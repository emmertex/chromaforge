//! CPU develop pipeline: linear Rec.2020 (EXIF-oriented) + [`DevelopSettings`] -> display sRGB + histogram.
//! Stages: 1. geometry (lens, perspective, crop, resample, defringe) -> 2. scene-linear (WB, spots, NR, skin, tone_eq, exposure, dehaze, local tone, texture, clarity, masks) -> 3. tone map -> 4. colour (OkLCh) -> 5. display (gamut map, encode, tone curves, vignette, grain).
//! Spatial params are relative to long edge. Exposure gain is applied per-pixel after spatial stages (shift-equivariant in log luminance) so [`render_cached`] reuses [`StageCache`] on tone/colour/exposure edits.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod auto;
pub mod auto_mask;
pub mod blemish;
pub mod brightness;
pub mod colorops;
pub mod colour_map;
pub mod cull;
pub mod curve;
pub mod depth_model;
pub mod dust;
pub mod fill_texture;
pub mod film_dust;
pub mod finish;
pub mod genpatch;
pub mod geometry;
pub mod glow;
pub mod grade;
pub mod grain;
pub mod hl_edge;
pub mod lens_blur;
pub mod levels;
pub mod local;
pub mod local_tone;
pub mod lut;
pub mod mask_space;
pub mod mask_tone;
pub mod masks;
pub mod meter;
pub mod mixer_measured;
pub mod negev_lift;
pub mod nrc_joint;
#[cfg(test)]
mod nrc_joint_reference;
pub mod optics;
pub mod output;
pub mod path_fill;
pub mod plugin_filters;
pub mod profiles;
pub mod quality;
pub mod recolor;
pub mod redeye;
pub mod retouch;
pub mod scene_model;
pub mod sensor_noise;
pub mod settings_turn;
pub mod skin;
pub mod source_stage;
pub mod split_v9;
pub mod spot_memory;
pub mod spots;
pub mod tone;
pub mod tone_eq;
pub mod tone_lift;
pub mod transform;
pub mod upright;
pub mod vignetting_calibration;
pub mod visualize;

pub use curve::{PARAM_AMOUNTS, PARAM_LUT, ParametricCurve};
pub use output::{DeepImage, DeepSamples, DisplaySpace, OutputDepth, OutputSpace, OutputTrc, Proof, ProofLut, proof_profile, register_proof_profile};
pub use visualize::{MaskView, Overlay, SharpenView};

use lcc_develop::{DevelopSettings, Treatment};
use std::any::Any;
use std::borrow::Cow;
use std::sync::{Arc, Mutex};

use lcc_raster::{Coverage, Histogram, Plane, Rgb32f, Rgba8, par_rows};

pub use tone::ToneMap;

/// Camera-space WB model (DNG spec ch. 6); re-evaluates camera matrices at the chosen white ([`local::wb_matrix_for`]).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CameraColor {
    /// The file's colour tags. Their profile look is left out (applied at load), except for its hue/saturation map
    /// and look table when [`Self::deferred_tables_gain`] says they wait for the white balance.
    pub tags: lcc_raw::ColorData,
    pub developed_for: lcc_color::Xy,
    /// Process V17 (`LoadOptions::defer_tables`): the source pixels are white-balanced, matrixed and scaled by this
    /// baseline-exposure gain, but the tags' hue/saturation map and look table are not in them yet; the scene-linear
    /// stage applies them after the white balance, at the chosen white ([`local::white_balance`]). `None`: any
    /// tables were applied while decoding, at the as-shot white.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred_tables_gain: Option<f32>,
}

/// Photo identity across decode sizes ([`SourceInfo::identity`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SourceIdentity {
    pub key: u64,
    /// Original size (px, either orientation; `[0, 0]` unknown) for sharing analyses across rounded preview sizes.
    pub size: [usize; 2],
}

/// Reads the picture a photo's per-photo analyses are made from ([`SourceInfo::analysis`]); `None` when unreadable.
/// Compared by identity (so [`SourceInfo`] stays `PartialEq`).
#[derive(Clone)]
pub struct AnalysisSource(pub Arc<dyn Fn() -> Option<Arc<Rgb32f>> + Send + Sync>);

impl AnalysisSource {
    /// The picture, read now.
    pub fn read(&self) -> Option<Arc<Rgb32f>> {
        (self.0)()
    }
}

impl std::fmt::Debug for AnalysisSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AnalysisSource")
    }
}

impl PartialEq for AnalysisSource {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Facts about the source the settings are interpreted against.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceInfo {
    /// Embedded DNG opcodes relative to EXIF-oriented source.
    pub lens: Option<lcc_develop::EmbeddedLens>,
    /// True if `lens` came from the file rather than a database profile.
    pub lens_from_file: bool,
    /// Raw uses absolute Kelvin WB; rendered uses relative scale around as-shot white.
    pub raw: bool,
    pub as_shot_temp: f64,
    pub as_shot_tint: f64,
    /// No measured illuminant: WB is relative to rendered look.
    pub relative_wb: bool,
    /// True if edited on relative scale before measured matrices were used ([`local::legacy_to_kelvin`]).
    pub legacy_relative_wb: bool,
    /// `None` adapts developed pixels via Bradford in linear Rec.2020.
    pub camera_color: Option<Arc<CameraColor>>,
    pub camera_tone: Option<tone::CameraTone>,
    /// Scene-linear luminance of sensor white after colour model; base curves divide by it (`tone::ToneMap::film`). `None` -> 1.0.
    pub white_scale: Option<f32>,
    /// Green row of inverse colour model (`probe · pixel` = raw green); anchors base curve input across WB ([`local::film_white_scale`]).
    pub green_probe: Option<[f32; 3]>,
    /// DNG semantic segmentation mattes for AI masks.
    pub mattes: Option<Arc<masks::Mattes>>,
    /// DNG `ProfileGainTableMap` ([`local_tone`]).
    pub local_tone: Option<Arc<local_tone::LocalTone>>,
    /// `None` uses process default ([`plugin_filters::set_default_host`]).
    pub filters: Option<plugin_filters::FilterHostRef>,
    /// Original long edge (px) when source is a smaller preview; scales NR ([`Plan::detail_scale`]) and pixel-scale plug-ins ([`source_stage`]).
    pub native_long: Option<usize>,
    /// True if raw lacks file matrices but has measured spectral matrices (`lcc_develop::CameraColour`).
    pub colorimetric: bool,
    /// DNG in linear RGB space (Photo Merge / Render to DNG); no camera profile applies.
    pub rendered_rgb: bool,
    /// Straight alpha (0..1), EXIF-oriented; pixels are flattened onto white in linear light and unflattened on export ([`render_alpha`]).
    pub alpha: Option<Arc<Plane>>,
    /// Film scanner IR pass ([`lcc_codecs::Decoded::infrared`]), dark under dust/scratches; read via [`render_plane`], never rendered.
    pub infrared: Option<Arc<Plane>>,
    pub generated: Option<genpatch::GenStore>,
    /// Normalized `[x0, y0, x1, y1]` (EXIF-oriented) regions content-aware fill must avoid (faces).
    pub avoid: Option<Arc<Vec<[f64; 4]>>>,
    /// Pre-demosaic hot/dead/stuck pixel repair (`None` if not raw).
    pub pixels: Option<PixelRepair>,
    /// The original's identity (file and content), the same at every decode size: slow per-photo analyses (Subject and
    /// scene model selections, [`auto_mask::for_source`]) are kept by it, so the loupe's and a 1:1 window's renders
    /// share one run. Made from the photo's fixed analysis source ([`SourceInfo::analysis`]), never whichever render
    /// asked first; a render without one keeps its own (see `plan`). `None`: kept by the pixels (a source of another
    /// size reruns them).
    pub identity: Option<SourceIdentity>,
    /// The one picture of the photo its per-photo analyses are made from (Subject, scene and depth models, sky
    /// analysis), read only when one has to be made: the session's preview-size decode of the original. Every render
    /// carrying it reads the same masks, whatever its own source's size or which render asked first (issue #1938).
    /// `None`: a render makes them from its own source and keeps them apart.
    pub analysis: Option<AnalysisSource>,
    /// Raw sources: where the developed picture sits in the active area and on the sensor (the same placement the
    /// raw's gain table uses), for a flat-field map ([`vignetting_calibration::field_for`]). `None`: not a raw.
    pub placement: Option<lcc_raw::gaintable::SourcePlacement>,
    /// The flat-field maps the settings may reference by id (`lcc_develop::Optics::vignetting_calibration`), from the catalog: the
    /// session fills it as it fills `generated`. `None`: no map renders.
    pub vignetting_maps: Option<vignetting_calibration::VignettingMapStore>,
    /// Where the source's colour interpretation came from (`"untagged"`, `"container"`,
    /// `"iccMatrixTrc"`, `"iccCms"`, `"iccUnsupported"`, `"naive"`, `"raw"`, `"demo"`), when known.
    pub space_origin: Option<String>,
    /// Bits per sample in the source file (`8`, `12`, `14`, `16`, `32`), when known.
    pub bits_per_sample: Option<u8>,
    /// Whether the source file stored floating-point samples.
    pub float: bool,
    /// The sensor's noise, measured on a raw's mosaic, and how the decode developed it ([`sensor_noise::SourceNoise`]):
    /// the joint colour NR's noise model from process V14 ([`colour_noise`]). `None` for every other source (no mosaic, a
    /// layout or development not carried) and for a decode not asked for it (an edit on V13 or earlier).
    pub sensor_noise: Option<Arc<sensor_noise::SourceNoise>>,
    /// The noise of a merge that holds linear RGB and no mosaic, and how the decode developed it
    /// ([`sensor_noise::LinearSourceNoise`]): the joint colour NR's noise model from process V16. `None` for every other source
    /// and for a decode not asked for it. Never together with `sensor_noise`.
    pub linear_noise: Option<Arc<sensor_noise::LinearSourceNoise>>,
}

/// Hot, dead and stuck pixels corrected on a raw's mosaic while it was decoded.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PixelRepair {
    /// Whether correction was on (the photo's `sensor.pixelFix`).
    pub on: bool,
    /// The camera body's key (`lcc_engine::sensor_maps::body_key`), when known.
    pub body: Option<String>,
    /// Samples corrected from the body's map, and found in this photo alone.
    pub from_map: u32,
    pub found: u32,
    /// The file's own orientation (the source is developed upright from it) and the developed sensor area's size
    /// before it: what turns a position on the photo into one on the sensor (sensor dust).
    pub orientation: lcc_geom::Orientation,
    pub developed: [usize; 2],
    /// The full raw data size and camera model (what a body's map is for).
    pub sensor: [usize; 2],
    pub model: String,
    /// Where the stored frame sits on the camera's sensor, when the file says (Nikon's crop modes): the body's maps are
    /// only used and added to for the same place.
    pub origin: Option<[usize; 2]>,
    /// The file states a window that is not its active area's, or one that cannot be read, so its place on the sensor is
    /// not known and no body's map is used for it or taught from it (`unplacedFrame` below).
    pub unplaced: bool,
    /// Why the body's pixel map was neither used for this photo nor added to by it (`threeSamples`, `otherSize`,
    /// `otherPlace`, `unplacedFrame`, `tooManyCandidates`: the names of `lcc_engine::sensor_maps::Refusal::key`), when it was not.
    pub map_refusal: Option<&'static str>,
}

impl Default for SourceInfo {
    fn default() -> Self {
        Self {
            raw: false,
            as_shot_temp: 6500.0,
            as_shot_tint: 0.0,
            lens: None,
            lens_from_file: false,
            relative_wb: false,
            legacy_relative_wb: false,
            camera_color: None,
            camera_tone: None,
            white_scale: None,
            green_probe: None,
            mattes: None,
            local_tone: None,
            filters: None,
            native_long: None,
            colorimetric: false,
            rendered_rgb: false,
            alpha: None,
            infrared: None,
            generated: None,
            avoid: None,
            pixels: None,
            identity: None,
            analysis: None,
            placement: None,
            vignetting_maps: None,
            space_origin: None,
            bits_per_sample: None,
            float: false,
            sensor_noise: None,
            linear_noise: None,
        }
    }
}

/// How a render shrinks its source to the output size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Downscale {
    /// Mitchell–Netravali: soft, no visible ringing. Previews and thumbnails.
    #[default]
    Smooth,
    /// Lanczos-3: keeps the detail a smaller output can hold, as a dedicated downscale does
    /// (exports, #2970). Its slight overshoot at hard edges stays below the output sharpening's.
    Sharp,
    /// Interactive previews: [`Sharp`](Self::Sharp) for a full-quality render that shrinks its
    /// source at least [`SHARP_PREVIEW_SHRINK`]×, so sharpening judged in the loupe looks as it will
    /// export; [`Smooth`](Self::Smooth) otherwise (drafts keep their budget, and a near-1:1 view
    /// gains nothing from the wider filter).
    Preview,
}

/// How much a full-quality preview must shrink its source before it uses the export's filter
/// ([`Downscale::Preview`]).
pub const SHARP_PREVIEW_SHRINK: f64 = 2.0;

impl Downscale {
    /// The filter of a render of `quality` that shrinks its source `shrink`× (output px per source px, inverted).
    pub fn filter_for(self, quality: Quality, shrink: f64) -> lcc_raster::resample::Filter {
        let sharp = match self {
            Downscale::Smooth => false,
            Downscale::Sharp => true,
            Downscale::Preview => quality == Quality::Full && shrink >= SHARP_PREVIEW_SHRINK,
        };
        if sharp { lcc_raster::resample::Filter::Lanczos3 } else { lcc_raster::resample::Filter::Mitchell }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Quality {
    /// Interactive drags: skips the most expensive refinements.
    Draft,
    #[default]
    Full,
}

#[derive(Clone, Copy, Debug)]
pub struct RenderRequest {
    /// Output must fit in `max_w × max_h` (aspect preserved). A box far beyond the photo is held
    /// to the render pixel ceiling (`geometry::MAX_RENDER_PIXELS`, or the photo's own pixels when
    /// larger) rather than allocated: see [`geometry::Frame::fit`].
    pub max_w: usize,
    pub max_h: usize,
    /// The box is the final export size, already fitted against the full-resolution photo.
    /// Reduced decode proxies must not fit it a second time.
    pub exact_size: bool,
    pub quality: Quality,
    /// Show the crop frame's content only (true) or the whole uncropped image (crop tool active).
    pub apply_crop: bool,
    /// A diagnostic view drawn over the result (e.g. Point Color's "visualize range").
    pub overlay: Overlay,
    /// Colour space of the result (exports; previews stay sRGB).
    pub space: OutputSpace,
    /// Sample format: 8-bit only, or also a 16-bit / linear float [`Rendered::deep`] (exports).
    pub depth: OutputDepth,
    /// Soft proofing (a proof against an output-device profile renders on the CPU; see [`Proof`]).
    pub proof: Option<Proof>,
    /// Render only this window of the output that `max_w × max_h` describes (a zoomed view):
    /// the result is that window's pixels, as in the whole render. See [`PixelWindow`].
    pub window: Option<PixelWindow>,
    /// Previews for a monitor with a display profile: render 8-bit into its primaries instead of
    /// `space` (see [`DisplaySpace`]). Of the deep renders only [`OutputDepth::F32Hdr`] does the same: its samples are
    /// then linear sRGB, negative where a colour lies outside sRGB.
    pub display: Option<DisplaySpace>,
    /// Filter of the downscale to the output size.
    pub downscale: Downscale,
    /// The output keeps the source's transparency (exports to PNG, TIFF and WebP): the caller
    /// renders unflattened colour and asks [`render_alpha`] for the alpha (issue #2976).
    pub alpha: bool,
}

/// A window of the (virtual) full output, in its pixels: what a zoomed view needs, rendered
/// without materializing the whole frame. The output frame is the one `max_w × max_h` fits, after
/// crop, straighten and flips, as drawn. Out-of-range windows are clamped into it. Spatial stages
/// (clarity, dehaze, sharpening…) read their neighbours, so ask for a margin around what is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelWindow {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl PixelWindow {
    /// This window inside a `full_w × full_h` frame: at least one pixel, wholly inside.
    pub fn clamped(self, full_w: usize, full_h: usize) -> PixelWindow {
        let (fw, fh) = (full_w.max(1), full_h.max(1));
        let x = self.x.min(fw - 1);
        let y = self.y.min(fh - 1);
        PixelWindow { x, y, w: self.w.clamp(1, fw - x), h: self.h.clamp(1, fh - y) }
    }
}

/// The longest output side a render may be asked for (TIFF/PNG/JPEG all fit within it).
pub const MAX_OUTPUT_SIDE: usize = 65_535;
/// The most output pixels a render may be asked for (the box it fits into, ≈ 1.07 Gpx).
pub const MAX_OUTPUT_PIXELS: usize = 1 << 30;

/// Rejects an output box past [`MAX_OUTPUT_SIDE`] or [`MAX_OUTPUT_PIXELS`] before anything is
/// sized from it.
pub fn check_output_size(max_w: usize, max_h: usize) -> Result<(), String> {
    let pixels = max_w.checked_mul(max_h);
    if max_w > MAX_OUTPUT_SIDE || max_h > MAX_OUTPUT_SIDE || pixels.is_none_or(|n| n > MAX_OUTPUT_PIXELS) {
        return Err(format!("output size {max_w}×{max_h} is too large (at most {MAX_OUTPUT_SIDE} px per side and {MAX_OUTPUT_PIXELS} pixels)"));
    }
    Ok(())
}

/// Fails when a visible brush mask holds more dabs than its budget ([`masks::MAX_STROKE_DABS`]) at this render's
/// output size: the render would otherwise skip its later strokes (an erase among them) and show a wrong mask
/// (upstream #3681).
pub fn check_brush_budget(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest) -> Result<(), String> {
    let brush = |m: &lcc_develop::Mask| m.visible && m.components.iter().any(|c| matches!(c.shape, lcc_develop::MaskShape::Brush { .. }));
    if !s.masks.iter().any(brush) {
        return Ok(());
    }
    let p = plan(src, info, s, req);
    // (the masks the render applies: one past the cap is never drawn, so its strokes cannot fail the render)
    for m in masks::kept_within(&s.masks, p.mask_cap()).filter(|m| brush(m)) {
        for c in &m.components {
            if let lcc_develop::MaskShape::Brush { strokes } = &c.shape
                && masks::brush_over_budget(strokes, &p.frame.for_mask(m.on_photo), p.w, p.h)
            {
                return Err(format!("mask \"{}\": the brush strokes hold more than {} dabs at this size", m.name, masks::MAX_STROKE_DABS));
            }
        }
    }
    Ok(())
}

impl RenderRequest {
    /// A request fitting in `max_w × max_h` (the size ceiling of [`Self::max_w`] applies).
    pub fn fit(max_w: usize, max_h: usize) -> Self {
        Self {
            max_w,
            max_h,
            exact_size: false,
            quality: Quality::Full,
            apply_crop: true,
            overlay: Overlay::None,
            space: OutputSpace::Srgb,
            depth: OutputDepth::U8,
            proof: None,
            window: None,
            display: None,
            downscale: Downscale::Smooth,
            alpha: false,
        }
    }

    /// Render to a final size calculated from the original photo, even from a rounded proxy.
    pub fn exact(width: usize, height: usize) -> Self {
        Self { exact_size: true, ..Self::fit(width, height) }
    }

    /// The output size for `frame`. An exact box stands against a proxy that only rounds the photo's
    /// shape differently; a source of another shape (a raw's embedded preview) is fitted, not
    /// stretched, and a box the render pixel ceiling shrinks is shrunk.
    fn size(&self, frame: &geometry::Frame) -> (usize, usize) {
        let fitted = frame.fit(self.max_w, self.max_h);
        let exact = (self.max_w.max(1), self.max_h.max(1));
        let near = |a: usize, b: usize| a.abs_diff(b) <= b / 64 + 1;
        let under_ceiling = exact.0 as f64 * exact.1 as f64 <= frame.pixel_ceiling();
        if self.exact_size && under_ceiling && near(fitted.0, exact.0) && near(fitted.1, exact.1) { exact } else { fitted }
    }
}

pub struct Rendered {
    /// The result, 8-bit (for deep renders: `deep` reduced to 8 bits, display-encoded).
    pub image: Rgba8,
    pub histogram: Histogram,
    /// The high-bit-depth result when [`RenderRequest::depth`] asks for one.
    pub deep: Option<DeepImage>,
    /// What went wrong without failing the render (e.g. a plug-in filter that isn't installed or
    /// failed and was skipped).
    pub warnings: Vec<String>,
    /// Which pixels of `image` show the photo, when lens corrections or perspective leave a blank
    /// border ([`geometry::Frame::coverage`]); `None` when all of them do. `histogram` leaves the rest out.
    pub coverage: Option<Arc<Coverage>>,
    /// Straight alpha (0..1) of the output, the size of `image`, when the request keeps the
    /// source's transparency and the source has some ([`render_alpha`]).
    pub alpha: Option<Plane>,
}

/// Everything the per-pixel stage needs, precomputed at output resolution.
///
/// The image and planes are computed *before exposure* (so they can be reused while exposure is
/// dragged): the per-pixel stage multiplies the image by `gain` and shifts log planes by `ev`.
/// Spatial filters on log luminance are shift-equivariant, so this equals filtering after exposure.
pub(crate) struct Prepared {
    pub img: Arc<Rgb32f>,
    /// Log2 luminance relative to middle grey (before exposure: add `ev`).
    pub log_l: Arc<Plane>,
    pub base: Arc<Plane>,
    pub clarity_blur: Option<Arc<Plane>>,
    pub texture_blur: Option<Arc<Plane>>,
    /// Log luminance blurred at the sharpen radius (the pixel-scale band sharpening boosts).
    pub sharpen_blur: Option<Arc<Plane>>,
    pub dark: Option<Arc<Plane>>,
    /// Blurred chromaticity (`rgb / Y`) for local Moiré / Noise.
    pub chroma_blur: Option<Arc<Rgb32f>>,
    /// Airlight of `dark` (before exposure).
    pub air: f32,
    pub masks: Vec<masks::Evaluated>,
    /// The masks' own Whites / Blacks tone ranges ([`Plan::mask_tone`]).
    pub mask_tone: Vec<[f32; 4]>,
    /// The global Highlights / Shadows table of process V17 ([`Plan::tone_lift`]).
    pub tone_lift: Option<Arc<tone_lift::Lift>>,
    /// Process V17's extra Highlights pull next to clipped areas ([`Plan::edge_pull`]).
    pub edge_pull: Option<Arc<hl_edge::EdgePull>>,
    /// The masks' Recolor main colours by mask id ([`Plan::recolor`]); copied from the plan in
    /// `render_impl`, so the GPU path reads the same numbers ([`crate::recolor`]).
    pub recolor: Vec<(u32, recolor::Reference)>,
    /// Output pixels per unit of the source long edge.
    pub px_per_long: f64,
    /// How many masks the render applies ([`Plan::mask_cap`]); the per-mask lists the per-pixel stage builds follow it.
    pub mask_cap: usize,
}

impl Prepared {
    /// A point-wise-only preparation: no blurred planes, masks or airlight, `base` the image's own
    /// log luminance (so Highlights / Shadows see each pixel as flat). What a LUT bake or a test
    /// that never reaches a spatial stage needs; one place to add a field's neutral value.
    pub(crate) fn point_wise(img: Arc<Rgb32f>, log_l: Arc<Plane>, px_per_long: f64, mask_cap: usize) -> Prepared {
        Prepared {
            img,
            base: log_l.clone(),
            log_l,
            clarity_blur: None,
            texture_blur: None,
            sharpen_blur: None,
            dark: None,
            chroma_blur: None,
            air: 1.0,
            masks: Vec::new(),
            mask_tone: Vec::new(),
            recolor: Vec::new(),
            tone_lift: None,
            edge_pull: None,
            px_per_long,
            mask_cap,
        }
    }
}

/// Output size for a source of `src_w × src_h` under `s`, fitting `max_w × max_h`. `lens` is the
/// source's embedded lens ([`SourceInfo::lens`]; `None` for a source without one): the render's
/// frame shrinks the crop inside the corrected photo, so a size asked without the lens would be the
/// unshrunk crop's and the render would not fill it.
pub fn output_size(src_w: usize, src_h: usize, s: &DevelopSettings, lens: Option<&lcc_develop::EmbeddedLens>, req: &RenderRequest) -> (usize, usize) {
    req.size(&geometry::Frame::with_lens(src_w, src_h, s, req.apply_crop, lens))
}

/// Size of the cropped output of a `src_w × src_h` source under `s` at the source's own resolution
/// (what a full-size export produces); `lens` as for [`output_size`]. The one thing it cannot know
/// without the pixels is the shrink an estimated lateral CA adds ([`frame_for`], Remove CA).
pub fn native_output_size(src_w: usize, src_h: usize, s: &DevelopSettings, lens: Option<&lcc_develop::EmbeddedLens>) -> (f64, f64) {
    geometry::Frame::with_lens(src_w, src_h, s, true, lens).native_size()
}

/// The geometric frame `render` uses for `src` (lens data, automatic CA estimate included).
pub fn frame_for(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, apply_crop: bool) -> geometry::Frame {
    let mut frame = geometry::Frame::with_lens(src.width, src.height, s, apply_crop, info.lens.as_ref());
    // (in every frame of the render: the noise model's tiles, masks, spots and Upright see the corrected light too)
    frame.add_vignetting_calibration(vignetting_calibration::field_for(info, s, frame.orient));
    if s.optics.remove_ca && s.section_enabled("optics") {
        frame.add_lateral_ca(optics::estimate_lateral_ca(src));
        if geometry::Frame::keeps_crop_inside_photo(s, apply_crop) {
            // The estimated CA moves the colour planes too: keep the crop inside every one of them (an extended
            // crop is left past the photo, as `with_lens` leaves it).
            frame.constrain_to_image(s.geometry.constrain_crop);
        }
    }
    frame
}

/// Intermediate results of recent renders of one view, reused by [`render_cached`].
///
/// Each stage is keyed by exactly the inputs it depends on: the resampled source by the source
/// buffer, framing and output size; the white-balanced, retouched, denoised image by those plus
/// white balance, spots and noise reduction; each spatial plane by that plus its own radius. So a
/// tone or colour slider drag (or exposure) re-runs only the per-pixel stage, a clarity drag skips
/// resampling and noise reduction, and so on. Holds the last few output sizes (a draft-size and a
/// full-size render of the same view both stay warm).
pub struct StageCache {
    entries: Mutex<Vec<CacheEntry>>,
    capacity: usize,
    /// Another renderer's per-view state (the GPU renderer keeps its device-resident stages here).
    ext: Mutex<Option<Arc<dyn Any + Send + Sync>>>,
}

impl Default for StageCache {
    fn default() -> Self {
        StageCache { entries: Mutex::new(Vec::new()), capacity: 2, ext: Mutex::new(None) }
    }
}

impl StageCache {
    /// Drop everything (e.g. when memory is needed).
    pub fn clear(&self) {
        self.lock().clear();
        source_stage::clear();
        *self.ext.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Per-view state of type `T` kept alongside this cache (created on first use). Lets another
    /// renderer of the same view (e.g. `lcc-gpu`) keep its own stage cache with this one.
    pub fn extension<T: Any + Send + Sync + Default>(&self) -> Arc<T> {
        let mut g = self.ext.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = g.as_ref()
            && let Ok(t) = e.clone().downcast::<T>()
        {
            return t;
        }
        let t = Arc::new(T::default());
        *g = Some(t.clone());
        t
    }

    /// The per-view state of type `T` if there is one (unlike [`Self::extension`], never creates it).
    pub fn peek_extension<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.ext.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|e| e.clone().downcast::<T>().ok())
    }

    /// Bytes of the intermediate images held (each buffer counted once; the sources they were
    /// made from belong to their owner and are not counted).
    pub fn bytes(&self) -> usize {
        fn size<T>(i: &lcc_raster::Image<T>) -> usize {
            i.data.len() * std::mem::size_of::<T>()
        }
        let mut seen: Vec<usize> = Vec::new();
        let mut total = 0;
        let mut add = |p: usize, n: usize| {
            if !seen.contains(&p) {
                seen.push(p);
                total += n;
            }
        };
        for e in self.lock().iter() {
            add(Arc::as_ptr(&e.sampled) as usize, size(&e.sampled));
            if let Some((_, d)) = &e.dusted {
                add(Arc::as_ptr(d) as usize, size(d));
            }
            if let Some((_, f)) = &e.filtered {
                add(Arc::as_ptr(f) as usize, size(f));
            }
            if let Some((_, l)) = &e.lin {
                add(Arc::as_ptr(l) as usize, size(l));
            }
            if let Some((_, l)) = &e.nr {
                add(Arc::as_ptr(l) as usize, size(l));
            }
            let pl = &e.planes;
            let planes = pl.log_l.iter().chain(pl.base.iter().map(|x| &x.1)).chain(pl.clarity.iter().map(|x| &x.1));
            for p in planes.chain(pl.texture.iter().map(|x| &x.1)).chain(pl.sharpen.iter().map(|x| &x.1)).chain(pl.dark.iter().map(|x| &x.1)) {
                add(Arc::as_ptr(p) as usize, size(p));
            }
        }
        total
    }

    /// Number of cached output sizes.
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<CacheEntry>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn get(&self, src: &Arc<Rgb32f>, geo: u64) -> Option<CacheEntry> {
        self.lock().iter().find(|e| e.geo == geo && Arc::ptr_eq(&e.src, src)).cloned()
    }

    /// The joint colour NR's noise model of the whole frame ([`colour_noise`]) kept under `key` ([`Plan::noise_key`]) by any
    /// entry of this view for `src`: it is the frame's, not a window's, so the window beside this one has measured it already.
    fn colour_noise_of(&self, src: &Arc<Rgb32f>, key: u64) -> Option<nrc_joint::JointNoise> {
        self.lock().iter().filter(|e| Arc::ptr_eq(&e.src, src)).find_map(|e| e.colour_noise.filter(|(k, _)| *k == key).map(|(_, n)| n))
    }

    fn put(&self, e: CacheEntry) {
        let mut v = self.lock();
        v.retain(|o| !(o.geo == e.geo && Arc::ptr_eq(&o.src, &e.src)));
        v.push(e);
        while v.len() > self.capacity {
            v.remove(0);
        }
    }
}

#[derive(Clone)]
struct CacheEntry {
    src: Arc<Rgb32f>,
    geo: u64,
    sampled: Arc<Rgb32f>,
    /// `sampled` with the film dust of the infrared pass filled in, keyed by [`film_dust_key`]: `sampled` itself stays
    /// the plain resample, which the key `geo` stands for (it does not include the film dust settings, so a dusted
    /// image kept there came back after Film Dust was turned off or its sensitivity lowered).
    dusted: Option<(u64, Arc<Rgb32f>)>,
    /// `sampled` (dusted) after the Source plug-in filters, keyed by [`Plan::source_key`] (and draft).
    filtered: Option<(u64, Arc<Rgb32f>)>,
    lin: Option<(u64, Arc<Rgb32f>)>,
    /// The denoised image before Smooth Skin (the same buffer as `lin` when Smooth Skin is off): a
    /// Smooth Skin drag redoes only Smooth Skin.
    nr: Option<(u64, Arc<Rgb32f>)>,
    /// The joint colour NR's noise model of the whole frame ([`colour_noise`]), keyed by [`Plan::noise_key`].
    colour_noise: Option<(u64, nrc_joint::JointNoise)>,
    /// A draft's image after colour NR alone, keyed by [`Plan::draft_col_key`].
    draft_col: Option<(u64, Arc<Rgb32f>)>,
    planes: local::Planes,
}

fn hash_of(parts: impl std::hash::Hash) -> u64 {
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
    BuildHasherDefault::<DefaultHasher>::default().hash_one(parts)
}

/// What a render resolves to before any pixel work: the effective settings (profile and Upright
/// applied), the geometric frame, the output size and the stage-cache keys. Shared by the CPU
/// renderer and the GPU renderer (`lcc-gpu`), so both key their caches identically.
pub struct Plan<'a> {
    pub settings: Cow<'a, DevelopSettings>,
    pub frame: geometry::Frame,
    pub w: usize,
    pub h: usize,
    /// Output pixels per unit of the oriented source's long edge.
    pub px_per_long: f64,
    /// Long edge of the source buffer (px).
    pub src_long: usize,
    /// Output pixels per pixel of the original photo ([`SourceInfo::native_long`], else the source
    /// buffer), at most 1: the scale of noise reduction, whose radii are in the original's pixels.
    pub detail_scale: f32,
    /// Key of the resampled source (together with the source buffer's identity).
    pub geo: u64,
    /// Key of the white-balanced, retouched, denoised, skin-smoothed image (and of the planes
    /// computed from it).
    pub lin_key: u64,
    /// [`Self::lin_key`] of the whole output frame: the same for every window of it (a zoomed
    /// view's tiles), so what is worked out from a window's linear pixels can be kept in the
    /// whole frame's coordinates ([`Self::filter_frame`] places the window) and shared by the
    /// windows around it.
    pub frame_lin_key: u64,
    /// [`Self::lin_key`] before Smooth Skin (equal to it when Smooth Skin is off).
    pub nr_key: u64,
    /// [`Self::lin_key`] without the noise-reduction settings: draft renders reuse the smooth
    /// planes of an image that differs from this one only in its noise reduction.
    pub pre_nr_key: u64,
    /// Key of the whole frame's noise model for the joint colour NR ([`colour_noise`]): what it is
    /// measured after (everything before the colour NR), not the colour NR's own settings.
    pub noise_key: u64,
    /// A draft with luminance NR (a slider drag): the key of the image after colour NR alone,
    /// before luminance NR ([`local::denoise_lum_draft`]). The draft applies luminance NR on top of that
    /// cached image, so a Luminance / Detail drag skips the colour NR. Full renders: `None` (they
    /// run luminance NR first, then colour NR, as always).
    pub draft_col_key: Option<u64>,
    /// Red eye / pet eye corrections with their detected pupils, in output pixels.
    pub eyes: Vec<redeye::EyeK>,
    /// The whole frame's dehaze airlight, for a windowed render (which can't see the whole frame).
    pub fixed_air: Option<f32>,
    /// The tone range each visible mask's Whites / Blacks act on, fitted to the tones under it in a fixed-size
    /// render of the whole frame ([`mask_tone`]), so previews, zoomed windows and exports agree; empty when no mask
    /// has Whites or Blacks (the masks then use [`finish::DEFAULT_MASK_TONE`]).
    pub mask_tone: Vec<[f32; 4]>,
    /// Process V17's global Highlights / Shadows curve for this photo ([`tone_lift`]), from a fixed-size render of
    /// the whole frame so previews, zoomed windows and exports agree; `None` before V17 or with both at 0.
    pub tone_lift: Option<Arc<tone_lift::Lift>>,
    /// Process V17's extra pull of a raw's Highlights − next to clipped areas ([`hl_edge`]), over the whole output
    /// frame; `None` without it.
    pub edge_pull: Option<Arc<hl_edge::EdgePull>>,
    /// Each visible mask's Recolor main colour, by mask id, measured on a fixed-size render of the
    /// whole frame ([`recolor::measure`]), so previews, zoomed windows, exports and the GPU agree;
    /// empty when no mask has Recolor on. A mask without an entry here recolors nothing.
    pub recolor: Vec<(u32, recolor::Reference)>,
    /// A windowed render works on a larger window when spots reach into it (see
    /// [`render_window`]); this is the requested window inside the rendered one, which
    /// the result is cut to.
    pub keep: Option<PixelWindow>,
    /// The source's segmentation mattes ([`SourceInfo::mattes`]).
    pub mattes: Option<Arc<masks::Mattes>>,
    /// The Source-stage plug-in filters (resolved), whose key is part of [`Self::pre_nr_key`].
    pub source_filters: Arc<plugin_filters::Stack>,
    /// Where the rendered pixels sit in the whole output frame (`x, y, full_w, full_h`), for
    /// position-dependent plug-in filters.
    pub filter_frame: lcc_filters::FrameInfo,
    /// The whole output frame (before any window), at which pixel-scale Source filters run
    /// ([`source_stage`]).
    pub whole_frame: geometry::Frame,
    /// The photo's full pixel count, when the source filters that work pixel by pixel run on a reduced copy of it
    /// ([`source_stage::MAX_NATIVE_PIXELS`]).
    filters_reduced_from: Option<usize>,
    /// The whole output frame's size (`full_w, full_h`; a windowed render is part of it).
    pub full_size: (usize, usize),
    /// Lens Blur's distance grid, when Lens Blur is on ([`lens_blur::resolve`]).
    pub lens_blur: Option<Arc<lens_blur::Depth>>,
}

impl Plan<'_> {
    /// How many masks this render applies ([`masks::max_masks`] of the WHOLE output frame, so every window of one
    /// export keeps the same masks): the cap every per-mask list of the render is built under ([`masks::kept_within`]).
    pub fn mask_cap(&self) -> usize {
        masks::max_masks(self.full_size.0, self.full_size.1)
    }
}

/// What a render of `plan` can already say it will not do, before drawing a pixel: plain-language warnings for
/// [`Rendered::warnings`]. Both renderers report these, so a CPU and a GPU render of one edit say the same.
pub fn plan_warnings(plan: &Plan<'_>) -> Vec<String> {
    let mut warnings = Vec::new();
    if plan.lens_blur.as_ref().is_some_and(|d| d.source == lens_blur::DepthSource::Subject) {
        warnings.push(lens_blur::NO_MODEL_WARNING.to_string());
    }
    if let Some(pixels) = plan.filters_reduced_from {
        warnings.push(format!(
            "Plug-in filters that work pixel by pixel ran on a copy of at most {} megapixels, then scaled back up: this photo has {} megapixels.",
            source_stage::MAX_NATIVE_PIXELS / 1_000_000,
            pixels.div_ceil(1_000_000)
        ));
    }
    let cap = plan.mask_cap();
    let dropped = masks::dropped_within(&plan.settings.masks, cap);
    if dropped > 0 {
        let was = if dropped == 1 { "was" } else { "were" };
        warnings.push(format!(
            "{dropped} of the {} masks {was} not applied, none of their adjustments is drawn: at this size only the first {cap} fit in memory (a smaller size keeps more, so a small preview can show masks the export leaves out). Export smaller, or delete masks you no longer use.",
            cap + dropped
        ));
    }
    warnings
}

/// The source facts a render's per-photo analyses are keyed by ([`auto_mask::photo_key`]). A render carrying the
/// photo's fixed analysis source ([`SourceInfo::analysis`]) keys them by the photo alone: made from that one picture
/// whichever render asks first, so the loupe, a 1:1 window and an export share one run of the models and an export
/// reads the same masks in every app run. A render without it keys them by its own decode size, so it never takes, or
/// leaves behind, an analysis made from another render's picture (before: the first render to ask decided the masks
/// for every later one, and the same photo exported in two runs came out two ways; issue #1938: loupe's 2560 px
/// source vs the export's own, 80 levels apart on 2 % of a masked photo). `None`: `info` as is (a fixed analysis
/// source, or no identity: analyses keyed by the pixels).
fn analysis_info(src: &Rgb32f, info: &SourceInfo) -> Option<SourceInfo> {
    let id = info.identity.filter(|_| info.analysis.is_none())?;
    let key = hash_of((id.key, "own source", src.width, src.height));
    Some(SourceInfo { identity: Some(SourceIdentity { key, ..id }), ..info.clone() })
}

/// Long edge of the small render a windowed render estimates the whole frame's airlight from.
const AIRLIGHT_PROXY_EDGE: usize = 384;

/// Resolve `s` against `src` for `req` (see [`Plan`]).
pub fn plan<'a>(src: &Rgb32f, info: &SourceInfo, s: &'a DevelopSettings, req: &RenderRequest) -> Plan<'a> {
    // what the per-photo analyses (Subject, scene, depth, sky) are made from and kept by
    let analysed = analysis_info(src, info);
    let analysed = analysed.as_ref().unwrap_or(info);
    // the whole-photo helpers below read the photo as the Source plug-in filters turn it
    let aux_cell = std::cell::OnceCell::new();
    let aux = || -> &Rgb32f { aux_cell.get_or_init(|| source_stage::aux_source(src, info, s)).as_deref().unwrap_or(src) };
    let mut settings: Cow<'a, DevelopSettings> = match profiles::effective(s) {
        Cow::Borrowed(b) => upright::resolve(if upright::pending(b) { aux() } else { src }, info, b),
        Cow::Owned(o) => Cow::Owned(upright::resolve(if upright::pending(&o) { aux() } else { src }, info, &o).into_owned()),
    };
    visualize::adjust_settings(req.overlay, &mut settings);
    // A Clone or Heal spot without a source gets one chosen here, from a fixed-size render of the whole frame, in every
    // render of the edit: a window must not choose from the pixels it happens to hold, and the whole render and the
    // export must choose the way the window does, or a zoomed view and the export of one edit would differ
    // (a Remove spot without a source is rebuilt from its surroundings, not copied from a source: giving it one turned
    // it into a Heal in the window while the whole render, and the export, kept the fill; an Even Out spot reads no
    // source either, so it is not asked for one: `spots::needs_picked_source`)
    if settings.spots.iter().any(spots::needs_picked_source) {
        // (every spot is picked on one 512 px picture of the frame, made once: not one resample of the whole source per spot)
        let basis = spots::PickBasis::new(aux(), info, &settings);
        let picked: Vec<Option<lcc_geom::Point>> = settings
            .spots
            .iter()
            .map(|sp| {
                spots::stored_source(sp)
                    .or_else(|| spots::needs_picked_source(sp).then(|| basis.as_ref().and_then(|b| spots::pick_source_in(b, sp, None))).flatten())
            })
            .collect();
        for (sp, o) in settings.to_mut().spots.iter_mut().zip(picked) {
            sp.source_offset = o;
        }
    }
    let s = &*settings;
    let mut frame = frame_for(src, info, s, req.apply_crop);
    let (full_w, full_h) = req.size(&frame);
    // how many masks this render applies, asked once of the WHOLE output frame (what `Plan::mask_cap` answers later)
    let mask_cap = masks::max_masks(full_w, full_h);
    let shrink = frame.crop.rect_px(frame.ow, frame.oh).width() / full_w.max(1) as f64;
    frame.downscale = req.downscale.filter_for(req.quality, shrink);
    let whole_frame = frame.clone();
    // sizes and scale are those of the whole output; a window only narrows what is drawn
    let px_per_long = frame.px_per_long(full_w);
    let src_long = src.width.max(src.height);
    // (an original reported smaller than the source is the source)
    let native_long = info.native_long.unwrap_or(0).max(src_long).max(1);
    let detail_scale = local::detail_scale(px_per_long, native_long);
    let mut fixed_air = None;
    let mut keep = None;
    let mut origin = (0, 0);
    let (frame, w, h) = match req.window {
        Some(win) => {
            let win = win.clamped(full_w, full_h);
            // (the masks that dehaze are the applied ones: a hidden one, or one past the cap, leaves the frame's airlight alone)
            if s.section_enabled("effects") && (s.effects.dehaze != 0.0 || masks::kept_within(&s.masks, mask_cap).any(|m| m.adjust.dehaze != 0.0)) {
                let k = (AIRLIGHT_PROXY_EDGE as f64 / full_w.max(full_h) as f64).min(1.0);
                let (pw, ph) = (((full_w as f64 * k).round() as usize).max(1), ((full_h as f64 * k).round() as usize).max(1));
                fixed_air = Some(local::frame_airlight(aux(), info, s, &frame, pw, ph));
            }
            // (the window the stages read, grown as `render_window` says: a render it cannot hold is the whole frame, cut back to
            // the request, whose own allocation says so when the machine cannot hold it)
            let reads = WindowReads { s, info, frame: &frame, full: (full_w, full_h), px_per_long, detail_scale, overlay: req.overlay };
            let work = render_window(&reads, win).unwrap_or(PixelWindow { x: 0, y: 0, w: full_w, h: full_h });
            if work != win {
                keep = Some(PixelWindow { x: win.x - work.x, y: win.y - work.y, ..win });
            }
            origin = (work.x, work.y);
            (frame.window(full_w, full_h, work), work.w, work.h)
        }
        None => (frame, full_w, full_h),
    };
    let u = |v: usize| u32::try_from(v).unwrap_or(u32::MAX);
    let filter_frame = lcc_filters::FrameInfo {
        x: u(origin.0),
        y: u(origin.1),
        full_w: u(full_w),
        full_h: u(full_h),
        draft: req.quality == Quality::Draft,
        draft_scale: None,
        native_canvas_w: None,
        native_canvas_h: None,
        source: plugin_filters::image_source(info),
    };
    let source_filters = Arc::new(plugin_filters::Stack::resolve(info, s, lcc_develop::FilterStage::Source));
    let filters_reduced_from = source_filters.pixel_scale().then(|| source_stage::reduced_from(&whole_frame, info)).flatten();
    let geo = hash_of((format!("{frame:?}"), w, h));
    let (wb_t, wb_tint) = local::effective_wb(info, s);
    let eyes = redeye::resolve(src, &s.red_eye, &frame, w, h, px_per_long);
    let d = &s.detail;
    let pre_nr_key = hash_of((
        geo,
        [wb_t, wb_tint, info.as_shot_temp, info.as_shot_tint].map(f64::to_bits),
        format!("{:?}", s.spots),
        format!("{eyes:?}"),
        // defringe runs in this stage
        format!("{:?}", s.optics),
        // and the local tone mapping
        local_tone::enabled(info, s),
        src_long,
        // the Source plug-in filters run before this stage
        source_filters.key,
        // and film dust removal before them
        film_dust_key(info, s),
        // the process picks Heal's recipe and whether the white balance floors at zero
        (spots::heals_from_edge(s.process.process()), local::wb_floors(s.process.process())),
    ));
    // a generated patch whose file appears (or goes) changes the image
    let mut shown: Vec<bool> = genpatch::shown(&s.spots, info.generated.as_ref()).iter().map(Option::is_some).collect();
    // and so does the fill of a crop extended past the photo (issue #861)
    let edge_fill = genpatch::edge_fill(s, info.generated.as_ref());
    shown.push(edge_fill.is_some());
    let edge_fill_key = format!("{:?}", s.shown_edge_fill());
    // (what makes the linear image besides the window: the window's own geometry and red-eye
    // positions are left out, so every window of the frame shares it)
    let frame_lin_key = hash_of((
        format!("{whole_frame:?}"),
        (full_w, full_h),
        [wb_t, wb_tint, info.as_shot_temp, info.as_shot_tint].map(f64::to_bits),
        format!("{:?}", s.spots),
        format!("{:?}", s.red_eye),
        format!("{:?}", s.optics),
        local_tone::enabled(info, s),
        src_long,
        source_filters.key,
        film_dust_key(info, s),
        (&shown, &edge_fill_key),
        // (with the recipe Heal renders by)
        // (and whether the white balance floors at zero)
        (format!("{:?}", info.avoid), spots::heals_from_edge(s.process.process()), local::wb_floors(s.process.process())),
    ));
    // and the network that fills a Content-Aware spot: another model draws another picture from the same settings
    let fill_model = spots::fill_model_stamp(&s.spots);
    let frame_lin_key = hash_of((frame_lin_key, fill_model));
    let pre_nr_key = hash_of((pre_nr_key, shown, edge_fill_key, format!("{:?}", info.avoid), fill_model));
    // a draft's colour NR may take the half-resolution blur: its result is never a final render's
    // (the joint colour NR of V8 has no draft form)
    // (the process's filter, not whether it runs at this size: the key moves with the process even where nothing is drawn)
    let joint_nr = local::joint_colour_nr(s);
    let draft_nr = req.quality == Quality::Draft && d.nr_color > 0.0 && !joint_nr;
    // a draft's luminance NR runs on the colour-NR'd image with half-resolution coefficients
    // (`local::denoise_lum_draft`): never a final render's result either
    let draft_lum = req.quality == Quality::Draft && local::nr_params(s, detail_scale).0.is_some();
    let draft_col_key = draft_lum.then(|| {
        hash_of((
            pre_nr_key,
            [d.nr_color, d.nr_color_detail, d.nr_color_smoothness].map(f64::to_bits),
            detail_scale.to_bits(),
            draft_nr,
            joint_nr,
            "draft col",
        ))
    });
    let nr_key = hash_of((
        pre_nr_key,
        [d.nr_luminance, d.nr_detail, d.nr_color, d.nr_color_detail, d.nr_color_smoothness].map(f64::to_bits),
        // (what Contrast does under this process: nothing before V11)
        local::nr_contrast_weight(s).to_bits(),
        detail_scale.to_bits(),
        draft_nr,
        draft_lum,
        // the process picks the colour filter (Update to Current Process, undo)
        joint_nr,
    ));
    let noise_key = colour_noise_key(info, s, &whole_frame, (full_w, full_h), detail_scale, &source_filters);
    // Lens Blur's distance grid (the depth model's, else from the Subject selection)
    let lens_depth = lens_blur::resolve(aux(), analysed, s);
    let lens_key = lens_blur::key(s, lens_depth.as_deref(), mask_cap);
    let lin_key = match (skin::key(s), retouch::key(s), tone_eq::key(s), &lens_key) {
        (None, None, None, None) => nr_key,
        (k, r, t, l) => hash_of((nr_key, k, r, t, l)),
    };
    let frame_lin_key = hash_of((
        frame_lin_key,
        [d.nr_luminance, d.nr_detail, d.nr_color, d.nr_color_detail, d.nr_color_smoothness].map(f64::to_bits),
        // (what Contrast does under this process: nothing before V11)
        local::nr_contrast_weight(s).to_bits(),
        detail_scale.to_bits(),
        draft_nr,
        draft_lum,
        joint_nr,
        skin::key(s),
        retouch::key(s),
        tone_eq::key(s),
        &lens_key,
    ));
    // AI masks without a model: analysed once per photo look on the whole frame (cached)
    let mattes = if auto_mask::needed(s) {
        let mut m = info.mattes.as_deref().cloned().unwrap_or_default();
        m.auto = Some(auto_mask::for_source(aux(), analysed, s));
        Some(Arc::new(m))
    } else {
        info.mattes.clone()
    };
    let mask_tone = mask_tone::ranges(src, info, s, &whole_frame, mattes.as_deref(), mask_cap);
    let recolor = recolor::measure::references(src, info, s, &whole_frame, mattes.as_deref(), mask_cap, req.quality == Quality::Draft);
    let shown = finish::shown_tone(s, info);
    let tone_lift = if tone_lift::active(s) { tone_lift::for_frame(aux(), info, s, &whole_frame, shown.as_ref()) } else { None };
    let edge_pull = hl_edge::for_frame(aux(), info, s, &whole_frame, (full_w, full_h), origin, shown.as_ref());
    Plan {
        settings,
        frame,
        w,
        h,
        px_per_long,
        src_long,
        detail_scale,
        geo,
        lin_key,
        frame_lin_key,
        nr_key,
        pre_nr_key,
        noise_key,
        draft_col_key,
        eyes,
        fixed_air,
        mask_tone,
        tone_lift,
        edge_pull,
        recolor,
        keep,
        mattes,
        source_filters,
        filter_frame,
        whole_frame,
        filters_reduced_from,
        full_size: (full_w, full_h),
        lens_blur: lens_depth,
    }
}

/// How far (px) the joint colour NR of `s` reads around a pixel at `detail_scale`
/// ([`local::nrc_params`], [`nrc_joint::reach`]: the GPU's band halo): a window is grown by it and
/// cut back. 0 when it is off.
fn joint_nr_reach(s: &DevelopSettings, detail_scale: f32) -> f64 {
    if !local::joint_colour_nr_runs(s, detail_scale) {
        return 0.0;
    }
    // the plan of an image larger than any window (a smaller one only stops the plan sooner)
    local::nrc_params(s, detail_scale)
        .and_then(|p| p.passes.last().map(|p| nrc_joint::reach(&nrc_joint::scale_plan(p.sigma, usize::MAX, usize::MAX)) as f64))
        .unwrap_or(0.0)
}

/// Whether the joint colour NR filters the sensor's noise carried to the render ([`sensor_noise`]) rather than the
/// noise measured on the render: from process V14, for a source that has it ([`SourceInfo::sensor_noise`]),
/// from V16 for a merge that has its own ([`SourceInfo::linear_noise`], which V14 leaves alone), unless a
/// stage before the colour NR changes the noise in a way not carried: the camera's local tone map (a gain that varies
/// over the picture) and a mix with the AI-denoised picture. (Source plug-in filters keep the measured noise too:
/// [`colour_noise`] asks before this.)
pub fn carries_sensor_noise(info: &SourceInfo, s: &DevelopSettings) -> bool {
    let known = (s.process.process() >= lcc_develop::Process::V14 && info.sensor_noise.is_some()) || linear_noise(info, s).is_some();
    known && !local_tone::enabled(info, s) && s.denoise_amount() <= 0.0
}

/// A merge's own noise, for a process that reads it.
fn linear_noise<'a>(info: &'a SourceInfo, s: &DevelopSettings) -> Option<&'a sensor_noise::LinearSourceNoise> {
    info.linear_noise.as_deref().filter(|_| s.process.process() >= lcc_develop::Process::V16)
}

/// The sensor's noise carried to the whole output frame of `p` ([`carries_sensor_noise`]): the source's development
/// and decode, then the frame's orientation, prefilter and sample to its full size, under the render's white balance.
fn carried_noise(src: &Rgb32f, info: &SourceInfo, p: &Plan<'_>) -> Option<nrc_joint::JointNoise> {
    let s = &*p.settings;
    if !carries_sensor_noise(info, s) {
        return None;
    }
    let (fw, fh) = p.full_size;
    let steps = p.whole_frame.noise_steps(src.width, src.height, fw, fh);
    let wb = local::wb_matrix_for(info, s);
    match &info.sensor_noise {
        Some(mosaic) => mosaic.joint_noise(&steps, wb),
        None => linear_noise(info, s)?.joint_noise(&steps, wb),
    }
}

/// The joint colour NR's noise model of the whole frame. From process V14, for a source that has the sensor's noise,
/// that noise carried to the frame ([`carries_sensor_noise`]). Otherwise, and when that can't be carried, measured on
/// fixed tiles of it ([`nrc_joint::tiles`]) so that every window of it is filtered alike. The tiles are resampled,
/// tone-mapped (the camera's local tone map), white-balanced and luminance-denoised like the frame;
/// the retouching and defringing are left out. `None` when the joint colour NR is off, when the
/// render is the whole frame and that is a single tile (the noise is then measured on the image
/// itself, as the CPU and the GPU do), or when Source plug-in filters run (the tiles can't take
/// them; the noise is measured on the rendered pixels).
pub fn colour_noise(src: &Rgb32f, info: &SourceInfo, p: &Plan<'_>) -> Option<nrc_joint::JointNoise> {
    let s = &*p.settings;
    if !local::joint_colour_nr_runs(s, p.detail_scale) || !p.source_filters.is_empty() {
        return None;
    }
    if let Some(n) = carried_noise(src, info, p) {
        return Some(n);
    }
    let full = &p.whole_frame;
    let (fw, fh) = p.full_size;
    let windows = nrc_joint::tiles(fw, fh);
    if (p.w, p.h) == (fw, fh) && windows.len() == 1 {
        return None;
    }
    #[cfg(test)]
    COLOUR_NOISE_RUNS.with(|c| c.set(c.get() + 1));
    let t = profiling().then(web_time::Instant::now);
    let (lum, _) = local::nr_params(s, p.detail_scale);
    // the source oriented and prefiltered once for all tiles
    let sampled = full.sample_windows(src, fw, fh, &windows);
    let tiles: Vec<Rgb32f> = windows
        .into_iter()
        .zip(sampled)
        .map(|(t, mut img)| {
            let frame = if (t.w, t.h) == (fw, fh) { full.clone() } else { full.window(fw, fh, t) };
            local_tone::apply_frame(&mut img, info, s, &frame);
            local::white_balance(&mut img, info, s);
            local::apply_nr(&mut img, lum, None, false);
            img
        })
        .collect();
    let noise = nrc_joint::noise_of_tiles(&tiles);
    if let Some(t) = t {
        eprintln!("    nr colour noise model ({} tiles): {:.0} ms", tiles.len(), t.elapsed().as_secs_f64() * 1e3);
    }
    Some(noise)
}

/// The key of [`colour_noise`]'s model: what it is measured from, and nothing else, in the order [`colour_noise`] reads
/// it. It asks the same questions the function asks before it measures (whether the joint colour NR runs here at all
/// ([`local::joint_colour_nr_runs`]), and whether Source plug-in filters run, which the tiles cannot take), then hashes
/// the whole output frame's tiles (the frame and its size, not the window, so every window of it shares the model), as the
/// camera's local tone map, the white balance and the luminance NR leave them. The retouching (spots, red eye, film dust,
/// generated patches, defringe, the faces to avoid) is left out of the tiles, so moving a spot does not make the model be
/// measured again. `tests_window` sweeps every control against [`colour_noise`] itself: a setting that changes the model
/// without changing this key fails there.
fn colour_noise_key(
    info: &SourceInfo,
    s: &DevelopSettings,
    whole_frame: &geometry::Frame,
    (full_w, full_h): (usize, usize),
    detail_scale: f32,
    source_filters: &plugin_filters::Stack,
) -> u64 {
    let (wb_t, wb_tint) = local::effective_wb(info, s);
    let lum = local::nr_params(s, detail_scale).0.map(|n| [n.sigma, n.eps, n.k].map(f32::to_bits));
    hash_of((
        local::joint_colour_nr_runs(s, detail_scale),
        source_filters.is_empty(),
        format!("{whole_frame:?}"),
        (full_w, full_h),
        [wb_t, wb_tint, info.as_shot_temp, info.as_shot_tint].map(f64::to_bits),
        format!("{:?}", s.wb),
        local::wb_floors(s.process.process()),
        local_tone::enabled(info, s),
        lum,
        detail_scale.to_bits(),
        // (the sensor's noise, when the model is carried from it)
        carries_sensor_noise(info, s).then(|| (info.sensor_noise.as_ref().map(|n| n.key()), linear_noise(info, s).map(|n| n.key()))),
    ))
}

/// What a render of a window of the output reads, for [`render_window`]: the edit, the source's facts, the frame of the
/// whole output (`full` is its size) and the scales the stages' radii are taken at.
#[derive(Clone, Copy)]
pub struct WindowReads<'a> {
    pub s: &'a DevelopSettings,
    pub info: &'a SourceInfo,
    pub frame: &'a geometry::Frame,
    /// The whole output frame's size in pixels.
    pub full: (usize, usize),
    /// Output pixels per unit of the long edge ([`Plan::px_per_long`]).
    pub px_per_long: f64,
    /// Output pixels per pixel of the original, at most 1 ([`Plan::detail_scale`]).
    pub detail_scale: f32,
    pub overlay: Overlay,
}

/// Where a stage that reads a ring of pixels around each one sits against the stages that change pixels ([`RINGS`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RingSide {
    /// Reads the image after the spots (the noise reduction, Smooth Skin, Lens Blur, Glow, an overlay): the ring is grown
    /// first, then the spots and patches that touch the grown window are held whole.
    AfterSpots,
    /// Reads the image the spots read, after the generated patches are in it (Defringe): grown after the spots are held,
    /// and the patches that touch the ring are held whole.
    BeforeSpots,
    /// Reads the resample before anything is drawn on it (film dust): grown last.
    BeforePatches,
}

/// One stage of [`RINGS`]: its name, its side and how far (px) it reads around a pixel for `WindowReads`.
pub struct Ring {
    pub stage: &'static str,
    pub side: RingSide,
    pub reach: fn(&WindowReads<'_>) -> f64,
}

/// Every stage that reads a ring of pixels around each one, as a window must hold it: the one table [`render_window`]
/// folds, so a stage is added by a row here, and `tests_window` arms every row. (The side is the stage's place in the
/// render: [`lin_cpu`]'s order and then the stages after it.)
pub const RINGS: &[Ring] = &[
    Ring { stage: "smooth skin", side: RingSide::AfterSpots, reach: |c| skin::reach(c.s, c.px_per_long) },
    Ring { stage: "retouch", side: RingSide::AfterSpots, reach: |c| retouch::reach(c.s, c.px_per_long) },
    Ring { stage: "tone equalizer", side: RingSide::AfterSpots, reach: |c| tone_eq::reach(c.s, c.px_per_long) },
    Ring { stage: "lens blur", side: RingSide::AfterSpots, reach: |c| lens_blur::reach(c.s, c.px_per_long, masks::max_masks(c.full.0, c.full.1)) },
    Ring { stage: "colour noise reduction", side: RingSide::AfterSpots, reach: |c| joint_nr_reach(c.s, c.detail_scale) },
    Ring { stage: "glow", side: RingSide::AfterSpots, reach: |c| glow::reach(c.s, c.px_per_long) },
    Ring { stage: "spots overlay", side: RingSide::AfterSpots, reach: |c| visualize::reach(c.overlay, c.px_per_long) },
    Ring { stage: "defringe", side: RingSide::BeforeSpots, reach: |c| optics::defringe_reach(c.s, c.px_per_long / optics::DEFRINGE_REF_LONG) },
    Ring { stage: "film dust", side: RingSide::BeforePatches, reach: |c| film_dust::reach(c.s, c.info) },
];

/// The window a render of `win` (a window of the output) works on, so that every pixel of `win` comes out as in the whole
/// render: `win` grown backwards through the stages in the order they run: the rings of the stages after the spots
/// ([`RingSide::AfterSpots`]), then every spot, Auto Mask stroke and generated patch that touches it held whole with what
/// it reads ([`spots::window_for_reads_checked_with`]), then the ring Defringe reads and the patches in it, then the
/// ring film dust reads. The one composition: [`plan`] renders what it says and the engine's region gate asks it too.
/// `None` when something a window reads (a spot's source, an Auto Mask stroke, a patch) cannot be held in
/// [`spots::window_for_reads_checked_with`]'s span: [`plan`] then renders the whole frame (cut back to the request) and the
/// engine keeps the loupe's whole-frame render instead of a window.
pub fn render_window(c: &WindowReads<'_>, win: PixelWindow) -> Option<PixelWindow> {
    let (full_w, full_h) = c.full;
    let ring = |side: RingSide, w: PixelWindow| RINGS.iter().filter(|r| r.side == side).fold(w, |w, r| grow_window(w, (r.reach)(c), full_w, full_h));
    let patches = genpatch::patch_boxes(c.s, c.info.generated.as_ref(), c.frame, full_w, full_h);
    let hold = |w: PixelWindow| spots::window_for_reads_checked_with(c.s, c.frame, full_w, full_h, c.px_per_long, w, &patches);
    let w = hold(ring(RingSide::AfterSpots, win))?;
    let w = hold(ring(RingSide::BeforeSpots, w))?;
    Some(ring(RingSide::BeforePatches, w))
}

/// `win` grown by `reach` pixels on every side, inside the `full_w × full_h` output.
fn grow_window(win: PixelWindow, reach: f64, full_w: usize, full_h: usize) -> PixelWindow {
    if !(reach.is_finite() && reach >= 1.0) {
        return win;
    }
    let r = reach.min((full_w.max(full_h)) as f64) as usize;
    let (x0, y0) = (win.x.saturating_sub(r), win.y.saturating_sub(r));
    let (x1, y1) = ((win.x + win.w).saturating_add(r).min(full_w), (win.y + win.h).saturating_add(r).min(full_h));
    PixelWindow { x: x0, y: y0, w: x1.saturating_sub(x0).max(1), h: y1.saturating_sub(y0).max(1) }
}

/// Whether Smooth Skin or the retouch of people's parts (Teeth) changes this render (they run after noise
/// reduction; the GPU renderer does Smooth Skin itself and the retouch on the CPU).
pub fn skin_needs_cpu(s: &DevelopSettings) -> bool {
    skin::analysis(s).is_some() || retouch::active(s) || tone_eq::active(s)
}

/// Smooth Skin, then the retouch of people's parts, on the noise-reduced scene-linear image (both
/// renderers run this, so they match).
pub fn retouch_people(img: &mut Rgb32f, s: &DevelopSettings, frame: &geometry::Frame, px_per_long: f64) {
    timed("smooth skin", || skin::apply(img, s, frame, px_per_long));
    timed("retouch", || retouch::apply(img, s, frame, px_per_long));
    timed("tone equalizer", || tone_eq::apply(img, s, px_per_long));
}

/// Whether the scene-linear stage needs work only the CPU does (content-aware Fill, Generate and
/// sourceless Remove spots, the camera's local tone map).
pub fn lin_needs_cpu(s: &DevelopSettings, info: &SourceInfo) -> bool {
    // defringe and Clone / Heal / sourced Remove / Even Out spots have GPU kernels; spots rebuilt
    // from their surroundings (Fill, Generate, a Remove without a source) and the camera's local
    // tone map don't
    s.spots.iter().any(spots::synthesises) || local_tone::enabled(info, s) || genpatch::edge_fill(s, info.generated.as_ref()).is_some()
}

/// The white-balanced, defringed, retouched image (before noise reduction): the CPU part of the
/// scene-linear stage, in place.
pub fn lin_cpu(img: &mut Rgb32f, info: &SourceInfo, p: &Plan<'_>) {
    let s = &*p.settings;
    // generated patches are source pixels: before anything else touches them
    // the fill of a crop extended past the photo first: generated spots may reach into it
    if let (Some(layer), Some(e)) = (genpatch::edge_fill(s, info.generated.as_ref()), s.shown_edge_fill()) {
        genpatch::apply_edge_fill(img, &layer, &p.frame, genpatch::seed_of(&e.fill.id, e.fill.variant));
    }
    let patches = genpatch::shown(&s.spots, info.generated.as_ref());
    for (sp, layer) in s.spots.iter().zip(&patches) {
        if let (Some(g), Some(layer)) = (sp.shown_gen(), layer) {
            genpatch::apply_layer(img, layer, &p.frame, genpatch::seed_of(&g.id, g.variant));
        }
    }
    // (before the white balance: the gain's input is the as-shot development, as in the file)
    local_tone::apply(img, info, p);
    // (process V17: the camera profile's tables with it, after the white balance, DNG spec ch. 6)
    local::white_balance(img, info, s);
    optics::defringe(img, s, p.px_per_long / optics::DEFRINGE_REF_LONG);
    // a Generative spot changes nothing until its patch is there (not generated yet, moved since,
    // or its file is missing): no content-aware stand-in that looks like a poor AI result
    let skip: Vec<bool> = s.spots.iter().zip(&patches).map(|(sp, p)| p.is_some() || sp.mode == lcc_develop::SpotMode::Generate).collect();
    let avoid = genpatch::avoid_boxes(info.avoid.as_deref().map_or(&[][..], Vec::as_slice), &p.frame, img.width, img.height);
    spots::apply_skipping(img, &s.spots, &p.frame, p.px_per_long, p.detail_scale, &skip, &avoid, s.process.process());
    redeye::apply(img, &p.eyes);
}

/// The settings a render of `s` for `req` uses: the HDR edit for an [`OutputDepth::F32Hdr`]
/// render, otherwise its SDR rendition (see [`DevelopSettings::sdr_rendition`]). Every renderer
/// (CPU and GPU) goes through this, so an SDR render of an HDR edit looks the same everywhere.
pub fn settings_for<'a>(s: &'a DevelopSettings, req: &RenderRequest) -> std::borrow::Cow<'a, DevelopSettings> {
    if req.depth == OutputDepth::F32Hdr { std::borrow::Cow::Borrowed(s) } else { s.sdr_rendition() }
}

/// Long edge (pixels) of the small HDR render [`hdr_histogram`] measures.
pub const HDR_HISTOGRAM_EDGE: usize = 384;

/// Long edge of the render that gives a slider drag its live HDR histogram (drafts have none: a
/// second render per tick would slow them down), run beside the drafts by the UI.
pub const HDR_HISTOGRAM_DRAG_EDGE: usize = 192;

/// The histogram of an HDR edit's HDR rendition for a preview request `req`: a small float HDR
/// render of the same framing ([`HDR_HISTOGRAM_EDGE`]), binned with SDR on the left half and the
/// whole HDR range ([`Hdr::MAX_EV_LIMIT`](lcc_develop::Hdr::MAX_EV_LIMIT) stops above SDR
/// white, whatever the headroom limit, so the scale stays put) on the right ([`Histogram::of_hdr`]). A preview of
/// an HDR edit shows its SDR rendition; this says how far its highlights go. `None` for SDR edits,
/// high-bit-depth, windowed and proofed requests (their histogram stays the image's).
pub fn hdr_histogram(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest) -> Option<Histogram> {
    hdr_histogram_with(s, req, |hreq| render(src, info, s, hreq))
}

/// [`hdr_histogram`], its render reusing (and refreshing) the intermediate results in `cache`, as
/// [`render_cached`] does: the same histogram. A slider drag of an HDR edit then redoes only the
/// stages the slider feeds (a loupe rendered on the GPU leaves its cache's CPU entries free).
pub fn hdr_histogram_cached(src: &Arc<Rgb32f>, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest, cache: &StageCache) -> Option<Histogram> {
    hdr_histogram_with(s, req, |hreq| render_cached(src, info, s, hreq, cache))
}

fn hdr_histogram_with(s: &DevelopSettings, req: &RenderRequest, render: impl FnOnce(&RenderRequest) -> Rendered) -> Option<Histogram> {
    // a drag's loupe-sized drafts keep their own histogram (a second render per tick would slow
    // them down); a small draft (the drag's own histogram request, `HDR_HISTOGRAM_DRAG_EDGE`) gets
    // a draft-grade HDR pass of its size
    let small = req.max_w.max(req.max_h) <= HDR_HISTOGRAM_DRAG_EDGE;
    if !s.hdr.enabled || req.depth != OutputDepth::U8 || req.window.is_some() || req.proof.is_some() || (req.quality == Quality::Draft && !small) {
        return None;
    }
    let k = (HDR_HISTOGRAM_EDGE as f64 / req.max_w.max(req.max_h).max(1) as f64).min(1.0);
    let size = |v: usize| ((v as f64 * k).round() as usize).max(1);
    let hreq = RenderRequest {
        max_w: size(req.max_w),
        max_h: size(req.max_h),
        depth: OutputDepth::F32Hdr,
        overlay: Overlay::None,
        proof: None,
        window: None,
        display: None,
        ..*req
    };
    let r = render(&hreq);
    let deep = r.deep?;
    let DeepSamples::F32(v) = &deep.samples else { return None };
    Some(Histogram::of_hdr_image(v.as_chunks::<3>().0, deep.width, r.coverage.as_deref(), lcc_develop::Hdr::MAX_EV_LIMIT as f32))
}

/// Render `src` with settings `s`.
pub fn render(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest) -> Rendered {
    render_impl(Src::Borrowed(src), info, s, req, None)
}

/// [`render`], reusing (and refreshing) the intermediate results in `cache`. The output is
/// identical to [`render`]'s.
pub fn render_cached(src: &Arc<Rgb32f>, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest, cache: &StageCache) -> Rendered {
    render_impl(Src::Shared(src), info, s, req, Some(cache))
}

/// The source's alpha ([`SourceInfo::alpha`]) through the same geometry as [`render`] of the same
/// arguments: orientation, crop, straighten, flips, lens corrections, Transform / Upright and the
/// output size. Develop settings never touch it; areas the warp brings in from outside the source
/// are transparent. `None` when the source has no alpha or a plane that does not match `src`.
pub fn render_alpha(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest) -> Option<Plane> {
    render_plane(src, info.alpha.as_deref()?, info, s, req)
}

/// A plane of the source's size (its alpha, a scanner's infrared pass) through the same geometry
/// as [`render`] of the same arguments (see [`render_alpha`]). `None` when the plane is not the
/// size of `src`.
pub fn render_plane(src: &Rgb32f, plane: &Plane, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest) -> Option<Plane> {
    if plane.width != src.width || plane.height != src.height {
        return None;
    }
    let effective = s.effective();
    let rendition = settings_for(&effective, req);
    let plan = plan(src, info, &rendition, req);
    let a = plan.frame.sample_alpha(plane, plan.w, plan.h);
    // (a grown window is cut back to the request, as in `render_impl`)
    Some(match plan.keep {
        Some(k) => a.crop(k.x, k.y, k.w, k.h),
        None => a,
    })
}

// Times this thread measured the whole frame's colour noise ([`colour_noise`] past its early returns), for the tests that say
// a view's windows share one measurement.
#[cfg(test)]
thread_local! {
    pub(crate) static COLOUR_NOISE_RUNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// The image the masks of this thread's last render were evaluated on ([`render_impl`] before `local::prepare`), for the tests
// that say the pickers read that same image.
#[cfg(test)]
thread_local! {
    pub(crate) static MASKED_IMAGE: std::cell::RefCell<Option<Rgb32f>> = const { std::cell::RefCell::new(None) };
}

// Times this thread's renders ran the film dust stage on a resample (a hit on the cached dusted copy does not), for
// the tests that say a frame reused it.
#[cfg(test)]
thread_local! {
    pub(crate) static DUST_STAGE_RUNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What film dust removal does to a render: nothing without the pass or while off, else its settings.
fn film_dust_key(info: &SourceInfo, s: &DevelopSettings) -> u64 {
    match info.infrared.as_ref().filter(|_| film_dust::active(info, s)) {
        Some(ir) => hash_of((film_dust::pass_id(ir), s.film_dust.sensitivity.to_bits(), s.film_dust.expand.to_bits())),
        None => 0,
    }
}

enum Src<'a> {
    Borrowed(&'a Rgb32f),
    Shared(&'a Arc<Rgb32f>),
}

fn render_impl(src: Src<'_>, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest, cache: Option<&StageCache>) -> Rendered {
    let spots_left_out = spot_memory::skipped_here();
    // sections switched off with their eye render as if at their defaults (issue #316)
    let effective = s.effective();
    let edit: &DevelopSettings = &effective;
    let rendition = settings_for(edit, req);
    let s: &DevelopSettings = &rendition;
    // `Instant::now()` panics on wasm32-unknown-unknown: only read the clock when profiling.
    let lap = |what: &str, t: &mut Option<web_time::Instant>| {
        if let Some(t) = t {
            eprintln!("  {what}: {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
            *t = web_time::Instant::now();
        }
    };
    let mut t = profiling().then(web_time::Instant::now);
    let src_img: &Rgb32f = match &src {
        Src::Borrowed(r) => r,
        Src::Shared(a) => a,
    };
    let plan = plan(src_img, info, s, req);
    let Plan { ref frame, w, h, px_per_long, detail_scale, geo, lin_key, nr_key, .. } = plan;
    let s = &*plan.settings;
    // (what the plan alone says about the render: the GPU renderer reports the same ones, `plan_warnings`)
    let mut warnings = plan_warnings(&plan);

    let shared = match (&src, cache) {
        (Src::Shared(a), Some(c)) => Some((*a, c)),
        _ => None,
    };
    let cached = shared.and_then(|(a, c)| c.get(a, geo));
    let sampled = match &cached {
        Some(e) => e.sampled.clone(),
        // The first output-sized buffer: reserved fallibly, so a size the machine can't hold fails
        // the render with a warning (an empty image) instead of aborting the process.
        None => match frame.try_sample(src_img, w, h) {
            Ok(img) => Arc::new(img),
            Err(e) => {
                let image = Rgba8::new(0, 0);
                let histogram = Histogram::of_srgb8_covered(&image, None);
                return Rendered { image, histogram, deep: None, warnings: vec![e.to_string()], coverage: None, alpha: None };
            }
        },
    };
    lap("sample", &mut t);
    // film dust: the infrared pass's marks filled in before anything reads the pixels. The cache keeps the plain
    // resample (`raw`) under `geo` and the dusted copy under its own key.
    let raw = sampled;
    let (sampled, dusted) = if film_dust::active(info, s) {
        let key = film_dust_key(info, s);
        let hit = cached.as_ref().and_then(|e| e.dusted.clone()).filter(|(k, _)| *k == key);
        let d = match hit {
            Some((_, d)) => d,
            None => {
                let mut img = (*raw).clone();
                #[cfg(test)]
                DUST_STAGE_RUNS.with(|c| c.set(c.get() + 1));
                film_dust::stage(&mut img, src_img, info, s, frame);
                lap("film dust", &mut t);
                Arc::new(img)
            }
        };
        (d.clone(), Some((key, d)))
    } else {
        (raw.clone(), None)
    };

    // Source plug-in filters: cached by their stack; a draft that can't reuse a result runs them
    // on a reduced copy (its key marked, so a full render never takes it, nor what follows it)
    let stack = &plan.source_filters;
    let draft = req.quality == Quality::Draft;
    let draft_key = hash_of((stack.key, "draft"));
    let mut filtered = None;
    let mut draft_src = false;
    if !stack.is_empty() {
        let hit = cached.as_ref().and_then(|e| e.filtered.clone()).filter(|(k, _)| *k == stack.key || (draft && *k == draft_key));
        filtered = Some(match hit {
            Some(h) => h,
            None => source_stage::run(src_img, info, &plan, &sampled, draft, draft_key, &mut warnings),
        });
        draft_src = filtered.as_ref().is_some_and(|(k, _)| *k == draft_key);
        lap("plug-in filters (source)", &mut t);
    }
    let (lin_key, nr_key) = if draft_src { (hash_of((lin_key, "draft source")), hash_of((nr_key, "draft source"))) } else { (lin_key, nr_key) };
    let base = filtered.as_ref().map_or(&sampled, |(_, i)| i);

    let cached_nr = cached.as_ref().and_then(|e| e.nr.clone()).filter(|(k, _)| *k == nr_key);
    // kept from the cache unless this render makes a new one (a full render drops it)
    let mut draft_col = cached.as_ref().and_then(|e| e.draft_col.clone()).filter(|_| plan.draft_col_key.is_some());
    // (the model of the whole frame: another window's entry of the same view holds it as well as this one's does)
    let mut colour_noise = cached
        .as_ref()
        .and_then(|e| e.colour_noise)
        .filter(|(k, _)| *k == plan.noise_key)
        .or_else(|| shared.and_then(|(a, c)| c.colour_noise_of(a, plan.noise_key)).map(|n| (plan.noise_key, n)));
    let (lin, nr) = match cached.as_ref().and_then(|e| e.lin.clone()).filter(|(k, _)| *k == lin_key) {
        Some((_, img)) => (img, cached_nr.map(|(_, n)| n)),
        None => {
            let nr = match cached_nr {
                Some((_, img)) => img,
                None => {
                    let col_key = plan.draft_col_key.map(|k| if draft_src { hash_of((k, "draft source")) } else { k });
                    match (col_key, cached.as_ref().and_then(|e| e.draft_col.clone())) {
                        (Some(k), Some((ck, col))) if ck == k => {
                            // a luminance NR drag: the colour-NR'd image is kept, only luminance NR reruns
                            let mut img = (*col).clone();
                            local::denoise_lum_draft(&mut img, s, detail_scale);
                            draft_col = Some((k, col));
                            Arc::new(img)
                        }
                        _ => {
                            // Without a cache (or filters) the resampled buffer is ours: work on it in place.
                            let mut img =
                                if shared.is_some() || filtered.is_some() { (**base).clone() } else { Arc::unwrap_or_clone(sampled.clone()) };
                            let col = lin_and_nr(&mut img, info, &plan, src_img, req.quality == Quality::Draft, col_key.is_some(), &mut colour_noise);
                            if let (Some(k), Some(col)) = (col_key, col) {
                                draft_col = Some((k, col));
                            }
                            Arc::new(img)
                        }
                    }
                }
            };
            if lin_key == nr_key {
                (nr.clone(), Some(nr))
            } else {
                let mut img = (*nr).clone();
                after_nr(&mut img, &plan);
                (Arc::new(img), Some(nr))
            }
        }
    };
    lap("wb/spots/nr/skin", &mut t);
    let mut planes = match cached.map(|e| e.planes) {
        Some(p) if p.key == lin_key => p,
        // A draft while noise reduction changes (a slider drag): the wide, edge-aware planes of the
        // image before the change stand in (noise reduction barely moves a blur that wide); the
        // per-pixel log luminance and the fine texture band are redone. Keyed so a full-quality
        // render never takes them.
        Some(p) if req.quality == Quality::Draft && p.pre_nr == plan.pre_nr_key => p.for_other_nr(),
        _ => local::Planes { key: lin_key, pre_nr: plan.pre_nr_key, ..Default::default() },
    };
    // (what the masks of this render are evaluated on: the tests compare it with the pickers' image)
    #[cfg(test)]
    MASKED_IMAGE.with(|c| *c.borrow_mut() = Some((*lin).clone()));
    let mut prep = local::prepare(lin.clone(), s, frame, px_per_long, req.quality, &mut planes, plan.mattes.as_ref(), plan.full_size);
    if let Some(a) = plan.fixed_air {
        prep.air = a;
    }
    prep.mask_tone = plan.mask_tone.clone();
    prep.tone_lift = plan.tone_lift.clone();
    prep.edge_pull = plan.edge_pull.clone();
    prep.recolor = plan.recolor.clone();
    lap("prepare", &mut t);
    if let Some((a, c)) = shared {
        // (a render whose filters stopped short at its cancel keeps nothing: its pixels aren't the stack's; nor does
        // one that had no memory for a spot)
        if !was_cut() && spot_memory::skipped_here() == spots_left_out {
            c.put(CacheEntry {
                src: a.clone(),
                geo,
                sampled: raw,
                dusted,
                filtered,
                lin: Some((lin_key, lin)),
                nr: nr.map(|n| (nr_key, n)),
                colour_noise,
                draft_col,
                planes,
            });
        }
    }
    // the canvas a fill covers past the photo's edge (issue #861) counts as the photo
    let filled_past_edge = genpatch::edge_fill(s, info.generated.as_ref()).is_some();
    let mut display_filters = plugin_filters::Stack::resolve(info, s, lcc_develop::FilterStage::Display);
    // a filter limited to a mask blends by the mask's coverage on this render's grid (#1397)
    if s.active_plugin_filters(lcc_develop::FilterStage::Display).any(|f| f.mask.is_some()) {
        display_filters.set_masks(|fm| {
            let m = plan.settings.masks.iter().find(|m| m.id == fm.id).ok_or("its mask is gone")?;
            if let Some(e) = prep.masks.iter().find(|e| e.id == m.id) {
                return Ok((*e.alpha).clone());
            }
            let ev = plan.settings.light.exposure as f32;
            Ok(masks::evaluate_one(m, &plan.frame, plan.w, plan.h, &prep.img, &prep.log_l, ev, plan.mattes.as_deref()))
        });
    }
    let post = finish::Post { stack: &display_filters, frame: plan.filter_frame.clone(), warnings: std::cell::RefCell::new(&mut warnings) };
    if req.depth != OutputDepth::U8 {
        let deep = finish::finish_deep(&prep, s, frame, info, req.space, req.depth, req.display.as_ref(), req.proof, &post);
        // (a window the joint colour NR grew is cut back to the request)
        let deep = match plan.keep {
            Some(k) => deep.crop(k.x, k.y, k.w, k.h),
            None => deep,
        };
        let image = deep.to_rgba8();
        let coverage = frame.coverage(src_img.width, src_img.height, w, h).filter(|_| !filled_past_edge).map(|c| match plan.keep {
            Some(k) => Arc::new(c.crop(k.x, k.y, k.w, k.h)),
            None => Arc::new(c),
        });
        let histogram = Histogram::of_srgb8_covered(&image, coverage.as_deref());
        lap("finish (deep)", &mut t);
        return Rendered { image, histogram, deep: Some(deep), warnings, coverage, alpha: None };
    }
    let image = finish::finish(&prep, s, frame, info, req.space, req.display.as_ref(), req.proof, &post);
    lap("finish", &mut t);
    let cut = |i: &Rgba8| match plan.keep {
        Some(k) => i.crop(k.x, k.y, k.w, k.h),
        None => i.clone(),
    };
    // the blank border past the photo's edge is shown but isn't part of the photo (issue #211)
    let coverage = frame.coverage(src_img.width, src_img.height, w, h).filter(|_| !filled_past_edge).map(|c| match plan.keep {
        Some(k) => Arc::new(c.crop(k.x, k.y, k.w, k.h)),
        None => Arc::new(c),
    });
    let histogram = match plan.keep {
        Some(_) => Histogram::of_srgb8_covered(&cut(&image), coverage.as_deref()),
        None => Histogram::of_srgb8_covered(&image, coverage.as_deref()),
    };
    lap("histogram", &mut t);
    let mut image = image;
    let mask = if matches!(req.overlay, Overlay::FilmDust | Overlay::Infrared) {
        film_dust::mask_for(info, src_img, s, frame, w, h)
    } else {
        overlay_alpha(req.overlay, &plan, &prep)
    };
    let masks = overlay_alphas_all(req.overlay, &plan, &prep);
    visualize::apply(&mut image, req.overlay, &plan, mask.as_ref(), masks.as_deref(), req.display.as_ref());
    if let Some(b) = prep.sharpen_blur.as_deref() {
        visualize::sharpen_view(req.overlay, &mut image, &plan.settings, &prep.log_l, b);
    }
    if req.overlay == Overlay::Infrared
        && let Some(ir) = film_dust::infrared_for(info, frame, w, h)
    {
        film_dust::paint_infrared(&mut image, &ir, mask.as_ref());
    }
    let mut image = if plan.keep.is_some() { cut(&image) } else { image };
    if req.overlay == Overlay::HdrRange && edit.hdr.enabled {
        // the HDR rendition of the same request says how far above SDR white each pixel goes
        let hreq = RenderRequest { depth: OutputDepth::F32Hdr, overlay: Overlay::None, proof: None, ..*req };
        if let Some(hdr) = render(src_img, info, edit, &hreq).deep {
            visualize::hdr_range(&mut image, &hdr, req.space.luma());
        }
        lap("visualize hdr", &mut t);
    }
    Rendered { image, histogram, deep: None, warnings, coverage, alpha: None }
}

/// The pixels the masks are evaluated on in a render of `plan`: the resample with the film dust filled, the Source
/// plug-in filters, the scene-linear stage ([`lin_cpu`]), the noise reduction, then Smooth Skin, the retouch of people's
/// parts, the Tone Equalizer and Lens Blur: the image [`render`] hands to `local::prepare`, without its caches. The
/// Colour Range and Luminance Range pickers read it, so a colour or a luminance picked on the photo is the one the mask
/// tests (they used to stop after [`lin_cpu`], so a Tone Equalizer band that moved a tone by 2 EV, Smooth Skin, Lens Blur
/// or the noise reduction left the pick on tones the mask never saw).
fn masked_image(src: &Rgb32f, info: &SourceInfo, plan: &Plan<'_>, quality: Quality) -> Rgb32f {
    let s = &*plan.settings;
    let mut img = plan.frame.sample(src, plan.w, plan.h);
    if film_dust::active(info, s) {
        film_dust::stage(&mut img, src, info, s, &plan.frame);
    }
    if !plan.source_filters.is_empty() {
        img = Arc::unwrap_or_clone(source_stage::run(src, info, plan, &img, false, 0, &mut Vec::new()).1);
    }
    lin_and_nr(&mut img, info, plan, src, quality == Quality::Draft, false, &mut None);
    after_nr(&mut img, plan);
    img
}

/// The stages [`render`] and [`masked_image`] share between the resample (with the film dust and the Source filters
/// done) and the masks, in two pieces so that the render can keep what lies between them: this one runs the scene-linear
/// stage ([`lin_cpu`]) and the noise reduction, using (and filling) `colour_noise`, the whole frame's noise model, when the
/// joint colour NR needs one. `split` (a draft with luminance NR) takes the colour NR first and returns that
/// image, for the luminance NR to be redone on top of it ([`local::denoise_lum_draft`]). [`after_nr`] is the rest.
fn lin_and_nr(
    img: &mut Rgb32f,
    info: &SourceInfo,
    plan: &Plan<'_>,
    src: &Rgb32f,
    draft: bool,
    split: bool,
    colour_noise: &mut Option<(u64, nrc_joint::JointNoise)>,
) -> Option<Arc<Rgb32f>> {
    let (s, detail_scale) = (&*plan.settings, plan.detail_scale);
    lin_cpu(img, info, plan);
    if colour_noise.is_none() {
        *colour_noise = self::colour_noise(src, info, plan).map(|n| (plan.noise_key, n));
    }
    let noise = colour_noise.as_ref().map(|c| &c.1);
    if split {
        local::denoise_colour_only(img, s, detail_scale, noise);
        let col = Arc::new(img.clone());
        local::denoise_lum_draft(img, s, detail_scale);
        Some(col)
    } else {
        local::denoise_with(img, s, detail_scale, draft, noise);
        None
    }
}

/// The stages after the noise reduction, on the scene-linear image: Smooth Skin, the retouch of people's parts, the Tone
/// Equalizer, then Lens Blur. The one place that says so, for the render and for [`masked_image`].
fn after_nr(img: &mut Rgb32f, plan: &Plan<'_>) {
    retouch_people(img, &plan.settings, &plan.frame, plan.px_per_long);
    timed("lens blur", || lens_blur::apply(img, plan));
}

/// The image the masks are measured on when a measurement takes a fixed-size proxy of the whole frame rather than the
/// render ([`mask_tone`]'s Whites / Blacks fit, [`recolor::measure`]'s mask alphas): `frame`'s resample of the photo as
/// the Source plug-in filters turn it ([`source_stage::aux_source`]: the image the render's masks test; `src` itself when
/// there are none) at `w × h`, with the camera's local tone map, the white balance, Smooth Skin, the retouch of people's
/// parts and the Tone Equalizer, so the tones fitted and the pixels a Colour Range mask selects are the ones the render's
/// masks test. `src` is always the photo as the render is handed it: the one place that picks the filtered basis is here,
/// for both measurements. Spots, defringe, the noise reduction and Lens Blur are left out: they move no tone the fit or
/// the selection could tell, and a proxy of this size is the cheap part of the measurement.
pub(crate) fn reference_proxy(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, frame: &geometry::Frame, w: usize, h: usize) -> Rgb32f {
    let filtered = source_stage::aux_source(src, info, s);
    let mut img = Rgb32f::clone(&local::frame_proxy(filtered.as_deref().unwrap_or(src), frame, w, h));
    local_tone::apply_frame(&mut img, info, s, frame);
    local::white_balance(&mut img, info, s);
    retouch_people(&mut img, s, frame, frame.px_per_long(w));
    img
}

/// What [`reference_proxy`] depends on beyond the frame and the white balance: the keys of its measurements (the Source
/// filters it draws the photo through, the camera's local tone map, Smooth Skin, the retouch and the Tone Equalizer).
pub(crate) fn reference_proxy_key(info: &SourceInfo, s: &DevelopSettings) -> u64 {
    hash_of((source_stage::aux_key(info, s), local_tone::enabled(info, s), skin::key(s), retouch::key(s), tone_eq::key(s)))
}

/// The colour a colour-range mask would sample at normalized image point `p` (OkLab of the
/// exposed scene colours, as [`MaskShape::ColorRange`](lcc_develop::MaskShape) compares
/// them), averaged over 3 × 3 pixels of a render fitting `req`. `None` outside the image.
pub fn color_range_sample(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest, p: lcc_geom::Point) -> Option<[f64; 3]> {
    // (a point that is not a place: NaN would floor to 0 below, the photo's top-left pixel, instead of nothing)
    if !(p.x.is_finite() && p.y.is_finite()) {
        return None;
    }
    // Pick from the same settings as the render: disabled panels contribute nothing, and an
    // SDR preview of an HDR edit includes the SDR rendition's exposure offset.
    let effective = s.effective();
    let rendition = settings_for(&effective, req);
    let plan = plan(src, info, &rendition, req);
    let img = masked_image(src, info, &plan, req.quality);
    let o = plan.frame.norm_to_out(plan.w, plan.h).apply(p);
    // (a finite point can still map to NaN or infinity: `NaN as i64` is 0, the photo's top-left pixel, not nothing)
    if !(o.x.is_finite() && o.y.is_finite()) {
        return None;
    }
    let (cx, cy) = (o.x.floor() as i64, o.y.floor() as i64);
    if cx < 0 || cy < 0 || cx >= plan.w as i64 || cy >= plan.h as i64 {
        return None;
    }
    let gain = (plan.settings.light.exposure as f32).exp2();
    let mut acc = [0f64; 3];
    let mut n = 0.0;
    for y in (cy - 1).max(0)..=(cy + 1).min(plan.h as i64 - 1) {
        for x in (cx - 1).max(0)..=(cx + 1).min(plan.w as i64 - 1) {
            let Some(c) = img.data.get(y as usize * plan.w + x as usize).map(|c| c.map(|v| v * gain)) else { continue };
            let lab = lcc_color::perceptual::oklab_from_2020(masks::tonemap_for_select(c));
            for k in 0..3 {
                acc[k] += lab[k] as f64;
            }
            n += 1.0;
        }
    }
    // (every pixel read: none missing from a short buffer; otherwise there is nothing to average)
    (n > 0.0).then(|| acc.map(|v| v / n))
}

/// What the Colour Range and Luminance Range pickers see in `area` (normalized `[x0, y0, x1, y1]`
/// of the oriented, cropped frame; a point, `x0 == x1`, reads the 3 × 3 pixels round it): each
/// pixel's OkLab colour as the colour range compares it, and its luminance on the luminance
/// range's 0..1 scale (−8..+4 EV, exposure included). Rendered as `req` asks (a small preview is
/// plenty); at most 65 536 pixels, evenly spread over a large area. `None` when the area misses
/// the photo.
pub fn range_area_pixels(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest, area: [f64; 4]) -> Option<Vec<([f64; 3], f64)>> {
    if !area.iter().all(|v| v.is_finite()) {
        return None;
    }
    let effective = s.effective();
    let rendition = settings_for(&effective, req);
    let plan = plan(src, info, &rendition, req);
    if plan.w == 0 || plan.h == 0 {
        return None;
    }
    let img = masked_image(src, info, &plan, req.quality);
    let to = plan.frame.norm_to_out(plan.w, plan.h);
    let (a, b) = (to.apply(lcc_geom::Point::new(area[0], area[1])), to.apply(lcc_geom::Point::new(area[2], area[3])));
    let (mut x0, mut x1) = (a.x.min(b.x).floor() as i64, a.x.max(b.x).floor() as i64);
    let (mut y0, mut y1) = (a.y.min(b.y).floor() as i64, a.y.max(b.y).floor() as i64);
    if x0 == x1 && y0 == y1 {
        // a click: the pixels round it
        // (saturating: a point far outside the photo saturates `as i64` to i64::MAX or MIN)
        (x0, x1, y0, y1) = (x0.saturating_sub(1), x1.saturating_add(1), y0.saturating_sub(1), y1.saturating_add(1));
    }
    let (x0, y0) = (x0.max(0), y0.max(0));
    let (x1, y1) = (x1.min(plan.w as i64 - 1), y1.min(plan.h as i64 - 1));
    if x0 > x1 || y0 > y1 {
        return None;
    }
    let (n_x, n_y) = ((x1 - x0 + 1) as u64, (y1 - y0 + 1) as u64);
    // every k-th pixel each way keeps a large area to about 65 536 of them
    let step = ((n_x.saturating_mul(n_y) as f64 / 65_536.0).sqrt().ceil() as i64).max(1);
    let ev = plan.settings.light.exposure as f32;
    let gain = ev.exp2();
    let mut out = Vec::new();
    let mut y = y0;
    while y <= y1 {
        let mut x = x0;
        while x <= x1 {
            if let Some(c) = img.data.get(y as usize * plan.w + x as usize) {
                let lab = lcc_color::perceptual::oklab_from_2020(masks::tonemap_for_select(c.map(|v| v * gain)));
                let lum = ((local::log_lum(*c) + ev + 8.0) / 12.0).clamp(0.0, 1.0);
                if lab.iter().all(|v| v.is_finite()) && lum.is_finite() {
                    out.push((lab.map(f64::from), f64::from(lum)));
                }
            }
            x += step;
        }
        y += step;
    }
    (!out.is_empty()).then_some(out)
}

/// The alpha plane a mask overlay shows: the one the render evaluated, or (for a hidden mask) a
/// fresh evaluation.
fn overlay_alpha(o: Overlay, plan: &Plan<'_>, prep: &Prepared) -> Option<Plane> {
    let m = o.mask(&plan.settings)?;
    if let Some(e) = prep.masks.iter().find(|e| e.id == m.id) {
        return Some((*e.alpha).clone());
    }
    let ev = plan.settings.light.exposure as f32;
    Some(masks::evaluate_one(m, &plan.frame, plan.w, plan.h, &prep.img, &prep.log_l, ev, plan.mattes.as_deref()))
}

/// The alpha planes an `Overlay::AllMasks` shows: one per kept mask ([`masks::kept_within`]),
/// reusing the render's own evaluation where available (a fresh evaluation otherwise).
fn overlay_alphas_all(o: Overlay, plan: &Plan<'_>, prep: &Prepared) -> Option<Vec<Plane>> {
    if !matches!(o, Overlay::AllMasks { .. }) {
        return None;
    }
    let ev = plan.settings.light.exposure as f32;
    let mut out = Vec::new();
    // (the masks the render applies: one past the cap is "not applied" ([`plan_warnings`]), so it shows nothing here either)
    for m in masks::kept_within(&plan.settings.masks, plan.mask_cap()) {
        if let Some(e) = prep.masks.iter().find(|e| e.id == m.id) {
            out.push((*e.alpha).clone());
        } else {
            out.push(masks::evaluate_one(m, &plan.frame, plan.w, plan.h, &prep.img, &prep.log_l, ev, plan.mattes.as_deref()));
        }
    }
    Some(out)
}

/// Convenience: render a before/after pair side by side is up to the UI; this renders "before"
/// (default look, keeping the crop so framing matches, under the photo's own rendering process).
pub fn before_settings(s: &DevelopSettings) -> DevelopSettings {
    let mut b = DevelopSettings { crop: s.crop, orientation: s.orientation, process: s.process, ..DevelopSettings::default() };
    b.wb = lcc_develop::WhiteBalance { mode: lcc_develop::WbMode::AsShot, ..b.wb };
    b
}

/// Whether the edit is Black & White: its treatment, or a profile whose look turns it to B&W ([`profiles::is_bw_look`]).
pub fn is_bw(s: &DevelopSettings) -> bool {
    s.treatment == Treatment::Bw || profiles::is_bw_look(&s.profile.id)
}

thread_local! {
    /// The flag that says this thread's render is no longer wanted ([`with_cancel`]), and whether a
    /// step stopped short because of it.
    static CANCEL: std::cell::RefCell<(Option<Arc<std::sync::atomic::AtomicBool>>, bool)> = const { std::cell::RefCell::new((None, false)) };
}

/// Runs `f` (a render on this thread) with `flag` as its cancel: once it is set, the plug-in
/// filters still to run stop (a render a newer edit replaced would otherwise run its whole stack,
/// beside the new one, each edit adding one more). The second value is true when something stopped
/// short: the result is then not the picture asked for, and nothing of it was cached.
pub fn with_cancel<R>(flag: Option<Arc<std::sync::atomic::AtomicBool>>, f: impl FnOnce() -> R) -> (R, bool) {
    let before = CANCEL.with(|c| c.replace((flag, false)));
    let r = f();
    let (_, cut) = CANCEL.with(|c| c.replace(before));
    (r, cut)
}

/// This thread's render's cancel flag ([`with_cancel`]).
pub(crate) fn cancel_flag() -> Option<Arc<std::sync::atomic::AtomicBool>> {
    CANCEL.with(|c| c.borrow().0.clone())
}

/// A step of this thread's render stopped short at its cancel.
pub(crate) fn note_cut() {
    CANCEL.with(|c| c.borrow_mut().1 = true);
}

/// Whether a step of this thread's render stopped short ([`note_cut`]): what it made is not to be kept.
pub(crate) fn was_cut() -> bool {
    CANCEL.with(|c| c.borrow().1)
}

/// `{ENV_PREFIX}_PROFILE` is set: print per-stage timings to stderr.
pub fn profiling() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| lcc_brand::env_is_set("PROFILE"))
}

/// Run `f`, printing its duration under `{ENV_PREFIX}_PROFILE`.
pub fn timed<R>(what: &str, f: impl FnOnce() -> R) -> R {
    if !profiling() {
        return f();
    }
    let t = web_time::Instant::now();
    let r = f();
    eprintln!("    {what}: {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
    r
}

pub(crate) fn for_rows<T: Send>(data: &mut [T], w: usize, f: impl Fn(usize, &mut [T]) + Sync + Send) {
    par_rows(data, w, f)
}

/// The box average of the reduced proxies: into `out` (`ow` blocks a row) the mean of each `f × f` block of the
/// `w × h` plane that `sample` reads by index. The last row and column average what they have; a block without a
/// sample is left as it is.
pub(crate) fn box_means<const N: usize>(
    out: &mut [[f32; N]],
    ow: usize,
    (w, h): (usize, usize),
    f: usize,
    sample: impl Fn(usize) -> Option<[f32; N]> + Sync + Send,
) {
    for_rows(out, ow, |y, row| {
        for (x, o) in row.iter_mut().enumerate() {
            let mut acc = [0f32; N];
            let mut n = 0f32;
            for sy in y * f..((y + 1) * f).min(h) {
                for sx in x * f..((x + 1) * f).min(w) {
                    if let Some(v) = sample(sy * w + sx) {
                        for (a, v) in acc.iter_mut().zip(v) {
                            *a += v;
                        }
                        n += 1.0;
                    }
                }
            }
            if n > 0.0 {
                *o = acc.map(|a| a / n);
            }
        }
    });
}

#[cfg(test)]
#[test]
fn box_means_average_what_a_cut_block_has() {
    // 3 × 3, blocks of 2: the right column and bottom row are cut to one sample across
    let src: Vec<[f32; 1]> = (0..9).map(|i| [i as f32]).collect();
    let mut out = [[-1.0f32; 1]; 4];
    box_means(&mut out, 2, (3, 3), 2, |i| src.get(i).copied());
    assert_eq!(out, [[2.0], [3.5], [6.5], [8.0]]);
    // samples that are missing are not counted, and a block with none keeps its value
    let mut out = [[-1.0f32; 1]; 4];
    box_means(&mut out, 2, (3, 3), 2, |i| src.get(i).copied().filter(|_| i != 0 && i != 8));
    assert_eq!(out, [[(1.0 + 3.0 + 4.0) / 3.0], [3.5], [6.5], [-1.0]]);
}

/// `plan` must keep the output box the caller (export) already decided instead of
/// re-fitting it: `Frame::fit` passes a box through unchanged only when it matches
/// the *decoded* frame's aspect within rounding slack, so a reduced source whose aspect
/// rounds differently (a 149 x 100 proxy of a 240 x 160 photo) makes `plan` return a size
/// a pixel off from the box.
#[cfg(test)]
#[test]
fn plan_preserves_matching_box_size() {
    let src = Rgb32f::from_fn(149, 100, |_, _| [0.5; 3]);
    let info = SourceInfo { native_long: Some(240), ..SourceInfo::default() };
    let s = DevelopSettings::default();
    let fitted = plan(&src, &info, &s, &RenderRequest::fit(240, 160));
    assert_eq!((fitted.w, fitted.h), (238, 160));
    let req = RenderRequest::exact(240, 160);
    let p = plan(&src, &info, &s, &req);
    assert_eq!((p.w, p.h), (240, 160));
    // an embedded preview of another shape keeps its shape: an exact box must not stretch it
    let preview = Rgb32f::from_fn(120, 100, |_, _| [0.5; 3]);
    let p = plan(&preview, &info, &s, &req);
    assert_eq!((p.w, p.h), (192, 160));
}

/// An exact box is still held to the render pixel ceiling: one just past it (here 512.3 MP, which
/// the ceiling shrinks by less than the slack an exact box is allowed) comes back fitted under it.
#[cfg(test)]
#[test]
fn an_exact_box_past_the_pixel_ceiling_is_shrunk() {
    let s = DevelopSettings::default();
    let (w, h) = output_size(3000, 2000, &s, None, &RenderRequest::exact(27_720, 18_480));
    assert!(w as f64 * h as f64 <= geometry::MAX_RENDER_PIXELS, "{w}x{h} is past the render pixel ceiling");
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_base_curve;
#[cfg(test)]
mod tests_colour_map;
#[cfg(test)]
mod tests_cpu_only_cost;
#[cfg(test)]
mod tests_curve_space;
#[cfg(test)]
mod tests_dark_noise;
#[cfg(test)]
mod tests_dead_controls;
#[cfg(test)]
mod tests_dehaze;
#[cfg(test)]
mod tests_draft_nr;
#[cfg(test)]
mod tests_film_dust_cache;
#[cfg(test)]
mod tests_geometry;
#[cfg(test)]
mod tests_glow;
#[cfg(test)]
mod tests_hdr;
#[cfg(test)]
mod tests_linear_noise;
#[cfg(test)]
mod tests_local_curve;
#[cfg(test)]
mod tests_mask_cap;
#[cfg(test)]
mod tests_mask_geometry;
#[cfg(test)]
mod tests_mask_point_color;
#[cfg(test)]
mod tests_mask_ranges;
#[cfg(test)]
mod tests_mask_reference;
#[cfg(test)]
mod tests_measured;
#[cfg(test)]
mod tests_nr_scale;
#[cfg(test)]
mod tests_pixel_scale;
#[cfg(test)]
mod tests_plugin_filters;
#[cfg(test)]
mod tests_profile_tables;
#[cfg(test)]
mod tests_recolor_render;
#[cfg(test)]
mod tests_retouch;
#[cfg(test)]
mod tests_sensor_noise;
#[cfg(test)]
mod tests_sharpen;
#[cfg(test)]
mod tests_skin;
#[cfg(test)]
mod tests_tone;
#[cfg(test)]
mod tests_tone_eq;
#[cfg(test)]
mod tests_window;
