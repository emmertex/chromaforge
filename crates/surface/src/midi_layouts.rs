//! Built-in layouts for MIDI controllers we know: their controls' names and how they send, and
//! starting bindings, so a known controller works as soon as it is plugged in. Its port is used
//! without asking ([`crate::midi::known_port`]); the first time it shows up its layout is added to
//! the active profile ([`apply`]): only controls with nothing bound get a binding, so a setup the
//! user made stays as it is.
//!
//! Layouts come from the makers' published MIDI maps (named in each layout) and from the bindings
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
    /// Words that, all found in a port name (case ignored), mean this controller.
    pub port_words: &'static [&'static str],
    /// Control id → how it sends and its name.
    pub controls: Vec<(String, MidiControl)>,
    /// Control id → its starting binding.
    pub bindings: Vec<(String, Binding)>,
}

impl MidiLayout {
    /// Whether port `name` is this controller's.
    pub fn matches(&self, name: &str) -> bool {
        let name = name.to_lowercase();
        self.port_words.iter().all(|w| name.contains(&w.to_lowercase()))
    }
}

fn control(mode: CcMode, name: String) -> MidiControl {
    MidiControl { mode, name }
}

fn reset(target: &str) -> Binding {
    Binding::command_with("develop.resetControl", json!({ "control": target }))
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
    let a = ["light.exposure", "light.contrast", "light.highlights", "light.shadows", "light.whites", "light.blacks", "wb.temp", "wb.tint"];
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
    let flag = |f: &str| Binding::command_with("photo.flag", json!({ "flag": f }));
    let rate = |n: u8| Binding::command_with("photo.rate", json!({ "rating": n }));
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
        Some(Binding::command("view.filmstrip")),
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

/// Every built-in layout.
pub fn layouts() -> Vec<MidiLayout> {
    vec![x_touch_mini()]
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
        for name in ["X-TOUCH", "X-Touch Extender", "nanoKONTROL2", ""] {
            assert!(for_port(name).is_none(), "{name}");
        }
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
        s.midi.controls.insert("midi.cc.11.2".into(), MidiControl { mode: CcMode::TwosComplement, name: "Mine".into() });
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
}
