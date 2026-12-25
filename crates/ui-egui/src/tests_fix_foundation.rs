//! The shared pieces the Develop panel fixes of review b64b stand on: the failure toast helper, the `ui.setValue` command,
//! the control surface's interface targets and `section.color`.

use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::{BRUSH_SIZE_DEFAULT, BRUSH_SIZE_MAX, BRUSH_SIZE_MIN, BrushPreset};
use crate::toast::ToastKind;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn app() -> LccApp {
    LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() })
}

/// Runs `f` inside one egui pass (the span a click or a drag's commands are run in).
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

fn exposure(app: &LccApp) -> f64 {
    app.session.develop_of(app.session.active().unwrap()).unwrap().light.exposure
}

fn errors(app: &LccApp) -> Vec<String> {
    app.ui.toasts.iter().filter(|t| t.kind == ToastKind::Error).map(|t| t.text.clone()).collect()
}

const BAD: &str = "develop.set";

fn bad_params() -> Value {
    json!({"control": "no.such.control", "value": 1.0})
}

/// A failure with other words than [`bad_params`]'.
fn other_params() -> Value {
    json!({"control": "light.exposure", "value": "high"})
}

/// #132 (#01, #155, #209): a command that fails is told of: the engine's own words, as an error toast, once.
#[test]
fn run_reported_tells_of_a_failure_once_and_hands_back_a_reply_when_it_worked() {
    let mut app = app();
    let ctx = egui::Context::default();

    let reply = in_pass(&ctx, |ctx| app.run_reported(ctx, "develop.set", json!({"control": "light.exposure", "value": 1.0})));
    assert!(reply.is_some(), "a command that worked gives its reply");
    assert_eq!(exposure(&app), 1.0);
    assert!(errors(&app).is_empty(), "and says nothing");

    let message = app.run(BAD, bad_params()).unwrap_err();
    assert!(!message.is_empty());
    let reply = in_pass(&ctx, |ctx| app.run_reported(ctx, BAD, bad_params()));
    assert!(reply.is_none(), "a failed one gives nothing");
    assert_eq!(errors(&app), vec![crate::state::plain_toast_text(message.clone())], "the engine's message, as an error toast");
    assert_eq!(exposure(&app), 1.0, "and nothing else changed");
}

/// The first failure of an interaction (one pass) tells; the failures it causes after that are not a toast each. The same
/// failure on the next pass of a drag is the toast that is there. A different failure in a later interaction tells again.
#[test]
fn run_reported_tells_once_per_interaction_not_once_per_command() {
    let mut app = app();
    let ctx = egui::Context::default();

    // one pass: the begin, the set and the end of a drag all fail, with their own words
    in_pass(&ctx, |ctx| {
        app.run_reported(ctx, BAD, bad_params());
        app.run_reported(ctx, BAD, other_params());
        app.run_reported(ctx, "develop.set", json!({"control": "light.contrast", "value": [1]}));
    });
    assert_eq!(errors(&app).len(), 1, "one toast for the interaction: {:?}", errors(&app));

    // the next frame of a drag that still fails: the same words, the toast already there
    in_pass(&ctx, |ctx| app.run_reported(ctx, BAD, bad_params()));
    assert_eq!(errors(&app).len(), 1, "{:?}", errors(&app));

    // another interaction, another failure: told too
    in_pass(&ctx, |ctx| app.run_reported(ctx, BAD, other_params()));
    assert_eq!(errors(&app).len(), 2, "{:?}", errors(&app));
}

/// A sequence stops at the first step that fails (the later ones depend on it), tells once, and gives the replies only when
/// every step worked.
#[test]
fn run_sequence_reported_stops_at_the_first_failure() {
    let mut app = app();
    let ctx = egui::Context::default();

    let replies = in_pass(&ctx, |ctx| {
        app.run_sequence_reported(
            ctx,
            vec![
                ("develop.set", json!({"control": "light.exposure", "value": 0.5})),
                ("develop.set", json!({"control": "light.contrast", "value": 10.0})),
            ],
        )
    });
    assert_eq!(replies.map(|r| r.len()), Some(2));
    assert!(errors(&app).is_empty());

    let replies = in_pass(&ctx, |ctx| {
        app.run_sequence_reported(
            ctx,
            vec![(BAD, bad_params()), ("develop.set", json!({"control": "light.exposure", "value": 2.0})), (BAD, other_params())],
        )
    });
    assert!(replies.is_none());
    assert_eq!(exposure(&app), 0.5, "the step after the failed one did not run");
    assert_eq!(errors(&app).len(), 1, "{:?}", errors(&app));
}

/// A failure outside an egui pass (a script's) is still one toast and does not need the pass to have a number.
#[test]
fn report_once_gives_the_value_of_an_ok_result_and_tells_of_an_error() {
    let mut app = app();
    let ctx = egui::Context::default();
    assert_eq!(app.report_once(&ctx, Ok::<_, String>(5)), Some(5));
    assert!(errors(&app).is_empty());
    assert_eq!(app.report_once(&ctx, Err::<u8, _>("it broke")), None);
    assert_eq!(errors(&app), vec!["it broke".to_string()]);
}

/// #66 (#137, #146): `ui.setValue` moves an interface value the way its slider does, held to the range; what is not an
/// interface value, or not a finite number, is an error that changes nothing.
#[test]
fn ui_set_value_moves_an_interface_value_and_refuses_what_is_not_one() {
    let mut app = app();
    let id = app.session.active().unwrap();
    let history = |app: &LccApp| app.session.catalog.photo(id).map_or(0, |p| p.history.len());
    let steps = history(&app);

    for (target, field) in [
        ("ui.brushSize", (|b: &BrushPreset| f64::from(b.size)) as fn(&BrushPreset) -> f64),
        ("ui.brushFeather", |b| f64::from(b.feather)),
        ("ui.brushFlow", |b| f64::from(b.flow)),
        ("ui.brushDensity", |b| f64::from(b.density)),
    ] {
        let reply = app.run("ui.setValue", json!({"id": target, "value": 33.0})).unwrap();
        assert_eq!((reply["id"].as_str(), reply["value"].as_f64()), (Some(target), Some(33.0)), "{target}");
        assert_eq!(field(&app.ui.brush_set(app.ui.brush_erasing())), 33.0, "{target} reaches the brush");
        // held to its range, whatever it is given
        for (given, held) in [(1e308, 100.0), (-1e308, if target == "ui.brushFeather" || target == "ui.brushDensity" { 0.0 } else { 1.0 })] {
            app.run("ui.setValue", json!({"id": target, "value": given})).unwrap();
            assert_eq!(field(&app.ui.brush_set(app.ui.brush_erasing())), held, "{target} at {given}");
        }
    }
    app.run("ui.setValue", json!({"id": "ui.maskOverlayOpacity", "value": 80.0})).unwrap();
    assert_eq!(app.ui.mask_overlay_opacity, 80.0);
    app.run("ui.setValue", json!({"id": "ui.brushAutoRange", "value": -40.0})).unwrap();
    assert_eq!(app.ui.brush_auto_range, -40.0);
    app.run("ui.setValue", json!({"id": "ui.brushAutoRange", "value": 500.0})).unwrap();
    assert_eq!(app.ui.brush_auto_range, 100.0, "held to the Auto Mask range");
    app.run("ui.setValue", json!({"id": "ui.spotsThreshold", "value": 12.0})).unwrap();
    assert_eq!(app.ui.spots_threshold, 12.0);
    app.run("ui.setValue", json!({"id": "ui.removeFeather", "value": 20.0})).unwrap();
    assert_eq!(app.ui.remove_feather, 20.0);
    assert_eq!(history(&app), steps, "an interface value is not an Undo step");
    assert_eq!(exposure(&app), 0.0);

    let before = (app.ui.brush_set(false), app.ui.mask_overlay_opacity, app.ui.spots_threshold, app.ui.brush_auto_range, exposure(&app));
    for params in [
        json!({}),
        json!({"id": "ui.brushSize"}),
        json!({"value": 5}),
        json!({"id": "ui.brushSize", "value": "big"}),
        json!({"id": "ui.brushSize", "value": null}),
        json!({"id": "ui.brushSize", "value": [1]}),
        json!({"id": 7, "value": 5}),
        json!({"id": "ui.noSuchThing", "value": 5}),
        json!({"id": "light.exposure", "value": 3.0}),
        json!({"id": "mask.amount", "value": 3.0}),
        json!({"id": "", "value": 3.0}),
        json!(null),
    ] {
        let e = app.run("ui.setValue", params.clone()).err().unwrap_or_else(|| panic!("{params} must be refused"));
        assert!(e.starts_with("ui.setValue:"), "{params}: {e}");
        let after = (app.ui.brush_set(false), app.ui.mask_overlay_opacity, app.ui.spots_threshold, app.ui.brush_auto_range, exposure(&app));
        assert_eq!(after, before, "{params} changed something");
    }
    assert_eq!(history(&app), steps);
}

/// The command list says what `ui.setValue` takes (as it does for the engine's commands) and lists every interface value.
#[test]
fn ui_set_value_is_in_the_command_list_with_what_it_takes() {
    let app = app();
    let all = crate::control::all_commands(&app);
    let entry = all.as_array().unwrap().iter().find(|c| c["id"] == "ui.setValue").expect("ui.setValue is listed");
    // `ui.set` is the control channel's whole-state request, so a command of that name is out of its reach: a request
    // with `{id, value}` would merge two unknown keys into the state and report success
    assert!(all.as_array().unwrap().iter().all(|c| c["id"] != "ui.set"), "a command shares the name of a control request");
    assert_eq!(entry["ui"], true);
    let doc = entry["params"].as_str().expect("with its parameters");
    for target in lcc_surface::targets::all_targets().iter().filter(|t| t.kind == lcc_surface::targets::TargetKind::Ui) {
        assert!(doc.contains(&target.id), "{} is an interface value but not in the command's doc", target.id);
    }
}

/// #146 (and #82): a surface's reset of a brush value and a double-click on the slider go to the same value, the one the brush
/// starts at; and what the surface moves is held to the range the Size slider has.
#[test]
fn the_surfaces_brush_targets_start_where_the_brush_does() {
    use lcc_surface::targets::target_spec;
    let brush = BrushPreset::default();
    for (id, default) in
        [("ui.brushSize", brush.size), ("ui.brushFeather", brush.feather), ("ui.brushFlow", brush.flow), ("ui.brushDensity", brush.density)]
    {
        assert_eq!(target_spec(id).map(|t| t.default), Some(f64::from(default)), "{id}");
    }
    assert_eq!(BRUSH_SIZE_DEFAULT, 15.0);
    let size = target_spec("ui.brushSize").unwrap();
    assert_eq!((size.min, size.max), (f64::from(BRUSH_SIZE_MIN), f64::from(BRUSH_SIZE_MAX)));
    assert_eq!(target_spec("ui.brushAutoRange").map(|t| (t.min, t.max)), Some((-lcc_develop::AUTO_RANGE_MAX, lcc_develop::AUTO_RANGE_MAX)));

    // a reset by the control surface puts the brush where a new brush is
    let mut app = app();
    app.ui.set_brush_set(false, BrushPreset { size: 80.0, feather: 5.0, flow: 5.0, density: 5.0, auto_mask: false });
    for id in ["ui.brushSize", "ui.brushFeather", "ui.brushFlow", "ui.brushDensity"] {
        crate::surface::set_ui_value(&mut app, id, target_spec(id).unwrap().default);
    }
    assert_eq!(app.ui.brush_set(false), BrushPreset::default());
}

/// #131: the older `section.color` opens the section Color is in (Basic, `light`) instead of a section the panel does not have.
#[test]
fn section_color_opens_the_section_that_holds_color() {
    let mut h = Headless::new(app(), [1300.0, 1400.0], 1.0);
    let r = h.request("ui.set", json!({"module": "develop", "view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.only_sections_open(&[]);
    h.settle(SETTLE);
    let r = h.request("engine.execute", json!({"command": "section.color", "params": {"solo": true}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.ui.section_open("light"), "{:?}", h.app.ui.open_sections);
    assert!(!h.app.ui.section_open("color"), "there is no such section in the panel: {:?}", h.app.ui.open_sections);
}
