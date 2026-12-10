use lcc_engine::segment::{DownloadStatus, NOT_INSTALLED, Segmenter};
use lcc_engine::{AiModel, ErrorKind};
use serde_json::json;

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{CommandError, LccApp, Services};

fn demo() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    Headless::new(app, [1200.0, 800.0], 1.0)
}

#[test]
fn ai_mask_errors_offer_the_model_by_kind() {
    let mut h = demo();
    let ctx = h.view.ctx.clone();
    let missing = CommandError { message: "Das SAM-3-Modell ist nicht installiert".into(), kind: ErrorKind::ModelMissing(AiModel::Sam3) };
    h.app.ai_error(&ctx, missing, Some(("object", "new")));
    if Segmenter::AVAILABLE {
        assert_eq!(h.app.ui.dialog, Some(Dialog::Settings { tab: "ai".into() }));
    } else {
        assert_eq!(h.app.ui.dialog, None, "a build without AI masks has nothing to offer");
    }
    h.app.ui.dialog = None;
    h.app.ai_error(&ctx, format!("{NOT_INSTALLED}: but this is some other failure"), None);
    assert_eq!(h.app.ui.dialog, None, "decided on the kind, not the words");

    let face = CommandError { message: "x".into(), kind: ErrorKind::ModelMissing(AiModel::FaceDetector) };
    h.app.ai_error(&ctx, face, None);
    assert!(!matches!(h.app.ui.dialog, Some(Dialog::SamModel { .. })), "{:?}", h.app.ui.dialog);
}

#[test]
fn run_typed_keeps_the_kind_and_run_the_message() {
    let dir = lcc_testkit::TempDir::new("lc-ui-error-kinds");
    let mut h = demo();
    let _ = std::fs::remove_dir_all(&dir);
    h.app.session.face_models_dir = Some(dir.join("models"));

    h.app.session.segmenter.models_root = Some(dir.join("models"));
    let typed = h.app.run_typed("faces.detect", json!({})).unwrap_err();
    if Segmenter::AVAILABLE {
        assert_eq!(typed.kind, ErrorKind::ModelMissing(AiModel::FaceDetector), "{typed}");
    } else {

        assert_ne!(typed.kind, ErrorKind::ModelMissing(AiModel::FaceDetector), "{typed}");
    }
    h.app.ui.dialog = None;
    let text = h.app.run("faces.detect", json!({})).unwrap_err();
    assert_eq!(text, typed.message);
    let unknown = h.app.run_typed("no.such.command", json!({})).unwrap_err();
    assert_eq!(unknown.kind, ErrorKind::UnknownCommand, "{unknown}");

    assert_eq!(CommandError::from("Tick the box to accept the model's terms first".to_string()).kind, ErrorKind::Other);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_cancelled_sam_download_is_told_by_its_flag() {
    let ended = |error: &str, cancelled: bool| {
        crate::sam_download_ended(&DownloadStatus { error: Some(error.into()), cancelled, ..DownloadStatus::default() }).unwrap()
    };
    let (text, error) = ended("Download abgebrochen", true);
    assert!(!error && text.starts_with("SAM 3 download stopped"), "{text}");
    let (text, error) = ended("could not download model.safetensors: the mirror cancelled the transfer", false);
    assert!(error && text.starts_with("The SAM 3 download failed: "), "{text}");
    assert_eq!(crate::sam_download_ended(&DownloadStatus::default()), None);
}

#[test]
fn a_missing_sam2_opens_the_ai_models_dialog() {
    let mut h = demo();
    let ctx = h.view.ctx.clone();
    let missing = CommandError { message: "x".into(), kind: ErrorKind::ModelMissing(AiModel::Sam2) };
    h.app.ai_error(&ctx, missing, Some(("object", "new")));
    if !Segmenter::AVAILABLE {
        assert_eq!(h.app.ui.dialog, None);
        return;
    }
    assert_eq!(h.app.ui.dialog, Some(Dialog::Settings { tab: "ai".into() }));
    h.app.ui.dialog = None;
    h.app.run("dialog.aiModels", json!({})).unwrap();
    assert!(matches!(&h.app.ui.dialog, Some(Dialog::Settings { tab }) if tab == "ai"));
    h.step();
    assert!(matches!(&h.app.ui.dialog, Some(Dialog::Settings { tab }) if tab == "ai"), "it stays open while shown");
}

#[test]
fn the_ai_models_dialog_offers_the_mediapipe_models() {
    if !Segmenter::AVAILABLE {
        lcc_testkit::skip!(Feature, "a build without AI masks offers no models");
        return;
    }
    let mut h = demo();
    h.app.run("dialog.aiModels", json!({})).unwrap();
    h.step();
    h.step();
    let shown =
        |id: &str| h.app.widgets.iter().any(|(w, _)| w == &format!("button:aiModelDownload-{id}") || w == &format!("link:aiModelLicense-{id}"));
    for id in ["sam3", "subject", "sam2", "people", "face"] {
        assert!(shown(id), "the dialog lists {id}");
    }
}

#[test]
fn the_ai_models_dialog_lists_the_downloadable_denoise_models() {
    let dir = lcc_testkit::TempDir::new("lc-ui-denoise-known");
    let known: Vec<String> = lcc_denoise::known::all().into_iter().filter(|k| k.download.is_some()).map(|k| k.manifest.id).collect();
    if known.is_empty() {
        lcc_testkit::skip!(Feature, "a build without own-model or rawnind-model offers no denoise download");
        return;
    }

    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 1800.0], 1.0);
    let _ = std::fs::remove_dir_all(&dir);
    h.app.session.set_denoise_models_dir(Some(dir.join("denoise-models")));
    h.app.run("dialog.aiModels", json!({})).unwrap();
    h.step();
    h.step();
    for id in &known {
        let w = format!("denoise:download:{id}");
        assert!(h.app.widgets.iter().any(|(n, _)| n == &w), "the dialog lists {id}");

        crate::settings_screen::reveal(&mut h, &w);
        assert_eq!(h.request("ui.clickWidget", json!({"id": w}), std::time::Duration::from_secs(5))["ok"], true, "{id}");
        h.step();
        assert!(
            matches!(h.app.ui.dialog, Some(Dialog::DenoiseModel { accepted: false, .. })),
            "Download shows the terms first: {:?} {:?}",
            h.app.ui.dialog,
            h.app.widgets.iter().find(|(n, _)| n == &w)
        );
        h.app.run("dialog.aiModels", json!({})).unwrap();
        h.step();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Audit AI-5: a missing model is never swallowed because another dialog is open: Settings jumps to AI Models, any
/// other dialog stays as it is and the error is a toast.
#[test]
fn a_missing_model_with_another_dialog_open_is_still_said() {
    if !Segmenter::AVAILABLE {
        return;
    }
    let mut h = demo();
    let ctx = h.view.ctx.clone();
    let missing = || CommandError { message: "The people model is not installed".into(), kind: ErrorKind::ModelMissing(AiModel::People) };
    h.app.ui.dialog = Some(Dialog::Settings { tab: "general".into() });
    h.app.ai_error(&ctx, missing(), None);
    assert_eq!(h.app.ui.dialog, Some(Dialog::Settings { tab: "ai".into() }), "Settings goes to AI Models");
    h.app.ui.dialog = Some(Dialog::CropOverlays { picked: Vec::new() });
    h.app.ui.toasts.clear();
    h.app.ai_error(&ctx, missing(), None);
    assert_eq!(h.app.ui.dialog, Some(Dialog::CropOverlays { picked: Vec::new() }), "the other dialog is left alone");
    assert!(h.app.ui.toasts.iter().any(|t| t.text.contains("not installed")), "{:?}", h.app.ui.toasts);
}
