//! Develop's Edit sections: each draws its own controls, in the Edit panel and on the Modern layout's dock cards, and
//! the sections that depend on the photo, the grading mode or the tool profile keep their conditions.

use std::time::Duration;

use lcc_catalog::{MediaKind, Op, Photo, Source};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LccApp, Services};

pub(crate) const T: Duration = Duration::from_secs(20);
pub(crate) const SETTLE: Duration = Duration::from_secs(120);

/// A widget each section draws and no other section does.
pub(crate) const MARKS: &[(&str, &str)] = &[
    ("light", "slider:light.exposure"),
    ("primaries", "wheel:primaries-lift"),
    ("hsl", "curve:hsl"),
    ("levels", "button:levelsTab-master"),
    ("toneEq", "slider:toneEq.ev8"),
    ("curve", "slider:curve.shadows"),
    ("mixer", "button:colorMixerTab-mixer"),
    ("grading", "wheel:shadows"),
    ("detail", "slider:detail.sharpenAmount"),
    ("retouch", "retouch:skin"),
    ("optics", "slider:optics.distortion"),
    ("lensBlur", "check:lensBlur.enabled"),
    ("geometry", "button:upright-auto"),
    ("effects", "slider:vignette.amount"),
    ("calibration", "slider:calibration.redHue"),
    ("pluginFilters", "pluginFilterAddMenu"),
];

pub(crate) fn exec(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    h.settle(SETTLE);
    r["result"].clone()
}

pub(crate) fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.settle(SETTLE);
}

pub(crate) fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

/// The section headers on screen, top to bottom.
pub(crate) fn sections(h: &Headless) -> Vec<String> {
    let mut rows: Vec<(f32, String)> =
        h.app.widgets.iter().filter_map(|(w, r)| w.strip_prefix("section:").map(|k| (r.top(), k.to_string()))).collect();
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    rows.into_iter().map(|(_, k)| k).collect()
}

/// The marks on screen, of all the sections'.
pub(crate) fn marks_shown(h: &Headless) -> Vec<&'static str> {
    MARKS.iter().filter(|(_, w)| has(h, w)).map(|(k, _)| *k).collect()
}

pub(crate) fn session() -> lcc_engine::Session {
    lcc_engine::Session::with_demo()
}

/// Develop's Edit panel on a tall window, so every open section is laid out, in the grading `mode`.
pub(crate) fn develop(s: lcc_engine::Session, mode: &str, compact: bool) -> Headless {
    let app = LccApp::new(s, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1300.0, 6000.0], 1.0);
    let r = h.request("ui.set", json!({"module": "develop", "view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "view.gradingMode", json!({"mode": mode}));
    if compact {
        exec(&mut h, "view.compactLayout", json!({"on": true}));
    }
    h
}

/// The Modern layout in Develop, in the grading `mode`.
pub(crate) fn modern(mode: &str) -> Headless {
    let app = LccApp::new(session(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1280.0, 4000.0], 1.0);
    let id = h.app.session.visible_cloned()[0].0;
    exec(&mut h, "view.modernLayout", json!({"on": true}));
    exec(&mut h, "library.select", json!({"ids": [id]}));
    exec(&mut h, "module.develop", json!({}));
    exec(&mut h, "view.detail", json!({}));
    exec(&mut h, "view.gradingMode", json!({"mode": mode}));
    h
}

/// Opens the dock card of `group`'s section `key` and returns the section marks it shows.
pub(crate) fn card(h: &mut Headless, group: crate::modern_dock::Group, key: &str) -> Vec<&'static str> {
    exec(h, "modern.group", json!({"group": group.label()}));
    click(h, &format!("modern:more:{key}"));
    h.step();
    h.step();
    let shown = marks_shown(h);
    click(h, "modern:moreBack");
    shown
}

#[test]
fn each_edit_section_draws_its_own_controls_and_none_of_the_others() {
    for compact in [false, true] {
        let mut h = develop(session(), "witchcraft", compact);
        let order: Vec<&str> = MARKS.iter().map(|(k, _)| *k).collect();
        assert_eq!(sections(&h), order, "the sections top to bottom, compact {compact}");
        for (key, _) in MARKS {
            exec(&mut h, &format!("section.{key}"), json!({"solo": true}));
            assert_eq!(h.app.ui.open_sections, [*key], "compact {compact}");
            assert_eq!(marks_shown(&h), [*key], "{key} open alone, compact {compact}");
        }
    }
}

#[test]
fn each_dock_card_shows_its_sections_controls_and_none_of_the_others() {
    use crate::modern_dock::Group;
    for mode in ["eboda", "witchcraft"] {
        let mut h = modern(mode);
        let grading: &[&str] = if mode == "witchcraft" { &["primaries", "hsl"] } else { &["grading"] };
        for (group, key, want) in [
            (Group::Light, "light", &["light"][..]),
            (Group::Colour, "mixer", &["mixer"]),
            (Group::Colour, "grading", grading),
            (Group::Colour, "calibration", &["calibration"]),
            (Group::Tone, "levels", &["levels"]),
            (Group::Tone, "toneEq", &["toneEq"]),
            (Group::Tone, "curve", &["curve"]),
            (Group::Detail, "detail", &["detail"]),
            (Group::Detail, "retouch", &["retouch"]),
            (Group::Optics, "optics", &["optics"]),
            (Group::Optics, "geometry", &["geometry"]),
            (Group::Effects, "effects", &["effects"]),
            (Group::Effects, "pluginFilters", &["pluginFilters"]),
        ] {
            assert_eq!(card(&mut h, group, key), want, "{mode}: the {key} card");
        }
        exec(&mut h, "modern.group", json!({"group": Group::Light.label()}));
        click(&mut h, "modern:more:light");
        assert!(!has(&h, "button:treatment-bw"), "{mode}: the Basic card leaves the profile rows to their own card");
        click(&mut h, "modern:moreBack");
        // the profile and treatment rows, which in the Edit panel sit at the top of Basic
        exec(&mut h, "modern.group", json!({"group": Group::Light.label()}));
        click(&mut h, "modern:more:profile");
        assert!(has(&h, "icon:profileBrowser") && has(&h, "button:treatment-bw"), "{mode}: the profile card");
        assert!(marks_shown(&h).is_empty(), "{mode}: the profile card has no section's controls: {:?}", marks_shown(&h));
    }
}

#[test]
fn primaries_and_hsl_curves_need_witchcraft_and_hsl_curves_a_colour_photo() {
    let mut h = develop(session(), "eboda", false);
    let s = sections(&h);
    assert!(!s.iter().any(|k| k == "primaries" || k == "hsl"), "eboda: {s:?}");
    assert!(s.iter().any(|k| k == "grading"), "eboda keeps Color Grading: {s:?}");

    exec(&mut h, "view.gradingMode", json!({"mode": "witchcraft"}));
    let s = sections(&h);
    assert!(s.iter().any(|k| k == "primaries") && s.iter().any(|k| k == "hsl"), "witchcraft: {s:?}");

    exec(&mut h, "develop.quickSet", json!({"treatment": "bw"}));
    let s = sections(&h);
    assert!(s.iter().any(|k| k == "primaries"), "black and white keeps Primaries: {s:?}");
    assert!(!s.iter().any(|k| k == "hsl"), "black and white has no HSL Curves: {s:?}");
}

#[test]
fn the_custom_section_is_there_only_while_the_tool_profile_has_custom_sliders() {
    let mut h = develop(session(), "eboda", false);
    exec(&mut h, "view.toolProfileEdit", json!({"op": "new", "name": "Mine"}));
    assert!(!sections(&h).iter().any(|k| k == "custom"), "{:?}", sections(&h));
    exec(&mut h, "view.toolProfileEdit", json!({"op": "custom", "items": ["vignette.amount"]}));
    assert_eq!(sections(&h).first().map(String::as_str), Some("custom"), "{:?}", sections(&h));
    exec(&mut h, "view.toolProfileEdit", json!({"op": "custom", "items": []}));
    assert!(!sections(&h).iter().any(|k| k == "custom"), "emptied: {:?}", sections(&h));
}

#[test]
fn on_a_video_the_sections_it_cannot_take_say_so_and_the_others_do_not() {
    let mut s = session();
    let id = s.catalog.alloc_photo_id();
    let mut clip = Photo::new(id, Source::Demo { scene: 0 }, "CLIP.MP4", "MP4", 600, 400, "2026-09-28T09:30:00");
    clip.kind = MediaKind::Video;
    clip.duration = Some(65.0);
    s.catalog.apply(Op::AddPhoto { photo: Box::new(clip) }).expect("add a clip");
    let mut h = develop(s, "eboda", false);
    exec(&mut h, "library.select", json!({"ids": [id.0]}));
    assert!(crate::video_ui::photo_is_video(&h.app, id));
    let note = crate::i18n::tr(crate::video_ui::NOT_FOR_VIDEO).to_string();
    for (key, allowed) in [("light", true), ("curve", true), ("detail", false), ("effects", false)] {
        assert_eq!(crate::video_ui::section_allowed(key), allowed, "{key}");
        exec(&mut h, &format!("section.{key}"), json!({"solo": true}));
        let r = h.request("ui.hoverWidget", json!({"id": format!("section:{key}")}), T);
        assert_eq!(r["ok"], true, "{r}");
        let said = h.step_until(Duration::from_secs(3), |h| h.painted_text().contains(&note));
        assert_eq!(said, !allowed, "{key}: the header says \"{note}\" only for a section video can't take");
    }
}

#[test]
fn a_tool_profile_hides_a_section_in_the_edit_panel_but_not_on_a_dock_card() {
    for compact in [false, true] {
        let mut h = develop(session(), "eboda", compact);
        exec(&mut h, "view.toolProfileEdit", json!({"op": "new", "name": "Mine"}));
        assert!(sections(&h).iter().any(|k| k == "curve"), "compact {compact}");
        exec(&mut h, "view.toolProfileEdit", json!({"op": "group", "group": "curve", "on": false}));
        let s = sections(&h);
        assert!(!s.iter().any(|k| k == "curve"), "compact {compact}: {s:?}");
        assert!(s.iter().any(|k| k == "detail"), "compact {compact}: the others stay: {s:?}");
    }
    let mut h = modern("eboda");
    exec(&mut h, "view.toolProfileEdit", json!({"op": "new", "name": "Mine"}));
    exec(&mut h, "view.toolProfileEdit", json!({"op": "group", "group": "curve", "on": false}));
    assert_eq!(card(&mut h, crate::modern_dock::Group::Tone, "curve"), ["curve"], "a dock card shows all of its section");
}

#[test]
fn on_a_video_a_dock_card_of_a_section_it_cannot_take_ignores_its_sliders() {
    use crate::modern_dock::Group;
    let mut s = session();
    let id = s.catalog.alloc_photo_id();
    let mut clip = Photo::new(id, Source::Demo { scene: 0 }, "CLIP.MP4", "MP4", 600, 400, "2026-09-28T09:30:00");
    clip.kind = MediaKind::Video;
    clip.duration = Some(65.0);
    s.catalog.apply(Op::AddPhoto { photo: Box::new(clip) }).expect("add a clip");
    let app = LccApp::new(s, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1280.0, 4000.0], 1.0);
    exec(&mut h, "view.modernLayout", json!({"on": true}));
    exec(&mut h, "library.select", json!({"ids": [id.0]}));
    exec(&mut h, "module.develop", json!({}));
    exec(&mut h, "view.detail", json!({}));
    for (group, key, control, allowed) in [(Group::Light, "light", "light.exposure", true), (Group::Effects, "effects", "vignette.amount", false)] {
        exec(&mut h, "modern.group", json!({"group": group.label()}));
        click(&mut h, &format!("modern:more:{key}"));
        let id = format!("slider:{control}");
        let track = h.app.widgets.iter().rev().find(|(w, _)| *w == id).map(|(_, r)| *r).expect("the slider on the card");
        let at = track.center();
        let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        h.app.synthetic.push(egui::Event::PointerMoved(at));
        h.step();
        h.app.synthetic.push(button(true));
        h.step();
        for i in 1..=10 {
            h.app.synthetic.push(egui::Event::PointerMoved(at + egui::vec2(i as f32 * 4.0, 0.0)));
            h.step();
        }
        let dragging = h.app.ui.dragging_control.clone();
        h.app.synthetic.push(button(false));
        h.step();
        h.settle(SETTLE);
        assert_eq!(dragging.as_deref() == Some(control), allowed, "{control} on a video's {key} card: dragging {dragging:?}");
        click(&mut h, "modern:moreBack");
    }
}
