//! The shared pieces the Develop panel fixes of review b64b stand on: the failure toast helper, the `ui.set` command,
//! the control surface's interface targets and `section.color`.

use serde_json::{Value, json};

use crate::toast::ToastKind;
use crate::{LccApp, Services};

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
