//! The develop settings schema. Every field has a neutral default; serde uses `#[serde(default)]` so
//! older/newer files load (unknown fields are ignored, missing fields take defaults). The one
//! exception is `process`: missing (or unreadable), it is V1, the rendering those older files were
//! made with.

use lcc_geom::{CropGeometry, Homography, Orientation, Point};
use serde::{Deserialize, Serialize};

use crate::clamp_finite;

pub const SCHEMA_VERSION: u32 = 1;

// Most items each list of the settings holds (issue #2121). Every one costs per-pixel work or a
// full-size plane when a photo renders (a mask keeps a plane; each brush stroke blends one; each
// colour sample, spot and red eye is visited for every pixel), and settings arrive as JSON from
// sidecars, presets, `develop.merge`, `render --settings` and the catalog: 2,000 tiny masks in
// 200 KB of JSON asked 128 GB at 4096². Settings past a limit keep their first items
// ([`capped`] while reading, [`DevelopSettings::cap_lists`] for settings built in code); the
// limits are far past what an edit uses.
/// Masks a photo has.
pub const MAX_MASKS: usize = 100;
/// Components (shapes added, subtracted or intersected) of one mask.
pub const MAX_MASK_COMPONENTS: usize = 64;
/// Colours sampled by one Color Range component (Lightroom's and the Masking panel's limit).
pub const MAX_COLOR_SAMPLES: usize = 5;
/// Brush strokes of one brush component.
pub const MAX_STROKES: usize = 2_000;
/// Points (and pressure values) of one brush stroke.
pub const MAX_STROKE_POINTS: usize = 100_000;
/// Include or exclude clicks of one Object component.
pub const MAX_PROMPT_POINTS: usize = 256;
/// Body parts named by one People component.
pub const MAX_PEOPLE_PARTS: usize = 32;
/// Spot removals, heals and clones of a photo.
pub const MAX_SPOTS: usize = 1_000;
/// Points of one brushed spot.
pub const MAX_SPOT_POINTS: usize = 10_000;
/// Red eye / pet eye corrections of a photo.
pub const MAX_RED_EYES: usize = 64;
/// Points of each point curve.
pub const MAX_CURVE_POINTS: usize = 256;
/// Guided Upright guides (the tool keeps 4).
pub const MAX_GUIDES: usize = 16;
/// Switched-off Edit panel sections.
pub const MAX_DISABLED_SECTIONS: usize = 64;

/// Read a list keeping its first `N` items: the rest are skipped without being built, so a huge
/// list in a file costs neither memory nor time past `N` (issue #2121).
pub(crate) fn capped<'de, const N: usize, D, T>(d: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Keep<T, const N: usize>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>, const N: usize> serde::de::Visitor<'de> for Keep<T, N> {
        type Value = Vec<T>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a list")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<T>, A::Error> {
            let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(N).min(1024));
            while out.len() < N {
                match seq.next_element()? {
                    Some(x) => out.push(x),
                    None => return Ok(out),
                }
            }
            while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
            Ok(out)
        }
    }
    d.deserialize_seq(Keep::<T, N>(std::marker::PhantomData))
}

impl DevelopSettings {
    /// Whether it holds what the models found for Smooth Skin or Retouch (`skin_analysis`, `retouch_analysis`): data of
    /// its own, a few hundred KB a photo, found again from the photo whenever it is missing.
    pub fn holds_analyses(&self) -> bool {
        self.skin_analysis.is_some() || self.retouch_analysis.is_some()
    }

    /// `s` as the History and the Versions keep it: without the analyses ([`DevelopSettings::holds_analyses`]), so a
    /// photo's steps never carry a copy each of what the models found (50 steps meant 50 copies in every record written:
    /// a 748-photo library grew from 106 MB to 852 MB in 25 minutes). Going to such a step finds the analysis again
    /// (kept while it still fits, else from the session's cache or the models). `s` itself when it holds none.
    pub fn lean(s: &std::sync::Arc<DevelopSettings>) -> std::sync::Arc<DevelopSettings> {
        if !s.holds_analyses() {
            return s.clone();
        }
        let mut d = (**s).clone();
        d.skin_analysis = None;
        d.retouch_analysis = None;
        std::sync::Arc::new(d)
    }

    /// Whether `self` and `other` are the same settings but for the analyses (a Version or History step against the
    /// photo's current settings).
    pub fn same_ignoring_analyses(&self, other: &DevelopSettings) -> bool {
        // Compared field by field, without a copy: the Versions panel asks this every frame for every Version, and an
        // analysis is a few hundred KB. Every field is named, so a new one fails to compile until it is listed here.
        macro_rules! same {
            ($($field:ident),+) => {{
                let DevelopSettings { $($field,)+ skin_analysis: _, retouch_analysis: _ } = self;
                true $(&& *$field == other.$field)+
            }};
        }
        same!(
            version,
            process,
            profile,
            treatment,
            wb,
            light,
            hdr,
            curve,
            color,
            mixer,
            point_colors,
            bw_mix,
            grading,
            primaries,
            levels,
            tone_eq,
            hsl_curves,
            effects,
            vignette,
            glow,
            grain,
            detail,
            optics,
            geometry,
            crop,
            orientation,
            masks,
            spots,
            red_eye,
            lens_blur,
            enhance,
            calibration,
            skin,
            retouch,
            sensor,
            film_dust,
            disabled_sections,
            plugin_filters,
            edge_fill
        )
    }

    /// Some list holds more than its limit (`MAX_MASKS` and the rest): settings built in code, or
    /// stored before the limits existed. The same lists as [`DevelopSettings::cap_lists`].
    pub fn over_list_limits(&self) -> bool {
        let over = |n: usize, max: usize| n > max;
        let c = &self.curve;
        over(self.point_colors.len(), MAX_POINT_COLORS)
            || over(self.masks.len(), MAX_MASKS)
            || over(self.spots.len(), MAX_SPOTS)
            || over(self.red_eye.len(), MAX_RED_EYES)
            || over(self.disabled_sections.len(), MAX_DISABLED_SECTIONS)
            || over(self.geometry.guides.len(), MAX_GUIDES)
            || [&c.master, &c.red, &c.green, &c.blue].into_iter().any(|v| over(v.len(), MAX_CURVE_POINTS))
            || self.spots.iter().any(|sp| over(sp.points.len(), MAX_SPOT_POINTS))
            || self.masks.iter().any(|m| {
                over(m.components.len(), MAX_MASK_COMPONENTS)
                    || over(m.point_colors.len(), MAX_POINT_COLORS)
                    || m.components.iter().any(|comp| match &comp.shape {
                        MaskShape::Brush { strokes } => {
                            over(strokes.len(), MAX_STROKES)
                                || strokes.iter().any(|st| over(st.points.len(), MAX_STROKE_POINTS) || over(st.pressure.len(), MAX_STROKE_POINTS))
                        }
                        MaskShape::ColorRange { samples, .. } => over(samples.len(), MAX_COLOR_SAMPLES),
                        MaskShape::Object { hint, exclude, .. } => over(hint.len(), MAX_PROMPT_POINTS) || over(exclude.len(), MAX_PROMPT_POINTS),
                        MaskShape::People { parts, .. } => over(parts.len(), MAX_PEOPLE_PARTS),
                        _ => false,
                    })
            })
    }

    /// Cut every list to its limit, keeping its first items.
    pub fn cap_lists(&mut self) {
        self.point_colors.truncate(MAX_POINT_COLORS);
        self.masks.truncate(MAX_MASKS);
        self.spots.truncate(MAX_SPOTS);
        self.red_eye.truncate(MAX_RED_EYES);
        self.disabled_sections.truncate(MAX_DISABLED_SECTIONS);
        self.geometry.guides.truncate(MAX_GUIDES);
        let c = &mut self.curve;
        for v in [&mut c.master, &mut c.red, &mut c.green, &mut c.blue] {
            v.truncate(MAX_CURVE_POINTS);
        }
        for sp in &mut self.spots {
            sp.points.truncate(MAX_SPOT_POINTS);
        }
        for m in &mut self.masks {
            m.components.truncate(MAX_MASK_COMPONENTS);
            m.point_colors.truncate(MAX_POINT_COLORS);
            for comp in &mut m.components {
                match &mut comp.shape {
                    MaskShape::Brush { strokes } => {
                        strokes.truncate(MAX_STROKES);
                        for st in strokes {
                            st.points.truncate(MAX_STROKE_POINTS);
                            st.pressure.truncate(MAX_STROKE_POINTS);
                        }
                    }
                    MaskShape::ColorRange { samples, areas, .. } => {
                        samples.truncate(MAX_COLOR_SAMPLES);
                        areas.truncate(MAX_COLOR_SAMPLES);
                    }
                    MaskShape::Object { hint, exclude, .. } => {
                        hint.truncate(MAX_PROMPT_POINTS);
                        exclude.truncate(MAX_PROMPT_POINTS);
                    }
                    MaskShape::People { parts, .. } => parts.truncate(MAX_PEOPLE_PARTS),
                    _ => {}
                }
            }
        }
    }
}

/// The rendering process a photo's settings are interpreted by (what Lightroom calls the process
/// version). A change that would alter how existing settings render ships as a new process, so a
/// photo keeps its look until someone updates it (`develop.updateProcess`). See
/// `docs/process-versions.md`.
///
/// Stored as a plain number: one written by a newer version of the app loads, is kept as it is, and
/// renders with the newest process this build knows ([`ProcessVersion::process`]). Reading is
/// lenient: a whole number from 0 to 2^32 - 1 (also written as `2.0`) is that process; anything
/// else (negative, fractional, too large, text, null, a list…) reads as V1, like a missing field,
/// so a damaged value never costs the rest of the settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct ProcessVersion(pub u32);

impl<'de> Deserialize<'de> for ProcessVersion {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Whole(u64),
            Number(f64),
            Other(serde::de::IgnoredAny),
        }
        Ok(match Wire::deserialize(d)? {
            Wire::Whole(n) => u32::try_from(n).map_or_else(|_| ProcessVersion::legacy(), ProcessVersion),
            Wire::Number(x) if x.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(&x) => ProcessVersion(x as u32),
            Wire::Number(_) | Wire::Other(_) => ProcessVersion::legacy(),
        })
    }
}

impl ProcessVersion {
    /// The first process: the app's rendering from before process versions existed. Frozen.
    pub const V1: ProcessVersion = Process::V1.version();
    /// The process new photos and Reset get.
    pub const LATEST: ProcessVersion = Process::LATEST.version();

    /// The process of settings saved without one (catalogs, snapshots, XMP sidecars and browser
    /// libraries written before process versions existed): V1, whatever [`Self::LATEST`] becomes.
    pub fn legacy() -> ProcessVersion {
        ProcessVersion::V1
    }

    /// Saved settings leave the field out for V1, so files and preview-cache keys of settings made
    /// before process versions existed stay byte for byte what they were.
    pub fn is_legacy(&self) -> bool {
        *self == ProcessVersion::legacy()
    }

    /// The process this build renders with: the newest one it knows that isn't newer than this
    /// number (a number from a newer version of the app renders with [`Process::LATEST`]; one below V1,
    /// which no version of the app writes, with V1).
    pub fn process(self) -> Process {
        Process::ALL.into_iter().rev().find(|p| p.version() <= self).unwrap_or(Process::V1)
    }

    /// A process this build implements.
    pub fn is_known(self) -> bool {
        Process::ALL.iter().any(|p| p.version() == self)
    }

    /// Older than [`Self::LATEST`]: Update to Current Process applies.
    pub fn is_outdated(self) -> bool {
        self < ProcessVersion::LATEST
    }
}

/// A rendering process this build implements. Matches on it are exhaustive, so adding a process
/// makes the compiler point at every stage whose behaviour depends on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Process {
    /// The rendering of the app before process versions existed (2026-10).
    V1,
    /// Highlights and Shadows keep the local contrast of the tones they move: their edge-aware base
    /// is taken of a fine median of log luminance (issue #632).
    V2,
    /// Dehaze estimates haze from a patch-minimum dark channel, eases in, and never pushes a
    /// pixel below a tenth of its darkest channel (issue #1237).
    V3,
    /// Sharpening is an unsharp mask at the Radius (in source pixels) with Detail soft-clipping its
    /// halos, instead of a boost of the Texture band (upstream #757 / #762).
    V4,
    /// Colours brighter than the output can show keep their hue and saturation: the brightest
    /// channel is limited to white and the others keep their places between it and the darkest,
    /// instead of the colour moving toward its luminance (which turned bright saturated reds pink).
    /// Adapted from upstream #2262.
    V5,
    /// AI Denoise's amount is eased (`1 − (1 − a)³`, [`denoise_weight`]) instead of a straight mix, so
    /// half-way already removes most of the noise, as Lightroom's slider does (fork issue: grainy at 50).
    V6,
    /// Film grain as clumps of irregular particles (a filtered Boolean model, resolution independent),
    /// with Size Variation, Clumping, Color and Response, calibrated against Lightroom Classic exports
    /// (OneSlips); V1–V6 keep their value-noise grain.
    V7,
    /// 8-bit output is dithered with an 8×8 ordered (Bayer) pattern before it is rounded, so smooth
    /// gradients (skies, vignettes) show no banding; black and white stay exact. Adapted from
    /// upstream #3509. Colour noise reduction filters the linear colour differences R−Y and B−Y
    /// jointly, leaving Y alone, with edge-aware weights from a denoised guide and a brake for
    /// isolated colour specks (adapted from upstream #1348).
    V8,
    /// Calibration's primary Saturation scales a primary's distance from the grey of its own luminance in linear light
    /// instead of its OkLab chroma, so it no longer turns blues in hue like the Hue slider (fork issue #1031). Released
    /// in 26.46.2.
    V9,
    /// The Tone Curve's point curves (RGB and each colour channel, with Refine Saturation) run in a fixed
    /// wide space, ProPhoto primaries encoded with gamma 1.8, before the conversion to the output space,
    /// instead of on the output's sRGB-encoded values; strong per-channel curves then act as in Lightroom
    /// and an edit no longer depends on the export colour space (fork issue #1142).
    V10,
    /// Noise Reduction's Contrast works: luminance NR leaves alone changes larger than noise, so detail keeps contrast
    /// as the slider rises (gap 44; idea from upstream #1259). V1–V10 store the slider but never read it.
    V11,
    /// Heal (and Remove with a source) takes its tone from the stroke's edge pixels, spread smoothly across the spot,
    /// not a blur of everything around it (nearby things bled into the patch).
    V12,
    /// White balance keeps negative channel values instead of flooring each channel at zero on every pixel, so
    /// zero-mean sensor noise stays zero-mean and high-ISO shadows no longer turn magenta (fork issue #1718).
    V13,
    /// The colour noise reduction filters the sensor's noise: measured once on a raw's mosaic and carried through the
    /// demosaic, the colour model and every resampling to the render's size (`lcc_pipeline::sensor_noise`), instead of
    /// measured on each render's own pixels, where fine colour texture (foliage) counted as noise and was smoothed
    /// away, most of all in small exports. The speck brake leaves alone colour differences far beyond any noise.
    V14,
    /// Geometry resamples with a clamped Catmull-Rom filter instead of a bilinear one: the single resample of the crop, the
    /// straightening, the lens and perspective warps and the colour-fringe correction (and the pure sub-pixel shift of a
    /// crop). The bilinear one kept about 80 % of the fine detail of the same picture left where it was; this keeps about
    /// 92 %, and its result stays inside the range of the four pixels nearest to the sample, so a hard edge gets no halo.
    /// Masks keep the bilinear sample. See `lcc_pipeline::geometry::WarpFilter`.
    V15,
    /// The colour noise reduction filters the sensor's noise in merges too: for a file that holds linear RGB and no mosaic (a
    /// pixel-shift merge, the app's or the camera maker's, an HDR, a panorama) the noise is measured on the merge's own
    /// full-size samples, with the correlation its making gives it (`lcc_pipeline::sensor_noise::LinearNoise`), and carried
    /// to the render as V14 carries a mosaic's.
    V16,
    /// A raw's camera-profile tables (a calibration's or `.dcp`'s hue/saturation map and look table, a DNG's own)
    /// apply after the white balance, at the chosen white, in the order of the DNG specification (chapter 6): white
    /// balance, matrix, hue/saturation map, exposure, look table. Before V17 they were applied while decoding, at the
    /// as-shot white, and a white-balance change re-balanced colours the tables had already moved, so a grey picked
    /// neutral stayed tinted (up to 12 b* on a Canon EOS R6 calibration from 5500 K to 3200 K).
    ///
    /// V17 is V16 plus the Lightroom Classic render stack below; where a step of it replaces one of V10 to V14
    /// (the Tone Curve: V10's gamma 1.8 ProPhoto curve becomes the stack's sRGB-encoded ProPhoto curve), V17 takes the
    /// stack's. V11 to V14 stay on.
    ///
    /// The global Highlights and Shadows follow Lightroom Classic's: one tone curve per picture, its shape taken from
    /// the picture's own histogram (fitted to Lightroom Classic exports of our own procedural pictures; OneSlips).
    /// The parametric Tone Curve's regions bend the curve as Lightroom Classic's do (measured on a grey wedge of our
    /// own), so Darks and Lights no longer fold the curve into a flat band of mid-tones; on a display-referred
    /// source Exposure up, Whites and Blacks follow Lightroom Classic's responses on the same wedge.
    ///
    /// HDR renders follow Lightroom Classic's HDR tone: above the SDR mid tones the HDR value unrolls the SDR
    /// shoulder (`ToneMap::hdr_from_sdr`, measured on LrC 15.5 exports of our own charts and of real raws) and
    /// clips at the headroom, instead of creeping toward it.
    /// Bright colours take the tone curve per channel: a colour near white keeps its saturation at about its
    /// brightness (`finish::top_shoulder`) instead of its brightest channel going over white and the colour fading
    /// to white, as Lightroom Classic renders it (yellows and reds near white had lost two thirds of their chroma).
    ///
    /// Calibration moves each ProPhoto primary in CIE xy around white as Lightroom Classic does (hue turns it,
    /// Saturation scales its distance from white), measured on Lightroom Classic's charts.
    V17,
    /// A raw whose starting colour is learnt from its camera JPEG keeps the colours the photo shows too little of: the
    /// fitted colour matrix is held to the camera model's standard colour where the photo leaves it open
    /// (`lcc_engine`'s `camera_preview::STANDARD_PULL`). In a photo of navy, white and skin alone the matrix was free to
    /// turn red into purple. The rendering itself is V17's, and so is the colour of every photo that isn't fitted to its
    /// JPEG or whose camera has no standard colour in the camera database.
    V18,
}

/// How much of the AI-denoised picture to mix in for a Denoise slider fraction `a` (0 to 1) under
/// `process`: `a` itself up to V5; from V6 `1 − (1 − a)³`, which leaves an eighth of the noise at 50
/// (a straight mix leaves half) and still rises over the whole slider. Not-a-number gives 0.
pub fn denoise_weight(process: Process, a: f32) -> f32 {
    let a = if a.is_finite() { a.clamp(0.0, 1.0) } else { 0.0 };
    match process {
        Process::V1 | Process::V2 | Process::V3 | Process::V4 | Process::V5 => a,
        Process::V6
        | Process::V7
        | Process::V8
        | Process::V9
        | Process::V10
        | Process::V11
        | Process::V12
        | Process::V13
        | Process::V14
        | Process::V15
        | Process::V16
        | Process::V17
        | Process::V18 => 1.0 - (1.0 - a).powi(3),
    }
}

impl Process {
    /// Every process, oldest first.
    pub const ALL: [Process; 18] = [
        Process::V1,
        Process::V2,
        Process::V3,
        Process::V4,
        Process::V5,
        Process::V6,
        Process::V7,
        Process::V8,
        Process::V9,
        Process::V10,
        Process::V11,
        Process::V12,
        Process::V13,
        Process::V14,
        Process::V15,
        Process::V16,
        Process::V17,
        Process::V18,
    ];
    pub const LATEST: Process = Process::V18;

    pub const fn version(self) -> ProcessVersion {
        match self {
            Process::V1 => ProcessVersion(1),
            Process::V2 => ProcessVersion(2),
            Process::V3 => ProcessVersion(3),
            Process::V4 => ProcessVersion(4),
            Process::V5 => ProcessVersion(5),
            Process::V6 => ProcessVersion(6),
            Process::V7 => ProcessVersion(7),
            Process::V8 => ProcessVersion(8),
            Process::V9 => ProcessVersion(9),
            Process::V10 => ProcessVersion(10),
            Process::V11 => ProcessVersion(11),
            Process::V12 => ProcessVersion(12),
            Process::V13 => ProcessVersion(13),
            Process::V14 => ProcessVersion(14),
            Process::V15 => ProcessVersion(15),
            Process::V16 => ProcessVersion(16),
            Process::V17 => ProcessVersion(17),
            Process::V18 => ProcessVersion(18),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DevelopSettings {
    /// Schema version of this structure (not the rendering process, see `process`).
    pub version: u32,
    /// The rendering process ([`ProcessVersion`]): the latest for new settings, V1 for settings
    /// saved without the field (the field-level default: not the struct's `Default`) or with a
    /// value that isn't a process number.
    #[serde(default = "ProcessVersion::legacy", skip_serializing_if = "ProcessVersion::is_legacy")]
    pub process: ProcessVersion,
    pub profile: Profile,
    pub treatment: Treatment,
    pub wb: WhiteBalance,
    pub light: Light,
    /// HDR editing: highlights above SDR white, and the SDR rendition derived from them. Not written while it is
    /// the default, so settings without HDR keep their JSON and `hash64` (and every cached preview stays valid).
    #[serde(skip_serializing_if = "Hdr::is_default")]
    pub hdr: Hdr,
    pub curve: ToneCurve,
    pub color: ColorAdj,
    pub mixer: Mixer,
    /// Point Color: up to [`MAX_POINT_COLORS`] sampled colours, each with its own adjustment.
    #[serde(deserialize_with = "capped::<MAX_POINT_COLORS, _, _>")]
    pub point_colors: Vec<PointColor>,
    pub bw_mix: BwMix,
    pub grading: ColorGrading,
    /// The colourist primaries (the Witchcraft grading mode): lift, gamma, gain and offset wheels
    /// with the Log variant's range boundaries. Not written while it is the default, so settings
    /// without them keep their JSON and `hash64` (and every cached preview stays valid).
    #[serde(skip_serializing_if = "Primaries::is_default")]
    pub primaries: Primaries,
    /// Levels (beyond Lightroom): black, midtone, white and output levels per channel, before the Tone
    /// Curve. A channel at its defaults is not written, so settings without Levels keep their JSON and
    /// `hash64` (and every cached preview stays valid).
    #[serde(default, skip_serializing_if = "Levels::is_default")]
    pub levels: Levels,
    /// Tone Equalizer (beyond Lightroom): exposure per luminance band through a smoothed mask, on the
    /// scene-linear image. Not written while it is the default, so settings without it keep their JSON
    /// and `hash64`.
    #[serde(default, skip_serializing_if = "crate::ToneEq::is_default", deserialize_with = "lenient")]
    pub tone_eq: crate::ToneEq,
    /// Resolve-style HSL curves (the Witchcraft mode's Curves): free points over the hue circle,
    /// one curve each for hue, saturation and luminance. Not written while neutral.
    #[serde(default, skip_serializing_if = "HslCurves::is_neutral")]
    pub hsl_curves: HslCurves,
    pub effects: Effects,
    pub vignette: Vignette,
    /// Glow, the Resolve-style bloom (beyond Lightroom). Not written while at the default, so
    /// settings without it keep their JSON and `hash64` (and every cached preview stays valid).
    #[serde(skip_serializing_if = "Glow::is_default", deserialize_with = "lenient")]
    pub glow: Glow,
    pub grain: Grain,
    pub detail: Detail,
    pub optics: Optics,
    pub geometry: Geometry,
    pub crop: Crop,
    pub orientation: Orientation,
    #[serde(deserialize_with = "capped::<MAX_MASKS, _, _>")]
    pub masks: Vec<Mask>,
    #[serde(deserialize_with = "capped::<MAX_SPOTS, _, _>")]
    pub spots: Vec<Spot>,
    #[serde(deserialize_with = "capped::<MAX_RED_EYES, _, _>")]
    pub red_eye: Vec<RedEye>,
    pub lens_blur: LensBlur,
    pub enhance: Enhance,
    /// Camera calibration: shadows tint and primary hue/saturation (applied before tone mapping).
    pub calibration: Calibration,
    /// Smooth Skin (beyond Lightroom). Not written while it is the default, so settings without it
    /// keep their JSON and `hash64`.
    #[serde(skip_serializing_if = "SkinSmoothing::is_default", deserialize_with = "lenient")]
    pub skin: SkinSmoothing,
    /// The skin and faces the models found for Smooth Skin on this photo (its own data: in no
    /// settings group, so copy, paste, sync and presets never carry it).
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "lenient")]
    pub skin_analysis: Option<SkinAnalysis>,
    /// The Retouch sections beyond Smooth Skin (Teeth). Not written while off, so settings without
    /// it keep their JSON and `hash64`.
    #[serde(skip_serializing_if = "crate::Retouch::is_default", deserialize_with = "lenient")]
    pub retouch: crate::Retouch,
    /// The parts of people the models found for them on this photo (its own data, like
    /// `skin_analysis`: in no settings group).
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "lenient")]
    pub retouch_analysis: Option<crate::RetouchAnalysis>,
    /// Sensor repairs made on the raw data before it is developed (hot, dead and stuck pixels). Not written while
    /// it is the default (on), so settings from before it existed keep their JSON and hash.
    #[serde(skip_serializing_if = "Sensor::is_default")]
    pub sensor: Sensor,
    /// Film dust removal from a scanner's infrared pass (dust, hairs and scratches filled in before the picture is
    /// converted). Not written while it is the default (off), so settings from before it existed keep their JSON and hash.
    #[serde(default, skip_serializing_if = "FilmDust::is_default")]
    pub film_dust: FilmDust,
    /// Section on/off toggles (the "eye" buttons on panel headers): section id → enabled.
    #[serde(deserialize_with = "capped::<MAX_DISABLED_SECTIONS, _, _>")]
    pub disabled_sections: Vec<String>,
    /// Pixel-filter plug-ins applied in order (section id `pluginFilters` for the eye toggle). Not written while
    /// empty, so settings saved before plug-in filters keep their JSON and `hash64`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugin_filters: Vec<PluginFilter>,
    /// Crop ▸ Fill Edges (issue #861): what fills the part of a crop extended past the photo
    /// ([`Crop::extend`]). Its pixels are a patch file in the library's `genfill` folder, as a generative fill's
    /// are; this only refers to it. The photo's own data (the file is this photo's): in no settings group, so copy,
    /// paste, sync and presets never carry it. Not written while there is none.
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "lenient")]
    pub edge_fill: Option<EdgeFill>,
}

/// How the area of a crop extended past the photo is filled ([`DevelopSettings::edge_fill`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EdgeFillKind {
    /// Rebuilt from the photo's own pixels (PatchMatch completion), on this computer.
    #[default]
    ContentAware,
    /// Made by an online image model with the user's own key (generative fill's services).
    Generative,
}

/// A fill of a crop's area past the photo ([`DevelopSettings::edge_fill`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EdgeFill {
    pub kind: EdgeFillKind,
    /// The patch files (`fill.file_name(n)`) and, for a generative fill, its service, prompt and variations.
    pub fill: GenFill,
    /// The area the patch covers, normalized to the EXIF-oriented source (`[x0, y0, x1, y1]`, past 0..1 where the
    /// crop reaches beyond the photo): a crop reaching further than this shows the blank canvas there until filled
    /// again.
    pub rect: [f64; 4],
}

/// Section id of the pixel-filter plug-in stack (its eye toggle in `disabled_sections`).
pub const PLUGIN_FILTERS_SECTION: &str = "pluginFilters";

/// Most pixel-filter plug-ins one photo's stack holds (input-derived lengths are capped).
pub const MAX_PLUGIN_FILTERS: usize = 32;

/// Where in the pipeline a pixel-filter plug-in runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FilterStage {
    /// On the decoded source, before white balance and tone (e.g. negative conversion).
    Source,
    /// On the display-referred result, after the develop adjustments.
    #[default]
    Display,
}

/// One pixel-filter plug-in in a photo's stack.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginFilter {
    /// Stable per photo: how the UI and commands name this entry.
    pub uid: u32,
    /// Plug-in id from its manifest.
    pub plugin: String,
    /// Hash of the wasm module the parameters were made for.
    pub module_hash: String,
    /// Display label cached from the manifest.
    pub name: String,
    /// Parameter values by manifest key.
    pub params: serde_json::Map<String, serde_json::Value>,
    pub enabled: bool,
    pub stage: FilterStage,
    /// Whole-image measurement the filter computed once (e.g. film base / black / white points).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub analysis: Option<serde_json::Value>,
    /// Where the filter applies (#1397): one of the photo's masks, its output blended with its input by the mask's
    /// coverage. `None`: the whole frame. Display stage only (a Source filter runs before masks exist). Not written
    /// while `None`, so settings from before it keep their JSON and hash.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mask: Option<FilterMask>,
}

/// A pixel filter's mask ([`PluginFilter::mask`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FilterMask {
    /// The [`Mask::id`] of the photo's mask.
    pub id: u32,
    /// Apply everywhere the mask is not.
    pub invert: bool,
}

impl Default for PluginFilter {
    fn default() -> Self {
        Self {
            uid: 0,
            plugin: String::new(),
            module_hash: String::new(),
            name: String::new(),
            params: serde_json::Map::new(),
            enabled: true,
            stage: FilterStage::Display,
            analysis: None,
            mask: None,
        }
    }
}

impl Default for DevelopSettings {
    fn default() -> Self {
        Self {
            version: SCHEMA_VERSION,
            process: ProcessVersion::LATEST,
            profile: Profile::default(),
            treatment: Treatment::Color,
            wb: WhiteBalance::default(),
            light: Light::default(),
            hdr: Hdr::default(),
            curve: ToneCurve::default(),
            color: ColorAdj::default(),
            mixer: Mixer::default(),
            point_colors: Vec::new(),
            bw_mix: BwMix::default(),
            grading: ColorGrading::default(),
            primaries: Primaries::default(),
            levels: Levels::default(),
            tone_eq: crate::ToneEq::default(),
            hsl_curves: HslCurves::default(),
            effects: Effects::default(),
            vignette: Vignette::default(),
            glow: Glow::default(),
            grain: Grain::default(),
            detail: Detail::default(),
            optics: Optics::default(),
            geometry: Geometry::default(),
            crop: Crop::default(),
            orientation: Orientation::Normal,
            masks: Vec::new(),
            spots: Vec::new(),
            red_eye: Vec::new(),
            lens_blur: LensBlur::default(),
            enhance: Enhance::default(),
            calibration: Calibration::default(),
            skin: SkinSmoothing::default(),
            skin_analysis: None,
            retouch: crate::Retouch::default(),
            retouch_analysis: None,
            sensor: Sensor::default(),
            film_dust: FilmDust::default(),
            disabled_sections: Vec::new(),
            plugin_filters: Vec::new(),
            edge_fill: None,
        }
    }
}

/// Sensor repairs on a raw photo's data, before demosaic (`lcc_raw::defects`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sensor {
    /// Fix hot, dead and stuck pixels: 1 = on (the default: the camera body's known defects and the clear ones this
    /// photo shows), 0 = off (the data as the camera recorded it). A number so it is a develop control
    /// (`sensor.pixelFix`).
    pub pixel_fix: f64,
    /// How sensor-clipped highlights are rebuilt (`sensor.highlightMode`): 0 = Rebuild (the default: the colour of
    /// reliable content nearby), 1 = Inpaint Opposed, 2 = Guided Laplacian (both ported from darktable). A number so
    /// it is a develop control. Not written while 0, so settings from before it keep their JSON and hash.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub highlight_mode: f64,
}

impl Default for Sensor {
    fn default() -> Self {
        Self { pixel_fix: 1.0, highlight_mode: 0.0 }
    }
}

/// Film dust removal from a film scanner's infrared pass (the pass is dark under dust, hairs and
/// scratches, which block infrared while the dyes pass it): the marked pixels are filled in from
/// their surroundings at the Source stage, before plug-in filters and the develop adjustments, as
/// a scanner's own infrared cleaning does. Nothing happens on a photo without the pass.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilmDust {
    /// 1 = on, 0 = off (a number so it is a develop control, `filmDust.remove`).
    pub remove: f64,
    /// How far below its local level the pass must fall to count, 0..100 (`filmDust.sensitivity`).
    pub sensitivity: f64,
    /// Pixels each mark is grown (shrunk when negative) at a 2400 px long edge, −8..40 (`filmDust.expand`).
    pub expand: f64,
}

impl Default for FilmDust {
    fn default() -> Self {
        Self { remove: 0.0, sensitivity: 50.0, expand: 1.0 }
    }
}

impl FilmDust {
    pub fn is_default(&self) -> bool {
        *self == FilmDust::default()
    }

    /// Whether the marks are filled in.
    pub fn on(&self) -> bool {
        self.remove >= 0.5
    }
}

impl Sensor {
    pub fn is_default(&self) -> bool {
        *self == Sensor::default()
    }

    /// Whether hot, dead and stuck pixels are fixed.
    pub fn fixes_pixels(&self) -> bool {
        self.pixel_fix >= 0.5 || self.pixel_fix.is_nan()
    }

    /// The highlight reconstruction method's index (`sensor.highlightMode`): 0 Rebuild, 1 Inpaint Opposed, 2 Guided
    /// Laplacian; anything out of range (NaN included) is 0.
    pub fn highlight_mode(&self) -> u8 {
        let r = self.highlight_mode.round();
        if r == 1.0 {
            1
        } else if r == 2.0 {
            2
        } else {
            0
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Treatment {
    #[default]
    Color,
    Bw,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    /// Profile id from the profile registry (e.g. `lc.color`, `lc.vivid`, `lc.mono`).
    pub id: String,
    /// Creative profile amount 0..200 (%).
    pub amount: f64,
    /// Render the raw's own local tone mapping (DNG `ProfileGainTableMap`, Apple ProRAW), as the
    /// camera does. Off: rendered as Lightroom Classic does, without it. Omitted when off, so
    /// settings without it keep their JSON (and hash).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub camera_local_tone: bool,
    /// Where a raw without colour matrices of its own takes its starting colour from
    /// (`docs/camera-preview-colour.md`). Omitted when [`CameraColour::Auto`], so settings without
    /// it keep their JSON (and hash).
    #[serde(skip_serializing_if = "CameraColour::is_auto")]
    pub camera_colour: CameraColour,
    /// How a raw's colour model is chosen: empty for its camera's default, `lc` for the app's own
    /// colour, `dcp:<id>` for an imported `.dcp` camera profile. Omitted when empty, so settings
    /// without it keep their JSON (and hash).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub camera: String,
    /// The base curve that replaces the base tone of a raw (`base:<file stem>`, see [`crate::base_curve`]), or empty for
    /// the default base tone. Omitted when empty, so settings without it keep their JSON (and hash). Not the Tone Curve
    /// tool ([`ToneCurve`]).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_curve: String,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            id: "lc.color".into(),
            amount: 100.0,
            camera_local_tone: false,
            camera_colour: CameraColour::Auto,
            camera: String::new(),
            base_curve: String::new(),
        }
    }
}

/// The starting colour of a raw that carries no colour matrices (NEF, ARW, CR3, …).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CameraColour {
    /// The first available of: a camera profile with tone fitted to the file's JPEG, a look fitted
    /// to the file's JPEG, the model's spectral matrices, the neutral fallback.
    #[default]
    Auto,
    /// The model's matrices from measured spectral sensitivities with the app's default tone
    /// curve, never the embedded JPEG; [`CameraColour::Auto`] for a model without them.
    Colorimetric,
}

impl CameraColour {
    pub fn is_auto(&self) -> bool {
        *self == CameraColour::Auto
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WbMode {
    #[default]
    AsShot,
    Auto,
    Daylight,
    Cloudy,
    Shade,
    Tungsten,
    Fluorescent,
    Flash,
    Custom,
}

impl WbMode {
    pub const ALL: [WbMode; 9] = [
        WbMode::AsShot,
        WbMode::Auto,
        WbMode::Daylight,
        WbMode::Cloudy,
        WbMode::Shade,
        WbMode::Tungsten,
        WbMode::Fluorescent,
        WbMode::Flash,
        WbMode::Custom,
    ];
    pub fn label(self) -> &'static str {
        match self {
            WbMode::AsShot => "As Shot",
            WbMode::Auto => "Auto",
            WbMode::Daylight => "Daylight",
            WbMode::Cloudy => "Cloudy",
            WbMode::Shade => "Shade",
            WbMode::Tungsten => "Tungsten",
            WbMode::Fluorescent => "Fluorescent",
            WbMode::Flash => "Flash",
            WbMode::Custom => "Custom",
        }
    }
    /// Preset temperature/tint for raw files with a Kelvin scale (K, tint): the CIE daylight series D55 / D65 /
    /// D75 (5503, 6504, 7504 K; CIE 15:2004) for Daylight / Cloudy / Shade, CIE Illuminant A (2856 K) for
    /// Tungsten, a typical cool-white fluorescent (CIE F2, 4230 K, is the lamp; 3800 K with a magenta correction
    /// is what a camera's preset neutralises) and a flash at daylight; the tints are the small magenta
    /// corrections daylight-series whites need above the Planckian locus, as Lightroom's presets of the same
    /// names show them in its panel (observed values, no Adobe data). On the relative scale (rendered files, raws
    /// without matrices) `develop.wb` scales them around 6500 K = as shot.
    pub fn preset(self) -> Option<(f64, f64)> {
        match self {
            WbMode::Daylight => Some((5500.0, 10.0)),
            WbMode::Cloudy => Some((6500.0, 10.0)),
            WbMode::Shade => Some((7500.0, 10.0)),
            WbMode::Tungsten => Some((2850.0, 0.0)),
            WbMode::Fluorescent => Some((3800.0, 21.0)),
            WbMode::Flash => Some((5500.0, 0.0)),
            _ => None,
        }
    }
}

/// Which scale a [`WhiteBalance`]'s `temp` / `tint` were written on.
///
/// Raws whose camera has colour matrices (in the file, or measured for the model) edit white balance in Kelvin;
/// before that, raws without matrices in the file were all edited relative to their as-shot look, where 6500 K / 0
/// means *as shot*. Settings written then carry no scale and keep that meaning (`Legacy`): the pipeline turns them
/// into the same colour change on the Kelvin scale (`lcc_pipeline::local::legacy_to_kelvin`), so no photo's
/// look changes. Settings written on the Kelvin scale say so (`Kelvin`). The scale is irrelevant on files the
/// Kelvin scale does not reach (rendered photos, raws without matrices): their values keep the relative meaning.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WbScale {
    /// Written before the scale existed, or by a preset / partial JSON without one: relative (6500 K / 0 = as shot)
    /// on a raw developed from a fitted look, Kelvin on a raw whose file carries matrices. Not written.
    #[default]
    Legacy,
    /// Absolute Kelvin and tint, as Lightroom writes them for raws.
    Kelvin,
}

impl WbScale {
    fn is_legacy(&self) -> bool {
        *self == WbScale::Legacy
    }
}

/// White balance. For raw files with colour matrices `temp` is the scene illuminant in Kelvin (`scale` says the
/// values were written on that scale); for rendered files (JPEG etc.) and raws without matrices the image is
/// assumed D65-balanced and `temp`/`tint` are the same model with an "as shot" of 6500 K / 0 (the UI shows a
/// relative −100..100 scale for those, like Lightroom).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WhiteBalance {
    pub mode: WbMode,
    pub temp: f64,
    /// Correction direction: negative adds green, positive adds magenta.
    pub tint: f64,
    /// The scale `temp` / `tint` were written on; left out of the JSON when [`WbScale::Legacy`], so settings
    /// from before it existed read and write unchanged.
    #[serde(skip_serializing_if = "WbScale::is_legacy")]
    pub scale: WbScale,
}

impl Default for WhiteBalance {
    fn default() -> Self {
        // (`Legacy`, like an absent field: a default photo's settings JSON stays what it was; the engine marks the
        // scale when white balance is written on a raw that has one, `lcc_pipeline::local::normalize_wb`)
        Self { mode: WbMode::AsShot, temp: 6500.0, tint: 0.0, scale: WbScale::Legacy }
    }
}

/// How the Contrast and Blacks sliders act on colour (`Light::contrast_mode`, issue #839):
/// `Luminance` scales all three RGB channels by the luminance tone ratio (preserving linear colour ratios
/// and saturation); `Rgb` applies Contrast and Blacks per RGB channel like an RGB tone curve (deepening
/// shadow contrast and saturation, matching the classic per-channel curve look).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContrastMode {
    #[default]
    Luminance,
    Rgb,
}

impl ContrastMode {
    pub const fn is_default(&self) -> bool {
        matches!(self, Self::Luminance)
    }

    pub const fn is_rgb(self) -> bool {
        matches!(self, Self::Rgb)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Light {
    pub exposure: f64,
    pub contrast: f64,
    pub highlights: f64,
    pub shadows: f64,
    pub whites: f64,
    pub blacks: f64,
    /// Mode for Contrast and Blacks: `Luminance` (default) or `Rgb` (issue #839).
    #[serde(skip_serializing_if = "ContrastMode::is_default")]
    pub contrast_mode: ContrastMode,
    /// Brightness (beyond Lightroom; Capture One's Brightness), -100..100 (C1's -50..50 doubled). Lifts or darkens the
    /// midtones, black and white stay fixed (`lcc_pipeline::brightness`, a stage on the encoded display values
    /// before Levels / the Tone Curve). Left out of the JSON while 0, so existing settings keep their JSON and hash;
    /// copying and presets write it explicitly (`presets::full_json`), so pasting an unedited photo resets it.
    #[serde(skip_serializing_if = "is_zero")]
    pub brightness: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToneCurve {
    pub highlights: f64,
    pub lights: f64,
    pub darks: f64,
    pub shadows: f64,
    /// Region split points (percent), Lightroom defaults 25/50/75.
    pub split_shadows: f64,
    pub split_mid: f64,
    pub split_highlights: f64,
    /// Point curves in 0..1 (identity = empty or [(0,0),(1,1)]).
    #[serde(deserialize_with = "capped::<MAX_CURVE_POINTS, _, _>")]
    pub master: Vec<Point>,
    #[serde(deserialize_with = "capped::<MAX_CURVE_POINTS, _, _>")]
    pub red: Vec<Point>,
    #[serde(deserialize_with = "capped::<MAX_CURVE_POINTS, _, _>")]
    pub green: Vec<Point>,
    #[serde(deserialize_with = "capped::<MAX_CURVE_POINTS, _, _>")]
    pub blue: Vec<Point>,
    /// Refine Saturation 0..100: 100 keeps the saturation a curve produces, lower values pull it
    /// back towards the saturation before the curve (strong contrast curves oversaturate).
    pub refine_saturation: f64,
}

impl Default for ToneCurve {
    fn default() -> Self {
        Self {
            highlights: 0.0,
            lights: 0.0,
            darks: 0.0,
            shadows: 0.0,
            split_shadows: 25.0,
            split_mid: 50.0,
            split_highlights: 75.0,
            master: Vec::new(),
            red: Vec::new(),
            green: Vec::new(),
            blue: Vec::new(),
            refine_saturation: 100.0,
        }
    }
}

impl ToneCurve {
    pub fn point_curve_is_identity(pts: &[Point]) -> bool {
        pts.is_empty() || pts.iter().all(|p| (p.x - p.y).abs() < 1e-9)
    }

    /// The four point curves (the parametric curve and Refine Saturation left out).
    pub fn points(&self) -> PointCurves {
        PointCurves { master: self.master.clone(), red: self.red.clone(), green: self.green.clone(), blue: self.blue.clone() }
    }

    /// Replace the four point curves (the parametric curve and Refine Saturation stay).
    pub fn set_points(&mut self, p: PointCurves) {
        self.master = p.master;
        self.red = p.red;
        self.green = p.green;
        self.blue = p.blue;
    }

    /// The points of one channel, to change.
    pub fn point_channel_mut(&mut self, ch: PointChannel) -> &mut Vec<Point> {
        match ch {
            PointChannel::Master => &mut self.master,
            PointChannel::Red => &mut self.red,
            PointChannel::Green => &mut self.green,
            PointChannel::Blue => &mut self.blue,
        }
    }
}

/// One of a curve's four point channels (Tone Curve and mask local Curve). Accepted spellings live only in
/// [`PointChannel::NAMES`]; all name readers use [`PointChannel::parse`] (`develop.curve`, `curve.reset`,
/// [`PointCurves::channel`]) so they can't disagree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointChannel {
    Master,
    Red,
    Green,
    Blue,
}

impl PointChannel {
    /// Accepted spellings, in command-listing order (`rgb`, `luma` alias master).
    pub const NAMES: [(&'static str, PointChannel); 6] = [
        ("master", PointChannel::Master),
        ("rgb", PointChannel::Master),
        ("luma", PointChannel::Master),
        ("red", PointChannel::Red),
        ("green", PointChannel::Green),
        ("blue", PointChannel::Blue),
    ];

    /// Channel for `name` (exact, lower case).
    pub fn parse(name: &str) -> Option<PointChannel> {
        Self::NAMES.iter().find(|(n, _)| *n == name).map(|(_, c)| *c)
    }

    /// Spellings, for error messages.
    pub fn names() -> impl Iterator<Item = &'static str> {
        Self::NAMES.iter().map(|(n, _)| *n)
    }
}

/// Point curves without a parametric part: a mask's local Curve. Points in 0..1 (in, out); a
/// channel is linear when it is empty or every point lies on the diagonal. The RGB (`master`)
/// curve applies to all three channels and each colour channel's curve after it, as in the Tone
/// Curve.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PointCurves {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub master: Vec<Point>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub red: Vec<Point>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub green: Vec<Point>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blue: Vec<Point>,
}

impl PointCurves {
    /// The channels, in the order the curve editor shows them.
    pub const CHANNELS: [&str; 4] = ["master", "red", "green", "blue"];

    /// No points in any channel (the default).
    pub fn is_empty(&self) -> bool {
        self.master.is_empty() && self.red.is_empty() && self.green.is_empty() && self.blue.is_empty()
    }

    /// Every channel linear.
    pub fn is_identity(&self) -> bool {
        [&self.master, &self.red, &self.green, &self.blue].iter().all(|c| ToneCurve::point_curve_is_identity(c))
    }

    /// The points of one channel.
    pub fn points_of(&self, ch: PointChannel) -> &Vec<Point> {
        match ch {
            PointChannel::Master => &self.master,
            PointChannel::Red => &self.red,
            PointChannel::Green => &self.green,
            PointChannel::Blue => &self.blue,
        }
    }

    /// The points of one channel, to change.
    pub fn points_of_mut(&mut self, ch: PointChannel) -> &mut Vec<Point> {
        match ch {
            PointChannel::Master => &mut self.master,
            PointChannel::Red => &mut self.red,
            PointChannel::Green => &mut self.green,
            PointChannel::Blue => &mut self.blue,
        }
    }

    /// Channel `ch`, by any spelling in [`PointChannel::NAMES`] (`master`, `rgb`, `luma`, `red`, `green`, `blue`).
    pub fn channel(&self, ch: &str) -> Option<&Vec<Point>> {
        PointChannel::parse(ch).map(|c| self.points_of(c))
    }

    /// Channel `ch` to change (see [`PointCurves::channel`]).
    pub fn channel_mut(&mut self, ch: &str) -> Option<&mut Vec<Point>> {
        PointChannel::parse(ch).map(|c| self.points_of_mut(c))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorAdj {
    pub vibrance: f64,
    pub saturation: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hsl {
    pub hue: f64,
    pub sat: f64,
    pub lum: f64,
}

/// The 8 colour-mixer bands in Lightroom order.
pub const MIXER_BANDS: [&str; 8] = ["red", "orange", "yellow", "green", "aqua", "blue", "purple", "magenta"];
/// Centre hue of each band in degrees (sRGB-ish HSV hue).
pub const MIXER_HUES: [f64; 8] = [0.0, 30.0, 60.0, 120.0, 180.0, 225.0, 270.0, 315.0];

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Mixer {
    pub red: Hsl,
    pub orange: Hsl,
    pub yellow: Hsl,
    pub green: Hsl,
    pub aqua: Hsl,
    pub blue: Hsl,
    pub purple: Hsl,
    pub magenta: Hsl,
}

impl Mixer {
    pub fn bands(&self) -> [Hsl; 8] {
        [self.red, self.orange, self.yellow, self.green, self.aqua, self.blue, self.purple, self.magenta]
    }
    pub fn is_neutral(&self) -> bool {
        self.bands().iter().all(|b| *b == Hsl::default())
    }
}

/// Most Point Color samples per photo (Lightroom's limit).
pub const MAX_POINT_COLORS: usize = 8;

/// One Point Color sample: a colour picked on the image (OkLCh, at the stage where Point Color
/// applies: after the colour mixer) and the adjustment of the colours around it. The range is a
/// box in OkLCh around the sample, widened by `range` (overall) and the per-axis widths, with a
/// soft edge.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PointColor {
    /// Sampled OkLab lightness (0..1).
    pub lum: f64,
    /// Sampled OkLCh chroma (0..~0.37).
    pub chroma: f64,
    /// Sampled OkLCh hue, degrees.
    pub hue: f64,
    /// Hue shift −100..100 (±~29° at the sample).
    pub hue_shift: f64,
    /// Saturation shift −100..100 (chroma scale).
    pub sat_shift: f64,
    /// Luminance shift −100..100.
    pub lum_shift: f64,
    /// −100 compresses the colour spread within the range towards the sample (evens out e.g.
    /// skin), +100 expands it.
    pub variance: f64,
    /// Skin-tone uniformity 0..100 per axis (Capture One's Uniformity): pulls the hues,
    /// saturations (chroma) and lightnesses within the range towards the sample, so at 100 every
    /// colour at the range's centre takes the sample's value on that axis.
    pub hue_uniformity: f64,
    pub sat_uniformity: f64,
    pub lum_uniformity: f64,
    /// Overall range 0..100 (scales all three widths).
    pub range: f64,
    pub hue_range: f64,
    pub sat_range: f64,
    pub lum_range: f64,
}

impl Default for PointColor {
    fn default() -> Self {
        Self {
            lum: 0.5,
            chroma: 0.1,
            hue: 0.0,
            hue_shift: 0.0,
            sat_shift: 0.0,
            lum_shift: 0.0,
            variance: 0.0,
            hue_uniformity: 0.0,
            sat_uniformity: 0.0,
            lum_uniformity: 0.0,
            range: 50.0,
            hue_range: 50.0,
            sat_range: 50.0,
            lum_range: 50.0,
        }
    }
}

impl PointColor {
    /// Every number held to the range the colour tools use it in (what [`DevelopSettings`]'s range check keeps for settings
    /// that arrive as JSON): a number that is not finite is the default's. The sample's lightness is 0..1, its chroma
    /// 0..1 (OkLCh reaches about 0.37), its hue wraps; the shifts and the variance are -100..100, the uniformities and
    /// ranges 0..100.
    #[must_use]
    pub fn clamped(mut self) -> PointColor {
        let d = PointColor::default();
        self.lum = clamp_finite(self.lum, 0.0, 1.0, d.lum);
        self.chroma = clamp_finite(self.chroma, 0.0, 1.0, d.chroma);
        // (a hue in range is kept as it is, 360 and negatives included: only a stray value is wrapped)
        self.hue = if !self.hue.is_finite() {
            d.hue
        } else if (-360.0..=720.0).contains(&self.hue) {
            self.hue
        } else {
            self.hue.rem_euclid(360.0)
        };
        // (the shifts, variance, uniformities and ranges are the Point Color sliders: held to the very specs the sliders
        // use, `controls::INDEXED`, a value that is not a number to the slider's default)
        for spec in crate::controls::INDEXED {
            if let Some(field) = spec.id.strip_prefix("pointColor.")
                && let Some(v) = crate::controls::point_color_field(&mut self, field)
            {
                *v = spec.clamp(*v);
            }
        }
        self
    }

    /// True when the sample changes nothing.
    pub fn is_neutral(&self) -> bool {
        self.hue_shift == 0.0
            && self.sat_shift == 0.0
            && self.lum_shift == 0.0
            && self.variance == 0.0
            && self.hue_uniformity == 0.0
            && self.sat_uniformity == 0.0
            && self.lum_uniformity == 0.0
    }
}

/// B&W mix (used when treatment = Bw): per-band luminance contribution −100..100.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BwMix {
    pub red: f64,
    pub orange: f64,
    pub yellow: f64,
    pub green: f64,
    pub aqua: f64,
    pub blue: f64,
    pub purple: f64,
    pub magenta: f64,
}

impl BwMix {
    pub fn bands(&self) -> [f64; 8] {
        [self.red, self.orange, self.yellow, self.green, self.aqua, self.blue, self.purple, self.magenta]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Wheel {
    /// Hue in degrees 0..360.
    pub hue: f64,
    /// Saturation 0..100.
    pub sat: f64,
    /// Luminance −100..100.
    pub lum: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorGrading {
    pub shadows: Wheel,
    pub midtones: Wheel,
    pub highlights: Wheel,
    pub global: Wheel,
    /// 0..100, default 50.
    pub blending: f64,
    /// −100..100.
    pub balance: f64,
}

impl Default for ColorGrading {
    fn default() -> Self {
        Self {
            shadows: Wheel::default(),
            midtones: Wheel::default(),
            highlights: Wheel::default(),
            global: Wheel::default(),
            blending: 50.0,
            balance: 0.0,
        }
    }
}

impl ColorGrading {
    pub fn is_neutral(&self) -> bool {
        [self.shadows, self.midtones, self.highlights, self.global].iter().all(|w| w.sat == 0.0 && w.lum == 0.0)
    }
}

/// The colourist primaries (the Witchcraft grading mode's wheels): two sets that both render, as
/// Resolve's do — the **Color wheels** (lift, gamma, gain, offset; wide tonal overlap) establish
/// the range, and the **Log wheels** (`log_wheels`; narrow ranges between `low` and `high`) refine
/// it. Each wheel is a [`Wheel`]: hue/saturation is the puck, luminance the master wheel beneath.
/// Semantics read from Blackmagic's *Colorist Guide to DaVinci Resolve 18* (pp. xviii, 12, 23–33);
/// the maths is this codebase's own. (An older experimental shape of this group wrote a `log`
/// switch into the same four wheels; that key is left unread.)
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Primaries {
    pub lift: Wheel,
    pub gamma: Wheel,
    pub gain: Wheel,
    pub offset: Wheel,
    pub log_wheels: LogWheels,
    /// Shadow/midtone boundary 0..1 (the Log wheels' ranges).
    pub low: f64,
    /// Midtone/highlight boundary 0..1 (the Log wheels' ranges).
    pub high: f64,
}

/// The Log wheels: narrowly separated shadows / midtones / highlights with their own offset —
/// complimentary to the Color wheels, not an alternative (both apply).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LogWheels {
    pub shadow: Wheel,
    pub midtone: Wheel,
    pub highlight: Wheel,
    pub offset: Wheel,
}

impl Default for Primaries {
    fn default() -> Self {
        Self {
            lift: Wheel::default(),
            gamma: Wheel::default(),
            gain: Wheel::default(),
            offset: Wheel::default(),
            log_wheels: LogWheels::default(),
            low: 0.35,
            high: 0.7,
        }
    }
}

impl Primaries {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// No wheel moves anything (the range boundaries alone cannot).
    pub fn is_neutral(&self) -> bool {
        [&self.lift, &self.gamma, &self.gain, &self.offset]
            .into_iter()
            .chain([&self.log_wheels.shadow, &self.log_wheels.midtone, &self.log_wheels.highlight, &self.log_wheels.offset])
            .all(|w| w.sat == 0.0 && w.lum == 0.0)
    }
}

/// Smallest distance between the input black and white points (on the 0..255 scale). The points may lie either way
/// round: black above white inverts the channel.
pub const LEVELS_MIN_GAP: f64 = 2.0;
/// One channel's Levels (beyond Lightroom): input black and white points (0..255), the signed midtone, and the
/// output levels the input range is re-mapped to (0..255). Black above white inverts the channel, and so does
/// output black above output white.
///
/// The midtone is the signed number Capture One shows (-1 to +1, 0 neutral): positive brightens the midtones (the
/// marker moves toward the shadows), negative darkens them. It is a value, not a marker position, so it stays valid
/// whenever the black or white point moves past where the marker was; [`ChannelLevels::midtone_position`] and
/// [`ChannelLevels::set_midtone_position`] convert for the marker and its box. The curve it stands for is
/// [`crate::levels_curve`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "ChannelLevelsWire")]
pub struct ChannelLevels {
    pub black: f64,
    /// -1..+1, 0 neutral. See [`ChannelLevels::midtone_position`].
    pub midtone: f64,
    pub white: f64,
    pub out_black: f64,
    pub out_white: f64,
}

/// What a channel is read from: whatever arrives (a sidecar, a preset, the catalog) is brought into range
/// ([`ChannelLevels::sanitized`]), so no stored settings hold values the render would clamp.
#[derive(Deserialize)]
#[serde(default)]
struct ChannelLevelsWire {
    black: f64,
    midtone: f64,
    white: f64,
    out_black: f64,
    out_white: f64,
}

impl Default for ChannelLevelsWire {
    fn default() -> Self {
        let d = ChannelLevels::default();
        Self { black: d.black, midtone: d.midtone, white: d.white, out_black: d.out_black, out_white: d.out_white }
    }
}

impl From<ChannelLevelsWire> for ChannelLevels {
    fn from(w: ChannelLevelsWire) -> Self {
        ChannelLevels { black: w.black, midtone: w.midtone, white: w.white, out_black: w.out_black, out_white: w.out_white }.sanitized()
    }
}

impl Default for ChannelLevels {
    fn default() -> Self {
        Self { black: 0.0, midtone: 0.0, white: 255.0, out_black: 0.0, out_white: 255.0 }
    }
}

impl ChannelLevels {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The values brought into range: finite numbers within 0..255 (the midtone within -1..+1), and at least
    /// [`LEVELS_MIN_GAP`] between black and white in whichever direction they lie (the white point
    /// gives way, see [`Self::separate`]). Black above white is valid: it inverts the channel.
    /// Whatever settings arrive, this is what renders.
    pub fn sanitized(&self) -> ChannelLevels {
        // (`clamp_finite` turns a negative zero into 0, so equal values never write differently)
        let fin = |v: f64, d: f64, lo: f64, hi: f64| clamp_finite(v, lo, hi, d);
        let black = fin(self.black, 0.0, 0.0, 255.0);
        let mut white = fin(self.white, 255.0, 0.0, 255.0);
        if (white - black).abs() < LEVELS_MIN_GAP {
            white = Self::separate(black, white);
        }
        ChannelLevels {
            black,
            midtone: fin(self.midtone, 0.0, -1.0, 1.0),
            white,
            out_black: fin(self.out_black, 0.0, 0.0, 255.0),
            out_white: fin(self.out_white, 255.0, 0.0, 255.0),
        }
    }

    /// The point `other` moved to when it comes within [`LEVELS_MIN_GAP`] of `fixed`: [`LEVELS_MIN_GAP`] away on
    /// the side it was on (above `fixed` when level, which also decides a tie), or on the other side when
    /// that side leaves the 0..255 scale.
    fn separate(fixed: f64, other: f64) -> f64 {
        let side = if other >= fixed { 1.0 } else { -1.0 };
        let moved = fixed + side * LEVELS_MIN_GAP;
        if (0.0..=255.0).contains(&moved) { moved } else { fixed - side * LEVELS_MIN_GAP }
    }

    /// Keeps the distance after the black point was set: the white point gives way, on the side it was on.
    pub fn after_black_set(&mut self) {
        self.black = self.black.clamp(0.0, 255.0);
        if (self.white - self.black).abs() < LEVELS_MIN_GAP {
            self.white = Self::separate(self.black, self.white);
        }
    }

    /// Keeps the distance after the white point was set: the black point gives way, on the side it was on.
    pub fn after_white_set(&mut self) {
        self.white = self.white.clamp(0.0, 255.0);
        if (self.white - self.black).abs() < LEVELS_MIN_GAP {
            self.black = Self::separate(self.white, self.black);
        }
    }

    /// Where the midtone marker sits on the 0..255 scale: the input level (between black and white) that comes
    /// out as the middle of the output range. Neutral is halfway; the marker never leaves about a quarter to
    /// seven tenths of the range ([`crate::levels_curve::marker`]), toward black for a positive midtone.
    pub fn midtone_position(&self) -> f64 {
        let c = self.sanitized();
        c.black + (c.white - c.black) * crate::levels_curve::marker(c.midtone)
    }

    /// Sets the midtone from a marker position typed or dragged on the 0..255 scale (the inverse of
    /// [`Self::midtone_position`]; a position the marker cannot reach gives -1 or +1). The position of the neutral
    /// midtone is `(black + white) / 2`; that level, rounded as the box shows it (127.5 shows as 128), sets exactly 0.
    pub fn set_midtone_position(&mut self, pos: f64) {
        let c = self.sanitized();
        if !pos.is_finite() {
            return;
        }
        let centre = (c.black + c.white) / 2.0;
        if (pos - centre.round()).abs() < 1e-9 {
            self.midtone = 0.0;
            return;
        }
        let p = ((pos - c.black) / (c.white - c.black)).clamp(0.0, 1.0);
        self.midtone = crate::levels_curve::from_marker(p);
    }
}

/// Levels (beyond Lightroom, Capture One's tool of that name): per channel black, midtone, white and
/// output levels, on the encoded display values after Exposure and before the Tone Curve. Each colour
/// channel's own levels apply first, then `master` to all three. A channel at its defaults is not written (and
/// not applied), so settings without Levels keep their JSON and `hash64`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Levels {
    #[serde(skip_serializing_if = "ChannelLevels::is_default")]
    pub master: ChannelLevels,
    #[serde(skip_serializing_if = "ChannelLevels::is_default")]
    pub red: ChannelLevels,
    #[serde(skip_serializing_if = "ChannelLevels::is_default")]
    pub green: ChannelLevels,
    #[serde(skip_serializing_if = "ChannelLevels::is_default")]
    pub blue: ChannelLevels,
}

impl Levels {
    /// The channels, in the order the tool's tabs show them.
    pub const CHANNELS: [&str; 4] = ["master", "red", "green", "blue"];

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Every channel written out (the neutral ones too), as a partial settings object: copy and presets carry
    /// it, so a photo without Levels resets the Levels it is pasted on.
    pub fn full_json(&self) -> serde_json::Value {
        let mut o = serde_json::Map::new();
        for ch in Self::CHANNELS {
            if let Some(c) = self.channel(ch) {
                o.insert(ch.to_string(), serde_json::to_value(c).unwrap_or(serde_json::Value::Null));
            }
        }
        serde_json::Value::Object(o)
    }

    /// Channel `ch`: `master` (also `rgb`), `red`, `green` or `blue`.
    pub fn channel(&self, ch: &str) -> Option<&ChannelLevels> {
        match ch {
            "master" | "rgb" => Some(&self.master),
            "red" => Some(&self.red),
            "green" => Some(&self.green),
            "blue" => Some(&self.blue),
            _ => None,
        }
    }

    /// Channel `ch` to change (see [`Levels::channel`]).
    pub fn channel_mut(&mut self, ch: &str) -> Option<&mut ChannelLevels> {
        match ch {
            "master" | "rgb" => Some(&mut self.master),
            "red" => Some(&mut self.red),
            "green" => Some(&mut self.green),
            "blue" => Some(&mut self.blue),
            _ => None,
        }
    }
}

/// Resolve's HSL curves ("the first word prompts the selection, and the second word affects the
/// change"): free points anywhere over the hue circle — the curve bends through them, not through
/// fixed colour bands. `x` is hue 0..1 around the OkLCh hue circle (0 = the hue the colour mixer
/// calls red), `y` −1..1 (the curve's own strength).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HslCurves {
    #[serde(deserialize_with = "capped::<MAX_CURVE_POINTS, _, _>")]
    pub hue: Vec<Point>,
    #[serde(deserialize_with = "capped::<MAX_CURVE_POINTS, _, _>")]
    pub sat: Vec<Point>,
    #[serde(deserialize_with = "capped::<MAX_CURVE_POINTS, _, _>")]
    pub lum: Vec<Point>,
}

impl HslCurves {
    pub fn is_neutral(&self) -> bool {
        self.hue.is_empty() && self.sat.is_empty() && self.lum.is_empty()
    }

    pub fn channel(&self, id: &str) -> Option<&Vec<Point>> {
        match id {
            "hue" => Some(&self.hue),
            "sat" => Some(&self.sat),
            "lum" => Some(&self.lum),
            _ => None,
        }
    }

    pub fn channel_mut(&mut self, id: &str) -> Option<&mut Vec<Point>> {
        match id {
            "hue" => Some(&mut self.hue),
            "sat" => Some(&mut self.sat),
            "lum" => Some(&mut self.lum),
            _ => None,
        }
    }
}

/// Camera calibration (Lightroom Classic's Calibration panel): a green/magenta tint of the shadows,
/// and a hue rotation / saturation scale of each working-space primary (−100..100), i.e. a
/// white-preserving 3×3 matrix applied in scene-linear light before tone mapping.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Calibration {
    pub shadows_tint: f64,
    pub red_hue: f64,
    pub red_sat: f64,
    pub green_hue: f64,
    pub green_sat: f64,
    pub blue_hue: f64,
    pub blue_sat: f64,
}

impl Calibration {
    /// (hue, saturation) of the red, green and blue primaries.
    pub fn primaries(&self) -> [(f64, f64); 3] {
        [(self.red_hue, self.red_sat), (self.green_hue, self.green_sat), (self.blue_hue, self.blue_sat)]
    }
    pub fn is_neutral(&self) -> bool {
        *self == Calibration::default()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Effects {
    pub texture: f64,
    pub clarity: f64,
    pub dehaze: f64,
}

/// How Glow composites over the picture (Resolve's Glow offers Screen, its gentler default, and
/// the hotter Add).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GlowComposite {
    #[default]
    Screen,
    Add,
}

/// Glow (beyond Lightroom, after DaVinci Resolve's Glow effect): the picture's bright parts,
/// taken above a threshold and spread as a halo over it. Not written while at the default
/// (Amount 0), so settings without Glow keep their JSON and `hash64` (and every cached preview
/// stays valid).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Glow {
    /// Overall strength, 0..100 (0: off). Resolve's Opacity.
    pub amount: f64,
    /// Only pixels brighter than this glow, 0..100. Resolve's Shine Threshold.
    pub threshold: f64,
    /// Halo width, 0..100 (relative to the frame, so a preview matches an export). Resolve's Spread.
    pub spread: f64,
    /// Brightness of the glow itself, 0..100 (50 = ×1). Resolve's Gain.
    pub gain: f64,
    /// Distribution of the glow's falloff, 0..100 (50 = 1). Resolve's Gamma.
    pub gamma: f64,
    /// Horizontal/vertical spread ratio, 0..100 (50 = an even halo; lower spreads the glow more
    /// vertically, higher more horizontally). Resolve's H/V Ratio.
    pub ratio: f64,
    /// How much of the bright regions' own detail comes back through the glow, 0..100.
    /// Resolve's Bright Region Recovery.
    pub recovery: f64,
    pub mode: GlowComposite,
}

impl Default for Glow {
    fn default() -> Self {
        Self { amount: 0.0, threshold: 50.0, spread: 25.0, gain: 50.0, gamma: 50.0, ratio: 50.0, recovery: 0.0, mode: GlowComposite::Screen }
    }
}

impl Glow {
    pub fn is_default(&self) -> bool {
        *self == Glow::default()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum VignetteStyle {
    #[default]
    HighlightPriority,
    ColorPriority,
    PaintOverlay,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Vignette {
    pub amount: f64,
    pub midpoint: f64,
    pub roundness: f64,
    pub feather: f64,
    pub highlights: f64,
    pub style: VignetteStyle,
}

impl Default for Vignette {
    fn default() -> Self {
        Self { amount: 0.0, midpoint: 50.0, roundness: 0.0, feather: 50.0, highlights: 0.0, style: VignetteStyle::HighlightPriority }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Grain {
    pub amount: f64,
    /// Grain size, relative to the frame (0..100). From process V7 the mean grain radius is 0.3–3 px on a
    /// 6000 px export (≈ 1.8–18 µm on a 35 mm frame); finer grain is also stronger, as in Lightroom Classic.
    pub size: f64,
    /// 0 = fine, round, regular grain; 100 = coarse, elongated, irregular grains.
    pub roughness: f64,
    /// Seed for the procedural grain (stable per photo).
    pub seed: u32,
    /// Colour (chroma) grain, 0..100: independent dye-layer grain on top of the luminance grain (V7).
    #[serde(skip_serializing_if = "is_zero")]
    pub color: f64,
    /// Where grain is strongest (V7): −100 shadows … 0 equal at every tone … +100 highlights.
    #[serde(skip_serializing_if = "is_zero")]
    pub response: f64,
    /// Spread of grain sizes, 0..100 (V7): 0 = all grains the mean size.
    pub size_variation: f64,
    /// Clumping, 0..100 (V7): 0 = single grains; 100 = clusters of several grains.
    pub clumping: f64,
}

impl Default for Grain {
    fn default() -> Self {
        Self { amount: 0.0, size: 25.0, roughness: 50.0, seed: 0, color: 0.0, response: 0.0, size_variation: 40.0, clumping: 30.0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Detail {
    pub sharpen_amount: f64,
    pub sharpen_radius: f64,
    pub sharpen_detail: f64,
    pub sharpen_masking: f64,
    pub nr_luminance: f64,
    pub nr_detail: f64,
    pub nr_contrast: f64,
    pub nr_color: f64,
    pub nr_color_detail: f64,
    pub nr_color_smoothness: f64,
    /// Replace single outlier photosites (noise spikes far above all their same-colour neighbours) in the
    /// raw mosaic before demosaicing, so they do not become coloured dots (#1345). On for newly imported
    /// raws ([`crate::DevelopSettings::for_raw`]); off for edits saved before it existed, so they look the
    /// same. Raw files only.
    pub nr_outliers: bool,
}

impl Default for Detail {
    /// Lightroom's raw defaults are sharpening 40/1.0/25/0 and colour NR 25/50/50; we use neutral
    /// values for rendered files and apply raw defaults at import time (`DevelopSettings::for_raw`).
    fn default() -> Self {
        Self {
            sharpen_amount: 0.0,
            sharpen_radius: 1.0,
            sharpen_detail: 25.0,
            sharpen_masking: 0.0,
            nr_luminance: 0.0,
            nr_detail: 50.0,
            nr_contrast: 0.0,
            nr_color: 0.0,
            nr_color_detail: 50.0,
            nr_color_smoothness: 50.0,
            nr_outliers: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Optics {
    pub remove_ca: bool,
    pub lens_profile: bool,
    pub profile_distortion: f64,
    pub profile_vignetting: f64,
    pub defringe_purple_amount: f64,
    pub defringe_purple_hue_lo: f64,
    pub defringe_purple_hue_hi: f64,
    pub defringe_green_amount: f64,
    pub defringe_green_hue_lo: f64,
    pub defringe_green_hue_hi: f64,
    pub distortion: f64,
    pub vignetting: f64,
    pub vignetting_midpoint: f64,
    /// Manual lateral chromatic aberration (red/cyan, blue/yellow fringes), −100..100: applied whether or not
    /// `remove_ca` is on (an independent slider, as in Lightroom), and added to the automatic estimate when it is.
    pub ca_red: f64,
    pub ca_blue: f64,
    /// A lens profile the user picked from the lens database for this photo (an adapted or manual lens, one its
    /// metadata misnames); `None`: the file's own correction, else the database's match by the lens name.
    /// Written to XMP with the rest of the settings (`lc:settings`), so another catalog reading the sidecar keeps it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lens: Option<ChosenLens>,
    /// The flat-field map (Capture One's LCC "Uniform Light", [`crate::vignetting_calibration`]) that evens out the lens's
    /// fall-off as measured from a reference shot, whatever `lens_profile` says: its id; the catalog holds the map.
    /// Not written while there is none, so settings without one keep their JSON and `hash64`; anything but an id
    /// reads as none.
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "lenient")]
    pub vignetting_calibration: Option<crate::VignettingMapId>,
    /// How much of the map's correction applies, % (0 to 120). Not written at the default (100).
    #[serde(skip_serializing_if = "is_default_vignetting_calibration_amount")]
    pub vignetting_calibration_amount: f64,
}

fn is_default_vignetting_calibration_amount(a: &f64) -> bool {
    *a == crate::DEFAULT_VIGNETTING_CALIBRATION_PERCENT
}

/// A lens picked from the lens database ([`Optics::lens`]): its maker and model as the database names them, and the
/// focal length to use when the photo records none.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChosenLens {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub make: Option<String>,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focal: Option<f64>,
}

impl Default for Optics {
    fn default() -> Self {
        Self {
            remove_ca: false,
            lens_profile: false,
            profile_distortion: 100.0,
            profile_vignetting: 100.0,
            defringe_purple_amount: 0.0,
            defringe_purple_hue_lo: 30.0,
            defringe_purple_hue_hi: 70.0,
            defringe_green_amount: 0.0,
            defringe_green_hue_lo: 40.0,
            defringe_green_hue_hi: 60.0,
            distortion: 0.0,
            vignetting: 0.0,
            vignetting_midpoint: 50.0,
            ca_red: 0.0,
            ca_blue: 0.0,
            lens: None,
            vignetting_calibration: None,
            vignetting_calibration_amount: crate::DEFAULT_VIGNETTING_CALIBRATION_PERCENT,
        }
    }
}

/// Lens corrections embedded in the file, converted to the oriented, default-cropped image: a DNG's `OpcodeList3`
/// (`WarpRectilinear`, `FixVignetteRadial`), or a raw reader's equivalent of the camera's own correction (Panasonic /
/// Leica RW2 distortion, `lcc_raw`'s `vendor/rw2.rs`). This is camera/file data (stored on the photo record, not in the develop
/// settings); "Enable Profile Corrections" applies it, scaled by the profile distortion/vignetting amounts.
/// The app never uses Adobe LCP lens profiles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EmbeddedLens {
    pub warp: Option<EmbeddedWarp>,
    pub vignette: Option<EmbeddedVignette>,
    /// A DNG 1.6 `WarpRectilinear2` chain (up to [`WARP_STAGES`] stages, in `OpcodeList3` order; each stage warps
    /// the result of the one before it). When any is set, `warp` is `None`: the chain holds every warp opcode.
    pub stages: [Option<EmbeddedWarpStage>; WARP_STAGES],
    /// This photo's record starts with "Enable Profile Corrections" on: set by import for a correction the camera
    /// applies itself (Nikon Z). A record keeps what it had when its lens data is replaced, so a photo already in a
    /// library never changes its default.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub on_by_default: bool,
}

/// Most warp stages an [`EmbeddedLens`] chain keeps.
pub const WARP_STAGES: usize = 3;

/// One DNG `WarpRectilinear2` (or a `WarpRectilinear` in a chain with one): per plane (R, G, B)
/// `[kr0 .. kr14, kt0, kt1, min_valid_radius, max_valid_radius]`. For an output point at offset
/// `d = (p − center) / radius` with `r = |d|` and `f = Σ krₚ·clamp(r, min, max)ᵖ`, the source point is
/// `center + radius · (d·f + tangential(d))`, or `d / f` for the radial part when `reciprocal`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EmbeddedWarpStage {
    pub planes: [[f64; 19]; 3],
    /// Optical centre, normalized to the oriented image (0..1).
    pub center: Point,
    /// Normalisation radius as a fraction of the oriented image's long edge.
    pub radius: f64,
    pub reciprocal: bool,
}

impl EmbeddedLens {
    /// Whether a `WarpRectilinear2` chain is set.
    pub fn has_stages(&self) -> bool {
        self.stages.iter().any(Option::is_some)
    }
}

/// DNG `WarpRectilinear`: per plane (R, G, B) `[kr0, kr1, kr2, kr3, kt0, kt1]`. For an output (corrected) point at
/// offset `d = (p − center) / radius`, the source point is `center + radius · (d·f(r²) + tangential(d))`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EmbeddedWarp {
    pub planes: [[f64; 6]; 3],
    /// Optical centre, normalized to the oriented image (0..1).
    pub center: Point,
    /// Normalisation radius as a fraction of the oriented image's long edge.
    pub radius: f64,
}

/// DNG `FixVignetteRadial`: gain `1 + k0 r² + k1 r⁴ + … + k4 r¹⁰` with `r = |p − center| / radius`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EmbeddedVignette {
    pub k: [f64; 5],
    pub center: Point,
    pub radius: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Upright {
    #[default]
    Off,
    Auto,
    Guided,
    Level,
    Vertical,
    Full,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Geometry {
    pub upright: Upright,
    /// Guided Upright guides, up to 4 line segments, in normalized coordinates of the lens-corrected
    /// (pre-perspective) oriented image.
    #[serde(deserialize_with = "capped::<MAX_GUIDES, _, _>")]
    pub guides: Vec<(Point, Point)>,
    /// The automatic Upright correction found by analysis for `upright` (Auto/Level/Vertical/Full), as a
    /// homography lens-corrected → transformed in centred coordinates (`(p − centre) / (long edge / 2)`).
    /// Stored so previews and exports use the identical transform; recomputed by `geometry.upright`.
    pub upright_transform: Option<Homography>,
    /// Lightroom Classic's own solved Upright correction for `upright`, read from its XMP
    /// (`crs:UprightTransform_<mode>`), in Lightroom's convention: lens-corrected → transformed in normalized
    /// coordinates of the oriented image (`x / width`, `y / height`), with the crop in the transformed frame.
    /// Used (converted to centred coordinates) when `upright_transform` is empty, so the photo's geometry and
    /// crop match Lightroom's instead of being detected afresh. Any Upright edit made here clears it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lrc_upright: Option<Homography>,
    pub vertical: f64,
    pub horizontal: f64,
    pub rotate: f64,
    pub aspect: f64,
    pub scale: f64,
    pub offset_x: f64,
    pub offset_y: f64,
    pub constrain_crop: bool,
}

impl Default for Geometry {
    fn default() -> Self {
        Self {
            upright: Upright::Off,
            guides: Vec::new(),
            upright_transform: None,
            lrc_upright: None,
            vertical: 0.0,
            horizontal: 0.0,
            rotate: 0.0,
            aspect: 0.0,
            scale: 100.0,
            offset_x: 0.0,
            offset_y: 0.0,
            constrain_crop: false,
        }
    }
}

impl Geometry {
    pub fn is_identity(&self) -> bool {
        self.upright == Upright::Off
            && self.vertical == 0.0
            && self.horizontal == 0.0
            && self.rotate == 0.0
            && self.aspect == 0.0
            && self.scale == 100.0
            && self.offset_x == 0.0
            && self.offset_y == 0.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Crop {
    pub geometry: CropGeometry,
    /// Locked aspect (w × 100, h × 100); None = free. "Original" is the photo's own size as
    /// oriented ([`Crop::original_aspect`]).
    pub aspect: Option<(u32, u32)>,
    pub flip_h: bool,
    pub flip_v: bool,
    /// Crop ▸ Extend Past the Edge (issue #861): the crop may reach past the photo, up to
    /// [`CropGeometry::extended_bounds`]; the area past it is blank canvas until filled
    /// ([`DevelopSettings::edge_fill`]). Not written while off, so settings without it keep their JSON and hash.
    #[serde(skip_serializing_if = "is_false")]
    pub extend: bool,
}

impl Crop {
    /// The "Original" aspect lock of a `w × h` photo (as oriented): its own size, in hundredths.
    pub fn original_aspect(w: f64, h: f64) -> (u32, u32) {
        ((w * 100.0) as u32, (h * 100.0) as u32)
    }
}

// ---------------------------------------------------------------------------------------------
// Masks and local adjustments

/// The sliders available inside a mask (Lightroom's local adjustments).
///
/// Serialized through [`LocalAdjustmentsWire`], which converts the Hue of older catalogs, presets
/// and effect files (a −100..100 slider value) to degrees.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "LocalAdjustmentsWire", into = "LocalAdjustmentsWire")]
pub struct LocalAdjustments {
    pub temp: f64,
    pub tint: f64,
    pub exposure: f64,
    pub contrast: f64,
    pub highlights: f64,
    pub shadows: f64,
    pub whites: f64,
    pub blacks: f64,
    pub texture: f64,
    pub clarity: f64,
    pub dehaze: f64,
    /// Hue shift in degrees, −180..180 ([`LOCAL_HUE_MAX`]).
    pub hue: f64,
    pub saturation: f64,
    pub sharpness: f64,
    pub noise: f64,
    pub moire: f64,
    pub defringe: f64,
    /// Colour overlay (hue degrees, saturation 0..100); sat 0 = none.
    pub color_hue: f64,
    pub color_sat: f64,
    /// Colour grading inside the mask: per zone (shadows, midtones, highlights, global) a hue
    /// (degrees 0..360), saturation (0..100) and luminance (−100..100), as the Color Grading
    /// panel's wheels, with its default blending and balance. Absent in older catalogs: 0.
    pub grade_shadows_hue: f64,
    pub grade_shadows_sat: f64,
    pub grade_shadows_lum: f64,
    pub grade_midtones_hue: f64,
    pub grade_midtones_sat: f64,
    pub grade_midtones_lum: f64,
    pub grade_highlights_hue: f64,
    pub grade_highlights_sat: f64,
    pub grade_highlights_lum: f64,
    pub grade_global_hue: f64,
    pub grade_global_sat: f64,
    pub grade_global_lum: f64,
    /// Recolor (0..100; 0 = off): the area's main colour takes `recolor_r/g/b` (sRGB-encoded,
    /// 0..1) and keeps its own shading, folds and light. Only the dominant colour changes;
    /// `recolor_range` (−100..100) widens or narrows which hues count as it. Ported from upstream
    /// (`feat/83-recolour`); see `lcc_pipeline::recolor`.
    pub recolor: f64,
    /// The Recolor target colour (sRGB-encoded, 0..1).
    pub recolor_r: f64,
    pub recolor_g: f64,
    pub recolor_b: f64,
    /// The Recolor hue window (−100..100; 0 = the default; each 50 doubles or halves it).
    pub recolor_range: f64,
    /// The colour to replace (sRGB-encoded, 0..1; all 0 = automatic: the area's main colour).
    pub recolor_from_r: f64,
    pub recolor_from_g: f64,
    pub recolor_from_b: f64,
    /// Lens Blur inside the mask, 0..100 (`lcc_pipeline::lens_blur`): bokeh blur whose radius
    /// follows the mask's strength. Left out of the JSON while 0, so masks without it keep their
    /// JSON (and hash). Ported from upstream PR #2661.
    pub lens_blur: f64,
    /// Brighter bokeh highlights in the mask's blur, 0..100.
    pub lens_blur_boost: f64,
    /// The mask's Lens Blur block switched off (its values kept).
    pub lens_blur_off: bool,
    /// Blur what the mask leaves out instead of what it selects (the mask's other adjustments
    /// still go where it selects).
    pub lens_blur_outside: bool,
    /// Local vignette/grain are not in Lightroom; we keep the struct extensible.
    pub amount: f64,
}

/// The mask Hue slider's reach either way, in degrees.
pub const LOCAL_HUE_MAX: f64 = 180.0;

/// Degrees per step of the old mask Hue slider: it was stored as −100..100 (Lightroom's
/// `crs:LocalHue` × 100) and rendered as `value / 100 × 0.6` radians (about ±34°).
pub const LEGACY_LOCAL_HUE_DEG: f64 = 0.6 * 180.0 / std::f64::consts::PI / 100.0;

/// The mask Hue's standard reach (Lightroom's `crs:LocalHue` ±1), in degrees: about 34.38°.
pub const LOCAL_HUE_STANDARD: f64 = 100.0 * LEGACY_LOCAL_HUE_DEG;

macro_rules! local_wire {
    ($($f:ident),* $(,)? ; $($z:ident),* $(,)? ; $($b:ident),* $(,)?) => {
        /// How [`LocalAdjustments`] is stored. `hue_deg` marks a Hue in degrees; without it (catalogs,
        /// presets and effect files from before the change, partial JSON) `hue` is the old −100..100
        /// slider value and converts to the same angle in degrees. The `$z` fields (Recolor) are
        /// left out while they are 0, so edits without Recolor save byte for byte as before; so are the
        /// `$b` switches while they are off.
        #[derive(Clone, Copy, Serialize, Deserialize)]
        #[serde(default)]
        pub struct LocalAdjustmentsWire {
            $($f: f64,)*
            $(
                #[serde(skip_serializing_if = "wire_is_zero")]
                $z: f64,
            )*
            $(
                #[serde(skip_serializing_if = "std::ops::Not::not")]
                $b: bool,
            )*
            hue: f64,
            hue_deg: bool,
        }

        impl Default for LocalAdjustmentsWire {
            fn default() -> Self {
                let d = LocalAdjustments::default();
                Self { $($f: d.$f,)* $($z: d.$z,)* $($b: d.$b,)* hue: d.hue, hue_deg: false }
            }
        }

        impl From<LocalAdjustmentsWire> for LocalAdjustments {
            fn from(w: LocalAdjustmentsWire) -> Self {
                let hue = if w.hue_deg { w.hue } else { w.hue * LEGACY_LOCAL_HUE_DEG };
                Self { $($f: w.$f,)* $($z: w.$z,)* $($b: w.$b,)* hue }
            }
        }

        impl From<LocalAdjustments> for LocalAdjustmentsWire {
            fn from(a: LocalAdjustments) -> Self {
                Self { $($f: a.$f,)* $($z: a.$z,)* $($b: a.$b,)* hue: a.hue, hue_deg: true }
            }
        }
    };
}

/// A wire field that stays out of the JSON while it is 0 (`local_wire!`'s second group).
fn wire_is_zero(v: &f64) -> bool {
    *v == 0.0
}

local_wire!(
    temp,
    tint,
    exposure,
    contrast,
    highlights,
    shadows,
    whites,
    blacks,
    texture,
    clarity,
    dehaze,
    saturation,
    sharpness,
    noise,
    moire,
    defringe,
    color_hue,
    color_sat,
    grade_shadows_hue,
    grade_shadows_sat,
    grade_shadows_lum,
    grade_midtones_hue,
    grade_midtones_sat,
    grade_midtones_lum,
    grade_highlights_hue,
    grade_highlights_sat,
    grade_highlights_lum,
    grade_global_hue,
    grade_global_sat,
    grade_global_lum,
    amount;
    recolor,
    recolor_r,
    recolor_g,
    recolor_b,
    recolor_range,
    recolor_from_r,
    recolor_from_g,
    recolor_from_b,
    lens_blur,
    lens_blur_boost;
    lens_blur_off,
    lens_blur_outside,
);

impl LocalAdjustments {
    /// Every slider held to its range (not finite: 0): what `mask.adjust` keeps and what settings arriving as JSON
    /// (a sidecar, a preset, `develop.merge`) get, so a stored `exposure` of 1e30 cannot reach `exp2` as infinity and
    /// turn the pixels it touches to NaN.
    pub fn clamped(mut self) -> LocalAdjustments {
        let a = &mut self;
        let c = |v: &mut f64, lo: f64, hi: f64| *v = clamp_finite(*v, lo, hi, 0.0);
        c(&mut a.exposure, -4.0, 4.0);
        for v in [
            &mut a.temp,
            &mut a.tint,
            &mut a.contrast,
            &mut a.highlights,
            &mut a.shadows,
            &mut a.whites,
            &mut a.blacks,
            &mut a.texture,
            &mut a.clarity,
            &mut a.dehaze,
            &mut a.saturation,
            &mut a.sharpness,
            &mut a.noise,
            &mut a.moire,
            &mut a.defringe,
        ] {
            c(v, -100.0, 100.0);
        }
        c(&mut a.lens_blur, 0.0, 100.0);
        c(&mut a.lens_blur_boost, 0.0, 100.0);
        c(&mut a.hue, -LOCAL_HUE_MAX, LOCAL_HUE_MAX);
        c(&mut a.color_hue, 0.0, 360.0);
        c(&mut a.color_sat, 0.0, 100.0);
        for v in [&mut a.grade_shadows_hue, &mut a.grade_midtones_hue, &mut a.grade_highlights_hue, &mut a.grade_global_hue] {
            c(v, 0.0, 360.0);
        }
        for v in [&mut a.grade_shadows_sat, &mut a.grade_midtones_sat, &mut a.grade_highlights_sat, &mut a.grade_global_sat] {
            c(v, 0.0, 100.0);
        }
        for v in [&mut a.grade_shadows_lum, &mut a.grade_midtones_lum, &mut a.grade_highlights_lum, &mut a.grade_global_lum] {
            c(v, -100.0, 100.0);
        }
        c(&mut a.recolor, 0.0, 100.0);
        c(&mut a.recolor_range, -100.0, 100.0);
        for v in [&mut a.recolor_r, &mut a.recolor_g, &mut a.recolor_b, &mut a.recolor_from_r, &mut a.recolor_from_g, &mut a.recolor_from_b] {
            c(v, 0.0, 1.0);
        }
        c(&mut a.amount, 0.0, 200.0);
        self
    }

    /// The mask's colour-grading wheels (shadows, midtones, highlights, global) as [`Wheel`]s.
    pub fn grading_wheels(&self) -> [Wheel; 4] {
        let w = |hue: f64, sat: f64, lum: f64| Wheel { hue, sat, lum };
        [
            w(self.grade_shadows_hue, self.grade_shadows_sat, self.grade_shadows_lum),
            w(self.grade_midtones_hue, self.grade_midtones_sat, self.grade_midtones_lum),
            w(self.grade_highlights_hue, self.grade_highlights_sat, self.grade_highlights_lum),
            w(self.grade_global_hue, self.grade_global_sat, self.grade_global_lum),
        ]
    }
}

impl Default for LocalAdjustments {
    fn default() -> Self {
        Self {
            temp: 0.0,
            tint: 0.0,
            exposure: 0.0,
            contrast: 0.0,
            highlights: 0.0,
            shadows: 0.0,
            whites: 0.0,
            blacks: 0.0,
            texture: 0.0,
            clarity: 0.0,
            dehaze: 0.0,
            hue: 0.0,
            saturation: 0.0,
            sharpness: 0.0,
            noise: 0.0,
            moire: 0.0,
            defringe: 0.0,
            color_hue: 0.0,
            color_sat: 0.0,
            grade_shadows_hue: 0.0,
            grade_shadows_sat: 0.0,
            grade_shadows_lum: 0.0,
            grade_midtones_hue: 0.0,
            grade_midtones_sat: 0.0,
            grade_midtones_lum: 0.0,
            grade_highlights_hue: 0.0,
            grade_highlights_sat: 0.0,
            grade_highlights_lum: 0.0,
            grade_global_hue: 0.0,
            grade_global_sat: 0.0,
            grade_global_lum: 0.0,
            recolor: 0.0,
            recolor_r: 0.0,
            recolor_g: 0.0,
            recolor_b: 0.0,
            recolor_range: 0.0,
            recolor_from_r: 0.0,
            recolor_from_g: 0.0,
            recolor_from_b: 0.0,
            lens_blur: 0.0,
            lens_blur_boost: 0.0,
            lens_blur_off: false,
            lens_blur_outside: false,
            amount: 100.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MaskOp {
    #[default]
    Add,
    Subtract,
    Intersect,
}

/// One brush dab sequence. Coordinates normalized to the uncropped oriented image.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrushStroke {
    #[serde(deserialize_with = "capped::<MAX_STROKE_POINTS, _, _>")]
    pub points: Vec<Point>,
    /// Radius as a fraction of the image's long edge: the whole dab ([`BRUSH_MODEL_LEGACY`]) or its solid core
    /// ([`BRUSH_MODEL_LRC`], Lightroom's Size; the halo reaches [`crate::brush_model::outer_ratio`] times it).
    pub size: f64,
    /// 0..100.
    pub feather: f64,
    pub flow: f64,
    pub density: f64,
    pub erase: bool,
    pub auto_mask: bool,
    /// Pen pressure (0..1) at each of `points`, recorded when the brush's pressure switch is on: it scales each dab's
    /// radius and flow. Empty (the default, a mouse or the switch off) is full pressure everywhere; a point past the
    /// end of a shorter list takes the last value.
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "capped::<MAX_STROKE_POINTS, _, _>")]
    pub pressure: Vec<f32>,
    /// The brush model the stroke is painted with: [`BRUSH_MODEL_LEGACY`] (absent, strokes saved before
    /// the app followed Lightroom: `size` is the whole footprint, Feather softens inward, strokes combine by
    /// their maximum) or [`BRUSH_MODEL_LRC`] (Lightroom Classic's brush, [`crate::brush_model`]: `size` is the
    /// solid core, Feather adds a halo outside it, dabs and strokes add up). Old strokes keep their look.
    #[serde(skip_serializing_if = "is_legacy_brush")]
    pub model: u8,
    /// Auto Mask range (−100 tight … 0 … +100 wide), fixed when the stroke is painted: how different a pixel
    /// may be from the one under the dab and still take the paint. 0 (the default, strokes saved before the
    /// slider and strokes imported from Lightroom) is the limits measured on Lightroom Classic; the range
    /// scales them all together, by ½ at −100 and 2× at +100 ([`BrushStroke::auto_range_scale`]). Only a
    /// Lightroom-model stroke with Auto Mask on uses it.
    #[serde(skip_serializing_if = "is_zero")]
    pub auto_range: f64,
}

/// The brush model of strokes saved before the app followed Lightroom's ([`BrushStroke::model`]).
pub const BRUSH_MODEL_LEGACY: u8 = 0;
/// Lightroom Classic's brush model ([`crate::brush_model`]): new strokes and strokes imported from Lightroom.
pub const BRUSH_MODEL_LRC: u8 = 1;

fn is_legacy_brush(m: &u8) -> bool {
    *m == BRUSH_MODEL_LEGACY
}

impl BrushStroke {
    /// Feather, flow and density held to 0..100 (not finite: the default's), and a finite size to 0..2 (a radius of two
    /// long edges covers any frame, so nothing a stroke could mean is lost). A size that is not a number is left as
    /// it is: the renderer skips such a stroke rather than paint it at a made-up size.
    pub fn keep_in_range(&mut self) {
        let d = BrushStroke::default();
        let c = |v: f64, or: f64| clamp_finite(v, 0.0, 100.0, or);
        self.feather = c(self.feather, d.feather);
        self.flow = c(self.flow, d.flow);
        self.density = c(self.density, d.density);
        if self.size.is_finite() {
            self.size = self.size.clamp(0.0, 2.0);
        }
    }

    /// Whether the stroke follows Lightroom Classic's brush model (any model past the legacy one).
    pub fn is_lrc(&self) -> bool {
        self.model != BRUSH_MODEL_LEGACY
    }

    /// The pressure at point `i` (0..1; 1 without pressure data, a hostile value clamped, NaN as 1).
    pub fn pressure_at(&self, i: usize) -> f32 {
        let p = self.pressure.get(i).or(self.pressure.last()).copied().unwrap_or(1.0);
        if p.is_nan() { 1.0 } else { p.clamp(0.0, 1.0) }
    }

    /// How much [`BrushStroke::auto_range`] widens Auto Mask's limits: `2^(range / 100)`, ½ (tight) … 1 … 2
    /// (wide); a hostile value is clamped, NaN is 1.
    pub fn auto_range_scale(&self) -> f32 {
        let v = clamp_finite(self.auto_range, -AUTO_RANGE_MAX, AUTO_RANGE_MAX, 0.0);
        2f64.powf(v / AUTO_RANGE_MAX) as f32
    }
}

/// The ends of [`BrushStroke::auto_range`]: −this is tightest, +this widest.
pub const AUTO_RANGE_MAX: f64 = 100.0;

impl Default for BrushStroke {
    fn default() -> Self {
        Self {
            points: Vec::new(),
            size: 0.03,
            feather: 50.0,
            flow: 100.0,
            density: 100.0,
            erase: false,
            auto_mask: false,
            pressure: Vec::new(),
            model: BRUSH_MODEL_LEGACY,
            auto_range: 0.0,
        }
    }
}

/// The place of a colour range sample picked before its pins existed (no pin shows for it).
pub const UNKNOWN_COLOR_AREA: [f64; 4] = [-1.0, -1.0, -1.0, -1.0];

/// Whether a colour range sample's picked place is on the photo (a pin shows for it): every number finite and in 0..1.
/// [`UNKNOWN_COLOR_AREA`] and anything off the photo is not a place.
pub fn is_color_pin(area: &[f64; 4]) -> bool {
    area.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v))
}

/// A colour range's pins: each place its samples were picked (`areas`, one per sample, see
/// [`MaskShape::ColorRange`]) and the samples it gave (consecutive ones from the same place make
/// one pin). Places not known (or not on the photo) have no pin.
pub fn color_range_pins(areas: &[[f64; 4]]) -> Vec<([f64; 4], std::ops::Range<usize>)> {
    let mut out: Vec<([f64; 4], std::ops::Range<usize>)> = Vec::new();
    for (i, a) in areas.iter().enumerate() {
        if !is_color_pin(a) {
            continue;
        }
        match out.last_mut() {
            Some((last, r)) if last == a && r.end == i => r.end = i + 1,
            _ => out.push((*a, i..i + 1)),
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum MaskShape {
    Brush {
        #[serde(deserialize_with = "capped::<MAX_STROKES, _, _>")]
        strokes: Vec<BrushStroke>,
    },
    /// Linear gradient: full effect at `start`, fading to none at `end` (normalized coords).
    Linear {
        start: Point,
        end: Point,
    },
    /// Radial gradient: ellipse centre, radii (normalized to the long edge), rotation (deg), feather 0..100.
    Radial {
        center: Point,
        rx: f64,
        ry: f64,
        angle: f64,
        feather: f64,
        invert: bool,
    },
    /// A closed outline drawn anchor by anchor (straight edges or Bézier curves) or traced freehand (a lasso,
    /// smoothed into anchors): everything inside is selected ([`crate::path_mask`]). Feather 0..100 softens the
    /// edge over a band centred on the outline (up to [`crate::path_mask::PATH_FEATHER_MAX`] of the long edge),
    /// Grow −100..100 moves the edge out or in (up to [`crate::path_mask::PATH_GROW_MAX`]), Density 0..100 scales
    /// the selection (the sub-mask's opacity).
    Path {
        #[serde(deserialize_with = "capped::<{ crate::path_mask::MAX_PATH_NODES }, _, _>")]
        nodes: Vec<crate::PathNode>,
        #[serde(default)]
        feather: f64,
        #[serde(default, skip_serializing_if = "is_zero")]
        grow: f64,
        #[serde(default = "full_density")]
        density: f64,
    },
    /// Colour range: sampled OkLab colours with a refine amount 0..100.
    ColorRange {
        #[serde(deserialize_with = "capped::<MAX_COLOR_SAMPLES, _, _>")]
        samples: Vec<[f64; 3]>,
        refine: f64,
        /// Where each of `samples` was picked (normalized `[x0, y0, x1, y1]`; a click is a point,
        /// `x0 == x1`), one per sample: the photo shows a pin per picked place (an area dragged
        /// gives up to three samples, one pin), which can be moved or removed. Empty for samples
        /// picked before the pins existed (no pins then).
        #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "capped::<MAX_COLOR_SAMPLES, _, _>")]
        areas: Vec<[f64; 4]>,
    },
    /// Luminance range (0..1 bounds with feathered falloff 0..1).
    LuminanceRange {
        lo: f64,
        hi: f64,
        lo_feather: f64,
        hi_feather: f64,
    },
    DepthRange {
        lo: f64,
        hi: f64,
        feather: f64,
    },
    /// AI / automatic selections, evaluated by a segmenter.
    Subject,
    Sky,
    Background,
    /// One object picked by clicks (SAM 3 point prompts): `hint` holds the clicks that include,
    /// `exclude` the ones that exclude; `seg` the segmentation computed from them.
    Object {
        #[serde(deserialize_with = "capped::<MAX_PROMPT_POINTS, _, _>")]
        hint: Vec<Point>,
        #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "capped::<MAX_PROMPT_POINTS, _, _>")]
        exclude: Vec<Point>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seg: Option<crate::SegMask>,
        /// Zoomed-in passes over parts of the image (higher resolution than `seg`), used
        /// inside their rectangles.
        #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "crate::segmask::de_detail")]
        detail: Vec<crate::SegMask>,
        /// Edge −100..100: below 0 harder (a steeper transition), above 0 softer (feathered).
        #[serde(default, skip_serializing_if = "is_zero")]
        edge: f64,
    },
    /// Everything a description names ("sky", "the red car": SAM 3 concept prompts); `seg` is
    /// the segmentation computed for it.
    Prompt {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seg: Option<crate::SegMask>,
        #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "crate::segmask::de_detail")]
        detail: Vec<crate::SegMask>,
        /// Edge −100..100, as for `Object`.
        #[serde(default, skip_serializing_if = "is_zero")]
        edge: f64,
    },
    People {
        person: u32,
        #[serde(deserialize_with = "capped::<MAX_PEOPLE_PARTS, _, _>")]
        parts: Vec<String>,
        /// Who it is about by name or role ("Sam", the Bride of this shoot), resolved on each
        /// photo when the mask is computed; `None`: by `person` (position).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        who: Option<crate::recipe::Who>,
        /// The selection the people models computed on this photo (`None`: not computed, or no
        /// models installed: the pipeline's heuristic).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seg: Option<crate::SegMask>,
    },
    Landscape {
        class: String,
    },
    /// A remembered object ("Wedding dress"), taught by example (`concepts.*`) and found again on
    /// each photo; `seg` what was found here (`None`: not yet, or not found: nothing selected).
    Concept {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seg: Option<crate::SegMask>,
    },
}

/// How far from the photo a mask's gradient points may lie (normalized coordinates: 0..1 is the photo): a gradient
/// anchored sixteen photo-lengths away still means what it says on any frame, and a larger number only makes the
/// per-pixel arithmetic overflow ([`MaskShape::keep_in_range`]).
pub const MASK_POINT_LIMIT: f64 = 16.0;
/// The largest radius of a radial gradient (a fraction of the long edge): from any point within [`MASK_POINT_LIMIT`] a
/// circle this wide covers every frame.
pub const MASK_RADIUS_LIMIT: f64 = 64.0;
/// The largest value of a colour-range sample's OkLab components (either sign): HDR lightness reaches about 4.
pub const MASK_SAMPLE_LIMIT: f64 = 4.0;

impl MaskShape {
    /// The shape's numbers held to the ranges the renderer uses them in, so a hand-written value (`lo: 1e300`) cannot
    /// reach per-pixel arithmetic as infinity and turn the mask's alpha to NaN: gradient points within
    /// [`MASK_POINT_LIMIT`] of the photo, radii `0..=`[`MASK_RADIUS_LIMIT`], the rotation within a turn (the same
    /// orientation), Feather 0..100, a luminance or depth bound 0..1 with a falloff 0..1, a colour range's Refine
    /// 0..100 and its samples within [`MASK_SAMPLE_LIMIT`]; a brush stroke's own values ([`BrushStroke::keep_in_range`]).
    /// A number that is not finite is the neutral one (a bound 0, or 1 for an upper bound; the falloff 0.1 of the
    /// Smoothness slider's default).
    pub fn keep_in_range(&mut self) {
        let point = |p: &mut Point| {
            p.x = clamp_finite(p.x, -MASK_POINT_LIMIT, MASK_POINT_LIMIT, 0.0);
            p.y = clamp_finite(p.y, -MASK_POINT_LIMIT, MASK_POINT_LIMIT, 0.0);
        };
        match self {
            MaskShape::Brush { strokes } => strokes.iter_mut().for_each(BrushStroke::keep_in_range),
            MaskShape::Linear { start, end } => {
                point(start);
                point(end);
            }
            MaskShape::Radial { center, rx, ry, angle, feather, .. } => {
                point(center);
                for r in [rx, ry] {
                    *r = clamp_finite(*r, 0.0, MASK_RADIUS_LIMIT, 0.0);
                }
                *angle = if angle.is_finite() { *angle % 360.0 } else { 0.0 };
                *feather = clamp_finite(*feather, 0.0, 100.0, 0.0);
            }
            MaskShape::Path { nodes, feather, grow, density } => {
                for n in nodes.iter_mut() {
                    point(&mut n.at);
                    // a handle reaches at most as far as a point may lie from the photo
                    for h in [&mut n.h_in, &mut n.h_out] {
                        h.x = clamp_finite(h.x, -2.0 * MASK_POINT_LIMIT, 2.0 * MASK_POINT_LIMIT, 0.0);
                        h.y = clamp_finite(h.y, -2.0 * MASK_POINT_LIMIT, 2.0 * MASK_POINT_LIMIT, 0.0);
                    }
                }
                *feather = clamp_finite(*feather, 0.0, 100.0, 0.0);
                *grow = clamp_finite(*grow, -100.0, 100.0, 0.0);
                *density = clamp_finite(*density, 0.0, 100.0, 100.0);
            }
            MaskShape::ColorRange { samples, refine, areas } => {
                *refine = clamp_finite(*refine, 0.0, 100.0, 0.0);
                for v in samples.iter_mut().flatten() {
                    *v = clamp_finite(*v, -MASK_SAMPLE_LIMIT, MASK_SAMPLE_LIMIT, 0.0);
                }
                // (-1 is "no pin": the place of a sample picked before pins existed)
                for v in areas.iter_mut().flatten() {
                    *v = clamp_finite(*v, -MASK_POINT_LIMIT, MASK_POINT_LIMIT, UNKNOWN_COLOR_AREA[0]);
                }
            }
            MaskShape::LuminanceRange { lo, hi, lo_feather, hi_feather } => {
                *lo = clamp_finite(*lo, 0.0, 1.0, 0.0);
                *hi = clamp_finite(*hi, 0.0, 1.0, 1.0);
                for f in [lo_feather, hi_feather] {
                    *f = clamp_finite(*f, 0.0, 1.0, 0.1);
                }
            }
            MaskShape::DepthRange { lo, hi, feather } => {
                *lo = clamp_finite(*lo, 0.0, 1.0, 0.0);
                *hi = clamp_finite(*hi, 0.0, 1.0, 1.0);
                *feather = clamp_finite(*feather, 0.0, 1.0, 0.1);
            }
            MaskShape::Subject
            | MaskShape::Sky
            | MaskShape::Background
            | MaskShape::Object { .. }
            | MaskShape::Prompt { .. }
            | MaskShape::People { .. }
            | MaskShape::Landscape { .. }
            | MaskShape::Concept { .. } => {}
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MaskComponent {
    /// A name given in the Masking panel (Rename); `None` shows the shape's kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// A gradient placed relative to a selection's box ("from the bottom of the couple"): the
    /// recipe, resolved into `shape` on each photo when its AI masks are computed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<crate::recipe::Anchor>,
    #[serde(default)]
    pub op: MaskOp,
    #[serde(default)]
    pub invert: bool,
    pub shape: MaskShape,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Mask {
    pub id: u32,
    pub name: String,
    pub visible: bool,
    pub invert: bool,
    #[serde(deserialize_with = "capped::<MAX_MASK_COMPONENTS, _, _>")]
    pub components: Vec<MaskComponent>,
    pub adjust: LocalAdjustments,
    /// Refine Edges 0..100: the mask's edges snap to the photo's (guided filter).
    #[serde(skip_serializing_if = "is_zero")]
    pub refine: f64,
    /// Feather 0..100: the whole mask's edges soften (a Gaussian blur of up to 2 % of the long edge,
    /// so previews and exports match).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub feather: f64,
    /// The local Curve: point curves applied inside the mask, after the photo's Tone Curve. Not written while it has
    /// no points, so masks without one keep their JSON (and every cached preview its `hash64`).
    #[serde(skip_serializing_if = "PointCurves::is_empty")]
    pub curve: PointCurves,
    /// The local Point Color: up to [`MAX_POINT_COLORS`] samples, applied inside the mask after the
    /// photo's colour tools, weighted by the mask. Not written while empty.
    #[serde(skip_serializing_if = "Vec::is_empty", deserialize_with = "capped::<MAX_POINT_COLORS, _, _>")]
    pub point_colors: Vec<PointColor>,
    /// The local Color Mixer: the global mixer's 8 bands, applied inside the mask after the photo's
    /// colour tools and before the mask's Point Color, weighted by the mask. Not written while neutral.
    #[serde(skip_serializing_if = "Mixer::is_neutral")]
    pub mixer: Mixer,
    /// Where its coordinates (gradients, brush strokes, Object clicks and AI selections) live:
    /// `true`, on the photo as shot (user orientation, before lens corrections, Upright and
    /// Transform), so the mask stays on the same content whatever those do; `false`, a mask from
    /// before that, on the corrected frame. Read as `false` when absent; [`Mask::default`] (every
    /// new mask) is `true`, and the next edit moves an old one there (`lcc_pipeline::mask_space`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub on_photo: bool,
    /// The preset that added it (applying that preset again refreshes it instead of adding a copy).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    /// The linked group it belongs to: the copies of one mask applied to several photos in one go
    /// (Auto Sync, a preset on a selection, Paste, Sync Settings, Paste from Previous) share it.
    /// With Auto Sync on, an edit of one of them goes to its copies on the other selected photos
    /// ([`crate::recipe::sync_masks`]); a copy on a photo that isn't selected, or any edit with Auto
    /// Sync off, stays as it is. Empty: not linked (every mask from before links existed).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub link: String,
}

fn full_density() -> f64 {
    100.0
}

fn is_zero(v: &f64) -> bool {
    *v == 0.0
}

fn is_false(v: &bool) -> bool {
    !*v
}

impl Default for Mask {
    fn default() -> Self {
        Self {
            id: 0,
            name: "Mask 1".into(),
            visible: true,
            invert: false,
            components: Vec::new(),
            adjust: LocalAdjustments::default(),
            refine: 0.0,
            feather: 0.0,
            curve: PointCurves::default(),
            point_colors: Vec::new(),
            mixer: Mixer::default(),
            on_photo: true,
            preset: None,
            link: String::new(),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Heal / remove / red eye

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpotMode {
    #[default]
    Remove,
    Heal,
    Clone,
    /// Content-aware: the spot is rebuilt from patches of its surroundings (no single source).
    Fill,
    /// Even out (flat-field): the spot keeps its own pixels and is lifted by the smooth gain that brings its tone to
    /// its surroundings' (divides by the estimated transmission of a sensor dust shadow). No source.
    Flat,
    /// Generative: the spot is filled by a cloud image model the user chose (their own API key),
    /// stored as a patch of the photo's own pixels ([`GenFill`]). Until it is generated (or when
    /// it was moved since, or its patch file is missing) it changes nothing: it only marks the area.
    Generate,
    /// Cable remover: a thin line (wire, cord) rebuilt from both sides with the photo's own grain (`lcc-cable`); the
    /// spot's dabs follow the cable. No source.
    Cable,
}

/// A generative fill: which patches a [`SpotMode::Generate`] spot shows. The pixels are never in the
/// settings (or XMP): they are files in the library's `genfill` folder, named by the photo and `id`
/// (`docs/generative-fill.md`); these settings only refer to them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GenFill {
    /// Id of this generation (16 hex digits): its variations are the files `<id>-<n>.lcpatch`.
    pub id: String,
    /// How many variations were generated, and which one (0-based) the spot shows.
    pub variants: u32,
    pub variant: u32,
    /// The provider that made them (`openai`, `stability`, …) and the prompt, if any.
    pub provider: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub prompt: String,
    /// [`Spot::stroke_key`] of the stroke they were made for: once the spot is moved or resized the
    /// patch no longer fits and the spot renders as a content-aware fill until generated again.
    pub stroke: u64,
    /// Generation resolution relative to the photo's own pixels: 1 = native, below 1 = upscaled
    /// (a softer patch; the panel says so).
    pub scale: f64,
    /// The stroke these results were made for, so a spot moved or resized since can be put back where its fill
    /// fits ([`Spot::put_back`]). `None` in fills made before it was kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub made_for: Option<GenStroke>,
    /// The spot's earlier generations, in the order they were made (each a paid result: kept, and offered with
    /// the variations). Never nested: their own `earlier` is empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub earlier: Vec<GenFill>,
    /// Where this generation sits among `earlier` (how many of them come before it).
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub place: u32,
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

/// A stroke a generative fill was made for: its points and size (see [`Spot`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GenStroke {
    pub points: Vec<Point>,
    pub size: f64,
}

impl GenStroke {
    /// [`Spot::stroke_key`] of a spot with this stroke.
    pub fn key(&self) -> u64 {
        stroke_key(&self.points, self.size)
    }
}

/// See [`Spot::stroke_key`].
fn stroke_key(points: &[Point], size: f64) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |v: f64| {
        for b in v.to_bits().to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    for p in points {
        eat(p.x);
        eat(p.y);
    }
    eat(size);
    h
}

/// Most generations a spot keeps (the oldest beyond are dropped from the spot; their files stay in the library and
/// can be restored from there).
pub const MAX_GENERATIONS: usize = 32;

impl GenFill {
    /// This spot's generations in the order they were made, this one among them (each without its `earlier`).
    pub fn generations(&self) -> Vec<GenFill> {
        let one = |g: &GenFill| GenFill { earlier: Vec::new(), place: 0, ..g.clone() };
        let place = (self.place as usize).min(self.earlier.len());
        let mut all: Vec<GenFill> = self.earlier.iter().take(place).map(one).collect();
        all.push(one(self));
        all.extend(self.earlier.iter().skip(place).map(one));
        all
    }

    /// `generations` with generation `index` shown (its variation `variant`), the others kept as earlier ones.
    fn from_generations(mut all: Vec<GenFill>, index: usize, variant: u32) -> Option<GenFill> {
        if index >= all.len() {
            return None;
        }
        let mut cur = all.remove(index);
        cur.variant = variant.min(cur.variants.saturating_sub(1));
        cur.place = index as u32;
        cur.earlier = all;
        Some(cur)
    }

    /// Every result of every generation: how many, and which one (0-based) is shown.
    pub fn results(&self) -> (u32, u32) {
        let place = (self.place as usize).min(self.earlier.len());
        let before: u32 = self.earlier.iter().take(place).map(|g| g.variants.max(1)).fold(0, u32::saturating_add);
        let after: u32 = self.earlier.iter().skip(place).map(|g| g.variants.max(1)).fold(0, u32::saturating_add);
        let total = before.saturating_add(self.variants.max(1)).saturating_add(after);
        (total, before.saturating_add(self.variant.min(self.variants.max(1) - 1)))
    }

    /// Show result `k` of [`GenFill::results`] (any generation's variation); `false` when there is no such result.
    pub fn choose(&mut self, k: u32) -> bool {
        let all = self.generations();
        let mut at = 0u32;
        for (i, g) in all.iter().enumerate() {
            let n = g.variants.max(1);
            if k < at.saturating_add(n) {
                let v = k - at;
                return match GenFill::from_generations(all, i, v) {
                    Some(g) => {
                        *self = g;
                        true
                    }
                    None => false,
                };
            }
            at = at.saturating_add(n);
        }
        false
    }

    /// `next`, made after this generation, with this one and its earlier ones kept as earlier generations (at
    /// most [`MAX_GENERATIONS`] in all).
    pub fn followed_by(&self, mut next: GenFill) -> GenFill {
        let mut all = self.generations();
        all.extend(next.generations().into_iter().skip(1));
        let drop = (all.len() + 1).saturating_sub(MAX_GENERATIONS);
        all.drain(..drop.min(all.len()));
        next.place = all.len() as u32;
        next.earlier = all;
        next
    }

    /// The name of the patch file of variation `variant` (without the folder).
    pub fn file_name(&self, variant: u32) -> String {
        format!("{}-{variant}.lcpatch", self.id)
    }

    /// Whether `id` is a generation id this build writes (16 lower-case hex digits): anything else
    /// is never turned into a file name.
    pub fn valid_id(id: &str) -> bool {
        id.len() == 16 && id.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Spot {
    pub mode: SpotMode,
    /// Target: a single point (circle spot) or a brushed path. Normalized coords.
    #[serde(deserialize_with = "capped::<MAX_SPOT_POINTS, _, _>")]
    pub points: Vec<Point>,
    /// Radius as a fraction of the long edge.
    pub size: f64,
    pub feather: f64,
    pub opacity: f64,
    /// Source offset (normalized) from the target; None = auto (content-aware remove).
    pub source_offset: Option<Point>,
    /// The generated patches of a [`SpotMode::Generate`] spot (none until generated).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generated: Option<GenFill>,
    /// Added by an automatic finder (Remove Dust), not drawn by hand; `None` once the user moves or resizes it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto: Option<AutoSpot>,
    /// The area Remove works on, chosen with Remove's own selection tools (brush, Subject, Sky, …, colour key). It is
    /// never a mask: it is not in the mask list and mask sync, copy and paste never see it. `points` hold its fill
    /// strokes (compiled from it), so the pipeline reads one thing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection: Option<crate::remove_selection::RemoveSelection>,
}

impl Default for Spot {
    fn default() -> Self {
        Self {
            mode: SpotMode::Remove,
            points: Vec::new(),
            size: 0.02,
            feather: 50.0,
            opacity: 100.0,
            source_offset: None,
            generated: None,
            auto: None,
            selection: None,
        }
    }
}

impl Spot {
    /// A stable fingerprint of the stroke (points and size; FNV-1a over their bits, the same in
    /// every build): a generated patch is shown only while the stroke is the one it was made for.
    pub fn stroke_key(&self) -> u64 {
        stroke_key(&self.points, self.size)
    }

    /// The generated patch this spot shows: its [`GenFill`] while it fits the stroke.
    pub fn shown_gen(&self) -> Option<&GenFill> {
        self.generated.as_ref().filter(|g| self.mode == SpotMode::Generate && g.stroke == self.stroke_key() && GenFill::valid_id(&g.id))
    }

    /// Put a spot that was moved or resized since its fill was generated back on the stroke the fill was made for,
    /// so it shows again. `false` when it already fits or the stroke isn't known.
    pub fn put_back(&mut self) -> bool {
        let Some(g) = &self.generated else { return false };
        if g.stroke == self.stroke_key() {
            return false;
        }
        let Some(at) = g.made_for.clone() else { return false };
        let (points, size) = (std::mem::replace(&mut self.points, at.points), self.size);
        self.size = at.size;
        if self.generated.as_ref().is_some_and(|g| g.stroke == self.stroke_key()) {
            return true;
        }
        // (a stroke that doesn't hash to its key: leave the spot as it was)
        (self.points, self.size) = (points, size);
        false
    }

    /// Move the spot's points with `f` (a change of coordinates, e.g. to follow a change of geometry), its
    /// generated fills' strokes with them: a fill that showed keeps showing.
    pub fn map_points(&mut self, f: impl Fn(Point) -> Point) {
        let fitted = self.generated.as_ref().is_some_and(|g| g.stroke == self.stroke_key());
        self.points.iter_mut().for_each(|p| *p = f(*p));
        let key = self.stroke_key();
        if let Some(g) = &mut self.generated {
            let remap = |g: &mut GenFill| {
                if let Some(at) = &mut g.made_for {
                    at.points.iter_mut().for_each(|p| *p = f(*p));
                    g.stroke = at.key();
                }
            };
            g.earlier.iter_mut().for_each(remap);
            remap(g);
            if fitted {
                g.stroke = key;
            }
        }
    }
}

/// What added a spot automatically.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AutoSpotKind {
    /// Sensor dust.
    Dust,
    /// Dust, a hair or a scratch on scanned film (Find Film Dust and Hair).
    FilmDust,
}

/// A spot an automatic finder added: what it is and how sure it was.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoSpot {
    pub kind: AutoSpotKind,
    /// The camera body's dust map has it (seen in several photos), rather than this photo alone.
    #[serde(default)]
    pub confirmed: bool,
    /// 0..1.
    #[serde(default)]
    pub confidence: f32,
}

/// A red eye / pet eye correction: the user's ellipse (centre normalized, radii as fractions of
/// the long edge); the pupil inside it is found automatically.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct RedEye {
    pub center: Point,
    pub rx: f64,
    pub ry: f64,
    /// 0..100 (50 = the detected pupil).
    pub pupil_size: f64,
    /// 0..100.
    pub darken: f64,
    pub pet: bool,
    /// Pet eye catchlight: offset of its centre from the pupil centre, in pupil radii.
    #[serde(default)]
    pub catchlight: Option<Point>,
}

impl Default for RedEye {
    fn default() -> Self {
        Self { center: Point::new(0.5, 0.5), rx: 0.02, ry: 0.015, pupil_size: 50.0, darken: 50.0, pet: false, catchlight: None }
    }
}

/// Lens Blur: a shallow depth of field added after the fact, from the photo's estimated depth
/// (`lcc_pipeline::lens_blur`). Distances are `0..100` (0 = nearest, 100 = farthest).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LensBlur {
    pub enabled: bool,
    /// Blur Amount, `0..100`: the largest blur, 100 ≈ 3 % of the photo's long edge.
    pub amount: f64,
    /// The middle of the sharp band, `0..100` (used when no [`Self::focus`] is picked).
    pub focal_distance: f64,
    /// How deep the sharp band is, `0..100`.
    pub focal_range: f64,
    /// The focus picker: a point of the uncropped, oriented photo (normalized) whose distance is
    /// kept sharp; it overrides [`Self::focal_distance`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus: Option<Point>,
    /// The focus picker's area: half its side in normalized units (0 = a point); the distance
    /// kept sharp is the area's median.
    pub focus_size: f64,
    /// The shape of the out-of-focus highlights.
    pub bokeh: BokehShape,
    /// Boost, `0..100`: how much brighter the out-of-focus highlights get before they are spread
    /// into bokeh discs. Omitted while 0, so settings without it keep their JSON (and hash).
    #[serde(skip_serializing_if = "is_zero")]
    pub boost: f64,
    /// Brush Refinement, Focus brush: strokes painted in focus whatever the depth says (their
    /// strength: how far; erase strokes take it back). Omitted while empty. Ported from upstream
    /// PR #2661.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub focus_strokes: Vec<BrushStroke>,
    /// Brush Refinement, Blur brush: strokes painted out of focus, over the depth and the Focus
    /// brush. Omitted while empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blur_strokes: Vec<BrushStroke>,
}

impl Default for LensBlur {
    fn default() -> Self {
        Self {
            enabled: false,
            amount: 50.0,
            focal_distance: 0.0,
            focal_range: 20.0,
            focus: None,
            focus_size: 0.0,
            bokeh: BokehShape::Circle,
            boost: 0.0,
            focus_strokes: Vec::new(),
            blur_strokes: Vec::new(),
        }
    }
}

impl LensBlur {
    /// Whether Lens Blur changes the photo.
    pub fn active(&self) -> bool {
        self.enabled && self.amount.is_finite() && self.amount > 0.0
    }
}

/// The aperture shape Lens Blur imitates (the look of out-of-focus highlights).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BokehShape {
    /// A round aperture.
    #[default]
    Circle,
    /// Five aperture blades.
    Pentagon,
    /// Six aperture blades.
    Hexagon,
    /// A mirror lens's ring.
    Ring,
}

impl BokehShape {
    pub const ALL: [BokehShape; 4] = [BokehShape::Circle, BokehShape::Pentagon, BokehShape::Hexagon, BokehShape::Ring];
    /// `circle`, `pentagon` (or `5`), `hexagon` (or `6`), `ring` (case-insensitive).
    pub fn parse(name: &str) -> Option<BokehShape> {
        match name.to_ascii_lowercase().as_str() {
            "circle" | "round" => Some(BokehShape::Circle),
            "pentagon" | "5" | "5-blade" => Some(BokehShape::Pentagon),
            "hexagon" | "6" | "6-blade" => Some(BokehShape::Hexagon),
            "ring" | "mirror" => Some(BokehShape::Ring),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            BokehShape::Circle => "circle",
            BokehShape::Pentagon => "pentagon",
            BokehShape::Hexagon => "hexagon",
            BokehShape::Ring => "ring",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            BokehShape::Circle => "Circle",
            BokehShape::Pentagon => "5 Blades",
            BokehShape::Hexagon => "6 Blades",
            BokehShape::Ring => "Ring",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Enhance {
    pub denoise: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub denoise_on: Option<bool>,
    pub raw_details: bool,
    pub super_resolution: bool,
}

impl Enhance {
    pub fn denoise_enabled(&self) -> bool {
        self.denoise_on.unwrap_or(self.denoise > 0.0)
    }
}

/// Which skin Smooth Skin works on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SkinArea {
    /// The face's skin (never the eyes, brows, lips or facial hair).
    #[default]
    Face,
    /// Shoulders, arms, back, hands: skin that is not the face.
    Body,
    Both,
}

impl SkinArea {
    /// `face`, `body` or `both` (case-insensitive).
    pub fn parse(name: &str) -> Option<SkinArea> {
        match name.to_ascii_lowercase().as_str() {
            "face" | "face skin" => Some(SkinArea::Face),
            "body" | "body skin" => Some(SkinArea::Body),
            "both" | "all" | "face and body" => Some(SkinArea::Both),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            SkinArea::Face => "face",
            SkinArea::Body => "body",
            SkinArea::Both => "both",
        }
    }
}

/// Smooth Skin: frequency separation on the scene-linear image inside the skin the models found
/// ([`SkinAnalysis`]). Its bands are measured in each face's eye distance, so a preview and an
/// export look alike. All zero is off.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkinSmoothing {
    /// 0..100: softens the middle band (uneven texture, small bumps), keeping edges.
    pub amount: f64,
    /// −100..100: the fine band (pores). 0 keeps it as it is; below softens it, above brings it out.
    pub texture: f64,
    /// 0..100: evens out blotches of tone and colour (the low band).
    pub even_tone: f64,
    /// 0..100: reduces patches redder than the skin around them.
    pub redness: f64,
    /// 0..100: tones down shine (hot spots brighter than the skin around them) towards that skin.
    pub shine: f64,
    pub area: SkinArea,
    /// 0: everyone; n: the n-th person from the left (by their face), as People masks count.
    pub person: u32,
}

impl Default for SkinSmoothing {
    fn default() -> Self {
        Self { amount: 0.0, texture: 0.0, even_tone: 0.0, redness: 0.0, shine: 0.0, area: SkinArea::Face, person: 0 }
    }
}

impl SkinSmoothing {
    /// Most people Smooth Skin tells apart (Person 1 to 4, as the People mask offers).
    pub const MAX_PERSON: u32 = 4;
    /// The subtle starting point Smooth Skin is switched on with.
    pub const SUBTLE: SkinSmoothing =
        SkinSmoothing { amount: 35.0, texture: 0.0, even_tone: 25.0, redness: 20.0, shine: 0.0, area: SkinArea::Face, person: 0 };

    pub fn is_default(&self) -> bool {
        *self == SkinSmoothing::default()
    }

    /// Whether it changes anything (some slider away from zero).
    pub fn active(&self) -> bool {
        let on = |v: f64| v.is_finite() && v != 0.0;
        on(self.amount) || on(self.texture) || on(self.even_tone) || on(self.redness) || on(self.shine)
    }
}

/// A face Smooth Skin measures its bands by: its centre (normalized, of the uncropped, upright
/// photo) and the distance between its eyes (a fraction of the photo's long edge).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SkinFace {
    pub x: f64,
    pub y: f64,
    pub eyes: f64,
}

/// Most faces a stored analysis keeps (a hostile document can't make rendering explode).
pub const MAX_SKIN_FACES: usize = 64;

/// The coordinates a stored analysis (the skin, faces and parts the models found) is in. The models are given the photo
/// as AI masks are (the oriented photo, without its flips, lens or perspective correction, Upright or Transform:
/// `Session::segment_key`), so what they find is on the photo and every later flip or correction moves the render under
/// it, as it does under a mask ([`Mask::on_photo`](crate::Mask)).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AnalysisFrame {
    /// Found on the developed render, with whatever flips and corrections the photo had then (the first versions kept
    /// nothing about them, so which they were is not known): never applied, found again.
    #[default]
    Render,
    /// Found on the oriented photo before any flip or correction; coordinates as the stored masks' are.
    Photo,
}

/// What the models found for Smooth Skin on one photo: its skin (for [`SkinArea`] `area` and
/// `person`, with the photo turned to `orientation`) and its faces. Recomputed when any of
/// those changes; rendering never needs the models.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SkinAnalysis {
    pub area: SkinArea,
    pub person: u32,
    pub orientation: Orientation,
    /// The coordinates `seg` and `faces` are in (stored data without the field is [`AnalysisFrame::Render`]).
    #[serde(default, deserialize_with = "lenient")]
    pub frame: AnalysisFrame,
    pub seg: crate::SegMask,
    #[serde(default, deserialize_with = "de_skin_faces")]
    pub faces: Vec<SkinFace>,
}

impl SkinAnalysis {
    /// Whether it was made for these settings on a photo turned to `orientation`, in the coordinates the renderer reads
    /// ([`AnalysisFrame::Photo`]: an older analysis is found again, never applied).
    pub fn is_for(&self, s: &SkinSmoothing, orientation: Orientation) -> bool {
        self.frame == AnalysisFrame::Photo && self.area == s.area && self.person == s.person && self.orientation == orientation
    }
}

/// A value that doesn't read (damaged, or from a newer version) is its default: it costs that
/// value, never the photo's other settings.
pub(crate) fn lenient<'de, D: serde::Deserializer<'de>, T: Default + serde::de::DeserializeOwned>(d: D) -> Result<T, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(v).unwrap_or_default())
}

/// Keep at most [`MAX_SKIN_FACES`] faces (the rest are skipped unread).
fn de_skin_faces<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<SkinFace>, D::Error> {
    struct Capped;
    impl<'de> serde::de::Visitor<'de> for Capped {
        type Value = Vec<SkinFace>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a list of faces")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<SkinFace>, A::Error> {
            let mut out = Vec::new();
            while out.len() < MAX_SKIN_FACES {
                match seq.next_element::<SkinFace>()? {
                    Some(f) => out.push(f),
                    None => return Ok(out),
                }
            }
            while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
            Ok(out)
        }
    }
    d.deserialize_seq(Capped)
}

/// HDR editing. When enabled, an HDR render ([`Hdr::peak`]) keeps highlights above SDR white (1.0)
/// up to `2^max_ev`; every SDR render (previews on SDR displays, 8/16-bit exports and a gain map's
/// base image) uses the SDR rendition ([`DevelopSettings::sdr_rendition`]): the same edit with the
/// `sdr_*` offsets applied.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hdr {
    pub enabled: bool,
    /// Headroom limit: stops above SDR white the HDR render may reach.
    pub max_ev: f64,
    /// SDR rendition offsets (−100..100): brightness (±1 EV), then added to the matching sliders.
    pub sdr_brightness: f64,
    pub sdr_contrast: f64,
    pub sdr_highlights: f64,
    pub sdr_shadows: f64,
    pub sdr_whites: f64,
    pub sdr_clarity: f64,
    /// SDR blend (−100..100, own design; see [`DevelopSettings::sdr_rendition`]): positive values fit more
    /// of the HDR highlight range into the SDR rendition (highlights and whites pulled down in proportion to
    /// the headroom limit), negative ones clip it harder (highlights and whites pushed up).
    pub sdr_blend: f64,
    /// Set only on an SDR rendition ([`DevelopSettings::sdr_rendition`]): the HDR edit's peak
    /// ([`Hdr::peak`]), whose highlights the SDR tone map rolls off into SDR white instead of
    /// clipping them (see `lcc_pipeline::tone::ToneMap::sdr_rolloff`). 1 (the default) = none.
    /// Never saved or read: settings files, presets and agents can't set it.
    #[serde(skip, default = "Hdr::no_rolloff")]
    pub rolloff_peak: f32,
}

impl Default for Hdr {
    fn default() -> Self {
        Self {
            enabled: false,
            max_ev: Hdr::DEFAULT_MAX_EV,
            sdr_brightness: 0.0,
            sdr_contrast: 0.0,
            sdr_highlights: 0.0,
            sdr_shadows: 0.0,
            sdr_whites: 0.0,
            sdr_clarity: 0.0,
            sdr_blend: 0.0,
            rolloff_peak: 1.0,
        }
    }
}

impl Hdr {
    /// New HDR edits start at Lightroom Classic's default headroom: it writes `crs:HDRMaxValue="+2.30"` on a
    /// photo whose HDR is switched on (read from its saved XMP, 7 Nov 2026), so an edit moved from LrC keeps its
    /// look. More headroom is the user's choice on the Headroom slider. Edits saved with HDR on keep their own
    /// value (an enabled `Hdr` is saved whole).
    pub const DEFAULT_MAX_EV: f64 = 2.3;
    /// The headroom V1 to V16 read for an edit with HDR on and no `max_ev`.
    pub const MAX_EV_BEFORE_V17: f64 = 3.0;
    /// The headroom the SDR blend's strength is measured against (the old default, so saved blends keep their effect).
    pub const BLEND_REF_EV: f64 = 3.0;
    pub const MAX_EV_LIMIT: f64 = 5.0;

    /// Whether these are the default HDR settings (HDR off, nothing changed).
    pub fn is_default(&self) -> bool {
        *self == Hdr::default()
    }

    fn no_rolloff() -> f32 {
        1.0
    }

    /// The HDR peak an SDR rendition rolls its highlights off from: 1 (none) unless this is the
    /// rendition of an HDR edit. Damaged values (non-finite, below 1) mean none; capped at the
    /// largest HDR peak.
    pub fn rolloff_peak(&self) -> f32 {
        if self.enabled || !self.rolloff_peak.is_finite() {
            return 1.0;
        }
        self.rolloff_peak.clamp(1.0, (Hdr::MAX_EV_LIMIT as f32).exp2())
    }

    /// Peak linear value of an HDR render relative to SDR white (1.0 when HDR is off). A non-finite headroom
    /// (a damaged file or argument) falls back to the default, so the peak is always finite and at least 1.
    pub fn peak(&self) -> f32 {
        if !self.enabled {
            return 1.0;
        }
        let ev = if self.max_ev.is_finite() { self.max_ev } else { Hdr::DEFAULT_MAX_EV };
        (ev.clamp(0.0, Hdr::MAX_EV_LIMIT) as f32).exp2()
    }
}

impl DevelopSettings {
    /// The fill of the crop's area past the photo that renders show: one is there, the crop may extend
    /// ([`Crop::extend`]) and its id is usable.
    pub fn shown_edge_fill(&self) -> Option<&EdgeFill> {
        self.edge_fill.as_ref().filter(|e| self.crop.extend && GenFill::valid_id(&e.fill.id))
    }

    /// The settings an SDR render uses: unchanged when HDR is off; otherwise HDR off and the
    /// SDR rendition offsets applied to exposure, contrast, highlights, shadows, whites, clarity,
    /// and [`Hdr::rolloff_peak`] set so the tone map compresses the HDR highlights into SDR.
    pub fn sdr_rendition(&self) -> std::borrow::Cow<'_, DevelopSettings> {
        if !self.hdr.enabled {
            return std::borrow::Cow::Borrowed(self);
        }
        let h = self.hdr;
        let mut s = self.clone();
        s.hdr.rolloff_peak = h.peak();
        s.hdr.enabled = false;
        let add = |v: f64, d: f64| (v + d).clamp(-100.0, 100.0);
        s.light.exposure = (s.light.exposure + h.sdr_brightness / 100.0).clamp(-5.0, 5.0);
        s.light.contrast = add(s.light.contrast, h.sdr_contrast);
        s.light.highlights = add(s.light.highlights, h.sdr_highlights);
        s.light.shadows = add(s.light.shadows, h.sdr_shadows);
        s.light.whites = add(s.light.whites, h.sdr_whites);
        s.effects.clarity = add(s.effects.clarity, h.sdr_clarity);
        // SDR blend: scaled by the headroom (stops, relative to the default limit) so a larger HDR range
        // takes a stronger compression; damaged values contribute nothing
        let blend = clamp_finite(h.sdr_blend, -100.0, 100.0, 0.0);
        let ev = clamp_finite(h.max_ev, 0.0, Hdr::MAX_EV_LIMIT, Hdr::DEFAULT_MAX_EV);
        let k = blend * (ev / Hdr::BLEND_REF_EV).min(1.5);
        s.light.highlights = add(s.light.highlights, -0.6 * k);
        s.light.whites = add(s.light.whites, -0.3 * k);
        std::borrow::Cow::Owned(s)
    }
}
