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
    let missing = CommandError::new("Das SAM-3-Modell ist nicht installiert", ErrorKind::ModelMissing(AiModel::Sam3));
    h.app.ai_error(&ctx, missing, Some(("object", "new")));
    if Segmenter::AVAILABLE {
        assert_eq!(h.app.ui.dialog, Some(Dialog::Settings { tab: "ai".into() }));
    } else {
        assert_eq!(h.app.ui.dialog, None, "a build without AI masks has nothing to offer");
    }
    h.app.ui.dialog = None;
    h.app.ai_error(&ctx, format!("{NOT_INSTALLED}: but this is some other failure"), None);
    assert_eq!(h.app.ui.dialog, None, "decided on the kind, not the words");

    let face = CommandError::new("x", ErrorKind::ModelMissing(AiModel::FaceDetector));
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
    let missing = CommandError::new("x", ErrorKind::ModelMissing(AiModel::Sam2));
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
    let missing = || CommandError::new("The people model is not installed", ErrorKind::ModelMissing(AiModel::People));
    h.app.ui.dialog = Some(Dialog::Settings { tab: "general".into() });
    h.app.ai_error(&ctx, missing(), None);
    assert_eq!(h.app.ui.dialog, Some(Dialog::Settings { tab: "ai".into() }), "Settings goes to AI Models");
    h.app.ui.dialog = Some(Dialog::CropOverlays { picked: Vec::new() });
    h.app.ui.toasts.clear();
    h.app.ai_error(&ctx, missing(), None);
    assert_eq!(h.app.ui.dialog, Some(Dialog::CropOverlays { picked: Vec::new() }), "the other dialog is left alone");
    assert!(h.app.ui.toasts.iter().any(|t| t.text.contains("not installed")), "{:?}", h.app.ui.toasts);
}

/// A typed error keeps its kind and figures from the engine to the app's caller and to an agent's reply; a menu
/// click's reply, and every other error, is the message alone.
#[test]
fn a_typed_error_reaches_the_control_reply() {
    let mut h = demo();
    let t = std::time::Duration::from_secs(30);
    let typed = h.app.run_typed("test.typedError", json!({"kind": "resourceLimit"})).unwrap_err();
    assert_eq!(typed.kind, ErrorKind::ResourceLimit);
    assert_eq!(typed.data.as_ref().unwrap()["needed"], 3000);

    for method in ["engine.execute", "command"] {
        let r = h.request(method, json!({"command": "test.typedError", "params": {"kind": "resourceLimit"}}), t);
        assert_eq!(r["ok"], false, "{method}: {r}");
        assert_eq!(r["error"], "too large for this computer", "{method}");
        assert_eq!(r["errorKind"], "resourceLimit", "{method}: {r}");
        assert_eq!(r["errorData"]["granted"], 2000, "{method}: {r}");
    }
    let r = h.request("engine.execute", json!({"command": "test.typedError", "params": {"kind": "needsConfirmation"}}), t);
    assert_eq!(r["errorKind"], "needsConfirmation", "{r}");
    assert_eq!(r["errorData"]["triggers"], json!(["sheets", "photos"]), "{r}");
    let r = h.request("engine.execute", json!({"command": "test.typedError", "params": {"kind": "cancelled"}}), t);
    assert_eq!(r["errorKind"], "cancelled", "{r}");
    assert!(r.get("errorData").is_none(), "{r}");

    // a menu click is a person's: a missing model is only its message, a job too large its dialog
    let click = h.request("ui.menu.invoke", json!({"command": "test.typedError", "params": {"kind": "modelMissing"}}), t);
    assert_eq!(click["error"], "no model", "{click}");
    assert!(click.get("errorKind").is_none() && click.get("errorData").is_none(), "{click}");
    let click = h.request("ui.menu.invoke", json!({"command": "test.typedError", "params": {"kind": "resourceLimit"}}), t);
    assert_eq!(click["result"]["dialog"], "jobRefusal", "{click}");
    let plain = h.request("engine.execute", json!({"command": "test.typedError", "params": {"kind": "x"}}), t);
    assert!(plain.get("errorKind").is_none() && plain.get("errorData").is_none(), "{plain}");
}

/// A print's refusal is shown when it came from the menu bar or a shortcut, which otherwise drop errors.
#[test]
fn a_refused_print_says_why() {
    let services = Services { png: None, ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.app.native_menu = false;
    let t = std::time::Duration::from_secs(30);
    h.settle(t);
    for (id, params) in [("module.print", json!({})), ("printui.set", json!({"settings": {"destination": "printer"}}))] {
        h.app.run(id, params).unwrap();
    }
    h.step();
    let refusal = h.app.run("printui.print", json!({})).unwrap_err();
    h.app.ui.toasts.clear();

    // ⌘P
    assert_eq!(h.request("ui.key", json!({"key": "p", "cmd": true}), t)["ok"], true);
    h.step();
    let shown = h.app.ui.toast().map(|t| t.text.clone()).unwrap_or_default();
    assert!(shown.contains(&refusal), "shortcut: {shown:?} / {refusal:?}");
    h.app.ui.toasts.clear();

    // File ▸ Print…
    for id in ["menu:File", "menuitem:dialog.print"] {
        let r = h.request("ui.clickWidget", json!({"id": id}), t);
        assert_eq!(r["ok"], true, "{id}: {r}");
        h.step();
    }
    let shown = h.app.ui.toast().map(|t| t.text.clone()).unwrap_or_default();
    assert!(shown.contains(&refusal), "menu bar: {shown:?} / {refusal:?}");
}

#[test]
fn every_print_job_id_is_a_command() {
    let known: Vec<&str> = crate::menus::ui_commands().map(|c| c.0).collect();
    for id in ["printui.print", "printui.printOne", "app.print", "dialog.print", "app.contactSheet", "book.export"] {
        assert!(crate::menubar::is_print_job(id), "{id}");
        assert!(known.contains(&id), "{id} is not a command");
    }
    assert!(!crate::menubar::is_print_job("printui.set"));
}

/// A contact sheet too large for the computer: a person gets a dialog with the figures, from the menu and from the
/// contact sheet's own dialog; a script gets the figures and no dialog.
#[test]
fn a_contact_sheet_too_large_is_explained_in_a_dialog() {
    let mut h = demo();
    let t = std::time::Duration::from_secs(60);
    h.settle(t);
    let dir = lcc_testkit::TempDir::new("lc-ui-job-refusal");
    let path = dir.join("sheet.pdf").to_string_lossy().into_owned();
    h.app.run("app.jobMemoryOverride", json!({"class": "render", "gib": 0.000001})).unwrap();

    let script = h.request("engine.execute", json!({"command": "app.contactSheet", "params": {"path": path}}), t);
    assert_eq!(script["errorKind"], "resourceLimit", "{script}");
    assert_eq!(script["errorData"]["basis"], "override", "{script}");
    assert!(script["error"].as_str().unwrap().contains("fewer photos"), "{script}");
    assert_eq!(h.app.ui.dialog, None, "a script opens nothing");
    // the engine's own command, the same
    let script = h.request("engine.execute", json!({"command": "export.contactSheet", "params": {"path": path}}), t);
    assert_eq!(script["errorKind"], "resourceLimit", "{script}");

    let asked = h.app.run("app.contactSheet", json!({"path": path})).unwrap();
    assert_eq!(asked, json!({"asked": true, "dialog": "jobRefusal"}));
    let Some(Dialog::JobRefusal { refusal }) = h.app.ui.dialog.clone() else { panic!("{:?}", h.app.ui.dialog) };
    assert!(refusal.needed > refusal.granted);
    h.step();
    assert_eq!(h.request("ui.dialog.confirm", json!({}), t)["ok"], true);
    assert_eq!(h.app.ui.dialog, None, "OK only closes it");

    // a menu click stands for a person
    let click = h.request("ui.menu.invoke", json!({"command": "app.contactSheet", "params": {"path": path}}), t);
    assert_eq!(click["result"]["dialog"], "jobRefusal", "{click}");
    h.app.ui.dialog = None;

    // from the contact sheet's dialog: OK asks where to save, and the file dialog's answer runs the command again
    let answer = path.clone();
    h.app.services.picker = Some(Box::new(move |_| {
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Ok(vec![answer.clone()])).map_err(|e| e.to_string())?;
        Ok(rx)
    }));
    h.app.ui.dialog = Some(Dialog::ContactSheet { options: Default::default() });
    h.step();
    assert_eq!(h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), t)["ok"], true);
    assert!(h.step_until(t, |h| matches!(h.app.ui.dialog, Some(Dialog::JobRefusal { .. }))), "{:?}", h.app.ui.dialog);
    assert!(!dir.join("sheet.pdf").exists(), "nothing was written");
    assert!(h.app.export.is_none(), "and nothing started");
}

#[test]
fn a_refusal_says_what_holds_the_memory_and_what_to_do() {
    use lcc_engine::refusal::{Advice, Basis, Holder, Refusal};
    let lines = |basis, holder, advice: &[Advice]| {
        crate::panels::dialogs::job_refusal_lines(&Refusal { needed: 900 << 20, granted: 512 << 20, basis, holder, advice: advice.to_vec() })
            .join("\n")
    };
    let all = lines(Basis::PoolShare, Some(Holder::Render { bytes: 3 << 20 }), &[Advice::FewerPhotos, Advice::CloseOtherApps, Advice::RaiseOverride]);
    for part in ["900 MB", "512 MB", "holding 3 MB", "fewer photos", "Close other apps", "_RENDER_MEMORY"] {
        assert!(all.contains(part), "{part}: {all}");
    }
    assert!(lines(Basis::PoolShare, Some(Holder::CacheBudget { bytes: 2 << 20 }), &[]).contains("caches are set to keep 2 MB"));
    assert!(lines(Basis::PoolReducedByPressure, Some(Holder::Pressure), &[]).contains("short of memory"));
    assert!(lines(Basis::CgroupHeadroom, None, &[]).contains("container"));
    assert!(lines(Basis::FreeMemoryVeto, None, &[]).contains("free right now"));
    let bare = lines(Basis::Override, None, &[]);
    assert!(bare.lines().count() == 1 && !bare.contains("other apps"), "{bare}");
}

/// Every way of printing is held to the memory budget (the book's export is checked with the other book tests): a script gets the figures and no dialog, a
/// person the dialog, and nothing is written.
#[test]
fn every_print_entry_refuses_a_job_too_large() {
    let mut h = demo();
    let t = std::time::Duration::from_secs(60);
    h.settle(t);
    let dir = lcc_testkit::TempDir::new("lc-ui-print-budget");
    let path = dir.join("out.pdf").to_string_lossy().into_owned();
    h.app.run("module.print", json!({})).unwrap();
    h.app.run("app.jobMemoryOverride", json!({"class": "render", "gib": 0.000001})).unwrap();
    for command in ["printui.print", "printui.printOne", "app.print", "dialog.print"] {
        let params = json!({"path": path, "destination": "pdf"});
        let script = h.request("engine.execute", json!({"command": command, "params": params}), t);
        assert_eq!(script["errorKind"], "resourceLimit", "{command}: {script}");
        assert_eq!(h.app.ui.dialog, None, "{command}: a script opens nothing");
        assert_eq!(h.app.run(command, params).unwrap(), json!({"asked": true, "dialog": "jobRefusal"}), "{command}");
        assert!(matches!(h.app.ui.dialog, Some(Dialog::JobRefusal { .. })), "{command}");
        h.app.ui.dialog = None;
    }
    assert!(!dir.join("out.pdf").exists() && !h.app.print.busy);
}

/// A slideshow export, a timelapse and a web gallery are held to the memory budget the same way: a script gets the
/// figures and no dialog, a person the dialog, and nothing is written.
#[test]
fn the_slideshow_timelapse_and_web_exports_refuse_a_job_too_large() {
    let mut h = demo();
    let t = std::time::Duration::from_secs(60);
    h.settle(t);
    let dir = lcc_testkit::TempDir::new("lc-ui-exporter-budget");
    let out = dir.join("out").to_string_lossy().into_owned();
    let movie = dir.join("tl.mp4").to_string_lossy().into_owned();
    h.app.run("app.jobMemoryOverride", json!({"class": "render", "gib": 0.000001})).unwrap();
    let cases = [
        ("slideshow.exportJpeg", json!({"dir": out})),
        ("slideshow.exportPdf", json!({"dir": out})),
        ("slideshow.exportVideo", json!({"dir": out})),
        ("slideshow.export", json!({"dir": out, "format": "jpeg"})),
        ("app.timelapse", json!({"path": movie, "size": "64x64"})),
        ("webui.export", json!({"dir": out})),
    ];
    for (command, params) in cases {
        let script = h.request("engine.execute", json!({"command": command, "params": params}), t);
        assert_eq!(script["errorKind"], "resourceLimit", "{command}: {script}");
        assert_eq!(h.app.ui.dialog, None, "{command}: a script opens nothing");
        assert_eq!(h.app.run(command, params).unwrap(), json!({"asked": true, "dialog": "jobRefusal"}), "{command}");
        let Some(Dialog::JobRefusal { refusal }) = h.app.ui.dialog.clone() else { panic!("{command}: {:?}", h.app.ui.dialog) };
        assert!(refusal.needed > refusal.granted, "{command}: {refusal:?}");
        h.app.ui.dialog = None;
    }
    assert!(!std::path::Path::new(&out).exists() && !std::path::Path::new(&movie).exists(), "nothing is written");
}

/// A selection over what one job holds is refused, not cut to the first photos.
#[test]
fn a_print_of_too_many_photos_is_refused_not_cut() {
    let mut h = demo();
    h.app.run("module.print", json!({})).unwrap();
    let id = h.app.session.catalog.photos().next().unwrap().id;
    let max = lcc_print::job::MAX_PHOTOS;
    for (command, what, max) in [("printui.print", "a print", max), ("printui.saveCreation", "a saved print", 5_000)] {
        h.app.session.selection.ids = vec![id; max + 1];
        let e = h.app.run(command, json!({"destination": "printer", "name": "x"})).unwrap_err();
        assert!(e.contains(&format!("{} photos are selected and {what} takes at most {max}", max + 1)), "{command}: {e}");
    }
}

/// A print over a threshold asks before anything: before a file name, with nothing written, and the yes prints the
/// photos that were asked about even if the selection has changed since.
#[test]
fn a_large_print_is_asked_about_before_a_file_name() {
    // (a tall window: the File menu's Print must be on screen to be clicked)
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let t = std::time::Duration::from_secs(120);
    h.settle(t);
    let dir = lcc_testkit::TempDir::new("lc-ui-print-review");
    let path = dir.join("big.pdf").to_string_lossy().into_owned();
    h.app.run("module.print", json!({})).unwrap();
    h.app.run("printui.set", json!({"settings": {"destination": "pdf", "job": {"dpi": 72}}})).unwrap();
    let ids: Vec<_> = h.app.session.catalog.photos().take(2).map(|p| p.id).collect();
    let many: Vec<_> = std::iter::repeat_n(ids[0], 201).collect();
    h.app.session.selection.ids = many.clone();
    let asked_names = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (count, answer) = (asked_names.clone(), path.clone());
    h.app.services.picker = Some(Box::new(move |_| {
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Ok(vec![answer.clone()])).map_err(|e| e.to_string())?;
        Ok(rx)
    }));

    let script = h.request("engine.execute", json!({"command": "printui.print", "params": {}}), t);
    assert_eq!(script["errorKind"], "needsConfirmation", "{script}");
    assert_eq!(script["errorData"]["pages"], 201, "{script}");
    assert_eq!(h.app.ui.dialog, None, "a script opens nothing");

    for command in ["dialog.print", "app.print", "printui.print"] {
        let asked = h.app.run(command, json!({})).unwrap();
        assert_eq!(asked, json!({"asked": true, "dialog": "printReview"}), "{command}");
        assert!(matches!(h.app.ui.dialog, Some(Dialog::PrintReview { .. })), "{command}");
        h.app.ui.dialog = None;
    }
    assert_eq!(asked_names.load(std::sync::atomic::Ordering::SeqCst), 0, "no file name before the question");

    // ⌘P and the menu bar ask too
    h.app.native_menu = false;
    h.step();
    assert_eq!(h.request("ui.key", json!({"key": "p", "cmd": true}), t)["ok"], true);
    h.step();
    assert!(matches!(h.app.ui.dialog, Some(Dialog::PrintReview { .. })), "shortcut: {:?}", h.app.ui.dialog);
    h.app.ui.dialog = None;
    h.step();
    for widget in ["menu:File", "menuitem:dialog.print"] {
        let r = h.request("ui.clickWidget", json!({"id": widget}), t);
        assert_eq!(r["ok"], true, "{widget}: {r}");
        h.step();
    }
    assert!(matches!(h.app.ui.dialog, Some(Dialog::PrintReview { .. })), "menu bar: {:?}", h.app.ui.dialog);

    // the selection moves on; the yes is still about the photos asked about
    h.app.session.selection.ids = vec![ids[1]];
    assert_eq!(h.request("ui.dialog.confirm", json!({}), t)["ok"], true);
    assert!(h.step_until(t, |h| !h.app.print.busy && h.app.print.last.is_some()), "{:?}", h.app.print.last);
    let last = h.app.print.last.clone().unwrap();
    assert_eq!((last["pages"].as_u64(), h.app.ui.dialog.clone()), (Some(201), None), "{last}");
    assert!(dir.join("big.pdf").exists());
}

#[test]
fn a_large_contact_sheet_is_asked_about_before_a_file_name() {
    let mut h = demo();
    let t = std::time::Duration::from_secs(120);
    h.settle(t);
    let dir = lcc_testkit::TempDir::new("lc-ui-sheet-review");
    let path = dir.join("sheet.pdf").to_string_lossy().into_owned();
    let id = h.app.session.catalog.photos().next().unwrap().id;
    h.app.session.selection.ids = vec![id; 201];
    let answer = path.clone();
    h.app.services.picker = Some(Box::new(move |_| {
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Ok(vec![answer.clone()])).map_err(|e| e.to_string())?;
        Ok(rx)
    }));
    h.app.ui.dialog =
        Some(Dialog::ContactSheet { options: lcc_engine::creations::ContactSheetOptions { columns: 1, rows: 1, ..Default::default() } });
    h.step();
    assert_eq!(h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), t)["ok"], true);
    h.step();
    assert!(matches!(h.app.ui.dialog, Some(Dialog::PrintReview { .. })), "{:?}", h.app.ui.dialog);
    assert!(h.app.pending_picks.is_empty() && !dir.join("sheet.pdf").exists());
    assert_eq!(h.request("ui.dialog.confirm", json!({}), t)["ok"], true);
    assert!(h.step_until(t, |h| h.app.export.is_none() && h.app.pending_picks.is_empty() && dir.join("sheet.pdf").exists()), "{:?}", h.app.ui.dialog);
}

#[test]
fn the_paper_area_a_print_is_asked_about_is_kept_with_the_settings() {
    let mut h = demo();
    let usual = lcc_print::review::CONFIRM_AREA_MM2;
    h.app.run("app.printConfirmArea", json!({"m2": 2.5})).unwrap();
    assert_eq!(h.app.ui.settings.print_confirm_area_mm2, 2_500_000);
    h.step();
    assert_eq!(h.app.session.print_confirm_area_mm2, 2_500_000);
    h.app.run("app.printConfirmArea", json!({"m2": null})).unwrap();
    assert_eq!(h.app.ui.settings.print_confirm_area_mm2, 0);
    h.step();
    assert_eq!(h.app.session.print_confirm_area_mm2, usual);
    // a stored figure out of range is passed over
    h.app.ui.settings.print_confirm_area_mm2 = 1;
    h.step();
    assert_eq!(h.app.session.print_confirm_area_mm2, usual);
}

#[test]
fn a_review_says_how_large_the_job_is() {
    use lcc_print::review::{Review, Trigger};
    let review = Review {
        destination: lcc_print::job::Destination::Printer,
        photos: 120,
        pages: 60,
        sheets: 180,
        paper_area_mm2: 7_900_000,
        whole_library: true,
        reduced: 3,
        triggers: vec![Trigger::Sheets],
    };
    let all = crate::panels::dialogs::print_review_lines(&review).join("\n");
    for part in ["Photos: 120. Pages: 60.", "180 sheets", "7.9 m²", "below the resolution asked for: 3.", "everything shown"] {
        assert!(all.contains(part), "{part}: {all}");
    }
    let file = Review { destination: lcc_print::job::Destination::Pdf, sheets: 60, paper_area_mm2: 0, whole_library: false, reduced: 0, ..review };
    assert_eq!(crate::panels::dialogs::print_review_lines(&file).len(), 1);
}

/// A print whose photos can't be rendered as large as the page needs says so, in the result and in the notice.
#[test]
fn a_print_below_its_resolution_says_so() {
    let mut h = demo();
    let t = std::time::Duration::from_secs(120);
    h.settle(t);
    let dir = lcc_testkit::TempDir::new("lc-ui-print-small");
    let path = dir.join("big.pdf").to_string_lossy().into_owned();
    // the page is estimated at more than the 8 GiB a 16 GB computer grants a render
    h.app.run("app.jobMemoryOverride", json!({"class": "render", "gib": 16})).unwrap();
    h.app.run("module.print", json!({})).unwrap();
    // a 40 in square page at 360 ppi asks for more than 12,000 px
    h.app.run("printui.set", json!({"settings": {"page": {"size": {"w": 2880, "h": 2880}}, "job": {"dpi": 360}}})).unwrap();
    h.app.run("printui.printOne", json!({"destination": "pdf", "path": path})).unwrap();
    assert!(h.step_until(t, |h| !h.app.print.busy && h.app.print.last.is_some()), "{:?}", h.app.print.last);
    let last = h.app.print.last.clone().unwrap();
    assert!(last["warnings"].to_string().contains("below the resolution"), "{last}");
    let shown = h.app.ui.toast().map(|t| t.text.clone()).unwrap_or_default();
    assert!(shown.contains("1 warning") && shown.contains("below the resolution"), "{shown}");
}

/// What can't be done is refused before anything is asked: a printer address that is none, a job the computer can't
/// hold, a photo that isn't there; and an error after the yes is said.
#[test]
fn nothing_is_asked_about_a_print_that_cannot_run() {
    let mut h = demo();
    let t = std::time::Duration::from_secs(60);
    h.settle(t);
    let dir = lcc_testkit::TempDir::new("lc-ui-print-order");
    let path = dir.join("x.pdf").to_string_lossy().into_owned();
    h.app.run("module.print", json!({})).unwrap();
    h.app.run("printui.set", json!({"settings": {"destination": "printer", "job": {"dpi": 72}}})).unwrap();
    let id = h.app.session.catalog.photos().next().unwrap().id;
    h.app.session.selection.ids = vec![id; 51];

    // large enough to be asked about
    let e = h.app.run_typed("printui.print", json!({"printer": "ipp://127.0.0.1:9/p"})).unwrap_err();
    assert_eq!(e.kind, ErrorKind::NeedsConfirmation, "{e}");
    assert_eq!(e.data.as_ref().unwrap()["sheets"], 51, "{e}");
    // A name without "://" is a Windows printer name and passes the form check there; a scheme the
    // printer does not speak fails the form check everywhere, so the address really comes first on
    // every platform.
    let e = h.app.run_typed("printui.print", json!({"printer": "ftp://not-a-printer"})).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Other, "the address comes first: {e}");
    let e = h.app.run_typed("printui.print", json!({"printer": "ipp://127.0.0.1:9/p", "ids": [id.0, u64::MAX]})).unwrap_err();
    assert!(e.message.contains("no photo"), "{e}");

    h.app.run("app.jobMemoryOverride", json!({"class": "render", "gib": 0.000001})).unwrap();
    let many = vec![id.0; 201];
    for (command, params) in [
        ("printui.print", json!({"destination": "pdf", "path": path, "ids": many})),
        ("export.contactSheet", json!({"path": path, "columns": 1, "rows": 1, "ids": many})),
        ("print.render", json!({"path": path, "template": "1 Large with Stroke", "ids": many})),
    ] {
        let e = h.app.run_typed(command, params).unwrap_err();
        assert_eq!(e.kind, ErrorKind::ResourceLimit, "{command} is refused before it is asked about: {e}");
    }
    h.app.run("app.jobMemoryOverride", json!({"class": "render", "gib": null})).unwrap();

    // a yes to figures that have changed since asks again, with the new ones
    h.app.run("printui.set", json!({"settings": {"destination": "pdf"}})).unwrap();
    h.app.session.selection.ids = vec![id; 201];
    assert_eq!(h.app.run("printui.print", json!({"path": path})).unwrap()["dialog"], "printReview");
    h.app
        .run("printui.set", json!({"settings": {"image": {"repeatOne": true}, "layout": {"style": "singleImage", "grid": {"rows": 2, "cols": 1}}}}))
        .unwrap();
    h.app.session.selection.ids = vec![id];
    h.app.pending_job.as_mut().unwrap().1["ids"] = json!(vec![id.0; 300]);
    h.step();
    for confirm in ["button", "control"] {
        if confirm == "button" {
            assert_eq!(h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), t)["ok"], true);
            h.step();
        } else {
            h.app.pending_job.as_mut().unwrap().1["ids"] = json!(vec![id.0; 400]);
            assert_eq!(h.request("ui.dialog.confirm", json!({}), t)["ok"], true);
        }
        let Some(Dialog::PrintReview { review }) = &h.app.ui.dialog else { panic!("{confirm}: {:?}", h.app.ui.dialog) };
        assert_eq!(review.pages, if confirm == "button" { 300 } else { 400 }, "{confirm}");
        assert!(!dir.join("x.pdf").exists(), "{confirm}");
    }
    h.app.ui.dialog = None;
    h.app
        .run("printui.set", json!({"settings": {"image": {"repeatOne": false}, "layout": {"style": "singleImage", "grid": {"rows": 1, "cols": 1}}}}))
        .unwrap();

    // the yes, then something is wrong: it is said
    h.app.session.selection.ids = vec![id; 201];
    assert_eq!(h.app.run("printui.print", json!({"path": path})).unwrap()["dialog"], "printReview");
    h.app.print.busy = true;
    h.step();
    assert_eq!(h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), t)["ok"], true);
    h.step();
    let shown = h.app.ui.toast().map(|t| t.text.clone()).unwrap_or_default();
    assert!(shown.contains("already running"), "{shown:?}");
    assert_eq!(h.app.ui.dialog, None);
}

/// A print too large for memory offers the disk: one button takes it, and the file is written with nothing left
/// behind. Where the disk would not help, the dialog only closes.
#[test]
fn a_print_too_large_for_memory_offers_the_disk() {
    let mut h = demo();
    let t = std::time::Duration::from_secs(120);
    h.settle(t);
    let dir = lcc_testkit::TempDir::new("lc-ui-print-spill");
    let root = dir.join("scratch");
    h.app.session.scratch_dir = Some(root.clone());
    let path = dir.join("x.pdf").to_string_lossy().into_owned();
    h.app.run("module.print", json!({})).unwrap();
    h.app.run("printui.set", json!({"settings": {"destination": "pdf", "job": {"dpi": 72}}})).unwrap();
    let ids: Vec<_> = h.app.session.catalog.photos().take(24).map(|p| p.id).collect();
    h.app.session.selection.ids = ids.clone();
    let params = json!({"path": path});
    let gib = |bytes: u64| bytes as f64 / f64::from(1 << 30);

    h.app.run("app.jobMemoryOverride", json!({"class": "render", "gib": 0.000001})).unwrap();
    let e = h.app.run_typed("printui.print", params.clone()).unwrap_err();
    let needed = e.data.as_ref().unwrap()["needed"].as_u64().unwrap();
    // nothing fits: no offer, and Close is the only button
    assert_eq!(h.app.run("printui.print", params.clone()).unwrap()["dialog"], "jobRefusal");
    let Some(Dialog::JobRefusal { refusal }) = h.app.ui.dialog.clone() else { panic!("{:?}", h.app.ui.dialog) };
    assert_eq!(refusal.disk_offer(), None);
    assert!(h.app.pending_job.is_none());
    h.step();
    assert_eq!(button_text(&mut h, "button:dialogOk"), "Close");
    assert!(!h.app.widgets.iter().any(|(w, _)| w == "button:dialogCancel"), "nothing to cancel");
    h.app.ui.dialog = None;

    h.app.run("app.jobMemoryOverride", json!({"class": "render", "gib": gib(needed - 1024 * 1024)})).unwrap();
    assert_eq!(h.app.run("printui.print", params.clone()).unwrap()["dialog"], "jobRefusal");
    let Some(Dialog::JobRefusal { refusal }) = h.app.ui.dialog.clone() else { panic!("{:?}", h.app.ui.dialog) };
    assert!(refusal.disk_offer().is_some(), "{refusal:?}");
    let lines = crate::panels::dialogs::job_refusal_lines(&refusal).join("\n");
    assert!(lines.contains("use the disk instead"), "{lines}");
    assert!(!dir.join("x.pdf").exists());
    // the button that takes the disk says so, and the other one cancels
    h.step();
    assert_eq!((button_text(&mut h, "button:dialogOk"), button_text(&mut h, "button:dialogCancel")), ("Use the Disk".into(), "Cancel".into()));
    assert_eq!(h.request("ui.clickWidget", json!({"id": "button:dialogCancel"}), t)["ok"], true);
    h.step();
    assert!(h.app.ui.dialog.is_none() && !h.app.print.busy && !dir.join("x.pdf").exists(), "Cancel writes nothing");
    assert_eq!(h.app.run("printui.print", params.clone()).unwrap()["dialog"], "jobRefusal");
    // the selection moves on; the disk is taken for the photos asked about
    h.app.session.selection.ids = vec![ids[0]];
    h.step();
    assert_eq!(h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), t)["ok"], true);
    assert!(h.step_until(t, |h| !h.app.print.busy && h.app.print.last.is_some()), "{:?}", h.app.ui.dialog);
    let last = h.app.print.last.clone().unwrap();
    assert_eq!(last["pages"], 24, "{last}");
    assert!(dir.join("x.pdf").exists());
    assert!(std::fs::read_dir(&root).unwrap().next().is_none(), "the scratch files are gone");
    assert_eq!(h.app.ui.dialog, None);
}

/// The Print module finishes its renders for print: Print Adjustment changes the file.
#[test]
fn a_print_is_finished_with_the_print_adjustment() {
    let mut h = demo();
    let t = std::time::Duration::from_secs(60);
    h.settle(t);
    let dir = lcc_testkit::TempDir::new("lc-ui-print-finish");
    h.app.run("module.print", json!({})).unwrap();
    let mut files = Vec::new();
    for (name, brightness) in [("plain.pdf", 0.0), ("bright.pdf", 40.0)] {
        let color = json!({"adjust": true, "brightness": brightness});
        h.app.run("printui.set", json!({"settings": {"destination": "pdf", "job": {"dpi": 72, "color": color}}})).unwrap();
        let path = dir.join(name);
        h.app.print.last = None;
        h.app.run("printui.print", json!({"path": path.to_string_lossy()})).unwrap();
        assert!(h.step_until(t, |h| !h.app.print.busy && h.app.print.last.is_some()), "{name}");
        files.push(std::fs::read(path).unwrap());
    }
    assert_ne!(files[0], files[1]);
}

/// The words painted on a dialog's button.
fn button_text(h: &mut Headless, id: &str) -> String {
    let rect = h.app.widgets.iter().find(|(w, _)| w.as_str() == id).map(|(_, r)| *r).unwrap_or(egui::Rect::NOTHING);
    h.view
        .painted_shapes()
        .iter()
        .filter_map(|s| match s {
            egui::epaint::Shape::Text(t) if rect.contains(t.visual_bounding_rect().center()) => Some(t.galley.job.text.clone()),
            _ => None,
        })
        .collect()
}

/// A job needing both the disk and a yes: the refusal, then the question, then the save window, and the answers hold.
#[test]
fn a_large_job_keeps_the_disk_through_the_question_and_the_save_window() {
    let mut h = demo();
    let t = std::time::Duration::from_secs(180);
    h.settle(t);
    let dir = lcc_testkit::TempDir::new("lc-ui-print-chain");
    h.app.session.scratch_dir = Some(dir.join("scratch"));
    h.app.run("module.print", json!({})).unwrap();
    h.app.run("printui.set", json!({"settings": {"destination": "pdf", "job": {"dpi": 72}}})).unwrap();
    let ids: Vec<_> = h.app.session.catalog.photos().take(24).map(|p| p.id).collect();
    h.app.session.selection.ids = ids.iter().copied().cycle().take(201).collect();
    let answer = dir.join("chain.pdf").to_string_lossy().into_owned();
    h.app.services.picker = Some(Box::new(move |_| {
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Ok(vec![answer.clone()])).map_err(|e| e.to_string())?;
        Ok(rx)
    }));
    h.app.run("app.jobMemoryOverride", json!({"class": "render", "gib": 0.000001})).unwrap();
    let needed = h.app.run_typed("printui.print", json!({})).unwrap_err().data.unwrap()["needed"].as_u64().unwrap();
    let short = (needed - 1024 * 1024) as f64 / f64::from(1 << 30);
    h.app.run("app.jobMemoryOverride", json!({"class": "render", "gib": short})).unwrap();

    assert_eq!(h.app.run("printui.print", json!({})).unwrap()["dialog"], "jobRefusal");
    for dialog in ["refusal", "review"] {
        h.step();
        assert_eq!(h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), t)["ok"], true, "{dialog}");
        h.step();
        if dialog == "refusal" {
            assert!(matches!(h.app.ui.dialog, Some(Dialog::PrintReview { .. })), "{:?}", h.app.ui.dialog);
        }
    }
    assert!(h.step_until(t, |h| !h.app.print.busy && h.app.print.last.is_some()), "{:?}", h.app.ui.dialog);
    assert_eq!(h.app.print.last.as_ref().unwrap()["pages"], 201);
    assert!(dir.join("chain.pdf").exists() && dir.join("scratch").exists());
}

#[test]
fn a_refusal_says_how_much_disk_is_missing() {
    use lcc_engine::refusal::{Advice, Basis, Refusal};
    let refusal = Refusal {
        needed: 2 << 30,
        granted: 1 << 30,
        basis: Basis::PoolShare,
        holder: None,
        advice: vec![Advice::FreeDiskSpace { needed_bytes: 3 << 30, free_bytes: 1 << 30 }],
    };
    let lines = crate::panels::dialogs::job_refusal_lines(&refusal).join("\n");
    assert!(lines.contains("needs 3072 MB of free space, and 1024 MB is free"), "{lines}");
    assert_eq!(refusal.disk_offer(), None, "nothing to take yet");
}
