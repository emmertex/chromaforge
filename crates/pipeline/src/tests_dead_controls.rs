//! No develop control is dead: every slider in the control table ([`lcc_develop::CONTROLS`]) changes the CPU render of
//! a lively synthetic scene in at least one of the contexts of [`contexts`] (the defaults; two that arm the controls
//! whose effect needs another control moved first, with and without the colourist wheels that take over from Color
//! Grading; black and white; and one for each control family that reads an input the scene alone does not carry: an
//! embedded lens profile, a scanner's infrared pass, a stored skin or teeth analysis, Lens Blur's Subject depth),
//! unless it is on [`NOT_SHOWN`] with the reader that is covered elsewhere.
//! A new slider nobody reads fails this test; so does a slider whose reader is removed; so does an entry of
//! [`NOT_SHOWN`] that starts to work (it is then removed from the list) or that names no control.

use lcc_develop::controls::{self, CONTROLS};
use lcc_develop::{ControlSpec, DevelopSettings};
use lcc_raster::{Rgb32f, Rgba8};

use crate::{RenderRequest, SourceInfo, render};

/// Controls (an id, or a family prefix ending in `.`) whose effect a CPU render of this synthetic scene cannot show even
/// with the inputs of [`contexts`], each with the reader that has them covered. An entry is a claim that the pipeline
/// reads the control where the named test, not this one, reaches it; the test below fails when an entry starts to
/// work here (then it belongs in the contexts, not on this list) and when an entry names no control at all.
const NOT_SHOWN: &[(&str, &str)] = &[
    (
        "sensor.",
        "read by the raw decode (engine `media.rs`, `lcc_raw`), before the pipeline: a non-raw scene has no hot or dead pixels to fix and no clipped raw highlights",
    ),
    ("enhance.", "read by the denoise model (`crates/engine`): the pipeline is handed its output; needs the model"),
    (
        "optics.vignettingCalibrationAmount",
        "needs a raw's sensor placement and a catalog table of measured maps; `tests_vignetting_calibration` covers `field_for`",
    ),
    // The one known dead slider: stored, imported from XMP and shown, but no stage reads it (review PIPE2-134 / PIPE2-155).
    // Do not add to this line: either give it a reader or take the control away (docs/gaps.md, gap 44).
    ("detail.nrContrast", "DEAD: no stage reads Noise Reduction Contrast; implement or remove (see docs/gaps.md)"),
];

/// A scene with colour, tone, edges and sensor-like noise, so that every kind of stage has something to act on.
pub(crate) fn scene() -> Rgb32f {
    Rgb32f::from_fn(96, 64, |x, y| {
        let (u, v) = (x as f32 / 95.0, y as f32 / 63.0);
        let hash = |k: u32| {
            let n = (x as u32).wrapping_mul(73856093) ^ (y as u32).wrapping_mul(19349663) ^ k.wrapping_mul(83492791);
            let n = n.wrapping_mul(2654435761).rotate_left(13).wrapping_mul(2246822519);
            (n >> 8) as f32 / (1u32 << 24) as f32 - 0.5
        };
        let base = if u < 0.5 { [0.05 + 0.9 * v, 0.1 + 0.5 * u, 0.6 - 0.5 * v] } else { [0.7 * (1.0 - v), 0.2 + 0.3 * v, 0.35 + 0.4 * u] };
        // a hard edge and a bright patch (for sharpening, glow, highlights); purple and green patches beside bright
        // edges (defringe); a strip of the eight mixer hues along the bottom
        let patch = if (0.2..0.3).contains(&u) && (0.2..0.4).contains(&v) { 2.0 } else { 1.0 };
        let purple = if (0.7..0.8).contains(&u) && (0.6..0.8).contains(&v) { [0.5, 0.1, 0.6] } else { [0.0; 3] };
        let mut px: [f32; 3] = std::array::from_fn(|c| ((base[c] * patch + purple[c]) * (1.0 + 0.12 * hash(c as u32))).max(0.0));
        if (0.85..0.9).contains(&u) && (0.1..0.3).contains(&v) {
            px = [0.1, 0.5, 0.35];
        } else if (0.9..0.95).contains(&u) && (0.1..0.3).contains(&v) {
            px = [3.0, 3.0, 3.0];
        }
        if u < 0.1 && (0.4..0.8).contains(&v) {
            // deep shadow
            px = std::array::from_fn(|c| [0.01, 0.012, 0.008][c] * (1.0 + 0.12 * hash(c as u32)));
        }
        if v > 0.85 {
            const HUES: [[f32; 3]; 8] = [
                [0.8, 0.05, 0.05],
                [0.8, 0.3, 0.03],
                [0.8, 0.7, 0.05],
                [0.1, 0.6, 0.1],
                [0.05, 0.6, 0.5],
                [0.05, 0.15, 0.8],
                [0.4, 0.1, 0.7],
                [0.7, 0.1, 0.5],
            ];
            px = HUES[((u * 8.0) as usize).min(7)];
        }
        px
    })
}

/// The controls armed (`primaries`: with the colourist wheels, which take over from Color Grading) so that the ones that matter only beside another (ranges, shapes, split points, tint hues,
/// noise reduction that needs noise) have something to modify.
fn armed(primaries: bool) -> DevelopSettings {
    let mut s = DevelopSettings::default();
    let wheels = [
        ("primaries.lift.sat", 30.0),
        ("primaries.lift.hue", 200.0),
        ("primaries.gamma.sat", 30.0),
        ("primaries.gamma.hue", 20.0),
        ("primaries.gain.sat", 30.0),
        ("primaries.gain.hue", 60.0),
        ("primaries.offset.sat", 20.0),
        ("primaries.offset.hue", 300.0),
        ("primaries.logWheels.shadow.sat", 30.0),
        ("primaries.logWheels.shadow.hue", 220.0),
        ("primaries.logWheels.midtone.sat", 30.0),
        ("primaries.logWheels.midtone.hue", 80.0),
        ("primaries.logWheels.highlight.sat", 30.0),
        ("primaries.logWheels.highlight.hue", 40.0),
        ("primaries.logWheels.offset.sat", 20.0),
        ("primaries.logWheels.offset.hue", 150.0),
    ];
    for (id, v) in [
        ("curve.lights", 40.0),
        ("curve.darks", -30.0),
        ("curve.highlights", 20.0),
        ("curve.shadows", -20.0),
        ("grading.shadows.sat", 40.0),
        ("grading.shadows.hue", 210.0),
        ("grading.midtones.sat", 30.0),
        ("grading.midtones.hue", 40.0),
        ("grading.highlights.sat", 40.0),
        ("grading.highlights.hue", 50.0),
        ("grading.global.sat", 10.0),
        ("grading.global.hue", 120.0),
        ("toneEq.ev6", 0.8),
        ("toneEq.ev4", -0.8),
        ("toneEq.ev2", 0.6),
        ("toneEq.ev1", -0.6),
        ("detail.sharpenAmount", 80.0),
        ("detail.nrLuminance", 30.0),
        ("detail.nrColor", 15.0),
        ("glow.amount", 60.0),
        ("grain.amount", 50.0),
        ("vignette.amount", -50.0),
        ("optics.defringePurple", 4.0),
        ("optics.defringeGreen", 4.0),
        ("optics.vignetting", 30.0),
        ("effects.clarity", 30.0),
    ] {
        assert!(controls::set(&mut s, id, v), "{id}");
    }
    for (id, v) in wheels.into_iter().filter(|_| primaries) {
        assert!(controls::set(&mut s, id, v), "{id}");
    }
    s.hdr.enabled = true;
    // (white balance moves a render only off As Shot; a profile's amount only scales a creative profile)
    s.wb.mode = lcc_develop::WbMode::Custom;
    s.profile.id = "lc.vivid".into();
    s
}

/// Black and white: the B&W mixer's controls only act in this treatment.
fn black_and_white() -> DevelopSettings {
    DevelopSettings { treatment: lcc_develop::Treatment::Bw, ..DevelopSettings::default() }
}

/// One way to render the scene: the settings and the source facts (what an embedded lens, a scanner or an analysis adds).
pub(crate) struct Context {
    pub(crate) name: &'static str,
    pub(crate) s: DevelopSettings,
    pub(crate) info: SourceInfo,
}

fn context(name: &'static str, s: DevelopSettings) -> Context {
    Context { name, s, info: SourceInfo::default() }
}

/// Every context a control may show in (see the module doc).
pub(crate) fn contexts() -> Vec<Context> {
    use lcc_develop::{RetouchPart, SkinSmoothing};
    // an embedded lens profile, read when the lens profile is on
    let mut lens = DevelopSettings::default();
    lens.optics.lens_profile = true;
    // a scanner's infrared pass with a speck, read when Film Dust removal is on
    let mut dust = DevelopSettings::default();
    dust.film_dust.remove = 1.0;
    dust.film_dust.sensitivity = 20.0;
    let (w, h) = (96usize, 64usize);
    // (a speck whose dip is deepest at its middle and shallow at its rim, so how much of it Sensitivity takes in matters)
    let ir = lcc_raster::Plane::from_fn(w, h, |x, y| {
        let d = ((x as f32 - 30.0).hypot(y as f32 - 30.0)) / 14.0;
        if d < 1.0 { 1.0 - 0.15 * (1.0 - d) } else { 1.0 }
    });
    // a stored skin analysis (everything is skin) and teeth analysis (a disc), with the sliders up
    let skin = crate::tests_skin::settings(
        SkinSmoothing { amount: 50.0, texture: 30.0, even_tone: 30.0, redness: 30.0, shine: 30.0, ..Default::default() },
        0.1,
        |_, _| true,
    );
    let mut teeth = DevelopSettings::default();
    teeth.retouch.teeth.whiten = 50.0;
    teeth.retouch.teeth.brighten = 50.0;
    let teeth = crate::tests_retouch::with_part(teeth, RetouchPart::Teeth, crate::tests_retouch::disc);
    // Lens Blur, from the Subject selection of the photo analysis (no depth model)
    let mut blur = DevelopSettings::default();
    blur.lens_blur.enabled = true;
    blur.lens_blur.amount = 100.0;
    // and with the focus picked on the photo (its Area then matters, and the Focal Distance no longer does)
    let mut picked = blur.clone();
    picked.lens_blur.focus = Some(lcc_geom::Point::new(0.3, 0.3));
    vec![
        context("defaults", DevelopSettings::default()),
        context("armed, with wheels", armed(true)),
        context("armed, without wheels", armed(false)),
        context("black and white", black_and_white()),
        Context {
            name: "embedded lens profile",
            s: lens,
            info: SourceInfo { lens: Some(crate::tests_window::embedded_lens()), ..SourceInfo::default() },
        },
        Context {
            name: "film dust with an infrared pass",
            s: dust,
            info: SourceInfo { infrared: Some(std::sync::Arc::new(ir)), ..SourceInfo::default() },
        },
        context("stored skin analysis", skin),
        context("stored teeth analysis", teeth),
        context("lens blur from the subject", blur),
        context("lens blur with a picked focus", picked),
    ]
}

fn shown(s: &DevelopSettings, info: &SourceInfo) -> Rgba8 {
    render(&scene(), info, s, &RenderRequest::fit(96, 64)).image
}

/// The value to try: the end of the range farthest from the control's current value.
pub(crate) fn farthest(spec: &ControlSpec, s: &DevelopSettings) -> f64 {
    let cur = controls::get(s, spec.id).unwrap_or(spec.default);
    if (spec.max - cur).abs() >= (spec.min - cur).abs() { spec.max } else { spec.min }
}

fn changes_the_render(spec: &ControlSpec, context: &Context) -> bool {
    let before = shown(&context.s, &context.info);
    let mut s = context.s.clone();
    assert!(controls::set(&mut s, spec.id, farthest(spec, &context.s)), "{}", spec.id);
    if s == context.s {
        return false;
    }
    let after = shown(&s, &context.info);
    (after.width, after.height) != (before.width, before.height) || after.data != before.data
}

fn not_shown(id: &str) -> Option<&'static str> {
    NOT_SHOWN.iter().find(|(p, _)| entry_matches(p, id)).map(|(_, why)| *why)
}

fn entry_matches(entry: &str, id: &str) -> bool {
    if entry.ends_with('.') { id.starts_with(entry) } else { id == entry }
}

#[test]
fn every_develop_control_changes_the_render_or_is_listed_with_why() {
    let contexts = contexts();
    let (mut dead, mut started) = (Vec::new(), Vec::new());
    for spec in CONTROLS {
        let works = contexts.iter().find(|c| changes_the_render(spec, c));
        match (works, not_shown(spec.id)) {
            (None, None) => dead.push(spec.id),
            (Some(c), Some(why)) if !why.starts_with("DEAD") => started.push(format!("{} (in `{}`; listed as: {why})", spec.id, c.name)),
            _ => {}
        }
    }
    assert!(
        dead.is_empty(),
        "these controls change nothing in the CPU render, in any context of `contexts()`: {dead:?}. Give each a reader, arm its prerequisite in \
         `armed()` or add a context, or list it in NOT_SHOWN with the reader that covers it"
    );
    assert!(
        started.is_empty(),
        "these NOT_SHOWN entries now change the render here, so they are not exempt any more: remove them from NOT_SHOWN: {started:?}"
    );
    // an entry that names no control is stale (a renamed or removed control); the family prefixes name at least one
    for (entry, _) in NOT_SHOWN {
        assert!(CONTROLS.iter().any(|c| entry_matches(entry, c.id)), "NOT_SHOWN lists `{entry}`, which names no control");
    }
}

/// The one control known to be dead stays dead until someone decides: if a stage starts reading Noise Reduction Contrast
/// this fails, and its entry (and the gap, the parity row, the manual text) must go.
#[test]
fn noise_reduction_contrast_is_the_known_dead_control() {
    let spec = CONTROLS.iter().find(|c| c.id == "detail.nrContrast").expect("the control exists");
    for context in contexts() {
        assert!(
            !changes_the_render(spec, &context),
            "detail.nrContrast now changes the render: remove it from NOT_SHOWN, the gap and the parity caveat"
        );
    }
    // its neighbours do read their controls (the test can see a noise reduction control at all)
    for id in ["detail.nrLuminance", "detail.nrDetail", "detail.nrColor"] {
        let spec = CONTROLS.iter().find(|c| c.id == id).expect("the control exists");
        assert!(changes_the_render(spec, &context("armed", armed(false))), "{id}");
    }
}
