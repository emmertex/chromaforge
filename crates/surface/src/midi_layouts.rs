//! Built-in layouts for MIDI controllers we know: their controls' names and how they send, and
//! starting bindings, so a known controller works as soon as it is plugged in. Its port is used
//! without asking ([`crate::midi::known_port`]); the first time it shows up its layout is added to
//! the active profile ([`apply`]): only controls with nothing bound get a binding, so a setup the
//! user made stays as it is.
//!
//! Layouts come from the makers' published MIDI maps and from the bindings
//! photographers commonly give these controllers in Lightroom (MIDI2LR community kits, read as a
//! reference for which values go where).

use serde_json::json;

use crate::Binding;
use crate::midi::{CcMode, MidiControl};
use crate::settings::SurfaceSettings;

/// A controller with a built-in layout.
#[derive(Clone, Debug)]
pub struct MidiLayout {
    /// Stable id (`settings.midi.layouts` records the ones added).
    pub id: &'static str,
    /// The name people know it by.
    pub name: &'static str,
    /// Words that, all found in a port name (case, spaces and dashes ignored), mean this controller.
    pub port_words: &'static [&'static str],
    /// Control id → how it sends and its name.
    pub controls: Vec<(String, MidiControl)>,
    /// Control id → its starting binding.
    pub bindings: Vec<(String, Binding)>,
}

impl MidiLayout {
    /// Whether port `name` is this controller's.
    pub fn matches(&self, name: &str) -> bool {
        let name = squash(name);
        !name.is_empty() && self.port_words.iter().all(|w| name.contains(&squash(w)))
    }
}

/// `s` in lower case with only its letters and digits ("MIDI Mix", "MIDImix" and "midi-mix" agree).
fn squash(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn control(mode: CcMode, name: String) -> MidiControl {
    MidiControl { mode, name, ..Default::default() }
}

fn reset(target: &str) -> Binding {
    Binding::command_with("develop.resetControl", json!({ "control": target }))
}

fn flag(f: &str) -> Binding {
    Binding::command_with("photo.flag", json!({ "flag": f }))
}

fn rate(n: u8) -> Binding {
    Binding::command_with("photo.rate", json!({ "rating": n }))
}

/// The Basic panel's values, left to right as photographers put them on eight faders.
const BASIC: [&str; 8] =
    ["light.exposure", "light.contrast", "light.highlights", "light.shadows", "light.whites", "light.blacks", "wb.temp", "wb.tint"];

/// Five ratings, then pick, reject and unflag: eight buttons for culling.
fn culling() -> [Binding; 8] {
    [rate(1), rate(2), rate(3), rate(4), rate(5), flag("pick"), flag("reject"), flag("none")]
}

/// Behringer X-Touch Mini in its Standard mode (as it ships), from Behringer's X-Touch Mini Quick
/// Start Guide, MIDI map: everything on channel 11. Layer A: encoders CC 1–8 (absolute 0–127),
/// encoder pushes notes 0–7, buttons notes 8–23 (top row 8–15, bottom row 16–23), fader CC 9.
/// Layer B: encoders CC 11–18, pushes notes 24–31, buttons notes 32–47, fader CC 10. The layer
/// buttons switch on the device: layer B sends other numbers, so both layers are bound at once.
fn x_touch_mini() -> MidiLayout {
    const CH: u8 = 11;
    let cc = |n: u8| format!("midi.cc.{CH}.{n}");
    let note = |n: u8| format!("midi.note.{CH}.{n}");
    let mut controls = Vec::new();
    let mut bindings = Vec::new();
    // knob values: layer A the Basic panel (as the community's favourite kit), layer B presence and detail
    let a = BASIC;
    let b = [
        "effects.texture",
        "effects.clarity",
        "effects.dehaze",
        "color.vibrance",
        "color.saturation",
        "detail.sharpenAmount",
        "detail.nrLuminance",
        "detail.sharpenMasking",
    ];
    for (layer, first_cc, first_push, values) in [("A", 1u8, 0u8, a), ("B", 11, 24, b)] {
        for (i, target) in (0u8..).zip(values) {
            let k = i + 1;
            controls.push((cc(first_cc + i), control(CcMode::Absolute, format!("Knob {k} {layer}"))));
            controls.push((note(first_push + i), control(CcMode::Absolute, format!("Knob {k} {layer} push"))));
            bindings.push((cc(first_cc + i), Binding::value(target)));
            bindings.push((note(first_push + i), reset(target)));
        }
    }
    // buttons: layer A culling and history, layer B tools and views
    let buttons_a: Vec<Option<Binding>> = vec![
        Some(Binding::command("library.previous")),
        Some(Binding::command("library.next")),
        Some(flag("pick")),
        Some(flag("reject")),
        Some(flag("none")),
        Some(Binding::command("view.beforeAfter")),
        Some(Binding::command("edit.undo")),
        Some(Binding::command("edit.redo")),
        Some(rate(1)),
        Some(rate(2)),
        Some(rate(3)),
        Some(rate(4)),
        Some(rate(5)),
        Some(Binding::command("develop.copy")),
        Some(Binding::command("develop.paste")),
        Some(Binding::command("develop.autoSync")),
    ];
    let buttons_b: Vec<Option<Binding>> = vec![
        Some(Binding::command("panel.edit")),
        Some(Binding::command("panel.crop")),
        Some(Binding::command("panel.masking")),
        Some(Binding::command("panel.remove")),
        Some(Binding::command("tool.brush")),
        Some(Binding::command("tool.linear")),
        Some(Binding::command("tool.radial")),
        Some(Binding::command("develop.treatment")),
        Some(Binding::command("develop.pastePrevious")),
        Some(Binding::command("develop.reset")),
        Some(Binding::command("view.clipping")),
        Some(Binding::command("view.maskOverlay")),
        Some(Binding::command("panel.bottom")),
        None,
        None,
        None,
    ];
    for (layer, first, list) in [("A", 8u8, buttons_a), ("B", 32, buttons_b)] {
        for (i, binding) in (0u8..).zip(list) {
            controls.push((note(first + i), control(CcMode::Absolute, format!("Button {} {layer}", i + 1))));
            if let Some(b) = binding {
                bindings.push((note(first + i), b));
            }
        }
    }
    controls.push((cc(9), control(CcMode::Absolute, "Fader A".into())));
    controls.push((cc(10), control(CcMode::Absolute, "Fader B".into())));
    bindings.push((cc(9), Binding::value("light.exposure")));
    bindings.push((cc(10), Binding::value("color.saturation")));
    MidiLayout { id: "behringer.xTouchMini", name: "Behringer X-Touch Mini", port_words: &["x-touch", "mini"], controls, bindings }
}

/// Korg nanoKONTROL2 in its CC mode (hold SET MARKER and CYCLE while plugging it in), from the
/// CC numbers it sends as it ships, channel 1: faders CC 0–7, knobs CC 16–23, S buttons CC 32–39,
/// M CC 48–55, R CC 64–71; transport Play 41, Stop 42, Rewind 43, Fast forward 44, Record 45,
/// Cycle 46, Track ◂ 58, Track ▸ 59, Marker Set 60, Marker ◂ 61, Marker ▸ 62. Everything is
/// absolute; the buttons send 127 on press and 0 on release. Their lights follow the app only in
/// the device's External LED mode (Korg's KONTROL Editor, LED Mode).
fn nano_kontrol2() -> MidiLayout {
    let cc = |n: u8| format!("midi.cc.1.{n}");
    let mut controls = Vec::new();
    let mut bindings = Vec::new();
    let knobs = [
        "effects.texture",
        "effects.clarity",
        "effects.dehaze",
        "color.vibrance",
        "color.saturation",
        "detail.sharpenAmount",
        "detail.nrLuminance",
        "vignette.amount",
    ];
    for (i, ((fader, knob), cull)) in (0u8..).zip(BASIC.into_iter().zip(knobs).zip(culling())) {
        let k = i + 1;
        controls.push((cc(i), control(CcMode::Absolute, format!("Fader {k}"))));
        controls.push((cc(16 + i), control(CcMode::Absolute, format!("Knob {k}"))));
        controls.push((cc(32 + i), control(CcMode::Button, format!("S {k}"))));
        controls.push((cc(48 + i), control(CcMode::Button, format!("M {k}"))));
        controls.push((cc(64 + i), control(CcMode::Button, format!("R {k}"))));
        bindings.push((cc(i), Binding::value(fader)));
        bindings.push((cc(16 + i), Binding::value(knob)));
        // S resets the strip's fader, M its knob, R culls
        bindings.push((cc(32 + i), reset(fader)));
        bindings.push((cc(48 + i), reset(knob)));
        bindings.push((cc(64 + i), cull));
    }
    let transport = [
        (58, "Track left", Binding::command("library.previous")),
        (59, "Track right", Binding::command("library.next")),
        (46, "Cycle", Binding::command("develop.autoSync")),
        (60, "Marker set", Binding::command("develop.copy")),
        (61, "Marker left", Binding::command("develop.paste")),
        (62, "Marker right", Binding::command("develop.pastePrevious")),
        (43, "Rewind", Binding::command("edit.undo")),
        (44, "Fast forward", Binding::command("edit.redo")),
        (42, "Stop", Binding::command("view.clipping")),
        (41, "Play", Binding::command("view.beforeAfter")),
        (45, "Record", Binding::command("view.maskOverlay")),
    ];
    for (n, name, b) in transport {
        controls.push((cc(n), control(CcMode::Button, name.into())));
        bindings.push((cc(n), b));
    }
    MidiLayout { id: "korg.nanoKontrol2", name: "Korg nanoKONTROL2", port_words: &["nanokontrol2"], controls, bindings }
}

/// Akai MIDImix as it ships, channel 1. Strips 1–8 each have three knobs and a fader:
/// knobs CC 16–18 / fader 19, 20–22 / 23, 24–26 / 27, 28–30 / 31, 46–48 / 49, 50–52 / 53,
/// 54–56 / 57, 58–60 / 61; master fader CC 62. Mute buttons notes 1, 4, … 22; the same with Solo
/// held notes 2, 5, … 23; Rec Arm notes 3, 6, … 24; Bank Left 25, Bank Right 26, Solo 27. Knobs
/// and faders are absolute. A button's light comes on with its note at velocity 127 and goes off
/// at 0.
fn midimix() -> MidiLayout {
    let cc = |n: u8| format!("midi.cc.1.{n}");
    let note = |n: u8| format!("midi.note.1.{n}");
    let mut controls = Vec::new();
    let mut bindings = Vec::new();
    // top row presence and effects, middle row detail, bottom row the rest of vignette and colour noise
    let top = [
        "effects.texture",
        "effects.clarity",
        "effects.dehaze",
        "color.vibrance",
        "color.saturation",
        "vignette.amount",
        "grain.amount",
        "grain.size",
    ];
    let middle = [
        "detail.sharpenAmount",
        "detail.sharpenRadius",
        "detail.sharpenDetail",
        "detail.sharpenMasking",
        "detail.nrLuminance",
        "detail.nrDetail",
        "detail.nrContrast",
        "detail.nrColor",
    ];
    let bottom = [
        Some("vignette.midpoint"),
        Some("vignette.roundness"),
        Some("vignette.feather"),
        Some("vignette.highlights"),
        Some("detail.nrColorDetail"),
        Some("detail.nrColorSmoothness"),
        None,
        None,
    ];
    let firsts: [u8; 8] = [16, 20, 24, 28, 46, 50, 54, 58];
    let knobs = top.into_iter().zip(middle).zip(bottom);
    let strips = (0u8..).zip(firsts).zip(knobs).zip(BASIC).zip(culling());
    for ((((i, first), ((t, m), b)), fader), cull) in strips {
        let k = i + 1;
        for (r, (row, target)) in (0u8..).zip([("top", Some(t)), ("middle", Some(m)), ("bottom", b)]) {
            controls.push((cc(first + r), control(CcMode::Absolute, format!("Knob {k} {row}"))));
            if let Some(t) = target {
                bindings.push((cc(first + r), Binding::value(t)));
            }
        }
        controls.push((cc(first + 3), control(CcMode::Absolute, format!("Fader {k}"))));
        bindings.push((cc(first + 3), Binding::value(fader)));
        let mute = 1 + 3 * i;
        controls.push((note(mute), control(CcMode::Absolute, format!("Mute {k}"))));
        controls.push((note(mute + 1), control(CcMode::Absolute, format!("Mute {k} with Solo"))));
        controls.push((note(mute + 2), control(CcMode::Absolute, format!("Rec Arm {k}"))));
        // Mute resets the strip's fader, Rec Arm culls
        bindings.push((note(mute), reset(fader)));
        bindings.push((note(mute + 2), cull));
    }
    controls.push((cc(62), control(CcMode::Absolute, "Master fader".into())));
    bindings.push((cc(62), Binding::value("light.exposure")));
    for (n, name, b) in [
        (25, "Bank Left", Binding::command("library.previous")),
        (26, "Bank Right", Binding::command("library.next")),
        (27, "Solo", Binding::command("view.beforeAfter")),
    ] {
        controls.push((note(n), control(CcMode::Absolute, name.into())));
        bindings.push((note(n), b));
    }
    MidiLayout { id: "akai.midimix", name: "Akai MIDImix", port_words: &["midimix"], controls, bindings }
}

/// Every built-in layout.
pub fn layouts() -> Vec<MidiLayout> {
    vec![x_touch_mini(), nano_kontrol2(), midimix()]
}

/// The layout of the controller on port `name`, if we know it.
pub fn for_port(name: &str) -> Option<MidiLayout> {
    layouts().into_iter().find(|l| l.matches(name))
}

/// The layout with id `id`.
pub fn by_id(id: &str) -> Option<MidiLayout> {
    layouts().into_iter().find(|l| l.id == id)
}

/// Add `layout` to `settings`: its controls' names and modes where Settings has none, and its
/// bindings to the active profile's All pages where the control has nothing bound. Records the
/// layout as added. Returns how many bindings it added.
pub fn apply(settings: &mut SurfaceSettings, layout: &MidiLayout) -> usize {
    for (id, c) in &layout.controls {
        if !settings.midi.controls.contains_key(id) && settings.midi.controls.len() < crate::midi::MAX_CONTROLS {
            settings.midi.controls.insert(id.clone(), c.clone());
        }
    }
    settings.midi.layouts.insert(layout.id.to_string());
    let name = settings.profile.clone();
    let Some(profile) = settings.profiles.iter_mut().find(|p| p.name == name) else { return 0 };
    let mut added = 0;
    for (id, b) in &layout.bindings {
        let bound = profile.base.contains_key(id) || profile.pages.iter().any(|p| p.bindings.contains_key(id));
        if !bound {
            profile.base.insert(id.clone(), b.clone());
            added += 1;
        }
    }
    added
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_x_touch_mini_is_known_by_its_port_names() {
        for name in ["X-TOUCH MINI", "X-TOUCH MINI 0", "MIDIIN2 (X-TOUCH MINI)", "x-touch mini"] {
            assert_eq!(for_port(name).map(|l| l.id), Some("behringer.xTouchMini"), "{name}");
        }
        for name in ["X-TOUCH", "X-Touch Extender", "nanoKONTROL", "nanoKEY2", ""] {
            assert!(for_port(name).is_none(), "{name}");
        }
    }

    #[test]
    fn the_nanokontrol2_and_midimix_are_known_by_their_port_names() {
        for name in ["nanoKONTROL2", "nanoKONTROL2 SLIDER/KNOB", "nanoKONTROL2 1 SLIDER/KNOB", "NANOKONTROL2"] {
            assert_eq!(for_port(name).map(|l| l.id), Some("korg.nanoKontrol2"), "{name}");
        }
        for name in ["MIDI Mix", "MIDImix", "Akai MIDImix 0", "MIDIIN2 (MIDI Mix)"] {
            assert_eq!(for_port(name).map(|l| l.id), Some("akai.midimix"), "{name}");
        }
    }

    #[test]
    fn every_layout_binds_only_what_it_names_and_values_the_surface_knows() {
        let all = layouts();
        let ids: std::collections::BTreeSet<&str> = all.iter().map(|l| l.id).collect();
        assert_eq!(ids.len(), all.len(), "ids are unique");
        for l in &all {
            assert!(by_id(l.id).is_some());
            let names: std::collections::BTreeSet<&str> = l.controls.iter().map(|(id, _)| id.as_str()).collect();
            assert_eq!(names.len(), l.controls.len(), "{}: each control once", l.id);
            let bound: std::collections::BTreeSet<&str> = l.bindings.iter().map(|(id, _)| id.as_str()).collect();
            assert_eq!(bound.len(), l.bindings.len(), "{}: each control bound once", l.id);
            for (id, b) in &l.bindings {
                assert!(names.contains(id.as_str()), "{}: {id} is bound but not named", l.id);
                if let Binding::Value { target } = b {
                    assert!(crate::targets::target_spec(target).is_some(), "{}: {target}", l.id);
                }
            }
            for (id, c) in &l.controls {
                assert!(crate::midi::parse_id(id).is_some(), "{id}");
                assert!(!c.name.is_empty() && c.name.chars().count() <= 40, "{id}");
            }
        }
    }

    #[test]
    fn the_nanokontrol2_layout_follows_its_cc_map() {
        let l = nano_kontrol2();
        // 8 × (fader, knob, S, M, R) + 11 transport buttons
        assert_eq!(l.controls.len(), 51);
        let get = |id: &str| l.bindings.iter().find(|(i, _)| i == id).map(|(_, b)| b.clone());
        assert_eq!(get("midi.cc.1.0"), Some(Binding::value("light.exposure")));
        assert_eq!(get("midi.cc.1.7"), Some(Binding::value("wb.tint")));
        assert_eq!(get("midi.cc.1.16"), Some(Binding::value("effects.texture")));
        assert_eq!(get("midi.cc.1.32"), Some(reset("light.exposure")), "S resets its fader");
        assert_eq!(get("midi.cc.1.48"), Some(reset("effects.texture")), "M resets its knob");
        assert_eq!(get("midi.cc.1.64"), Some(rate(1)));
        assert_eq!(get("midi.cc.1.59"), Some(Binding::command("library.next")));
        let mode = |id: &str| l.controls.iter().find(|(i, _)| i == id).map(|(_, c)| c.mode);
        assert_eq!(mode("midi.cc.1.0"), Some(CcMode::Absolute));
        assert_eq!(mode("midi.cc.1.32"), Some(CcMode::Button), "buttons press on 127 and release on 0, and can be lit");
        assert_eq!(mode("midi.cc.1.41"), Some(CcMode::Button));
    }

    #[test]
    fn the_midimix_layout_follows_akais_map() {
        let l = midimix();
        // 8 × (3 knobs, fader, Mute, Mute with Solo, Rec Arm) + master + Bank Left, Bank Right, Solo
        assert_eq!(l.controls.len(), 60);
        let get = |id: &str| l.bindings.iter().find(|(i, _)| i == id).map(|(_, b)| b.clone());
        assert_eq!(get("midi.cc.1.19"), Some(Binding::value("light.exposure")), "strip 1 fader");
        assert_eq!(get("midi.cc.1.49"), Some(Binding::value("light.whites")), "strip 5 fader");
        assert_eq!(get("midi.cc.1.61"), Some(Binding::value("wb.tint")), "strip 8 fader");
        assert_eq!(get("midi.cc.1.46"), Some(Binding::value("color.saturation")), "strip 5 top knob");
        assert_eq!(get("midi.cc.1.17"), Some(Binding::value("detail.sharpenAmount")), "strip 1 middle knob");
        assert_eq!(get("midi.cc.1.62"), Some(Binding::value("light.exposure")), "master");
        assert_eq!(get("midi.note.1.1"), Some(reset("light.exposure")), "Mute resets its fader");
        assert_eq!(get("midi.note.1.24"), Some(flag("none")), "strip 8 Rec Arm");
        assert_eq!(get("midi.note.1.26"), Some(Binding::command("library.next")));
        assert!(get("midi.note.1.2").is_none(), "Mute with Solo is left free");
        assert!(l.controls.iter().all(|(_, c)| c.mode == CcMode::Absolute));
    }

    #[test]
    fn the_x_touch_mini_layout_follows_behringers_midi_map() {
        let l = x_touch_mini();
        let ids: std::collections::BTreeSet<&str> = l.controls.iter().map(|(id, _)| id.as_str()).collect();
        // 2 layers × (8 encoders + 8 pushes + 16 buttons + 1 fader)
        assert_eq!(ids.len(), 66);
        assert!(ids.iter().all(|id| crate::midi::parse_id(id).is_some_and(|(_, ch, _)| ch == 11)), "everything on channel 11");
        for id in ["midi.cc.11.1", "midi.cc.11.8", "midi.cc.11.11", "midi.cc.11.18", "midi.cc.11.9", "midi.cc.11.10"] {
            assert!(ids.contains(id), "{id}");
        }
        for n in (0..=47).map(|n| format!("midi.note.11.{n}")) {
            assert!(ids.contains(n.as_str()), "{n}");
        }
        let get = |id: &str| l.bindings.iter().find(|(i, _)| i == id).map(|(_, b)| b.clone());
        assert_eq!(get("midi.cc.11.1"), Some(Binding::value("light.exposure")));
        assert_eq!(get("midi.note.11.0"), Some(reset("light.exposure")), "a push puts its knob's value back");
        assert_eq!(get("midi.cc.11.11"), Some(Binding::value("effects.texture")));
        assert_eq!(get("midi.note.11.9"), Some(Binding::command("library.next")));
        assert!(l.controls.iter().all(|(_, c)| c.name.chars().count() <= 40));
        // every value it binds is one the surface knows
        for (_, b) in &l.bindings {
            if let Binding::Value { target } = b {
                assert!(crate::targets::target_spec(target).is_some(), "{target}");
            }
        }
    }

    #[test]
    fn applying_keeps_what_the_user_bound() {
        let mut s = SurfaceSettings::default();
        let name = s.profile.clone();
        let p = s.profiles.iter_mut().find(|p| p.name == name).unwrap();
        p.base.insert("midi.cc.11.1".into(), Binding::value("effects.clarity"));
        s.midi.controls.insert("midi.cc.11.2".into(), MidiControl { mode: CcMode::TwosComplement, name: "Mine".into(), ..Default::default() });
        let layout = x_touch_mini();
        let added = apply(&mut s, &layout);
        assert_eq!(added, layout.bindings.len() - 1);
        let p = s.active_profile().unwrap();
        assert_eq!(p.base["midi.cc.11.1"], Binding::value("effects.clarity"), "the user's binding stays");
        assert_eq!(p.base["midi.cc.11.2"], Binding::value("light.contrast"));
        assert_eq!(s.midi.controls["midi.cc.11.2"].name, "Mine", "the user's control settings stay");
        assert_eq!(s.midi.controls["midi.cc.11.3"].name, "Knob 3 A");
        assert!(s.midi.layouts.contains("behringer.xTouchMini"));
        assert_eq!(apply(&mut s, &layout), 0, "a second time adds nothing");
    }

    #[test]
    fn the_filmstrip_button_of_a_built_in_layout_is_the_one_with_an_icon() {
        for layout in layouts() {
            let mut s = crate::settings::SurfaceSettings::default();
            apply(&mut s, &layout);
            let p = s.active_profile().unwrap();
            for b in p.base.values() {
                assert_ne!(b, &crate::binding::Binding::command("view.filmstrip"), "{}", layout.name);
            }
        }
        assert!(crate::icons::icon_for(&crate::binding::Binding::command("panel.bottom")).is_some());
    }
}
