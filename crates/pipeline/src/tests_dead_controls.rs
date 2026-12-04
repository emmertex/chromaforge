//! No develop control is dead: every slider in the control table ([`lcc_develop::CONTROLS`]) changes the CPU render of
//! a lively synthetic scene in at least one of four contexts (the defaults; two that arm the controls
//! whose effect needs another control moved first, with and without the colourist wheels that take over from Color
//! Grading; and black and white), unless it is on [`NOT_SHOWN`] with the reason it cannot show here.
//! A new slider nobody reads fails this test; so does a slider whose reader is removed.

use lcc_develop::controls::{self, CONTROLS};
use lcc_develop::{ControlSpec, DevelopSettings};
use lcc_raster::{Rgb32f, Rgba8};

use crate::{RenderRequest, SourceInfo, render};

/// Controls (an id, or a family prefix ending in `.`) whose effect a CPU render of a synthetic non-raw scene cannot
/// show, with why. An entry here is a claim that the pipeline reads the control somewhere this test does not reach.
const NOT_SHOWN: &[(&str, &str)] = &[
    ("sensor.", "raw sensor data: a non-raw scene has no hot or dead pixels to fix and no clipped raw highlights"),
    ("filmDust.", "needs a scanner's infrared pass"),
    ("lensBlur.", "needs the depth model's map"),
    ("skin.", "needs the face and skin analysis the models make"),
    ("retouch.", "needs the part analysis the models make"),
    ("enhance.", "needs the denoise model"),
    ("optics.profileDistortion", "needs an embedded lens profile"),
    ("optics.profileVignetting", "needs an embedded lens profile"),
    ("optics.vignettingCalibrationAmount", "needs a camera's vignetting calibration"),
    // The one known dead slider: stored, imported from XMP and shown, but no stage reads it (review PIPE2-134 / PIPE2-155).
    // Do not add to this line: either give it a reader or take the control away (docs/gaps.md, gap 44).
    ("detail.nrContrast", "DEAD: no stage reads Noise Reduction Contrast; implement or remove (see docs/gaps.md)"),
];

/// A scene with colour, tone, edges and sensor-like noise, so that every kind of stage has something to act on.
fn scene() -> Rgb32f {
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

fn shown(s: &DevelopSettings) -> Rgba8 {
    render(&scene(), &SourceInfo::default(), s, &RenderRequest::fit(96, 64)).image
}

/// The value to try: the end of the range farthest from the control's current value.
fn farthest(spec: &ControlSpec, s: &DevelopSettings) -> f64 {
    let cur = controls::get(s, spec.id).unwrap_or(spec.default);
    if (spec.max - cur).abs() >= (spec.min - cur).abs() { spec.max } else { spec.min }
}

fn changes_the_render(spec: &ControlSpec, context: &DevelopSettings) -> bool {
    let before = shown(context);
    let mut s = context.clone();
    assert!(controls::set(&mut s, spec.id, farthest(spec, context)), "{}", spec.id);
    if s == *context {
        return false;
    }
    let after = shown(&s);
    (after.width, after.height) != (before.width, before.height) || after.data != before.data
}

fn not_shown(id: &str) -> Option<&'static str> {
    NOT_SHOWN.iter().find(|(p, _)| if p.ends_with('.') { id.starts_with(p) } else { id == *p }).map(|(_, why)| *why)
}

#[test]
fn every_develop_control_changes_the_render_or_is_listed_with_why() {
    let contexts = [DevelopSettings::default(), armed(true), armed(false), black_and_white()];
    let mut dead = Vec::new();
    for spec in CONTROLS {
        let works = contexts.iter().any(|c| changes_the_render(spec, c));
        match (works, not_shown(spec.id)) {
            (false, None) => dead.push(spec.id),
            (true, Some(why)) if !why.starts_with("DEAD") => {
                eprintln!("note: {} is listed as not shown here ({why}) but does change the render", spec.id)
            }
            _ => {}
        }
    }
    assert!(
        dead.is_empty(),
        "these controls change nothing in the CPU render, in any context (defaults, armed with or without wheels, black and white): {dead:?}. Give each a reader, arm its prerequisite in \
         `armed()`, or list it in NOT_SHOWN with the reason"
    );
}

/// The one control known to be dead stays dead until someone decides: if a stage starts reading Noise Reduction Contrast
/// this fails, and its entry (and the gap, the parity row, the manual text) must go.
#[test]
fn noise_reduction_contrast_is_the_known_dead_control() {
    let spec = CONTROLS.iter().find(|c| c.id == "detail.nrContrast").expect("the control exists");
    for context in [DevelopSettings::default(), armed(true), armed(false), black_and_white()] {
        assert!(
            !changes_the_render(spec, &context),
            "detail.nrContrast now changes the render: remove it from NOT_SHOWN, the gap and the parity caveat"
        );
    }
    // its neighbours do read their controls (the test can see a noise reduction control at all)
    for id in ["detail.nrLuminance", "detail.nrDetail", "detail.nrColor"] {
        let spec = CONTROLS.iter().find(|c| c.id == id).expect("the control exists");
        assert!(changes_the_render(spec, &armed(false)), "{id}");
    }
}
