//! The Develop panel's fixes of review b64b, first half (the Edit panel: sliders, sections, white balance, Detail,
//! Lens Corrections, the histogram, the curves, Point Color).

use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::toast::ToastKind;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn app() -> LccApp {
    LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() })
}

/// The Edit panel of the demo photo, with the Basic section open.
fn edit_panel() -> Headless {
    let mut h = Headless::new(app(), [1400.0, 3200.0], 1.0);
    let id = h.app.session.visible_cloned()[0].0;
    assert_eq!(h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id]}}), T)["ok"], true);
    assert_eq!(h.request("ui.set", json!({"view": "detail", "right": "edit"}), T)["ok"], true);
    h.app.ui.open_sections = vec!["light".to_string()];
    h.settle(SETTLE);
    h
}

fn ask(h: &mut Headless, method: &str, params: Value) {
    let r = h.request(method, params.clone(), T);
    assert_eq!(r["ok"], true, "{method} {params}: {r}");
    h.settle(SETTLE);
}

fn command(h: &mut Headless, id: &str, params: Value) {
    ask(h, "engine.execute", json!({"command": id, "params": params}));
}

fn widget(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
}

fn disabled(h: &Headless) -> Vec<String> {
    let id = h.app.session.active().expect("a photo is open");
    h.app.session.develop_of(id).unwrap_or_default().disabled_sections.clone()
}

fn errors(app: &LccApp) -> Vec<String> {
    app.ui.toasts.iter().filter(|t| t.kind == ToastKind::Error).map(|t| t.text.clone()).collect()
}

/// Runs `f` inside one egui pass.
fn in_pass<R>(ctx: &egui::Context, f: impl FnOnce(&egui::Context) -> R) -> R {
    let mut out = None;
    let mut f = Some(f);
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        if let Some(f) = f.take() {
            out = Some(f(ui.ctx()));
        }
    });
    output.textures_delta.clear();
    out.expect("the pass ran")
}

// ------------------------------------------------------------------------------------------------ sliders (#01)

/// #01 (#155, #209): the slider chokepoint tells of a command that fails (one toast for the drag), and the interaction it
/// opened is closed whether or not the value could be set.
#[test]
fn a_slider_whose_command_fails_says_so_once_and_closes_its_interaction() {
    let mut app = app();
    let ctx = egui::Context::default();
    let spec = lcc_develop::controls::find("light.exposure").expect("a control");
    let out = crate::widgets::SliderOut { value: Some(1.0), drag_started: true, drag_stopped: true, ..Default::default() };

    in_pass(&ctx, |ctx| {
        crate::panels::edit::apply_slider_out_in(&mut app, ctx, spec, out, |app, v| {
            app.run("develop.set", json!({"control": "light.exposure", "value": format!("{v}")}))
        });
    });

    assert_eq!(errors(&app).len(), 1, "one toast for the drag: {:?}", errors(&app));
    assert!(app.session.interaction.is_none(), "the interaction the drag opened is closed");
    assert_eq!(app.ui.dragging_control, None);

    // the same drag with a command that works says nothing
    in_pass(&ctx, |ctx| {
        crate::panels::edit::apply_slider_out_in(&mut app, ctx, spec, out, |app, v| {
            app.run("develop.set", json!({"control": "light.exposure", "value": v}))
        });
    });
    assert_eq!(errors(&app).len(), 1, "no second toast: {:?}", errors(&app));
}

// ------------------------------------------------------------------------------------------------ sections (#06, #07, #16)

/// #06: the panel's one list of sections holds every group the tool profiles offer, with the same titles, and every id of
/// it is a `section.<id>` command a header click can run (#16).
#[test]
fn the_sections_table_agrees_with_the_tool_profile_groups_and_the_section_commands() {
    use crate::panels::edit::{SECTIONS, section_title};
    for (id, title) in crate::tool_profiles::GROUPS {
        assert_eq!(SECTIONS.iter().find(|(s, _)| s == id).map(|(_, t)| *t), Some(*title), "{id} is a section of the panel with the group's title");
    }
    let mut seen = std::collections::HashSet::new();
    let mut app = app();
    for (id, title) in SECTIONS {
        assert!(seen.insert(*id), "{id} is listed once");
        assert_eq!(section_title(id), *title);
        assert!(app.run(&format!("section.{id}"), json!({})).is_ok(), "section.{id} is a command");
    }
    assert_eq!(section_title("noSuchSection"), "noSuchSection", "a section that is not listed is named by its id, not by nothing");
}

/// #07 (#134): the Basic section's eye reads and switches Basic and Color together: with only Color off (a command, a
/// sidecar) it shows off, and one click turns both on, as one undo step.
#[test]
fn the_basic_eye_turns_light_and_color_on_together() {
    let mut h = edit_panel();
    command(&mut h, "develop.sectionEnabled", json!({"section": "color", "enabled": false}));
    assert_eq!(disabled(&h), vec!["color".to_string()]);
    assert!(widget(&h, "sectionEye:light").is_some(), "Basic shows its eye while Color is off");

    let undo = h.app.session.undo.len();
    ask(&mut h, "ui.clickWidget", json!({"id": "sectionEye:light"}));
    assert!(disabled(&h).is_empty(), "both are on: {:?}", disabled(&h));
    assert_eq!(h.app.session.undo.len() - undo, 1, "one undo step for the two");
    assert!(widget(&h, "sectionEye:light").is_none(), "and with both on there is no eye to show");

    // both off: one click turns both on too
    command(&mut h, "develop.sectionEnabled", json!({"section": "light", "enabled": false}));
    command(&mut h, "develop.sectionEnabled", json!({"section": "color", "enabled": false}));
    ask(&mut h, "ui.clickWidget", json!({"id": "sectionEye:light"}));
    assert!(disabled(&h).is_empty(), "{:?}", disabled(&h));
}

// ------------------------------------------------------------------------------------------------ white balance (#04, #05)

/// #04 (#133, #214): the relative temperature scale of the panel and the sidecar import are one conversion: the panel's
/// `rel_to_k` is the engine's `rel_to_kelvin`, holds the scale to ±100 (past it the formula passes its pole at about 192 and
/// comes out negative), and a number that is no temperature reads as the neutral middle. The two directions round-trip.
#[test]
fn the_relative_temperature_scale_is_the_engines_and_stays_inside_its_range() {
    use crate::panels::edit::{k_to_rel, rel_to_k};
    for r in [-100.0, -63.5, -1.0, 0.0, 0.4, 50.0, 100.0] {
        assert_eq!(rel_to_k(r), lcc_engine::crs::rel_to_kelvin(r), "{r}: the same Kelvin as the import");
        assert!((k_to_rel(rel_to_k(r)) - r).abs() < 1e-9, "{r}: and back");
    }
    // past the ends: held at the ends (the pole of 1e6 / (1e6 / 6500 - 0.8 r) is at r = 192.3)
    for r in [100.5, 150.0, 192.3, 200.0, 1e6, f64::INFINITY] {
        assert_eq!(rel_to_k(r), rel_to_k(100.0), "{r}");
        assert_eq!(rel_to_k(-r), rel_to_k(-100.0), "-{r}");
        assert!(rel_to_k(r) > 0.0, "{r}: a temperature");
    }
    assert_eq!(rel_to_k(f64::NAN), 6500.0, "not a number: as shot");
    // a temperature that is none reads as 0; the scale never leaves ±100
    for k in [0.0, -5.0, -6500.0, f64::NAN, f64::NEG_INFINITY] {
        assert_eq!(k_to_rel(k), 0.0, "{k}");
    }
    for k in [1.0, 2000.0, 6500.0, 50_000.0, 1e12, f64::INFINITY] {
        assert!((-100.0..=100.0).contains(&k_to_rel(k)), "{k}");
    }
    assert_eq!(k_to_rel(6500.0), 0.0);
}

/// #05: a raw whose camera has no matrices is edited relative to its as-shot look: on As Shot the panel shows 0 / 0 whatever
/// numbers are stored, and the Modern dock's sliders read the same.
#[test]
fn the_dock_reads_as_shot_on_a_relative_white_balance_raw_as_the_panel_does() {
    use lcc_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    let mut app = app();
    let id = PhotoId(app.session.catalog.photos().map(|p| p.id.0).max().unwrap_or(0) + 1);
    let mut photo = Photo::new(id, Source::File { path: "/nonexistent/IMG_1.ARW".into() }, "IMG_1.ARW", "ARW", 6000, 4000, "2026-10-01T00:00:00");
    photo.kind = MediaKind::Raw;
    photo.meta.camera = "Zzz NoSuchMaker Test 1".into();
    app.session.commit("setup", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    app.run("library.select", json!({"ids": [id.0]})).unwrap();
    // As Shot, with numbers stored that a sidecar or a script left
    app.run("develop.merge", json!({"settings": {"wb": {"temp": 5000.0, "tint": 12.0}}})).unwrap();

    let photo = app.session.catalog.photo(id).expect("the photo");
    assert!(photo.relative_wb(), "the premise: this raw is edited relative to as shot");
    let d = app.session.develop_of(id).unwrap();
    assert_eq!(d.wb.mode, lcc_develop::WbMode::AsShot, "still on As Shot");
    assert_eq!((d.wb.temp, d.wb.tint), (5000.0, 12.0), "with the stored numbers");

    assert_eq!(crate::panels::edit::displayed_wb(&app, id, &d), (6500.0, 0.0));
    assert_eq!(crate::modern_dock::value_of(&app, &crate::panels::edit::REL_TEMP), Some(0.0));
    assert_eq!(crate::modern_dock::value_of(&app, &crate::panels::edit::REL_TINT), Some(0.0));
}

// ------------------------------------------------------------------------------------------------ hot pixels, Lens Blur (#08, #10, #15)

/// The edit panel of a raw photo (a file that is not there: the panel only needs the record), the sections `open` unfolded, in the
/// Classic or the Compact layout.
fn raw_edit_panel(open: &[&str], compact: bool) -> Headless {
    use lcc_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    let mut h = Headless::new(app(), [1400.0, 3200.0], 1.0);
    let id = PhotoId(h.app.session.catalog.photos().map(|p| p.id.0).max().unwrap_or(0) + 1);
    let path = std::env::temp_dir().join("lc-fix-edit").join("IMG_1.dng");
    let mut photo = Photo::new(id, Source::File { path: path.to_string_lossy().into_owned() }, "IMG_1.dng", "DNG", 6000, 4000, "2026-10-01T00:00:00");
    photo.kind = MediaKind::Raw;
    h.app.session.commit("setup", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    assert_eq!(h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0]}}), T)["ok"], true);
    assert_eq!(h.request("ui.set", json!({"view": "detail", "right": "edit"}), T)["ok"], true);
    h.app.ui.settings.compact_layout = compact;
    h.app.ui.open_sections = open.iter().map(|s| s.to_string()).collect();
    h.settle(SETTLE);
    h
}

fn develop(h: &Headless) -> lcc_develop::DevelopSettings {
    let id = h.app.session.active().expect("a photo is open");
    (*h.app.session.develop_of(id).unwrap_or_default()).clone()
}

/// #10: the highlight reconstruction methods are one list, as long as the control's range, and each entry is the method the
/// renderer reads that control value as.
#[test]
fn the_highlight_method_list_is_the_controls_values() {
    use crate::panels::edit::{HIGHLIGHT_MODES, highlight_name};
    let spec = lcc_develop::controls::find("sensor.highlightMode").expect("the control");
    assert_eq!(spec.min, 0.0);
    assert_eq!(HIGHLIGHT_MODES.len() as f64, spec.max - spec.min + 1.0, "one entry for each value the control takes");
    for (i, (mode, name)) in HIGHLIGHT_MODES.iter().enumerate() {
        assert_eq!(lcc_raw::highlight::Mode::from_control(i as f64), *mode, "value {i} is {name}");
        assert_eq!(lcc_develop::Sensor { highlight_mode: i as f64, ..Default::default() }.highlight_mode() as usize, i);
    }
    assert_eq!(highlight_name(99), highlight_name(0), "an index that is none is the first method");
}

/// #08 (#10): both layouts offer the highlight method and picking one sets `sensor.highlightMode`. (The Compact rows had no such
/// choice before: it could only be changed in Classic.)
#[test]
fn both_layouts_offer_the_highlight_method_and_picking_one_sets_it() {
    for (compact, opener) in [(false, "combo:sensor.highlightMode"), (true, "dropdown:sensor.highlightMode")] {
        let mut h = raw_edit_panel(&["detail"], compact);
        assert!(widget(&h, opener).is_some(), "compact {compact}: {opener} is drawn");
        assert_eq!(develop(&h).sensor.highlight_mode(), 0);
        ask(&mut h, "ui.clickWidget", json!({"id": opener}));
        ask(&mut h, "ui.clickWidget", json!({"id": "item:sensor.highlightMode-2"}));
        assert_eq!(develop(&h).sensor.highlight_mode(), 2, "compact {compact}: Guided Laplacian was picked");
        assert!(errors(&h.app).is_empty(), "{:?}", errors(&h.app));
    }
}

/// #15: Clear Focus is off while Apply is unticked: a click on it does not clear the focus point and switch Lens Blur on.
#[test]
fn clear_focus_does_nothing_while_lens_blur_is_not_applied() {
    let mut h = edit_panel();
    h.app.ui.open_sections = vec!["lensBlur".to_string()];
    command(&mut h, "lensBlur.set", json!({"focus": {"x": 0.3, "y": 0.6}}));
    command(&mut h, "lensBlur.set", json!({"enabled": false}));
    let lb = |h: &Headless| develop(h).lens_blur;
    assert!(lb(&h).focus.is_some() && !lb(&h).enabled, "the premise: a focus point and Apply unticked");

    ask(&mut h, "ui.clickWidget", json!({"id": "button:lensBlurClearFocus"}));
    assert!(lb(&h).focus.is_some(), "the focus point is still there");
    assert!(!lb(&h).enabled, "and Lens Blur is still off");

    // ticked, the same click clears the point
    command(&mut h, "lensBlur.set", json!({"enabled": true}));
    ask(&mut h, "ui.clickWidget", json!({"id": "button:lensBlurClearFocus"}));
    assert!(lb(&h).focus.is_none());
}

/// #15: the Bokeh shapes are off the same way while Apply is unticked.
#[test]
fn a_bokeh_shape_is_not_picked_while_lens_blur_is_not_applied() {
    let mut h = edit_panel();
    h.app.ui.open_sections = vec!["lensBlur".to_string()];
    h.settle(SETTLE);
    assert!(!develop(&h).lens_blur.enabled);
    let before = develop(&h).lens_blur.bokeh;
    ask(&mut h, "ui.clickWidget", json!({"id": "button:lensBlurBokeh-hexagon"}));
    assert_eq!(develop(&h).lens_blur.bokeh, before, "the shape is as it was");
    assert!(!develop(&h).lens_blur.enabled, "and Lens Blur is still off");
    command(&mut h, "lensBlur.set", json!({"enabled": true}));
    ask(&mut h, "ui.clickWidget", json!({"id": "button:lensBlurBokeh-hexagon"}));
    assert_eq!(develop(&h).lens_blur.bokeh, lcc_develop::BokehShape::Hexagon);
}
