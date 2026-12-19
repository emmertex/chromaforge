//! Base rendering profiles. A profile is a look applied *underneath* the user's sliders (the sliders
//! stay at their displayed values); `profile.amount` (0–200 %) scales it. Every look is our own design except
//! `lc.eboda`, which is fitted to another app's output (below).
//!
//! **Provenance of `lc.eboda`.** Its slider deltas were fitted by a Nelder-Mead search over this app's own
//! sliders against rendered output only: the other app is Adobe Lightroom Classic, the reference is its Adobe
//! Color export of one Leica SL photograph (a DNG, through the Adobe Standard camera profile; mean ΔE 12.2
//! before, 1.2 after the fit), and nothing of Lightroom's (curve, table, profile, file or rendered picture) is
//! copied or shipped: only the numbers in the `lc.eboda` arm are. This is black-box measurement; AGENTS.md allows
//! it on synthetic charts or on photos whose owner agrees, and the repository records neither who owns the Leica
//! SL photograph nor that the owner agreed, so whether this fit meets that rule is open (`NOTICE`,
//! `docs/license-status.md`, "Open questions").
//!
//! Every look is a set of *deltas* on the user's settings, each multiplied by the amount: slider
//! offsets (contrast, saturation, colour mixer, B&W mix…), colour-grading wheels (added as colour
//! vectors to the user's wheels) and point-curve fades (black/white output levels composed after
//! the user's point curves). The CPU pipeline and the GPU path both render [`effective`]
//! settings, so a profile needs no kernel of its own. No look adds grain.

use std::borrow::Cow;

use lcc_develop::{DevelopSettings, Treatment, Wheel};
use lcc_geom::Point;

/// Add a colour-grading wheel (`hue` °, `sat` 0..100, `lum` −100..100) scaled by `k` to `w`, as a
/// colour vector (so a profile's tint combines with the user's instead of replacing it).
fn wheel(w: &mut Wheel, hue: f64, sat: f64, lum: f64, k: f64) {
    let (ua, ub) = (w.sat * w.hue.to_radians().cos(), w.sat * w.hue.to_radians().sin());
    let (pa, pb) = (sat * k * hue.to_radians().cos(), sat * k * hue.to_radians().sin());
    let (a, b) = (ua + pa, ub + pb);
    let s = a.hypot(b);
    if s > 1e-9 {
        w.hue = b.atan2(a).to_degrees().rem_euclid(360.0);
    } else if w.sat == 0.0 {
        w.hue = hue;
    }
    w.sat = s.clamp(0.0, 100.0);
    w.lum = (w.lum + lum * k).clamp(-100.0, 100.0);
}

/// Fade a point curve: output black level `black` and white level `white` (0..1, moved from the
/// identity by `k`), composed after the user's curve (`y → b + y·(w − b)`).
fn fade(pts: &mut Vec<Point>, black: f64, white: f64, k: f64) {
    let b = (black * k).clamp(0.0, 0.45);
    let w = (1.0 - (1.0 - white) * k).clamp(0.55, 1.0);
    if pts.len() < 2 {
        *pts = vec![Point::new(0.0, 0.0), Point::new(1.0, 1.0)];
    }
    for p in pts.iter_mut() {
        p.y = b + p.y.clamp(0.0, 1.0) * (w - b);
    }
}

/// The looks, once: `LOOK_IDS` and the arms [`apply_look`] dispatches on are both written by this one list, so an id
/// cannot be listed without an arm, nor have an arm without being listed. Each arm edits `e` (a copy of the user's
/// settings) by the amount factor `k`; `add` moves a slider by a delta scaled by `k`.
macro_rules! looks {
    (|$e:ident, $k:ident, $add:ident| $($id:literal => $body:block)*) => {
        /// Ids of the looks [`effective`] implements (besides the identity `lc.color`).
        pub const LOOK_IDS: &[&str] = &[$($id),*];

        /// Apply look `id` to `e` at amount factor `k`; false when `id` is no look.
        fn apply_look(id: &str, $e: &mut DevelopSettings, $k: f64) -> bool {
            let $add = |v: &mut f64, d: f64| *v = (*v + d * $k).clamp(-100.0, 100.0);
            match id {
                $($id => {
                    $body
                    true
                })*
                _ => false,
            }
        }
    };
}

/// The settings the pipeline actually renders: user settings plus the profile's look. An amount that is NaN or not
/// positive is no look at all (the user's settings, borrowed); above 200 % it is 200 %.
pub fn effective(s: &DevelopSettings) -> Cow<'_, DevelopSettings> {
    let amount = s.profile.amount;
    let k = if amount.is_nan() { 0.0 } else { (amount / 100.0).clamp(0.0, 2.0) };
    let id = s.profile.id.as_str();
    if id == "lc.color" || id.is_empty() || k == 0.0 {
        return Cow::Borrowed(s);
    }
    let mut e = s.clone();
    if apply_look(id, &mut e, k) { Cow::Owned(e) } else { Cow::Borrowed(s) }
}

/// Whether profile `id` is a look that turns the treatment to Black & White: read from the look itself (its arm sets the
/// treatment), so a new black-and-white look needs no second list, and an id that is no look is not one whatever it begins
/// with. [`crate::is_bw`] and the app's menus ask this.
pub fn is_bw_look(id: &str) -> bool {
    if !LOOK_IDS.contains(&id) {
        return false;
    }
    let mut e = DevelopSettings::default();
    apply_look(id, &mut e, 1.0) && e.treatment == Treatment::Bw
}

looks! { |e, k, add|
    // ---- Basic
    // Eboda Colour: a camera profile's colour (`.dcp`) with the default tone rendered the way Lightroom Classic's
    // Adobe Color profile renders it, fitted to its export of one photo (see the module doc: observed output only,
    // no curve or table of Lightroom's is copied). Brighter by most of a stop, more contrast and colour, rolled-off
    // whites.
    "lc.eboda" => {
        e.light.exposure = (e.light.exposure + 0.9 * k).clamp(-5.0, 5.0);
        add(&mut e.light.contrast, 62.0);
        add(&mut e.light.highlights, 2.0);
        add(&mut e.light.shadows, 15.0);
        add(&mut e.light.whites, -22.0);
        add(&mut e.light.blacks, -4.0);
        add(&mut e.color.saturation, 53.0);
        add(&mut e.color.vibrance, -24.0);
        add(&mut e.curve.highlights, -5.0);
        add(&mut e.curve.lights, 10.0);
        add(&mut e.curve.darks, -1.0);
        add(&mut e.curve.shadows, -39.0);
    }
    "lc.neutral" => {
        add(&mut e.light.contrast, -18.0);
        add(&mut e.color.saturation, -10.0);
        add(&mut e.light.highlights, -10.0);
        add(&mut e.light.shadows, 8.0);
    }
    "lc.vivid" => {
        add(&mut e.light.contrast, 16.0);
        add(&mut e.color.saturation, 14.0);
        add(&mut e.color.vibrance, 14.0);
        add(&mut e.light.blacks, -6.0);
    }
    "lc.landscape" => {
        add(&mut e.light.contrast, 10.0);
        add(&mut e.color.vibrance, 10.0);
        add(&mut e.mixer.green.sat, 14.0);
        add(&mut e.mixer.aqua.sat, 10.0);
        add(&mut e.mixer.blue.sat, 14.0);
        add(&mut e.mixer.blue.lum, -6.0);
        add(&mut e.effects.clarity, 6.0);
    }
    "lc.portrait" => {
        add(&mut e.light.contrast, -6.0);
        add(&mut e.mixer.orange.sat, -8.0);
        add(&mut e.mixer.orange.lum, 6.0);
        add(&mut e.mixer.red.sat, -5.0);
        add(&mut e.effects.texture, -6.0);
    }
    "lc.mono" => {
        e.treatment = Treatment::Bw;
        add(&mut e.light.contrast, 8.0);
    }
    // ---- Film
    "lc.film.warm-print" => {
        add(&mut e.light.contrast, 6.0);
        add(&mut e.color.saturation, -4.0);
        add(&mut e.mixer.orange.lum, 4.0);
        fade(&mut e.curve.master, 0.04, 0.97, k);
        wheel(&mut e.grading.highlights, 40.0, 18.0, 0.0, k);
        wheel(&mut e.grading.shadows, 25.0, 8.0, 0.0, k);
    }
    "lc.film.cool-fade" => {
        add(&mut e.light.contrast, -8.0);
        add(&mut e.color.saturation, -10.0);
        fade(&mut e.curve.master, 0.07, 0.95, k);
        wheel(&mut e.grading.shadows, 210.0, 16.0, 0.0, k);
        wheel(&mut e.grading.highlights, 190.0, 6.0, 0.0, k);
    }
    "lc.film.golden-hour" => {
        add(&mut e.color.vibrance, 10.0);
        add(&mut e.curve.highlights, -8.0);
        add(&mut e.mixer.orange.sat, 8.0);
        add(&mut e.mixer.yellow.hue, -6.0);
        wheel(&mut e.grading.global, 45.0, 10.0, 0.0, k);
        wheel(&mut e.grading.highlights, 35.0, 20.0, 0.0, k);
    }
    "lc.film.faded-slide" => {
        add(&mut e.light.contrast, 14.0);
        add(&mut e.color.vibrance, 8.0);
        add(&mut e.color.saturation, 6.0);
        add(&mut e.curve.shadows, 10.0);
        fade(&mut e.curve.blue, 0.06, 1.0, k);
        fade(&mut e.curve.red, 0.0, 0.97, k);
    }
    // ---- Cinematic
    "lc.cine.teal-amber" => {
        add(&mut e.light.contrast, 10.0);
        add(&mut e.mixer.orange.sat, 6.0);
        add(&mut e.mixer.green.hue, 20.0);
        add(&mut e.mixer.green.sat, -20.0);
        add(&mut e.mixer.blue.hue, -8.0);
        wheel(&mut e.grading.shadows, 195.0, 30.0, 0.0, k);
        wheel(&mut e.grading.highlights, 38.0, 24.0, 0.0, k);
    }
    "lc.cine.night-blue" => {
        add(&mut e.light.contrast, 12.0);
        add(&mut e.color.saturation, -12.0);
        add(&mut e.curve.darks, -8.0);
        wheel(&mut e.grading.shadows, 220.0, 28.0, -4.0, k);
        wheel(&mut e.grading.midtones, 215.0, 10.0, 0.0, k);
    }
    "lc.cine.desert-heat" => {
        add(&mut e.light.contrast, 8.0);
        add(&mut e.curve.lights, 6.0);
        add(&mut e.mixer.blue.sat, -25.0);
        add(&mut e.mixer.aqua.sat, -20.0);
        wheel(&mut e.grading.global, 32.0, 16.0, 0.0, k);
        wheel(&mut e.grading.highlights, 48.0, 12.0, 0.0, k);
    }
    "lc.cine.neon-dusk" => {
        add(&mut e.light.contrast, 10.0);
        add(&mut e.color.vibrance, 18.0);
        add(&mut e.mixer.magenta.sat, 12.0);
        add(&mut e.mixer.purple.sat, 12.0);
        wheel(&mut e.grading.shadows, 265.0, 22.0, 0.0, k);
        wheel(&mut e.grading.highlights, 330.0, 14.0, 0.0, k);
    }
    // ---- Muted
    "lc.muted.matte-soft" => {
        add(&mut e.light.contrast, -12.0);
        add(&mut e.color.saturation, -14.0);
        add(&mut e.curve.highlights, -6.0);
        fade(&mut e.curve.master, 0.08, 0.96, k);
    }
    "lc.muted.bleached" => {
        add(&mut e.light.contrast, 22.0);
        add(&mut e.color.saturation, -38.0);
        add(&mut e.curve.lights, 6.0);
        add(&mut e.effects.clarity, 8.0);
    }
    "lc.muted.pastel-haze" => {
        add(&mut e.light.contrast, -18.0);
        add(&mut e.color.saturation, -20.0);
        add(&mut e.color.vibrance, 12.0);
        fade(&mut e.curve.master, 0.1, 1.0, k);
        wheel(&mut e.grading.highlights, 330.0, 6.0, 0.0, k);
        wheel(&mut e.grading.shadows, 200.0, 6.0, 0.0, k);
    }
    "lc.muted.quiet-green" => {
        add(&mut e.light.contrast, -4.0);
        add(&mut e.color.saturation, -8.0);
        add(&mut e.mixer.green.sat, -30.0);
        add(&mut e.mixer.green.hue, -10.0);
        add(&mut e.mixer.yellow.sat, -18.0);
        add(&mut e.mixer.aqua.sat, -15.0);
        fade(&mut e.curve.master, 0.04, 1.0, k);
    }
    // ---- B&W
    "lc.bw.mono-rich" => {
        e.treatment = Treatment::Bw;
        add(&mut e.light.contrast, 18.0);
        add(&mut e.curve.darks, -8.0);
        add(&mut e.curve.lights, 6.0);
        add(&mut e.bw_mix.red, 8.0);
        add(&mut e.bw_mix.orange, 10.0);
        add(&mut e.bw_mix.blue, -12.0);
    }
    "lc.bw.red-filter" => {
        e.treatment = Treatment::Bw;
        add(&mut e.light.contrast, 12.0);
        add(&mut e.bw_mix.red, 40.0);
        add(&mut e.bw_mix.orange, 30.0);
        add(&mut e.bw_mix.yellow, 10.0);
        add(&mut e.bw_mix.green, -20.0);
        add(&mut e.bw_mix.aqua, -30.0);
        add(&mut e.bw_mix.blue, -45.0);
    }
    "lc.bw.soft" => {
        e.treatment = Treatment::Bw;
        add(&mut e.light.contrast, -14.0);
        add(&mut e.bw_mix.orange, 12.0);
        fade(&mut e.curve.master, 0.06, 0.97, k);
    }
    "lc.bw.sepia" => {
        e.treatment = Treatment::Bw;
        add(&mut e.light.contrast, 6.0);
        fade(&mut e.curve.master, 0.04, 0.98, k);
        wheel(&mut e.grading.shadows, 28.0, 18.0, 0.0, k);
        wheel(&mut e.grading.highlights, 45.0, 14.0, 0.0, k);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_scale_with_amount_and_never_add_grain() {
        let mut s = DevelopSettings::default();
        s.light.contrast = 5.0;
        for id in LOOK_IDS {
            s.profile.id = (*id).into();
            let at = |a: f64| {
                let mut t = s.clone();
                t.profile.amount = a;
                effective(&t).into_owned()
            };
            let (half, full, double) = (at(50.0), at(100.0), at(200.0));
            // slider deltas are linear in the amount
            let d = |e: &DevelopSettings| e.light.contrast - s.light.contrast;
            assert!((d(&full) - 2.0 * d(&half)).abs() < 1e-9, "{id}");
            // (until the slider's range clamps it)
            if double.light.contrast.abs() < 100.0 {
                assert!((d(&double) - 2.0 * d(&full)).abs() < 1e-9, "{id}");
            }
            // wheels and point-curve fades grow with the amount
            let lift = |e: &DevelopSettings| e.curve.master.first().map_or(0.0, |p| p.y);
            for (a, b) in [(&half, &full), (&full, &double)] {
                assert!(a.grading.shadows.sat <= b.grading.shadows.sat + 1e-9, "{id}");
                assert!(a.grading.highlights.sat <= b.grading.highlights.sat + 1e-9, "{id}");
                assert!(lift(a) <= lift(b) + 1e-9, "{id}");
            }
            if lift(&full) > 0.0 {
                assert!((lift(&full) - 2.0 * lift(&half)).abs() < 1e-9, "{id}");
            }
            assert_eq!(full.grain, s.grain, "{id} adds no grain");
            assert_eq!(full.profile, s.profile, "{id}");
        }
    }

    fn with(id: &str, amount: f64) -> DevelopSettings {
        let mut s = DevelopSettings::default();
        s.profile.id = id.into();
        s.profile.amount = amount;
        s
    }

    #[test]
    fn every_listed_look_renders_as_a_profile_and_ids_that_are_no_look_do_not() {
        for id in LOOK_IDS {
            let s = with(id, 100.0);
            let e = effective(&s);
            assert!(matches!(e, Cow::Owned(_)), "{id} has no look: it renders as no profile");
            assert_ne!(*e, s, "{id} changes nothing at 100 %");
        }
        let mut seen = std::collections::HashSet::new();
        assert!(LOOK_IDS.iter().all(|id| seen.insert(*id)), "an id is listed twice");
        assert!(!LOOK_IDS.contains(&"lc.color"), "lc.color is the identity, not a look");
        for id in ["lc.color", "", "lc.nope", "lc.film.golden-hr", "LC.VIVID", "lc.vivid "] {
            let s = with(id, 100.0);
            assert!(matches!(effective(&s), Cow::Borrowed(_)), "{id:?} is no look and must leave the settings alone");
        }
    }

    #[test]
    fn black_and_white_looks_switch_the_treatment_at_any_amount_and_colour_looks_do_not() {
        let mut bw_looks = 0;
        for id in LOOK_IDS {
            let bw = is_bw_look(id);
            bw_looks += usize::from(bw);
            for amount in [1.0, 50.0, 100.0, 200.0] {
                let t = effective(&with(id, amount)).treatment;
                assert_eq!(t == Treatment::Bw, bw, "{id} at {amount} %: treatment {t:?}");
            }
        }
        assert!(bw_looks >= 2 && bw_looks < LOOK_IDS.len(), "the looks hold both kinds: {bw_looks} of {}", LOOK_IDS.len());
        // an id that is no look is no black-and-white look, whatever it begins with; so are the identity and nothing at all
        for id in ["lc.bw.nope", "lc.mono2", "lc.bw.", "LC.MONO", "lc.color", ""] {
            assert!(!is_bw_look(id), "{id:?}");
        }
    }

    fn near(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn a_looks_wheel_has_the_looks_hue_and_adds_to_the_users_tint_as_a_vector() {
        // warm-print's highlights: hue 40, saturation 18, scaled by the amount
        for (amount, sat) in [(100.0, 18.0), (50.0, 9.0), (200.0, 36.0)] {
            let h = effective(&with("lc.film.warm-print", amount)).grading.highlights;
            assert!(near(h.hue, 40.0) && near(h.sat, sat), "{amount} %: hue {} sat {}", h.hue, h.sat);
        }
        // on the user's own tint it is a vector sum: two equal vectors 50 degrees apart meet on the bisector, the
        // sum is 2 cos(25 deg) as long as either
        let mut s = with("lc.film.warm-print", 100.0);
        s.grading.highlights = Wheel { hue: 90.0, sat: 18.0, lum: 10.0 };
        let h = effective(&s).grading.highlights;
        assert!(near(h.hue, 65.0), "hue {}", h.hue);
        assert!(near(h.sat, 36.0 * 25f64.to_radians().cos()), "sat {}", h.sat);
        assert!(near(h.lum, 10.0), "a look with no luminance leaves the user's");
        // a hue below the look's, the sum goes the other way round the wheel (this is what swapping atan2's
        // arguments would mirror)
        s.grading.highlights = Wheel { hue: 10.0, sat: 18.0, lum: 0.0 };
        let h = effective(&s).grading.highlights;
        assert!(near(h.hue, 25.0), "hue {}", h.hue);
        // across the 0/360 seam: 350 (that is -10) and 40 meet at 15
        s.grading.highlights = Wheel { hue: 350.0, sat: 18.0, lum: 0.0 };
        let h = effective(&s).grading.highlights;
        assert!(near(h.hue, 15.0), "hue {}", h.hue);
        // opposite vectors cancel: no tint left, and the user's hue is kept rather than a rounding artefact
        s.grading.highlights = Wheel { hue: 220.0, sat: 18.0, lum: 0.0 };
        let h = effective(&s).grading.highlights;
        assert!(h.sat < 1e-6 && near(h.hue, 220.0), "hue {} sat {}", h.hue, h.sat);
        // saturation tops out at 100
        s.grading.highlights = Wheel { hue: 40.0, sat: 95.0, lum: 0.0 };
        assert!(near(effective(&s).grading.highlights.sat, 100.0));
        // an untinted wheel of a look with a luminance of its own gets it, scaled and clamped
        let n = effective(&with("lc.cine.night-blue", 100.0)).grading.shadows;
        assert!(near(n.lum, -4.0) && near(n.hue, 220.0) && near(n.sat, 28.0), "{n:?}");
        assert!(near(effective(&with("lc.cine.night-blue", 200.0)).grading.shadows.lum, -8.0));
    }

    #[test]
    fn a_fade_moves_both_ends_of_the_curve_with_the_amount() {
        let ends = |s: &DevelopSettings| {
            let m = &s.curve.master;
            (m.first().map_or(f64::NAN, |p| p.y), m.last().map_or(f64::NAN, |p| p.y))
        };
        // warm-print fades to black 0.04 and white 0.97 at 100 %
        for (amount, black, white) in [(50.0, 0.02, 0.985), (100.0, 0.04, 0.97), (200.0, 0.08, 0.94)] {
            let (b, w) = ends(&effective(&with("lc.film.warm-print", amount)));
            assert!(near(b, black) && near(w, white), "{amount} %: black {b} white {w}");
        }
        // a white level of 1.0 and a black level of 0 stay where they are at any amount
        let slide = effective(&with("lc.film.faded-slide", 200.0)).into_owned();
        let (blue, red) = (&slide.curve.blue, &slide.curve.red);
        assert!(near(blue.first().map_or(f64::NAN, |p| p.y), 0.12) && near(blue.last().map_or(f64::NAN, |p| p.y), 1.0));
        assert!(near(red.first().map_or(f64::NAN, |p| p.y), 0.0) && near(red.last().map_or(f64::NAN, |p| p.y), 0.94));
        // composed after the user's own curve: a midpoint at 0.7 goes to black + 0.7 (white - black)
        let mut s = with("lc.film.warm-print", 100.0);
        s.curve.master = vec![Point::new(0.0, 0.0), Point::new(0.5, 0.7), Point::new(1.0, 1.0)];
        let mid = effective(&s).curve.master.get(1).map_or(f64::NAN, |p| p.y);
        assert!(near(mid, 0.04 + 0.7 * (0.97 - 0.04)), "{mid}");
        // an empty curve is the identity before the fade
        let mut s = with("lc.film.warm-print", 100.0);
        s.curve.master.clear();
        let (b, w) = ends(&effective(&s));
        assert!(near(b, 0.04) && near(w, 0.97), "{b} {w}");
    }

    #[test]
    fn a_nan_or_out_of_range_amount_never_reaches_the_sliders() {
        let base = with("lc.vivid", 100.0);
        let full = effective(&base).into_owned();
        for amount in [f64::NAN, 0.0, -0.0, -1.0, -100.0, f64::NEG_INFINITY] {
            let s = with("lc.vivid", amount);
            assert!(matches!(effective(&s), Cow::Borrowed(_)), "amount {amount} renders no look");
        }
        // above 200 % is 200 %, and nothing but the amount's own field is touched
        let double = effective(&with("lc.vivid", 200.0)).into_owned();
        for amount in [200.5, 1000.0, f64::INFINITY] {
            let e = effective(&with("lc.vivid", amount)).into_owned();
            assert_eq!(e.light.contrast, double.light.contrast, "amount {amount}");
            assert_eq!(e.color.saturation, double.color.saturation);
        }
        assert!(double.light.contrast > full.light.contrast, "200 % is more than 100 %");
        for e in [&full, &double] {
            assert!(e.light.contrast.is_finite() && e.color.saturation.is_finite() && e.color.vibrance.is_finite());
        }
        // a tiny positive amount is a tiny look, not none
        let tiny = effective(&with("lc.vivid", 1e-6)).into_owned();
        assert!(tiny.light.contrast > 0.0 && tiny.light.contrast < 1e-3);
    }
}
