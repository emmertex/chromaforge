//! Video grading: one clip's [`DevelopSettings`] applied to each decoded frame.
//!
//! Frames take the display-referred input path that JPEG/TIFF photos use (linear-light
//! [`Rgb32f`], a non-raw [`SourceInfo`]): no raw stages, white balance as relative multipliers
//! around the as-shot look. Only global controls apply to the grade ([`video_settings`]); masks,
//! spots and noise reduction are dropped. Each frame is framed before the grade
//! ([`video_framing`]): the quarter turns (Rotate Left / Right), the crop and flips, the lens corrections (manual distortion, vignetting,
//! chromatic aberration, a lens profile) and the perspective (Upright, the Transform sliders),
//! all resolution-independent, so one setting fits every frame.
//!
//! Sources: own design (reuses [`crate::render`]).

use crate::{Quality, RenderRequest, SourceInfo};
use lcc_develop::{DevelopSettings, Process};
use lcc_raster::{Rgb32f, Rgba8};

/// The widest frame a draft (playback) grade renders.
pub const DRAFT_MAX_WIDTH: usize = 960;

/// What a clip does with one [`DevelopSettings`] field ([`VIDEO_FIELDS`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoUse {
    /// Graded on every frame ([`video_settings`]).
    Grade,
    /// Frames the clip ([`video_framing`]): crop, lens corrections, perspective.
    Framing,
    /// Both: the section on/off switches apply to the grade and to the framing.
    Switches,
    /// Photo-only: dropped for video.
    Dropped,
}

impl VideoUse {
    /// [`video_settings`] keeps the field.
    pub const fn in_grade(self) -> bool {
        matches!(self, VideoUse::Grade | VideoUse::Switches)
    }
    /// [`video_framing`] keeps the field.
    pub const fn in_framing(self) -> bool {
        matches!(self, VideoUse::Framing | VideoUse::Switches)
    }
}

/// One row of [`VIDEO_FIELDS`].
#[derive(Clone, Copy, Debug)]
pub struct VideoField {
    /// The [`DevelopSettings`] field.
    pub field: &'static str,
    pub video: VideoUse,
    /// The Edit-panel section ids and develop-control id families (the part of a control id before
    /// its first `.`) that edit the field, for [`video_takes_panel`].
    pub panels: &'static [&'static str],
}

/// The one table of what video does with `DevelopSettings`: [`video_settings`], [`video_framing`]
/// and [`video_develop`] are generated from it, and the Edit panel's greying
/// ([`video_takes_panel`]) reads it, so the three cannot disagree. The macro also destructures
/// `DevelopSettings` without `..`: a new field has no decision until it gets a row here, and the
/// crate does not compile until it does (the default for an unlisted field would be a silent drop).
macro_rules! video_fields {
    ($( $field:ident : $use:ident [$($panel:literal),*] ),* $(,)?) => {
        /// Every `DevelopSettings` field with its decision for video.
        pub const VIDEO_FIELDS: &[VideoField] = &[
            $( VideoField { field: stringify!($field), video: VideoUse::$use, panels: &[$($panel),*] }, )*
        ];

        /// `s` reduced to the fields `keep` selects, the rest at their defaults.
        #[allow(clippy::clone_on_copy)]
        fn video_subset(s: &DevelopSettings, keep: fn(VideoUse) -> bool) -> DevelopSettings {
            let mut out = DevelopSettings::default();
            $( if keep(VideoUse::$use) { out.$field = s.$field.clone(); } )*
            out
        }

        /// Compile-time exhaustiveness: names every field of `DevelopSettings`.
        #[allow(dead_code)]
        fn every_field_has_a_decision(s: &DevelopSettings) {
            let DevelopSettings { $( $field: _ ),* } = s;
        }
    };
}

video_fields! {
    version: Grade [],
    process: Grade [],
    profile: Grade ["profile"],
    treatment: Grade [],
    wb: Grade ["wb"],
    light: Grade ["light"],
    hdr: Dropped ["hdr"],
    curve: Grade ["curve"],
    color: Grade ["color"],
    mixer: Grade ["mixer"],
    point_colors: Dropped ["pointColor"],
    bw_mix: Grade ["bw"],
    grading: Grade ["grading"],
    primaries: Dropped ["primaries"],
    levels: Dropped ["levels"],
    tone_eq: Dropped ["toneEq"],
    hsl_curves: Dropped ["hsl"],
    effects: Dropped ["effects"],
    vignette: Dropped ["vignette"],
    glow: Dropped ["glow"],
    grain: Dropped ["grain"],
    detail: Dropped ["detail"],
    optics: Framing ["optics"],
    geometry: Framing ["geometry"],
    crop: Framing ["crop"],
    orientation: Framing [],
    masks: Dropped [],
    spots: Dropped [],
    red_eye: Dropped ["redEye"],
    lens_blur: Dropped ["lensBlur"],
    enhance: Dropped ["enhance"],
    calibration: Dropped ["calibration"],
    skin: Dropped ["skin"],
    skin_analysis: Dropped [],
    retouch: Dropped ["retouch"],
    retouch_analysis: Dropped [],
    sensor: Dropped ["sensor"],
    film_dust: Dropped ["filmDust"],
    disabled_sections: Switches [],
    plugin_filters: Dropped ["pluginFilters"],
    edge_fill: Dropped [],
}

/// Whether video takes the Edit-panel section or develop-control family `id` ([`VIDEO_FIELDS`]'s
/// `panels`): the panel greys out every other one for a clip. A control id counts by the part
/// before its first `.`.
pub fn video_takes_panel(id: &str) -> bool {
    let family = id.split('.').next().unwrap_or(id);
    VIDEO_FIELDS.iter().any(|f| f.video != VideoUse::Dropped && f.panels.contains(&family))
}

/// The controls video grades, everything else at its default ([`VIDEO_FIELDS`]): white balance
/// (relative), Light (exposure, contrast, highlights, shadows, whites, blacks), tone curve, colour
/// (vibrance, saturation, HSL), colour mixer and B&W mix, colour grading, profile and treatment.
/// Section on/off toggles are kept. Dropped: effects (texture, clarity, dehaze), vignette, grain,
/// detail (sharpening, noise reduction), masks, spots, red eye, lens blur, enhance,
/// point colour, calibration, HDR, and the beyond-Lightroom sections (Tone Equalizer, Levels,
/// Primaries, HSL curves, Glow, Smooth Skin, Retouch, film dust, plug-in filters, edge fill);
/// the orientation, crop, optics and geometry are framing ([`video_framing`]), not grade.
///
/// Video stays at most at process V16 (staging's latest): V17's Highlights / Shadows curve follows each picture's own histogram, which
/// would flicker from frame to frame, and its measured Exposure response is not a linear gain.
pub fn video_settings(s: &DevelopSettings) -> DevelopSettings {
    let mut out = video_subset(s, VideoUse::in_grade);
    if out.process.process() >= Process::V17 {
        out.process = Process::V16.version();
    }
    out
}

/// What a clip keeps of `s`: [`video_settings`] plus its framing ([`video_framing`]: quarter turns, crop, flips,
/// lens corrections, Upright and Transform).
/// Posters, thumbnails and the stored settings use it; frames are graded by `video_settings`
/// and framed by `video_framing` separately.
pub fn video_develop(s: &DevelopSettings) -> DevelopSettings {
    video_subset(s, |u| u.in_grade() || u.in_framing())
}

/// The part of `s` that frames a video clip: the quarter turns (Rotate Left / Right), the crop (with
/// its straighten angle and aspect), the flips, the lens corrections (Optics) and the perspective
/// (Upright's stored transform, the Transform sliders), with the section switches. Upright's
/// correction is analysed once (on the poster frame) and stored, so every frame takes the same one.
pub fn video_framing(s: &DevelopSettings) -> DevelopSettings {
    video_subset(s, VideoUse::in_framing)
}

/// Whether [`video_framing`] changes the frame at all (an unturned, full-frame, unflipped crop with
/// no lens correction and no perspective does not).
pub fn video_is_framed(s: &DevelopSettings) -> bool {
    let d = DevelopSettings::default();
    let f = video_framing(s);
    f.orientation != d.orientation
        || f.crop.geometry != d.crop.geometry
        || f.crop.flip_h
        || f.crop.flip_v
        || crate::geometry::Frame::new(64, 64, &f, false).warp.is_some()
}

/// Draw a decoded `frame` into a `w × h` output under the clip's [`video_framing`].
pub fn frame_video(frame: &Rgb32f, framing: &DevelopSettings, w: usize, h: usize) -> Rgb32f {
    crate::geometry::Frame::new(frame.width, frame.height, framing, true).sample(frame, w, h)
}

/// The source facts a video frame is graded against: display-referred, relative white balance.
pub fn video_source_info() -> SourceInfo {
    SourceInfo::default()
}

/// The render request for a `w × h` frame: [`Quality::Draft`] fits [`DRAFT_MAX_WIDTH`] (never
/// upscaling), [`Quality::Full`] keeps the frame's size.
pub fn grade_request(w: usize, h: usize, quality: Quality) -> RenderRequest {
    let (w, h) = (w.max(1), h.max(1));
    let (mw, mh) = match quality {
        Quality::Full => (w, h),
        Quality::Draft if w > DRAFT_MAX_WIDTH => {
            let mh = (h as u64 * DRAFT_MAX_WIDTH as u64).div_ceil(w as u64).max(1) as usize;
            (DRAFT_MAX_WIDTH, mh)
        }
        Quality::Draft => (w, h),
    };
    RenderRequest { quality, ..RenderRequest::fit(mw, mh) }
}

/// Grade one frame on the CPU: `settings` reduced to [`video_settings`], rendered sRGB 8-bit.
pub fn grade_frame(img: &Rgb32f, settings: &DevelopSettings, quality: Quality) -> Rgba8 {
    let s = video_settings(settings);
    crate::render(img, &video_source_info(), &s, &grade_request(img.width, img.height, quality)).image
}

/// [`grade_frame`] keeping float precision: the graded frame as *linear* Rec.709 / sRGB-primaries
/// RGB (0..1, [`crate::OutputDepth::F32Linear`]), the same type and convention as the input. For
/// export, where an 8-bit round trip would band 10-bit ProRes. `None` when the render produced no
/// float samples of the frame's size (never expected).
pub fn grade_frame_linear(img: &Rgb32f, settings: &DevelopSettings, quality: Quality) -> Option<Rgb32f> {
    let s = video_settings(settings);
    let req =
        RenderRequest { depth: crate::OutputDepth::F32Linear, space: crate::OutputSpace::Srgb, ..grade_request(img.width, img.height, quality) };
    let deep = crate::render(img, &video_source_info(), &s, &req).deep?;
    let crate::DeepSamples::F32(v) = deep.samples else { return None };
    let (chunks, _) = v.as_chunks::<3>();
    (chunks.len() == deep.width.checked_mul(deep.height)?).then(|| Rgb32f { width: deep.width, height: deep.height, data: chunks.to_vec() })
}

/// Lattice points per axis of a baked grade ([`GradeLut`]).
pub const LUT_SIZE: usize = 33;

/// A clip's grade baked into a 3D LUT for playback: the per-pixel global ops of
/// [`video_settings`] evaluated on a [`LUT_SIZE`]³ lattice and looked up with tetrahedral
/// interpolation. Highlights / Shadows are evaluated point-wise (their edge-aware base taken as
/// the pixel's own luminance, exact on flat areas), so a LUT grade approximates the real one
/// where those are used; texture, clarity and dehaze never enter the LUT path (they are stripped
/// for video). Use the real pipeline ([`grade_frame`]) on pause and export.
///
/// The lattice spans display-encoded (sRGB curve) values of the linear working-space input,
/// 0..1; brighter inputs clamp. Sources: own design; tetrahedral interpolation after
/// Kasson, Nin, Plouffe & Hafner, "Performing color space conversions with three-dimensional
/// linear interpolation" (J. Electronic Imaging, 1995).
#[derive(Clone, Debug, PartialEq)]
pub struct GradeLut {
    /// Display-encoded sRGB output (0..1) per lattice point, red fastest, then green, then blue.
    data: Vec<[f32; 3]>,
    /// The input shaper: linear 0..1 → lattice coordinate, sampled at [`SHAPER_SIZE`] points.
    shaper: Vec<f32>,
}

/// Entries of the [`GradeLut`] input shaper (linear → sRGB-curve lattice coordinate).
const SHAPER_SIZE: usize = 16384;

impl GradeLut {
    /// Bake `settings` (reduced to [`video_settings`]).
    pub fn bake(settings: &DevelopSettings) -> Result<GradeLut, String> {
        use lcc_color::transfer::srgb_to_linear;
        let n = LUT_SIZE;
        let v = video_settings(settings);
        let effective = v.effective();
        let req = RenderRequest::fit(n * n, n);
        let rendition = crate::settings_for(&effective, &req);
        let s: &DevelopSettings = &rendition;
        let at = |i: usize| srgb_to_linear(i as f32 / (n - 1) as f32);
        let lattice = Rgb32f::from_fn(n * n, n, |x, y| [at(x % n), at(x / n), at(y)]);
        let info = video_source_info();
        let plan = crate::plan(&lattice, &info, s, &req);
        if (plan.w, plan.h) != (n * n, n) {
            return Err(format!("grade LUT: lattice planned at {}×{}", plan.w, plan.h));
        }
        let mut lin = lattice;
        crate::lin_cpu(&mut lin, &info, &plan);
        let log_l = std::sync::Arc::new(lin.map(crate::local::log_lum));
        let prep = crate::Prepared::point_wise(std::sync::Arc::new(lin), log_l, plan.px_per_long, plan.mask_cap());
        // (a grading LUT for video: no plug-in filters)
        let none = crate::plugin_filters::Stack::empty();
        let mut warnings = Vec::new();
        let post = crate::finish::Post { stack: &none, frame: Default::default(), warnings: std::cell::RefCell::new(&mut warnings) };
        let out = crate::finish::finish(&prep, &plan.settings, &plan.frame, &info, crate::OutputSpace::Srgb, None, None, &post);
        if out.data.len() != n * n * n {
            return Err("grade LUT: unexpected output size".into());
        }
        let data = out.data.iter().map(|p| [p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0]).collect();
        let scale = (n - 1) as f32;
        let shaper = (0..SHAPER_SIZE).map(|i| lcc_color::transfer::linear_to_srgb(i as f32 / (SHAPER_SIZE - 1) as f32) * scale).collect();
        Ok(GradeLut { data, shaper })
    }

    /// The lattice: display-encoded sRGB output (0..1) per point, red fastest, then green, then
    /// blue ([`LUT_SIZE`]³ entries). For a GPU twin of [`GradeLut::lookup`], whose input
    /// coordinate is the sRGB curve of the clamped linear input times `LUT_SIZE - 1`.
    pub fn table(&self) -> &[[f32; 3]] {
        &self.data
    }

    /// Look up one linear working-space colour: display-encoded sRGB, 0..1. A finite input channel clamps into
    /// 0..1; a non-finite one (NaN, +inf, -inf) reads as 0, as in the GPU twin.
    pub fn lookup(&self, c: [f32; 3]) -> [f32; 3] {
        let n = LUT_SIZE;
        let top = (SHAPER_SIZE - 1) as f32;
        let mut i = [0usize; 3];
        let mut f = [0f32; 3];
        for k in 0..3 {
            let v = if c[k].is_finite() { c[k].clamp(0.0, 1.0) } else { 0.0 };
            let x = self.shaper.get((v * top + 0.5) as usize).copied().unwrap_or(0.0);
            let lo = (x.floor() as usize).min(n - 2);
            i[k] = lo;
            f[k] = x - lo as f32;
        }
        let get = |dr: usize, dg: usize, db: usize| -> [f32; 3] {
            self.data.get((i[0] + dr) + n * ((i[1] + dg) + n * (i[2] + db))).copied().unwrap_or([0.0; 3])
        };
        let (fr, fg, fb) = (f[0], f[1], f[2]);
        // the tetrahedron of the unit cube holding (fr, fg, fb): walk its vertices from 000 to 111
        let (a, b, c2, w) = if fr >= fg {
            if fg >= fb {
                (get(1, 0, 0), get(1, 1, 0), get(1, 1, 1), [1.0 - fr, fr - fg, fg - fb, fb])
            } else if fr >= fb {
                (get(1, 0, 0), get(1, 0, 1), get(1, 1, 1), [1.0 - fr, fr - fb, fb - fg, fg])
            } else {
                (get(0, 0, 1), get(1, 0, 1), get(1, 1, 1), [1.0 - fb, fb - fr, fr - fg, fg])
            }
        } else if fb >= fg {
            (get(0, 0, 1), get(0, 1, 1), get(1, 1, 1), [1.0 - fb, fb - fg, fg - fr, fr])
        } else if fb >= fr {
            (get(0, 1, 0), get(0, 1, 1), get(1, 1, 1), [1.0 - fg, fg - fb, fb - fr, fr])
        } else {
            (get(0, 1, 0), get(1, 1, 0), get(1, 1, 1), [1.0 - fg, fg - fr, fr - fb, fb])
        };
        let o = get(0, 0, 0);
        let mut out = [0f32; 3];
        for k in 0..3 {
            out[k] = w[0] * o[k] + w[1] * a[k] + w[2] * b[k] + w[3] * c2[k];
        }
        out
    }

    /// Grade a frame through the LUT at the size [`grade_request`] gives for `quality`.
    pub fn apply(&self, img: &Rgb32f, quality: Quality) -> Rgba8 {
        let req = grade_request(img.width, img.height, quality);
        let s = DevelopSettings::default();
        let plan = crate::plan(img, &video_source_info(), &s, &req);
        let small;
        let src = if (plan.w, plan.h) == (img.width, img.height) {
            img
        } else {
            small = plan.frame.sample(img, plan.w, plan.h);
            &small
        };
        src.map(|c| {
            let o = self.lookup(c);
            let q = |v: f32| (v * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
            [q(o[0]), q(o[1]), q(o[2]), 255]
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcc_develop::{Mask, Spot};

    fn frame() -> Rgb32f {
        lcc_scenes::demo_library()[0].render(320, 180)
    }

    fn allowed() -> DevelopSettings {
        let mut s = DevelopSettings::default();
        s.light.exposure = 0.4;
        s.light.contrast = 20.0;
        s.light.highlights = -30.0;
        s.light.shadows = 25.0;
        s.light.whites = 10.0;
        s.light.blacks = -5.0;
        s.wb.temp = 7200.0;
        s.wb.tint = 8.0;
        s.color.vibrance = 15.0;
        s.color.saturation = -10.0;
        s.curve.lights = 12.0;
        s.grading.shadows.hue = 220.0;
        s.grading.shadows.sat = 30.0;
        s
    }

    #[test]
    fn graded_frame_matches_photo_pipeline() {
        let img = frame();
        let s = allowed();
        // a photo under the process video is held to (V16)
        let mut p = s.clone();
        p.process = Process::V16.version();
        let photo = crate::render(&img, &SourceInfo::default(), &p, &RenderRequest::fit(320, 180)).image;
        assert_eq!(grade_frame(&img, &s, Quality::Full), photo);
    }

    #[test]
    fn disallowed_controls_are_stripped() {
        let mut s = allowed();
        s.effects.clarity = 50.0;
        s.effects.dehaze = 30.0;
        s.vignette.amount = -40.0;
        s.grain.amount = 50.0;
        s.detail.sharpen_amount = 100.0;
        s.crop.flip_h = true;
        s.masks.push(Mask::default());
        s.spots.push(Spot::default());
        let v = video_settings(&s);
        assert_eq!(v, video_settings(&allowed()));
        assert_eq!(v.light, allowed().light);
        assert!(v.masks.is_empty() && v.spots.is_empty());
        let img = frame();
        assert_eq!(grade_frame(&img, &s, Quality::Full), grade_frame(&img, &allowed(), Quality::Full));
    }

    /// `DevelopSettings::default()` with the one field `name` set to a non-default value.
    /// (A new field needs a sample here, and a row in [`VIDEO_FIELDS`], before the tests pass.)
    fn with_field(name: &str) -> DevelopSettings {
        use lcc_develop::{FilterStage, PointColor, RedEye, SkinAnalysis, Treatment};
        use lcc_geom::Orientation;
        /// The first control of the family, set to a value other than its default.
        fn bump(s: &mut DevelopSettings, family: &str) {
            let spec = lcc_develop::CONTROLS.iter().find(|c| c.id.split('.').next() == Some(family)).unwrap_or_else(|| panic!("no control {family}"));
            let v = if spec.max != spec.default { spec.max } else { spec.min };
            assert!(lcc_develop::controls::set(s, spec.id, v), "{}", spec.id);
        }
        let mut s = DevelopSettings::default();
        match name {
            "version" => s.version += 1,
            "process" => s.process = lcc_develop::ProcessVersion::legacy(),
            "profile" => s.profile.id = "lc.vivid".into(),
            "treatment" => s.treatment = Treatment::Bw,
            "wb" | "hdr" | "curve" | "color" | "mixer" | "grading" | "primaries" | "levels" | "effects" | "vignette" | "glow" | "grain"
            | "detail" | "optics" | "geometry" | "enhance" | "calibration" | "skin" | "retouch" | "sensor" | "light" => bump(&mut s, name),
            "tone_eq" => bump(&mut s, "toneEq"),
            "lens_blur" => bump(&mut s, "lensBlur"),
            "film_dust" => bump(&mut s, "filmDust"),
            "bw_mix" => bump(&mut s, "bw"),
            "crop" => s.crop.flip_h = true,
            "orientation" => s.orientation = Orientation::Rotate90,
            "point_colors" => s.point_colors.push(PointColor { hue_shift: 40.0, ..serde_json::from_str("{}").unwrap() }),
            "hsl_curves" => s.hsl_curves.hue.push(lcc_geom::Point::new(0.5, 0.6)),
            "masks" => s.masks.push(Mask::default()),
            "spots" => s.spots.push(Spot::default()),
            "red_eye" => s.red_eye.push(RedEye::default()),
            "skin_analysis" => {
                s.skin_analysis = Some(SkinAnalysis {
                    area: s.skin.area,
                    person: 0,
                    orientation: Orientation::Normal,
                    frame: lcc_develop::AnalysisFrame::Photo,
                    seg: lcc_develop::SegMask::from_logits(2, &[1.0; 4]),
                    faces: Vec::new(),
                })
            }
            "retouch_analysis" => {
                s.retouch_analysis = Some(lcc_develop::RetouchAnalysis {
                    orientation: Orientation::Normal,
                    frame: lcc_develop::AnalysisFrame::Photo,
                    masks: Vec::new(),
                })
            }
            "disabled_sections" => s.disabled_sections.push("light".into()),
            "plugin_filters" => {
                s.plugin_filters.push(lcc_develop::PluginFilter { uid: 1, plugin: "t.p".into(), stage: FilterStage::Source, ..Default::default() })
            }
            "edge_fill" => s.edge_fill = Some(lcc_develop::EdgeFill::default()),
            other => panic!("video test: no sample for DevelopSettings::{other}"),
        }
        assert_ne!(s, DevelopSettings::default(), "the sample for {name} must change the field");
        s
    }

    /// The contract of the module docs, spelled out apart from [`VIDEO_FIELDS`]: every field is
    /// either graded, framing, both (the switches) or dropped, and a field set alone shows up in
    /// exactly the stages that keep it. Deleting a field from the grade (or adding one to it) fails here.
    #[test]
    fn every_field_goes_where_the_contract_says() {
        const GRADED: &[&str] =
            &["version", "process", "profile", "treatment", "wb", "light", "curve", "color", "mixer", "bw_mix", "grading", "disabled_sections"];
        const FRAMING: &[&str] = &["orientation", "crop", "optics", "geometry", "disabled_sections"];
        let none = DevelopSettings::default();
        for f in VIDEO_FIELDS {
            let s = with_field(f.field);
            let (g, fr) = (GRADED.contains(&f.field), FRAMING.contains(&f.field));
            // (the grade caps the process, so a default photo is compared with its own capped grade)
            assert_eq!(video_settings(&s) != video_settings(&none), g, "{}: graded", f.field);
            assert_eq!(video_framing(&s) != none, fr, "{}: framing", f.field);
            assert_eq!(video_develop(&s) != video_develop(&none), g || fr, "{}: develop", f.field);
            // (and the table's own reading of it)
            assert_eq!((f.video.in_grade(), f.video.in_framing()), (g, fr), "{}: table", f.field);
        }
        // a kept field keeps its value, not just "something"
        let s = DevelopSettings { treatment: lcc_develop::Treatment::Bw, ..allowed() };
        let v = video_settings(&s);
        assert_eq!((v.treatment, v.wb, v.curve.clone(), v.color, v.grading), (s.treatment, s.wb, s.curve.clone(), s.color, s.grading));
    }

    /// Rotate Left / Right turns a clip's frames (issue #2107): a quarter turn frames the clip, swaps the
    /// output's sides, and puts the source's top-left corner where the turn takes it.
    #[test]
    fn a_quarter_turn_turns_the_frame() {
        use lcc_geom::Orientation;
        // a 4 × 2 frame, dark everywhere but its top-left pixel
        let mut img = Rgb32f::filled(4, 2, [0.0, 0.0, 0.0]);
        img.data[0] = [1.0, 1.0, 1.0];
        let s = DevelopSettings { orientation: Orientation::Rotate90, ..DevelopSettings::default() };
        assert!(video_is_framed(&s), "a turn frames the clip");
        assert!(!video_is_framed(&DevelopSettings::default()));
        let (w, h) = crate::native_output_size(img.width, img.height, &video_framing(&s), None);
        assert_eq!((w.round() as usize, h.round() as usize), (2, 4), "the sides swap");
        let out = frame_video(&img, &video_framing(&s), 2, 4);
        assert_eq!((out.width, out.height), (2, 4));
        // a clockwise quarter turn takes the top-left corner to the top-right
        let at = |x: usize, y: usize| out.data[y * out.width + x][0];
        assert!(at(1, 0) > 0.5, "the bright corner is top-right: {:?}", out.data);
        assert!(at(0, 0) < 0.5 && at(0, 3) < 0.5 && at(1, 3) < 0.5, "{:?}", out.data);
    }

    /// The Edit panel greys exactly what the grade drops: every develop control, set alone, reaches a
    /// clip if and only if its family is one video takes ([`video_takes_panel`]).
    #[test]
    fn the_panel_greying_follows_the_grade() {
        let none = DevelopSettings::default();
        for spec in lcc_develop::CONTROLS {
            let mut s = DevelopSettings::default();
            let v = if spec.max != spec.default { spec.max } else { spec.min };
            assert!(lcc_develop::controls::set(&mut s, spec.id, v), "{}", spec.id);
            assert_ne!(s, none, "{} changes nothing", spec.id);
            assert_eq!(video_develop(&s) != none, video_takes_panel(spec.id), "{}", spec.id);
        }
        for dropped in
            ["detail", "effects", "primaries", "levels", "toneEq", "hsl", "pointColor", "hdr", "calibration", "lensBlur", "retouch", "unknown", ""]
        {
            assert!(!video_takes_panel(dropped), "{dropped}");
        }
        for kept in ["light", "wb.temp", "color", "curve", "mixer", "grading", "profile", "optics", "geometry", "crop.angle"] {
            assert!(video_takes_panel(kept), "{kept}");
        }
    }

    /// CIE76 ΔE between two sRGB 8-bit colours (D65).
    fn delta_e(a: [u8; 4], b: [u8; 4]) -> f64 {
        let lab = |p: [u8; 4]| {
            let l = |v: u8| lcc_color::transfer::srgb_to_linear(v as f32 / 255.0) as f64;
            let (r, g, b) = (l(p[0]), l(p[1]), l(p[2]));
            let x = (0.4124 * r + 0.3576 * g + 0.1805 * b) / 0.95047;
            let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            let z = (0.0193 * r + 0.1192 * g + 0.9505 * b) / 1.08883;
            let f = |t: f64| if t > 0.008856 { t.cbrt() } else { 7.787 * t + 16.0 / 116.0 };
            let (fx, fy, fz) = (f(x), f(y), f(z));
            [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
        };
        let (p, q) = (lab(a), lab(b));
        ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2)).sqrt()
    }

    /// (mean, 99th percentile) ΔE of the LUT grade against the real one.
    fn lut_error(s: &DevelopSettings) -> (f64, f64) {
        let img = lcc_scenes::demo_library()[0].render(480, 270);
        let lut = GradeLut::bake(s).unwrap();
        let a = lut.apply(&img, Quality::Full);
        let b = grade_frame(&img, s, Quality::Full);
        assert_eq!((a.width, a.height), (b.width, b.height));
        let mut d: Vec<f64> = a.data.iter().zip(&b.data).map(|(x, y)| delta_e(*x, *y)).collect();
        d.sort_by(f64::total_cmp);
        (d.iter().sum::<f64>() / d.len() as f64, d[d.len() * 99 / 100])
    }

    #[test]
    fn lut_matches_pipeline_for_pointwise_controls() {
        let mut s = allowed();
        s.light.highlights = 0.0;
        s.light.shadows = 0.0;
        let (mean, p99) = lut_error(&s);
        eprintln!("LUT ΔE (point-wise controls): mean {mean:.2}, p99 {p99:.2}");
        // (measured 0.44 / 1.57)
        assert!(mean < 0.7 && p99 < 2.5, "mean {mean}, p99 {p99}");
    }

    /// Highlights / Shadows enter the LUT with the pixel's own luminance as their base: exact on a flat area,
    /// so a flat frame graded through the LUT matches the real pipeline (a bake whose base plane were wrong
    /// would not).
    #[test]
    fn lut_is_exact_on_flat_areas_for_highlights_and_shadows() {
        let mut s = allowed();
        s.light.highlights = -60.0;
        s.light.shadows = 60.0;
        let lut = GradeLut::bake(&s).unwrap();
        for colour in [[0.03, 0.05, 0.08], [0.18, 0.18, 0.18], [0.6, 0.5, 0.4], [0.9, 0.85, 0.8]] {
            let flat = Rgb32f::filled(8, 8, colour);
            let (a, b) = (lut.apply(&flat, Quality::Full), grade_frame(&flat, &s, Quality::Full));
            let de = delta_e(a.data[0], b.data[0]);
            assert!(de < 1.5, "{colour:?}: ΔE {de} (LUT {:?}, real {:?})", a.data[0], b.data[0]);
        }
    }

    #[test]
    fn lut_identity_is_near_exact() {
        // (measured 0.39 / 1.27: the lattice is stored in 8 bits and the shaper is sampled; a lookup that picks
        // the wrong cell or a shaper that is a little off moves these, the wrong-tetrahedron case itself is
        // pinned by `lookup_picks_the_right_tetrahedron_for_every_channel_ordering`)
        let (mean, p99) = lut_error(&DevelopSettings::default());
        assert!(mean < 0.6 && p99 < 2.0, "mean {mean}, p99 {p99}");
    }

    #[test]
    fn lut_lookup_survives_hostile_input() {
        let lut = GradeLut::bake(&allowed()).unwrap();
        for c in [[f32::NAN; 3], [f32::INFINITY, -1.0, 1e30], [-0.0, 0.0, 2.0]] {
            assert!(lut.lookup(c).iter().all(|v| v.is_finite()));
        }
        // The rule, per channel: a finite value clamps into 0..1, and a non-finite one (NaN and both
        // infinities) reads as 0 — the same as the GPU twin (video_lut.wgsl), not as white. (The raster
        // sample rule sends +inf to 1; decoded video frames carry none.)
        let (black, white) = (lut.lookup([0.0; 3]), lut.lookup([1.0; 3]));
        assert_ne!(black, white, "the baked grade tells black from white");
        for nonfinite in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(lut.lookup([nonfinite; 3]), black, "{nonfinite} reads as 0");
        }
        assert_eq!(lut.lookup([1e30; 3]), white, "a huge finite value clamps to 1");
        assert_eq!(lut.lookup([-1e30; 3]), black, "a huge negative one to 0");
        // channels are independent: one NaN channel does not take the others with it
        assert_eq!(lut.lookup([f32::NAN, 1.0, 1.0]), lut.lookup([0.0, 1.0, 1.0]));
    }

    /// A lattice whose values are a fixed non-linear function of the lattice point (a product term and a
    /// hash-like wobble, different per output channel), with an identity shaper: input `i / 16383` lands on
    /// lattice coordinate `i * 32 / 16383`. A linear table would not do: any affine function interpolates
    /// exactly in every tetrahedron, wrong or right.
    fn wobbly_lut() -> GradeLut {
        let n = LUT_SIZE;
        let mut data = Vec::with_capacity(n * n * n);
        for b in 0..n {
            for g in 0..n {
                for r in 0..n {
                    let (r, g, b) = (r as f32 / 32.0, g as f32 / 32.0, b as f32 / 32.0);
                    data.push([
                        (r * g + 0.3 * b * b + 0.1 * (11.0 * g).sin()).clamp(0.0, 1.0),
                        (g * b + 0.4 * r * r + 0.1 * (13.0 * b).sin()).clamp(0.0, 1.0),
                        (b * r + 0.5 * g * g + 0.1 * (7.0 * r).sin()).clamp(0.0, 1.0),
                    ]);
                }
            }
        }
        let shaper = (0..SHAPER_SIZE).map(|i| i as f32 * 32.0 / (SHAPER_SIZE - 1) as f32).collect();
        GradeLut { data, shaper }
    }

    /// Tetrahedral interpolation the textbook way, independent of `lookup`'s six branches: sort the three
    /// fractions, walk from the cube's 000 corner to 111 one axis at a time, weights the gaps between them.
    fn tetra_reference(lut: &GradeLut, lo: [usize; 3], f: [f32; 3]) -> [f32; 3] {
        let n = LUT_SIZE;
        let at = |c: [usize; 3]| lut.data[(lo[0] + c[0]) + n * ((lo[1] + c[1]) + n * (lo[2] + c[2]))];
        let mut axes = [0usize, 1, 2];
        axes.sort_by(|&a, &b| f[b].total_cmp(&f[a]));
        let (hi, mid, low) = (f[axes[0]], f[axes[1]], f[axes[2]]);
        let mut v = [0usize; 3];
        let mut out = [0f32; 3];
        let mut add = |w: f32, c: [usize; 3]| {
            let p = at(c);
            for k in 0..3 {
                out[k] += w * p[k];
            }
        };
        add(1.0 - hi, v);
        v[axes[0]] = 1;
        add(hi - mid, v);
        v[axes[1]] = 1;
        add(mid - low, v);
        v[axes[2]] = 1;
        add(low, v);
        out
    }

    /// Points strictly inside a cell for each of the six orderings of (r, g, b) fractions, and the ties: the
    /// lookup equals the textbook tetrahedral interpolation, its weights partition unity (checked through a
    /// constant table), and it never leaves the range of the cell's eight corners (a wrong simplex has
    /// negative weights and does).
    #[test]
    fn lookup_picks_the_right_tetrahedron_for_every_channel_ordering() {
        let lut = wobbly_lut();
        let top = (SHAPER_SIZE - 1) as f32;
        let lo = [5usize, 11, 20];
        // fractions for rank (largest, middle, smallest), distinct and not near the faces
        let orders: [[usize; 3]; 6] = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];
        let mut cases: Vec<[f32; 3]> = Vec::new();
        for o in orders {
            let mut f = [0f32; 3];
            f[o[0]] = 0.8;
            f[o[1]] = 0.45;
            f[o[2]] = 0.15;
            cases.push(f);
        }
        // ties (two equal fractions, all equal) sit on a shared face of two tetrahedra: both agree there
        cases.extend([[0.6, 0.6, 0.2], [0.2, 0.6, 0.6], [0.6, 0.2, 0.6], [0.4, 0.4, 0.4]]);
        for f in cases {
            let input: [f32; 3] = std::array::from_fn(|k| (((lo[k] as f32 + f[k]) / 32.0) * top).round() / top);
            // the fractions the lookup actually sees, from the same lattice coordinate
            let x: [f32; 3] = std::array::from_fn(|k| (input[k] * top + 0.5).floor() * 32.0 / top);
            let fr: [f32; 3] = std::array::from_fn(|k| x[k] - lo[k] as f32);
            let got = lut.lookup(input);
            let want = tetra_reference(&lut, lo, fr);
            for k in 0..3 {
                assert!((got[k] - want[k]).abs() < 2e-4, "fractions {f:?}: channel {k}: {got:?} vs {want:?}");
            }
            // inside the hull of the cell's corners
            let n = LUT_SIZE;
            for k in 0..3 {
                let corners: Vec<f32> =
                    (0..8usize).map(|c| lut.data[(lo[0] + (c & 1)) + n * ((lo[1] + ((c >> 1) & 1)) + n * (lo[2] + ((c >> 2) & 1)))][k]).collect();
                let (mn, mx) = (corners.iter().cloned().fold(f32::MAX, f32::min), corners.iter().cloned().fold(f32::MIN, f32::max));
                assert!(got[k] >= mn - 1e-5 && got[k] <= mx + 1e-5, "fractions {f:?}: channel {k} = {} outside [{mn}, {mx}]", got[k]);
            }
        }
        // partition of unity: a constant table comes back as that constant, whichever tetrahedron
        let flat = GradeLut { data: vec![[0.25, 0.5, 0.75]; LUT_SIZE.pow(3)], shaper: lut.shaper.clone() };
        for f in [[0.8, 0.45, 0.15], [0.15, 0.45, 0.8], [0.45, 0.15, 0.8], [0.8, 0.15, 0.45]] {
            let input: [f32; 3] = std::array::from_fn(|k| (((lo[k] as f32 + f[k]) / 32.0) * top).round() / top);
            let got = flat.lookup(input);
            for (g, w) in got.iter().zip([0.25, 0.5, 0.75]) {
                assert!((g - w).abs() < 1e-5, "{got:?}");
            }
        }
    }

    /// Draft (playback) frames fit `DRAFT_MAX_WIDTH`: at the limit and below nothing changes (never
    /// upscaled), above it the width is the limit and the height follows the aspect, rounded up; Full is
    /// the frame's own size. Pinned at the limit and one pixel either side.
    #[test]
    fn a_draft_request_fits_the_playback_width() {
        let size = |w: usize, h: usize, q: Quality| {
            let r = grade_request(w, h, q);
            (r.max_w, r.max_h, r.quality)
        };
        assert_eq!(DRAFT_MAX_WIDTH, 960, "the playback width the docs and the player assume");
        assert_eq!(size(960, 540, Quality::Draft), (960, 540, Quality::Draft), "at the limit: unchanged");
        assert_eq!(size(959, 539, Quality::Draft), (959, 539, Quality::Draft), "below: not upscaled");
        assert_eq!(size(640, 360, Quality::Draft), (640, 360, Quality::Draft));
        assert_eq!(size(961, 541, Quality::Draft), (960, 541, Quality::Draft), "one over: scaled (540.44 rounds up)");
        assert_eq!(size(1920, 1080, Quality::Draft), (960, 540, Quality::Draft));
        assert_eq!(size(3840, 2160, Quality::Draft), (960, 540, Quality::Draft));
        assert_eq!(size(1000, 501, Quality::Draft), (960, 481, Quality::Draft), "the height rounds up (480.96)");
        assert_eq!(size(4000, 1, Quality::Draft), (960, 1, Quality::Draft), "never a zero height");
        assert_eq!(size(1920, 1080, Quality::Full), (1920, 1080, Quality::Full));
        assert_eq!(size(0, 0, Quality::Draft), (1, 1, Quality::Draft), "an empty frame asks for one pixel");
    }

    /// The LUT grade renders a draft frame at the draft size and a full one at its own.
    #[test]
    fn the_lut_grade_applies_the_draft_size() {
        let lut = GradeLut::bake(&DevelopSettings::default()).unwrap();
        let big = Rgb32f::filled(1920, 1080, [0.2, 0.3, 0.4]);
        let d = lut.apply(&big, Quality::Draft);
        assert_eq!((d.width, d.height), (960, 540));
        let f = lut.apply(&big, Quality::Full);
        assert_eq!((f.width, f.height), (1920, 1080));
        let small = Rgb32f::filled(320, 180, [0.2, 0.3, 0.4]);
        let s = lut.apply(&small, Quality::Draft);
        assert_eq!((s.width, s.height), (320, 180), "no upscaling");
    }

    /// A horizontal ramp frame: brightness rises left to right.
    fn ramp(w: usize, h: usize) -> Rgb32f {
        let mut f = Rgb32f::new(w, h);
        for (i, p) in f.data.iter_mut().enumerate() {
            let v = (i % w) as f32 / (w - 1) as f32;
            *p = [v, v, v];
        }
        f
    }

    fn mean(f: &Rgb32f, x0: usize, x1: usize, y0: usize, y1: usize) -> f32 {
        let (mut sum, mut n) = (0.0, 0.0);
        for y in y0..y1 {
            for x in x0..x1 {
                sum += f.data[y * f.width + x][1];
                n += 1.0;
            }
        }
        sum / n
    }

    // Feature (7.11): lens corrections and Transform frame every video frame; the grade never sees them.
    #[test]
    fn lens_and_transform_frame_a_clip() {
        let mut s = DevelopSettings::default();
        assert!(!video_is_framed(&s));
        s.optics.vignetting = 100.0;
        assert!(video_is_framed(&s), "manual vignetting frames the clip");
        assert_eq!(video_framing(&s).optics, s.optics);
        assert_eq!(video_develop(&s).optics, s.optics, "posters and stored settings keep it");
        assert_eq!(video_settings(&s).optics, DevelopSettings::default().optics, "the grade does not");
        // vignetting correction lifts the corners of a flat frame
        let flat = Rgb32f::filled(64, 48, [0.2, 0.2, 0.2]);
        let out = frame_video(&flat, &video_framing(&s), 64, 48);
        assert!(mean(&out, 0, 4, 0, 4) > mean(&out, 28, 36, 20, 28) * 1.1, "corners brighter than the centre");

        // Transform: a horizontal flip-free perspective / rotate moves pixels of a ramp
        let mut t = DevelopSettings::default();
        t.geometry.horizontal = 60.0;
        assert!(video_is_framed(&t));
        assert_eq!(video_develop(&t).geometry, t.geometry);
        let src = ramp(64, 48);
        let plain = frame_video(&src, &video_framing(&DevelopSettings::default()), 64, 48);
        let warped = frame_video(&src, &video_framing(&t), 64, 48);
        let diff: f32 = plain.data.iter().zip(&warped.data).map(|(a, b)| (a[1] - b[1]).abs()).sum::<f32>() / plain.data.len() as f32;
        assert!(diff > 0.01, "the transform moves the frame's pixels ({diff})");
        // a disabled geometry section takes it off again
        t.disabled_sections.push("geometry".into());
        assert!(!video_is_framed(&t));
    }

    // Upright's stored correction is applied per frame like the sliders (no analysis per frame).
    #[test]
    fn a_stored_upright_correction_frames_a_clip() {
        let mut s = DevelopSettings::default();
        s.geometry.upright = lcc_develop::Upright::Vertical;
        s.geometry.upright_transform = Some(lcc_geom::Homography([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.3, 1.0]));
        assert!(video_is_framed(&s));
        let src = ramp(32, 24);
        let a = frame_video(&src, &video_framing(&s), 32, 24);
        let b = frame_video(&src, &video_framing(&s), 32, 24);
        assert_eq!(a.data, b.data, "the same correction on every frame");
        assert!(a.data.iter().all(|p| p.iter().all(|c| c.is_finite())));
    }

    /// A clip edited under V17 grades as under V16: the same frame, the same pixels.
    #[test]
    fn video_grades_with_v7s_tone() {
        let img = frame();
        let mut s = DevelopSettings::default();
        s.light.exposure = 1.0;
        s.light.shadows = 100.0;
        s.light.highlights = -100.0;
        s.light.whites = 40.0;
        s.curve.darks = -100.0;
        s.process = Process::V17.version();
        let new = grade_frame(&img, &s, Quality::Draft);
        s.process = Process::V16.version();
        let old = grade_frame(&img, &s, Quality::Draft);
        assert_eq!(new.data, old.data);
    }
}
