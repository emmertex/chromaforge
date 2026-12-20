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

// ------------------------------------------------------------------------------------------------ histogram (#20, #22)

/// #22: the HDR part of the histogram is drawn in at most a few dozen bands whatever the bins say: a count from a damaged cache word
/// (a huge, infinite or not-a-number number of stops) neither makes the panel loop for ever nor draw nothing.
#[test]
fn the_hdr_bands_of_the_histogram_are_few_whatever_the_stops_say() {
    use crate::panels::edit::hdr_stop_count;
    use lcc_raster::HdrBins;
    for stops in [f32::NAN, f32::NEG_INFINITY, -3.0, 0.0, 0.4, 0.5, 1.0] {
        assert_eq!(hdr_stop_count(HdrBins { from: 128, stops }), 1, "{stops}: at least one band");
    }
    assert_eq!(hdr_stop_count(HdrBins { from: 128, stops: 3.4 }), 3);
    assert_eq!(hdr_stop_count(HdrBins { from: 128, stops: 7.0 }), 7);
    for stops in [64.0, 65.0, 1e9, f32::MAX, f32::INFINITY] {
        let n = hdr_stop_count(HdrBins { from: 128, stops });
        assert!((1..=64).contains(&n), "{stops}: {n} bands");
    }
}

/// #20: the HDR histogram an edit keeps for a moment is the photo's own: after looking at another photo, coming back to the first
/// shows nothing of the one it had before until its render arrives (and only one is ever kept).
#[test]
fn a_photo_does_not_get_back_the_hdr_histogram_it_had_before_another_photo() {
    use crate::panels::edit::steady_hdr_histogram;
    use lcc_catalog::PhotoId;
    use lcc_raster::Histogram;
    let ctx = egui::Context::default();
    let (a, b) = (PhotoId(7), PhotoId(8));
    let hdr = |v: f32| Histogram::of_hdr(&[[v, v, v]], 5.0);
    assert_eq!(steady_hdr_histogram(&ctx, a, true, Some(hdr(2.0))), Some(hdr(2.0)));
    assert_eq!(steady_hdr_histogram(&ctx, a, true, None), Some(hdr(2.0)), "kept while its render is not there");
    assert_eq!(steady_hdr_histogram(&ctx, b, true, Some(hdr(3.0))), Some(hdr(3.0)));
    assert_eq!(steady_hdr_histogram(&ctx, a, true, None), None, "back on the first photo: not the one from before the second");
    assert_eq!(steady_hdr_histogram(&ctx, b, true, None), Some(hdr(3.0)), "the slot is the second photo's now");
}

// ------------------------------------------------------------------------------------------------ curves (#25, #29, #30, #31)

/// #25: the four amounts of the parametric curve are sliders of the range the curve model honours: set to either end of their range, the
/// model reads them as set (it holds an amount to ±100). The drag takes its limits and steps from the same specs.
#[test]
fn the_parametric_amounts_span_the_range_the_curve_model_reads() {
    for (region, id) in lcc_pipeline::PARAM_AMOUNTS.iter().enumerate() {
        let spec = lcc_develop::controls::find(id).expect("a control");
        assert_eq!((spec.min, spec.max), (-spec.max, spec.max), "{id}: symmetric");
        for end in [spec.min, spec.max] {
            let mut settings = lcc_develop::DevelopSettings::default();
            assert!(lcc_develop::controls::set(&mut settings, id, end), "{id}");
            let model = lcc_pipeline::ParametricCurve::new(&settings.curve);
            assert_eq!(model.amounts[region], end, "{id} at {end}: the model reads the whole range of the slider");
            assert_eq!(spec.snap(end + 0.4 * spec.step), end, "{id}: the drag holds a value to the ends");
        }
    }
}

/// #29: the parametric sliders are listed brightest first, as Lightroom does: Highlights, Lights, Darks, Shadows.
#[test]
fn the_parametric_curve_lists_highlights_first() {
    let mut h = Headless::new(app(), [1400.0, 3200.0], 1.0);
    assert_eq!(h.request("ui.set", json!({"view": "detail", "right": "edit"}), T)["ok"], true);
    h.app.ui.curve_channel = "parametric".into();
    h.app.ui.open_sections = vec!["curve".to_string()];
    h.settle(SETTLE);
    let top = |id: &str| widget(&h, &format!("slider:curve.{id}")).unwrap_or_else(|| panic!("no slider curve.{id}")).top();
    assert!(top("highlights") < top("lights") && top("lights") < top("darks") && top("darks") < top("shadows"));
}

/// #30 (#31, #212): the room of a point of the curve and the one rule for x that the drag and the typed Input field share: at and
/// either side of the gap to the neighbours, the first and last point as well as the ones between, and neighbours too close to leave
/// any room.
#[test]
fn a_point_of_the_curve_keeps_its_gap_to_its_neighbours_wherever_its_x_comes_from() {
    use crate::panels::edit::{POINT_GAP, clamp_point_x, point_x_range};
    use lcc_geom::Point;
    let curve = |xs: &[f64]| xs.iter().map(|x| Point::new(*x, *x)).collect::<Vec<_>>();
    let pts = curve(&[0.0, 0.5, 1.0]);
    // between
    assert_eq!(point_x_range(&pts, 1), (POINT_GAP, 1.0 - POINT_GAP));
    assert_eq!(clamp_point_x(&pts, 1, POINT_GAP), POINT_GAP, "at the gap");
    assert_eq!(clamp_point_x(&pts, 1, POINT_GAP - 1e-9), POINT_GAP, "just inside it: held to it");
    assert_eq!(clamp_point_x(&pts, 1, POINT_GAP + 1e-9), POINT_GAP + 1e-9, "just outside: as typed");
    assert_eq!(clamp_point_x(&pts, 1, 1.0 - POINT_GAP + 1e-9), 1.0 - POINT_GAP);
    // the first point: from the left end to one gap short of the next; the last: one gap past the one before it to the right end
    assert_eq!(clamp_point_x(&pts, 0, 0.7), 0.5 - POINT_GAP);
    assert_eq!(clamp_point_x(&pts, 0, -0.2), 0.0);
    assert_eq!(clamp_point_x(&pts, 2, 0.1), 0.5 + POINT_GAP);
    assert_eq!(clamp_point_x(&pts, 2, 1.3), 1.0);
    // neighbours closer than two gaps: midway between them, never out of the graph
    let tight = curve(&[0.0, 0.004, 0.012, 1.0]);
    assert!(point_x_range(&tight, 1).0 > point_x_range(&tight, 1).1);
    assert_eq!(clamp_point_x(&tight, 1, 0.9), 0.006);
    assert!((clamp_point_x(&tight, 2, 0.0) - (0.004 + POINT_GAP)).abs() < 1e-12, "a point with room is held to its own gap");
    // the end points with a neighbour inside the first gap used to be put left of the graph (or right of it) by `min` / `max` alone
    let crowded = curve(&[0.0, 0.004, 1.0]);
    assert_eq!(clamp_point_x(&crowded, 0, 0.3), 0.002, "the first point");
    let crowded = curve(&[0.0, 0.996, 1.0]);
    assert_eq!(clamp_point_x(&crowded, 2, 0.3), 0.998, "the last point");
    // a point alone, or no point: nothing to keep a gap to
    assert_eq!(clamp_point_x(&curve(&[0.4]), 0, 2.0), 1.0);
    assert_eq!(clamp_point_x(&[], 0, 0.3), 0.3, "no points at all: held to the graph");
    for x in [f64::INFINITY, f64::NEG_INFINITY, f64::MAX] {
        assert!((0.0..=1.0).contains(&clamp_point_x(&pts, 1, x)), "{x}");
    }
}

// ------------------------------------------------------------------------------------------------ Point Color (#34)

/// #34: the Compact layout lists the Uniformity sliders of a Point Color swatch too (photo-level Uniformity could only be reached in
/// Classic), and both layouts list the same sliders.
#[test]
fn both_layouts_list_the_same_point_color_sliders() {
    let mut lists = Vec::new();
    for compact in [false, true] {
        let mut h = Headless::new(app(), [1400.0, 3200.0], 1.0);
        assert_eq!(h.request("ui.set", json!({"view": "detail", "right": "edit"}), T)["ok"], true);
        command(&mut h, "develop.merge", json!({"settings": {"point_colors": [{"lum": 0.6, "chroma": 0.1, "hue": 30.0}]}}));
        h.app.ui.settings.compact_layout = compact;
        h.app.ui.open_sections = vec!["mixer".to_string()];
        if !h.app.ui.flyout_open("pointColor") {
            h.app.ui.toggle_flyout("pointColor");
        }
        h.settle(SETTLE);
        assert_eq!(develop(&h).point_colors.len(), 1, "the premise: one sampled colour");
        let mut ids: Vec<String> = h.app.widgets.iter().map(|(w, _)| w.clone()).filter(|w| w.starts_with("slider:pointColor.")).collect();
        ids.sort();
        for k in ["hueUniformity", "satUniformity", "lumUniformity"] {
            assert!(ids.iter().any(|w| w == &format!("slider:pointColor.{k}")), "compact {compact}: {k} is listed: {ids:?}");
        }
        lists.push(ids);
    }
    assert_eq!(lists[0], lists[1], "the same sliders in Classic and in Compact");
}

// ================================================================================================ the Edit panel, second half (B2b)

// ------------------------------------------------------------------------------------------------ Color Grading (#37)

/// #37: Color Grading's tabs and wheels are one table: every stored mode resolves to its own tab, a mode no tab has (a stale or a
/// hand-edited one) reads as the 3-way view, and the wheels come in the order the history, the eyes and the picture use, each
/// reading its own wheel of the settings.
#[test]
fn the_grading_tabs_are_one_table_every_mode_resolves_in() {
    use crate::panels::edit::{GRADING_TABS, grading_tab, grading_wheels};
    for t in &GRADING_TABS {
        assert_eq!(grading_tab(t.key).key, t.key, "{} is its own tab", t.key);
    }
    for stale in ["", "nope", "Shadows", "3WAY", "global"] {
        assert_eq!(grading_tab(stale).key, "3way", "{stale:?} falls back to the 3-way view");
    }
    let wheels: Vec<_> = grading_wheels().collect();
    assert_eq!(wheels.iter().map(|(t, _)| t.key).collect::<Vec<_>>(), ["shadows", "midtones", "highlights"]);
    assert_eq!(wheels.iter().map(|(_, w)| w.index).collect::<Vec<_>>(), [0, 1, 2]);
    let mut g = lcc_develop::ColorGrading::default();
    g.shadows.hue = 10.0;
    g.midtones.hue = 20.0;
    g.highlights.hue = 30.0;
    assert_eq!(wheels.iter().map(|(_, w)| (w.get)(&g).hue).collect::<Vec<_>>(), [10.0, 20.0, 30.0], "each tab reads its own wheel");
    // every tab that shows one wheel has a slider set in the controls
    for (t, _) in wheels {
        for part in ["hue", "sat", "lum"] {
            assert!(lcc_develop::controls::find(&format!("grading.{}.{part}", t.key)).is_some(), "grading.{}.{part}", t.key);
        }
    }
}

// ------------------------------------------------------------------------------------------------ Quick Develop (#38, #39, #198)

/// #39: the words of a step key are the step to two decimals with its sign and no tail: a third of a stop reads `-0.33`, not
/// the float's sixteen digits.
#[test]
fn a_quick_develop_step_is_told_in_two_decimals() {
    use crate::panels::quick_develop::step_tip;
    assert_eq!(step_tip("Exposure", -1.0 / 3.0), "Exposure -0.33 on every selected photo");
    assert_eq!(step_tip("Exposure", 1.0 / 3.0), "Exposure +0.33 on every selected photo");
    assert_eq!(step_tip("Exposure", 1.0), "Exposure +1 on every selected photo");
    assert_eq!(step_tip("Clarity", 5.0), "Clarity +5 on every selected photo");
    assert_eq!(step_tip("Temperature", -500.0), "Temperature -500 on every selected photo");
    assert_eq!(step_tip("Exposure", 0.004), "Exposure +0 on every selected photo", "a step that rounds to nothing has no minus");
    assert_eq!(step_tip("Exposure", -0.004), "Exposure +0 on every selected photo");
}

/// #38 (#198): the Edit panel's Quick Develop grid is the Quick Develop panel's rows: the same controls with the same steps (so
/// Tint is there), four keys each, and the keys are the ones that panel names.
#[test]
fn the_edit_panels_quick_develop_grid_is_the_quick_develop_panels_rows() {
    use crate::panels::quick_develop::step_rows;
    let mut app = app();
    let ids: Vec<u64> = app.session.visible_cloned().iter().take(2).map(|id| id.0).collect();
    app.run("library.select", json!({"ids": ids})).expect("a selection of two");
    app.ui.view = crate::state::ViewMode::PhotoGrid;
    let photo = app.session.active().expect("one of them is active");
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    crate::theme::apply(&ctx);
    let mut keys = Vec::new();
    for frame in 0..3 {
        let raw = crate::headless::HeadlessView::raw_input(egui::vec2(380.0, 4000.0), 1.0, frame as f64 / 60.0, vec![]);
        let mut out = ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| crate::panels::edit::show(&mut app, ui, photo));
        });
        out.textures_delta.clear();
        keys = crate::widgets::take_registry(&ctx).into_iter().map(|(w, _)| w).filter(|w| w.starts_with("button:quick-")).collect();
    }
    let rows: Vec<_> = step_rows().collect();
    assert!(rows.iter().any(|(_, ctl, ..)| *ctl == "wb.tint"), "the premise: the panel's table has Tint");
    assert_eq!(keys.len(), rows.len() * 4, "four keys for each row of the table: {keys:?}");
    for (_, ctl, ..) in &rows {
        for txt in ["◀◀", "◀", "▶", "▶▶"] {
            assert!(keys.contains(&format!("button:quick-{ctl}-{txt}")), "{ctl} {txt}: {keys:?}");
        }
    }
}

// ------------------------------------------------------------------------------------------------ paths of develop.merge (#135)

/// #135: every setting the panels merge by path is a field the settings really have: merged with a value that is not its default, it
/// reads back at the same path (several of them are left out of the JSON at their default, so only a non-default one proves the
/// field). A rename of a settings field fails here and not as a toggle that silently does nothing.
#[test]
fn every_path_the_panels_merge_is_a_field_of_the_settings() {
    use crate::panels::edit::{
        BASE_CURVE, CAMERA_COLOUR, CAMERA_LOCAL_TONE, CONSTRAIN_CROP, CONTRAST_MODE, DEVELOP_PATHS, GLOW_MODE, LENS_CORRECTIONS, MergePath,
        REMOVE_CA, REMOVE_HOT_PIXELS, VIGNETTE_STYLE,
    };
    // each path with a value that differs from the settings' default
    let samples = [
        (VIGNETTE_STYLE, json!("paintOverlay")),
        (GLOW_MODE, json!("add")),
        (REMOVE_HOT_PIXELS, json!(true)),
        (REMOVE_CA, json!(true)),
        (LENS_CORRECTIONS, json!(true)),
        (CAMERA_LOCAL_TONE, json!(true)),
        (CAMERA_COLOUR, json!("colorimetric")),
        (BASE_CURVE, json!("base:Linear")),
        (CONTRAST_MODE, json!("rgb")),
        (CONSTRAIN_CROP, json!(true)),
    ];
    let default = lcc_develop::DevelopSettings::default();
    for (path, value) in &samples {
        let merged = default.merged(&path.params(value.clone())["settings"]).expect("the value merges");
        let back = serde_json::to_value(merged).expect("the settings serialize");
        assert_eq!(back[path.section][path.field], *value, "{path:?} is a field of the settings: {}", back[path.section]);
        let before = serde_json::to_value(&default).expect("the settings serialize");
        assert_ne!(before[path.section][path.field], *value, "{path:?}: the sample is not the default");
    }
    // the table is the list of those, once each, and each runs as the command the panels use
    let mut seen = std::collections::HashSet::new();
    let mut h = edit_panel();
    for path in DEVELOP_PATHS {
        let MergePath { section, field, .. } = path;
        assert!(seen.insert((section, field)), "{section}.{field} is listed once");
        let (_, value) = samples.iter().find(|(p, _)| *p == path).unwrap_or_else(|| panic!("{path:?} has a sample"));
        let r = h.request("engine.execute", json!({"command": "develop.merge", "params": path.params(value.clone())}), T);
        assert_eq!(r["ok"], true, "{path:?}: {r}");
    }
    assert_eq!(seen.len(), samples.len(), "no path without a sample, no sample without a path");
}

// ------------------------------------------------------------------------------------------------ base curves (#156, #172, #208)

fn curves(n: usize) -> Vec<lcc_engine::base_curves::Listed> {
    (0..n)
        .map(|i| lcc_engine::base_curves::Listed {
            id: format!("base:Curve {i}"),
            stem: format!("Curve {i}"),
            name: format!("Curve {i}"),
            unsupported: None,
            camera: String::new(),
            bundled: false,
        })
        .collect()
}

/// #172 (#208): the list shows 200 curves and says how many more there are; at 199 and 200 nothing is hidden, at 201 one is. The
/// filter looks through all of them, also the ones the cap hides.
#[test]
fn the_base_curve_list_says_how_many_it_cuts() {
    use crate::panels::edit::{base_curve_filter_shown, base_curve_rows};
    for (n, shown, hidden) in [(0, 0, 0), (199, 199, 0), (200, 200, 0), (201, 200, 1), (250, 200, 50)] {
        let all = curves(n);
        let (rows, more) = base_curve_rows(&all, "");
        assert_eq!((rows.len(), more), (shown, hidden), "{n} curves");
    }
    let all = curves(300);
    let (rows, more) = base_curve_rows(&all, "curve 29");
    assert_eq!(
        (rows.len(), more),
        (11, 0),
        "Curve 29 and Curve 290-299: the filter reaches past the 200th: {:?}",
        rows.iter().map(|c| &c.stem).collect::<Vec<_>>()
    );
    assert!(rows.iter().any(|c| c.stem == "Curve 299"));
    let (rows, more) = base_curve_rows(&all, "nothing like it");
    assert_eq!((rows.len(), more), (0, 0));
    // the filter box: from the ninth curve (8 and fewer fit the menu)
    for (n, shown) in [(0, false), (1, false), (8, false), (9, true), (200, true)] {
        assert_eq!(base_curve_filter_shown(n), shown, "{n} curves");
    }
}

/// #156: Refresh tells why a file in the folder was not used: nothing when all were read, else the count and the first reasons.
#[test]
fn refreshing_the_base_curves_names_the_files_it_could_not_use() {
    use crate::panels::edit::base_curve_refresh_notice;
    assert_eq!(base_curve_refresh_notice(&[]), None);
    let one = base_curve_refresh_notice(&["mine.json: not a curve file".to_string()]).expect("a notice");
    assert!(one.contains("(1)") && one.contains("mine.json: not a curve file"), "{one}");
    let many: Vec<String> = (1..=5).map(|i| format!("f{i}.json: too big")).collect();
    let said = base_curve_refresh_notice(&many).expect("a notice");
    assert!(said.contains("(5)") && said.contains("f1.json") && said.contains("f3.json"), "{said}");
    assert!(!said.contains("f4.json") && said.ends_with('…'), "the first three, then an ellipsis: {said}");
}

// ------------------------------------------------------------------------------------------------ the lens picker's focal length (#46, #168)

/// #46: the focal length box commits when a typed value is entered and when a drag ends, not on every frame of a drag.
#[test]
fn the_lens_focal_length_commits_once_per_drag() {
    use crate::panels::edit::focal_commits;
    // (changed, dragged, drag_stopped)
    assert!(!focal_commits(false, false, false), "nothing happened");
    assert!(!focal_commits(true, true, false), "a frame in the middle of a drag");
    assert!(focal_commits(false, false, true), "the drag ended");
    assert!(focal_commits(true, true, true) && focal_commits(true, false, true), "the last frame of a drag");
    assert!(focal_commits(true, false, false), "a typed value");
    let frames = [(true, true, false), (true, true, false), (true, true, false), (false, false, true)];
    assert_eq!(frames.iter().filter(|(c, d, s)| focal_commits(*c, *d, *s)).count(), 1, "one command for a drag of four frames");
}

/// #168: with no focal length known the box shows a dash, not an invented 50 mm; once a value is stored or being dragged it shows it.
#[test]
fn the_lens_focal_length_shows_none_until_there_is_one() {
    use crate::panels::edit::FocalLength;
    let unknown = FocalLength::of(None, None);
    assert_eq!(unknown, FocalLength::Unknown);
    assert_eq!(unknown.text(unknown.value()), "–", "not '50 mm'");
    assert_eq!(unknown.value(), 50.0, "a drag still starts from a normal lens");
    let dragging = FocalLength::of(None, Some(71.4));
    assert_eq!((dragging, dragging.text(71.4)), (FocalLength::Pending(71.4), "71 mm".to_string()));
    let stored = FocalLength::of(Some(35.0), Some(71.0));
    assert_eq!((stored, stored.text(stored.value())), (FocalLength::Stored(35.0), "35 mm".to_string()), "the stored one wins");
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(FocalLength::of(Some(bad), Some(bad)), FocalLength::Unknown, "{bad} is no focal length");
    }
}

// ------------------------------------------------------------------------------------------------ the curve editor (#212)

/// #212: `with_point` keeps exactly the gap: a point closer than `POINT_GAP` to another is refused, one at the gap goes in, a point
/// is placed in x order, and hostile numbers never panic.
#[test]
fn a_new_curve_point_goes_in_x_order_and_keeps_exactly_the_gap() {
    use crate::panels::edit::{POINT_GAP, with_point};
    use lcc_geom::Point;
    let pts = [Point::new(0.0, 0.0), Point::new(0.5, 0.5), Point::new(1.0, 1.0)];
    assert_eq!(with_point(&pts, 0.25, 0.3).map(|(i, v)| (i, v.len())), Some((1, 4)), "between the first two");
    let (i, v) = with_point(&pts, 0.75, 0.7).expect("room");
    assert_eq!((i, v[i].x, v[i].y), (2, 0.75, 0.7));
    assert!(with_point(&pts, 0.5, 0.2).is_none(), "on a point");
    assert!(with_point(&pts, 0.5 + POINT_GAP * 0.5, 0.2).is_none(), "inside the gap");
    assert!(with_point(&pts, 0.5 - POINT_GAP * 0.5, 0.2).is_none(), "inside the gap on the other side");
    // below / at / above the gap: the gap itself is refused (`<`: a point exactly POINT_GAP away is not "inside")
    let just_over = with_point(&pts, 0.5 + POINT_GAP * 1.01, 0.2);
    assert!(just_over.is_some(), "just past the gap goes in");
    // exactly the gap from the first point (at 0): in; a hair inside: refused
    assert_eq!(with_point(&pts, POINT_GAP, 0.2).map(|(i, _)| i), Some(1), "a distance of exactly the gap is not inside it (`<`)");
    assert!(with_point(&pts, POINT_GAP * 0.999, 0.2).is_none(), "a hair inside the gap");
    // before the first and after the last, and an empty curve
    assert_eq!(with_point(&[Point::new(0.5, 0.5)], 0.1, 0.1).map(|(i, _)| i), Some(0));
    assert_eq!(with_point(&[Point::new(0.5, 0.5)], 0.9, 0.9).map(|(i, _)| i), Some(1), "appended");
    assert_eq!(with_point(&[], 0.4, 0.4).map(|(i, v)| (i, v.len())), Some((0, 1)), "an empty curve takes it");
    // hostile x: not a number or infinite is a point somewhere, not a panic
    for x in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e300, -1e300] {
        let _ = with_point(&pts, x, 0.5);
        let _ = with_point(&[], x, 0.5);
    }
}

// ------------------------------------------------------------------------------------------------ vignetting calibration (#41-#44, #157, #159-#162)

fn a_calibration_map(file: &str, sha1: &str, ev: f64) -> lcc_develop::EmbeddedVignettingMap {
    let source = lcc_develop::VignettingMapOrigin {
        lens: Some("NIKKOR Z 85mm f/1.8 S".into()),
        model: Some("Nikon Z 8".into()),
        focal_length: Some(85.0),
        aperture: Some(1.8),
        file_name: Some(file.into()),
        captured: Some("2021-03-27T10:00:00".into()),
        sha1: Some(sha1.into()),
        ..Default::default()
    };
    lcc_develop::EmbeddedVignettingMap::from_ev([300, 200], [3, 2], None, source, &[ev, 0.1, ev, ev, 0.1, ev]).expect("a map")
}

/// A raw photo with `lens` and `camera` in its metadata that uses `map`, in an app that has no calibration library.
fn raw_using(map: &lcc_develop::EmbeddedVignettingMap, lens: &str, camera: &str, aperture: Option<f32>) -> (LccApp, lcc_catalog::PhotoId) {
    use lcc_catalog::{MediaKind, Op, Photo, Source};
    let mut app = app();
    app.session.vignetting_calibration_dir_override = Some(None);
    let id = app.session.catalog.alloc_photo_id();
    let mut p = Photo::new(id, Source::Demo { scene: 0 }, "SHOT_0001.NEF", "NEF", 300, 200, "2026-01-01T10:00:00");
    p.kind = MediaKind::Raw;
    p.meta.lens = lens.into();
    p.meta.camera_model = camera.into();
    p.meta.aperture = aperture;
    app.session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).expect("added");
    let fid = lcc_develop::VignettingMapId::of(map);
    let record = Box::new(lcc_catalog::VignettingMapRecord { map: map.clone(), photo: None, added: String::new(), withdrawn: false });
    app.session.catalog.apply(Op::AddVignettingMap { id: fid.clone(), record }).expect("the map is kept");
    app.run("library.select", json!({"ids": [id.0]})).expect("selected");
    app.run("develop.merge", json!({"settings": {"optics": {"vignetting_calibration": fid.as_str()}}})).expect("used");
    (app, id)
}

/// #41 (#159, #161): the seam with the engine. `vignettingCalibration.photo`'s real reply, for a photo that fits the calibration, for
/// one that has another lens or camera and one that records no aperture, is read into the typed form with no code it does not
/// know, and the words come from the typed form.
#[test]
fn the_calibration_replys_codes_are_all_known_to_the_panel() {
    use crate::panels::edit::{CalibrationAuto, CalibrationInfo, CalibrationNone, CalibrationRefusal, CalibrationWarning};
    let map = a_calibration_map("REF_0001.NEF", "a9993e364706816aba3e25717850c26c9cd0d89d", 0.4);
    for (lens, camera, aperture) in [
        ("NIKKOR Z 85mm f/1.8 S", "Nikon Z 8", Some(1.8)),
        ("", "Nikon Z 8", Some(1.8)),
        ("Another 50mm", "Nikon Z 8", Some(1.8)),
        ("NIKKOR Z 85mm f/1.8 S", "Canon R5", Some(1.8)),
        ("NIKKOR Z 85mm f/1.8 S", "Nikon Z 8", None),
        ("NIKKOR Z 85mm f/1.8 S", "Nikon Z 8", Some(8.0)),
    ] {
        let (mut app, id) = raw_using(&map, lens, camera, aperture);
        let reply = app.run("vignettingCalibration.photo", json!({"id": id.0})).expect("the command answers");
        let info = CalibrationInfo::parse(&reply);
        let case = format!("{lens:?} {camera:?} {aperture:?}: {reply}");
        assert!(info.raw && !info.missing, "{case}");
        let used = info.map.as_ref().unwrap_or_else(|| panic!("the photo uses the map: {case}"));
        assert_eq!(used.source.line(), "NIKKOR Z 85mm f/1.8 S, 85 mm, f/1.8, Nikon Z 8", "{case}");
        assert_eq!(used.source.origin_line().as_deref(), Some("From REF_0001.NEF, 2021-03-27"), "{case}");
        assert_eq!(info.reference_in_catalog, reply["reference"]["inCatalog"] == json!(true));
        // what the engine said is what was read: a refusal of the reply is a refusal of the form, and none is an unknown code
        assert_eq!(info.matched.refused.is_some(), reply["match"]["refused"].is_string(), "{case}");
        assert!(!matches!(info.matched.refused, Some(CalibrationRefusal::Other(_))), "{case}");
        assert_eq!(info.matched.warnings.len(), reply["match"]["warnings"].as_array().map_or(0, Vec::len), "{case}");
        assert!(!info.matched.warnings.iter().any(|w| matches!(w, CalibrationWarning::Other(_))), "{case}");
        assert!(!matches!(info.auto, CalibrationAuto::None { why: CalibrationNone::Other(_), .. }), "{case}");
        // and the words follow
        assert_eq!(
            crate::panels::edit::vignetting_calibration_refusal(&info.matched).is_some(),
            info.matched.refused.is_some(),
            "a refusal is worded, nothing else is: {case}"
        );
    }
    // a photo with no lens named: the engine's warning is read (it names no figure)
    let (mut app, id) = raw_using(&map, "", "Nikon Z 8", Some(1.8));
    let info = CalibrationInfo::parse(&app.run("vignettingCalibration.photo", json!({"id": id.0})).expect("answers"));
    assert!(info.matched.warnings.contains(&CalibrationWarning::LensUnknown), "{:?}", info.matched);
    assert_eq!(crate::panels::edit::vignetting_calibration_note(&info.matched).as_deref(), Some("lens not recorded, can't be checked"));
}

/// #159: every code the engine documents is one the panel knows: each variant of the engine's refusals, warnings and verdicts and each
/// reason Apply has none, written as the command writes it, is read as itself, not as an unknown code.
#[test]
fn every_code_the_engine_documents_is_read_as_itself() {
    use crate::panels::edit::{CalibrationNone, CalibrationRefusal as R, CalibrationVerdict as V, CalibrationWarning as W};
    use lcc_engine::vignetting_calibration_library::{Refusal, Warning};
    // (an exhaustive match: a variant added to the engine is a compile error here until the panel learns it)
    let refusals = [
        (Refusal::NotRaw, R::NotRaw),
        (Refusal::AnotherCamera, R::AnotherCamera),
        (Refusal::ImageArea, R::ImageArea),
        (Refusal::AnotherLens, R::AnotherLens),
        (Refusal::FocalLength, R::FocalLength),
        (Refusal::Aperture, R::Aperture),
        (Refusal::ApertureUnknown, R::ApertureUnknown),
    ];
    for (engine, panel) in refusals {
        match engine {
            Refusal::NotRaw
            | Refusal::AnotherCamera
            | Refusal::ImageArea
            | Refusal::AnotherLens
            | Refusal::FocalLength
            | Refusal::Aperture
            | Refusal::ApertureUnknown => {}
        }
        let code = serde_json::to_value(&engine).expect("serializes");
        assert_eq!(R::parse(code.as_str().expect("a string")), panel, "{code}");
    }
    let warnings = [
        (Warning::LensUnknown, W::LensUnknown),
        (Warning::FocalLength { diff: -3.0 }, W::FocalLength(Some(-3.0))),
        (Warning::ApertureUnknown, W::ApertureUnknown),
        (Warning::Uneven, W::Uneven),
    ];
    for (engine, panel) in warnings {
        match engine {
            Warning::LensUnknown | Warning::FocalLength { .. } | Warning::ApertureUnknown | Warning::Uneven => {}
        }
        let code = serde_json::to_value(&engine).expect("serializes");
        assert_eq!(W::parse(&code), Some(panel), "{code}");
    }
    // the exposure verdicts as the engine decides them
    use lcc_engine::cmd::vignetting_calibration::Exposure;
    for (centre, verdict) in [([0.1; 3], V::Under), ([0.5; 3], V::Ok), ([0.9, 0.5, 0.5], V::NearClip)] {
        let code = Exposure { centre, darkest: 0.2, clipped: 0.0 }.verdict();
        assert_eq!(V::parse(code), verdict, "{centre:?}");
    }
    for (code, none) in [
        ("noReference", CalibrationNone::NoReference),
        ("noReferenceAtAperture", CalibrationNone::NoReferenceAtAperture),
        ("notRaw", CalibrationNone::NotRaw),
    ] {
        assert_eq!(CalibrationNone::parse(code), none);
    }
    // a code from a newer engine is kept (and logged), shown in general words, not dropped
    assert_eq!(R::parse("fromTheFuture"), R::Other("fromTheFuture".into()));
    let m = crate::panels::edit::CalibrationMatch { refused: Some(R::Other("x".into())), warnings: vec![W::Other("y".into())] };
    assert_eq!(crate::panels::edit::vignetting_calibration_refusal(&m).as_deref(), Some("This calibration can't be used for this photo"));
    assert_eq!(crate::panels::edit::vignetting_calibration_note(&m).as_deref(), Some("differs from the reference"));
    // a refusal for a photo that is not a raw is worded (it was not before)
    let not_raw = crate::panels::edit::CalibrationMatch { refused: Some(R::NotRaw), warnings: Vec::new() };
    assert_eq!(crate::panels::edit::vignetting_calibration_refusal(&not_raw).as_deref(), Some("Vignetting calibrations are made from raw photos"));
}

/// #161: a value the reply does not carry hides its clause: no `+0 mm`, no `0 %`, no `From , `; and nothing in a reply of the wrong shape
/// panics.
#[test]
fn a_missing_value_hides_its_clause_and_a_hostile_reply_panics_nowhere() {
    use crate::panels::edit::{CalibrationInfo, CalibrationMatch, CalibrationReport, CalibrationSource, CalibrationWarning as W};
    let no_figure = CalibrationMatch { refused: None, warnings: vec![W::FocalLength(None), W::Uneven] };
    assert_eq!(crate::panels::edit::vignetting_calibration_note(&no_figure).as_deref(), Some("unevenly lit reference"), "no '+0 mm'");
    let figure = CalibrationMatch { refused: None, warnings: vec![W::FocalLength(Some(-3.0))] };
    assert_eq!(crate::panels::edit::vignetting_calibration_note(&figure).as_deref(), Some("-3 mm"));
    let only_no_figure = CalibrationMatch { refused: None, warnings: vec![W::FocalLength(None)] };
    assert_eq!(crate::panels::edit::vignetting_calibration_note(&only_no_figure), None, "nothing to say, nothing said");

    let bare = CalibrationReport::parse(&json!({"map": {"id": "x"}}));
    assert!(crate::panels::edit::vignetting_calibration_exposure_lines(&bare).is_empty(), "no levels, no '0 %' line");
    let full = CalibrationReport::parse(
        &json!({"map": {"id": "x"}, "exposure": {"centre": [0.4, 0.5, 0.4], "darkest": 0.25, "verdict": "under"}, "vr": true}),
    );
    let lines = crate::panels::edit::vignetting_calibration_exposure_lines(&full);
    assert_eq!(lines.len(), 3, "the levels, the verdict's advice and the VR note: {lines:?}");
    assert!(lines[0].contains("50 %") && lines[0].contains("25 %"), "{lines:?}");

    let neither = CalibrationSource::default();
    assert_eq!(neither.origin_line(), None, "no file and no date: no 'From , '");
    let file_only = CalibrationSource { file_name: Some("REF.NEF".into()), ..Default::default() };
    assert_eq!(file_only.origin_line().as_deref(), Some("From REF.NEF"));
    assert_eq!(neither.line(), "");

    for hostile in [
        json!(null),
        json!(7),
        json!("text"),
        json!([1, 2, 3]),
        json!({"map": 5, "match": [], "auto": {"none": 4}, "referenceOf": {"a": 1}}),
        json!({"match": {"warnings": [null, 3, {"kind": 5}]}}),
    ] {
        let info = CalibrationInfo::parse(&hostile);
        assert!(info.map.is_none() || hostile["map"].is_object(), "{hostile}");
        let _ = CalibrationReport::parse(&hostile);
        let _ = crate::panels::edit::vignetting_calibration_note(&info.matched);
    }
}

/// #42 (#157): a reply that is an error is told once, is not shown as "no calibration" and is not asked for again until what it depends
/// on changes.
#[test]
fn a_calibration_reply_that_fails_is_told_once_and_not_kept_as_an_empty_one() {
    use crate::panels::edit::vignetting_calibration_info;
    let mut app = app();
    let ctx = egui::Context::default();
    let settings = lcc_develop::DevelopSettings::default();
    let ghost = lcc_catalog::PhotoId(9_999_999);
    let asked = in_pass(&ctx, |ctx| vignetting_calibration_info(&mut app, ctx, ghost, &settings));
    assert!(asked.is_none(), "an unreadable reply is not an empty calibration");
    assert_eq!(errors(&app).len(), 1, "the failure is told: {:?}", errors(&app));
    assert!(matches!(&app.ui.vignetting_calibration_info, Some((id, _, None)) if *id == ghost), "kept as 'not read'");

    app.ui.toasts.clear();
    let again = in_pass(&ctx, |ctx| vignetting_calibration_info(&mut app, ctx, ghost, &settings));
    assert!(again.is_none());
    assert!(errors(&app).is_empty(), "not asked again while nothing changed: {:?}", errors(&app));

    // a photo that is there reads, and is kept as read
    let id = app.session.visible_cloned()[0];
    let info = in_pass(&ctx, |ctx| vignetting_calibration_info(&mut app, ctx, id, &settings));
    assert!(info.is_some_and(|i| i.map.is_none() && !i.raw), "a demo photo has no calibration and is no raw");
    assert!(errors(&app).is_empty());
}

/// #43: an f-number reads the same everywhere (`f/4`, not `f/4.0` in one line and `f/4` in the next), a focal length in whole
/// millimetres, and a date is cut by characters.
#[test]
fn a_calibrations_aperture_and_date_read_the_same_in_every_line() {
    use crate::panels::edit::{CalibrationSource, aperture_label, capture_day, focal_label, replace_question};
    for (a, want) in [(4.0, "f/4"), (1.8, "f/1.8"), (5.6, "f/5.6"), (1.4, "f/1.4"), (11.0, "f/11"), (6.299999, "f/6.3")] {
        assert_eq!(aperture_label(a), want);
        let line = CalibrationSource { aperture: Some(a), ..Default::default() }.line();
        assert_eq!(line, want, "the panel's line says it the same way");
        let mut map = a_calibration_map("REF.NEF", "a9993e364706816aba3e25717850c26c9cd0d89d", 0.4);
        map.source.aperture = Some(a);
        assert!(replace_question(&[&map]).contains(&format!("at {want} on")), "the question too: {}", replace_question(&[&map]));
    }
    assert_eq!(focal_label(49.6), "50 mm");
    assert_eq!(capture_day("2021-03-27T10:00:00"), "2021-03-27");
    assert_eq!(capture_day("2021"), "2021", "a year alone is whole");
    assert_eq!(capture_day(""), "");
    assert_eq!(capture_day("2021年03月27日10:00"), "2021年03月27日10:00".chars().take(10).collect::<String>(), "cut by characters, not bytes");
}

/// #162: the Replace question names every reference the new one would replace, not the first only.
#[test]
fn the_replace_question_lists_every_reference_it_replaces() {
    use crate::panels::edit::replace_question;
    let one = a_calibration_map("REF_0001.NEF", "a9993e364706816aba3e25717850c26c9cd0d89d", 0.4);
    let two = a_calibration_map("REF_0002.NEF", "84983e441c3bd26ebaae4aa1f95129e5e54670f1", 0.45);
    let q1 = replace_question(&[&one]);
    assert!(q1.contains("REF_0001.NEF") && q1.contains("Replace it?"), "{q1}");
    let q2 = replace_question(&[&one, &two]);
    assert!(q2.contains("REF_0001.NEF") && q2.contains("REF_0002.NEF") && q2.contains('2') && q2.contains("Replace them?"), "{q2}");
    assert!(q2.contains("NIKKOR Z 85mm f/1.8 S") && q2.contains("f/1.8") && q2.contains("Nikon Z 8"), "{q2}");
    assert_eq!(replace_question(&[]), "", "none: no question, no panic");

    // end to end: Create over two references in use asks about both
    let (mut app, id) = raw_using(&one, "NIKKOR Z 85mm f/1.8 S", "Nikon Z 8", Some(1.8));
    let record = Box::new(lcc_catalog::VignettingMapRecord { map: two.clone(), photo: None, added: String::new(), withdrawn: false });
    app.session.catalog.apply(lcc_catalog::Op::AddVignettingMap { id: lcc_develop::VignettingMapId::of(&two), record }).expect("a second reference");
    let new = a_calibration_map("REF_0003.NEF", "da39a3ee5e6b4b0d3255bfef95601890afd80709", 0.5);
    let pass = lcc_raw::vignetting_plausibility::Plausibility::judge(lcc_raw::vignetting_plausibility::Metrics {
        level: 0.3,
        falloff: 1.0,
        ..Default::default()
    });
    let measured = lcc_engine::cmd::vignetting_calibration::Measured::for_tests(new, pass);
    crate::panels::edit::continue_vignetting_calibration(&mut app, id, measured, false).expect("asks");
    let Some(crate::state::Dialog::VignettingReplace { question, .. }) = app.ui.dialog.clone() else { panic!("asks first: {:?}", app.ui.dialog) };
    assert!(question.contains("REF_0001.NEF") && question.contains("REF_0002.NEF"), "both are named: {question}");
}

/// #160: the Apply tooltip says why there is nothing to apply: a photo that is not a raw gets its own reason.
#[test]
fn the_apply_tooltip_says_why_there_is_nothing_to_apply() {
    use crate::panels::edit::{CalibrationAuto, CalibrationInfo, CalibrationNone as N, calibration_apply_unavailable as why};
    assert_eq!(why(&N::NotRaw, None), "Vignetting calibrations are made from raw photos");
    assert_eq!(why(&N::NoReferenceAtAperture, Some(2.8)), "No reference at f/2.8 for this lens yet");
    assert_eq!(why(&N::NoReferenceAtAperture, None), "No reference for this camera and lens yet", "no aperture to name");
    assert_eq!(why(&N::NoReference, Some(2.8)), "No reference for this camera and lens yet");
    assert_eq!(why(&N::Other("future".into()), None), "No reference for this camera and lens yet");
    // the engine's own answer for a demo photo (not a raw) is the reason the tooltip now names
    let mut app = app();
    let id = app.session.visible_cloned()[0];
    let info = CalibrationInfo::parse(&app.run("vignettingCalibration.photo", json!({"id": id.0})).expect("answers"));
    assert!(matches!(info.auto, CalibrationAuto::None { why: N::NotRaw, .. }), "{:?}", info.auto);
}

/// #44: the error for a measured reference that is gone is a sentence of the interface (capitalised, from the catalogs), not a
/// lower-case string of the code.
#[test]
fn the_error_for_a_reference_that_is_gone_is_a_sentence() {
    let mut app = app();
    let said = crate::panels::edit::create_vignetting_calibration_anyway(&mut app, 424_242).expect_err("nothing was measured");
    assert_eq!(said, "The measured reference is gone; Create again");
    let said = crate::panels::edit::replace_vignetting_calibration(&mut app, 424_242).expect_err("nothing was measured");
    assert_eq!(said, "The measured reference is gone; Create again");
}

// ------------------------------------------------------------------------------------------------ slider reset on a raw (#215)

/// #215: a slider's own default on a raw photo is the photo's camera default (a raw starts with its own sharpening): a default within
/// 1e-9 of the control's is the control's, one further off is the photo's.
#[test]
fn a_raw_photos_slider_default_is_its_camera_default_past_a_billionth() {
    use crate::panels::edit::photo_default_spec;
    let spec = lcc_develop::controls::find("detail.sharpenAmount").expect("a control");
    let (app, id) = raw_using(&a_calibration_map("REF.NEF", "a9993e364706816aba3e25717850c26c9cd0d89d", 0.4), "", "", None);
    let photo = app.session.catalog.photo(id).expect("the photo");
    let camera = lcc_develop::controls::get(&photo.camera_defaults(), spec.id).expect("a value");
    assert!(camera > spec.default + 1.0, "the premise: a raw starts sharpened ({camera} against {})", spec.default);
    let own = photo_default_spec(&app, spec).expect("the raw has its own default");
    assert_eq!(own.default, camera.clamp(spec.min, spec.max));

    // at the boundary: a control whose default is the camera's, give or take a billionth, has nothing of its own
    for (off, own) in [(0.0, false), (5e-10, false), (-5e-10, false), (2e-9, true), (-2e-9, true)] {
        let near = lcc_develop::ControlSpec { default: camera + off, ..*spec };
        assert_eq!(photo_default_spec(&app, &near).is_some(), own, "off by {off}");
    }
}

/// #215: on a raw photo with a non-zero default, a double click on the slider's name brings the value to that default, in one undo
/// step (not to the control's zero).
#[test]
fn double_clicking_a_raw_photos_sharpening_goes_to_its_camera_default() {
    let mut h = raw_edit_panel(&["detail"], false);
    let spec = lcc_develop::controls::find("detail.sharpenAmount").expect("a control");
    let id = h.app.session.active().expect("a photo");
    let camera = lcc_develop::controls::get(&h.app.session.catalog.photo(id).expect("it").camera_defaults(), spec.id).expect("a value");
    assert!(camera > 1.0, "the premise: a raw starts sharpened: {camera}");
    command(&mut h, "develop.set", json!({"control": spec.id, "value": 7.0}));
    assert_eq!(lcc_develop::controls::get(&develop(&h), spec.id), Some(7.0));
    let undo = h.app.session.undo.len();
    ask(&mut h, "ui.clickWidget", json!({"id": format!("sliderLabel:{}", spec.id), "count": 2, "fx": 0.1}));
    assert_eq!(lcc_develop::controls::get(&develop(&h), spec.id), Some(camera), "back to the camera's default, not to {}", spec.default);
    assert_eq!(h.app.session.undo.len() - undo, 1, "one undo step");
}
