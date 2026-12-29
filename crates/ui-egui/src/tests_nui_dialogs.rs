//! Renders the small dialogs in the Compact look. With `NUI_SHOTS` set to a folder, writes one PNG per dialog
//! (`<name>.png`) so the windows can be compared with the pictures; without it, only checks that each draws.

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LccApp, Services};
use serde_json::json;
use std::time::Duration;

const T: Duration = Duration::from_secs(20);

fn save(dir: &std::path::Path, name: &str, image: &egui::ColorImage) {
    let [w, h] = image.size;
    let rgb: Vec<u8> = image.pixels.iter().flat_map(|c| [c.r(), c.g(), c.b()]).collect();
    if let Some(img) = image::RgbImage::from_raw(w as u32, h as u32, rgb) {
        let _ = std::fs::create_dir_all(dir);
        let _ = img.save(dir.join(name));
    }
}

/// The picture of the open dialog's window alone (with a little around it), or the whole frame when none is open.
fn dialog_image(h: &Headless) -> egui::ColorImage {
    let full = h.paint();
    let Some((_, r)) = h.app.widgets.iter().find(|(id, _)| id == "dialog:window") else { return full };
    let [w, hh] = full.size;
    let x0 = (r.left() - 10.0).max(0.0) as usize;
    let y0 = (r.top() - 10.0).max(0.0) as usize;
    let x1 = ((r.right() + 10.0) as usize).min(w);
    let y1 = ((r.bottom() + 10.0) as usize).min(hh);
    if x1 <= x0 + 8 || y1 <= y0 + 8 {
        return full;
    }
    let mut pixels = Vec::with_capacity((x1 - x0) * (y1 - y0));
    for y in y0..y1 {
        pixels.extend_from_slice(&full.pixels[y * w + x0..y * w + x1]);
    }
    egui::ColorImage { size: [x1 - x0, y1 - y0], source_size: egui::vec2((x1 - x0) as f32, (y1 - y0) as f32), pixels }
}

fn app(compact: bool, size: [f32; 2]) -> Headless {
    let services = Services { png: None, ..Default::default() };
    let mut app = LccApp::new(lcc_engine::Session::with_demo(), services);
    app.ui.settings.compact_layout = compact;
    let mut h = Headless::new(app, size, 1.0);
    let r = h.request("ui.set", json!({"view": "photoGrid"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(Duration::from_secs(120));
    h
}

#[test]
fn small_dialogs_draw_in_the_compact_look() {
    let dir = std::env::var_os("NUI_SHOTS").map(std::path::PathBuf::from);
    let size = std::env::var("NUI_SIZE")
        .ok()
        .and_then(|s| s.split_once('x').and_then(|(w, h)| Some([w.parse().ok()?, h.parse().ok()?])))
        .unwrap_or([1100.0, 760.0]);
    let compact = std::env::var("NUI_CLASSIC").is_err();
    let mut h = app(compact, size);
    match std::env::var("NUI_THEME").as_deref() {
        Ok("midnight") => h.app.ui.settings.select_theme(crate::theme::ThemeKind::Midnight),
        Ok("silver") => h.app.ui.settings.select_theme(crate::theme::ThemeKind::Silver),
        Ok("paper") => h.app.ui.settings.select_theme(crate::theme::ThemeKind::Paper),
        _ => {}
    }
    h.app.session.trash = Some(std::sync::Arc::new(|_| Ok(())));
    h.settle(Duration::from_secs(60));
    let only = std::env::var("NUI_ONLY").ok();
    let cmds: Vec<(&str, serde_json::Value)> = vec![
        ("copy-settings", json!({"command": "dialog.copySettings", "params": {}})),
        ("create-preset", json!({"command": "dialog.createPreset", "params": {}})),
        ("paste-settings", json!({"command": "dialog.pasteSettings", "params": {}})),
        ("new-album", json!({"command": "dialog.newAlbum", "params": {}})),
        ("auto-stack", json!({"command": "dialog.autoStack", "params": {}})),
        ("about", json!({"command": "app.about", "params": {}})),
        ("shortcuts", json!({"command": "app.shortcuts", "params": {}})),
        ("whats-new", json!({"command": "app.whatsNew", "params": {}})),
        ("system-info", json!({"command": "app.systemInfo", "params": {}})),
        ("view-options", json!({"command": "view.viewOptions", "params": {}})),
        ("cull", json!({"command": "dialog.cull", "params": {}})),
        ("label-names", json!({"command": "dialog.labelNames", "params": {}})),
        ("advanced-search", json!({"command": "dialog.advancedSearch", "params": {}})),
        ("sync-settings", json!({"command": "dialog.syncSettings", "params": {}})),
        ("watermark", json!({"command": "dialog.watermark", "params": {}})),
        ("crop-overlays", json!({"command": "dialog.cropOverlays", "params": {}})),
        ("update", json!({"command": "app.checkForUpdates", "params": {}})),
        ("contact-sheet", json!({"command": "dialog.contactSheet", "params": {}})),
        ("rename-photo", json!({"command": "dialog.rename", "params": {}})),
    ];
    for (name, req) in cmds {
        if only.as_deref().is_some_and(|o| o != name) {
            continue;
        }
        let _ = h.request("engine.execute", req, T);
        h.settle(Duration::from_secs(60));
        let img = dialog_image(&h);
        if let Some(d) = &dir {
            save(d, &format!("{name}.png"), &img);
        }
        h.app.ui.dialog = None;
        h.step();
    }
    // every other command that opens a dialog by its id
    let listed: Vec<String> = crate::menus::ui_commands().map(|c| c.0.to_string()).filter(|id| id.starts_with("dialog.")).collect();
    let mut report = String::new();
    for id in listed {
        let name = id.replace("dialog.", "cmd-");
        if only.as_deref().is_some_and(|o| o != name) {
            continue;
        }
        let _ = h.request("engine.execute", json!({"command": id, "params": {}}), T);
        h.settle(Duration::from_secs(60));
        let opened = h.app.ui.dialog.is_some();
        report.push_str(&format!("{id}: {}\n", if opened { "opened" } else { "no dialog" }));
        if let Some(d) = &dir {
            // (a tool window has no dialog: the whole frame shows it)
            save(d, &format!("{name}.png"), &dialog_image(&h));
        }
        h.app.ui.dialog = None;
        // close the tool windows each command may have opened, so the next picture is clean
        let _ = h.request("engine.execute", json!({"command": "dialog.identityPlateSetup", "params": {"close": "cancel"}}), T);
        let _ = h.request("ui.key", json!({"key": "Escape"}), T);
        h.settle(Duration::from_secs(60));
        h.step();
    }
    if let Some(d) = &dir {
        let _ = std::fs::write(d.join("opened.txt"), report);
    }
    let others: Vec<(&str, Dialog)> = vec![
        ("confirm-delete", Dialog::ConfirmDelete { count: 1, disk_files: 1, ids: vec![1] }),
        ("confirm-delete-many", Dialog::ConfirmDelete { count: 7, disk_files: 0, ids: vec![1, 2, 3, 4, 5, 6, 7] }),
        ("confirm-purge", Dialog::ConfirmPurge { count: 3, all: false }),
    ];
    for (name, d) in others {
        if only.as_deref().is_some_and(|o| o != name) {
            continue;
        }
        h.app.ui.dialog = Some(d);
        h.settle(Duration::from_secs(60));
        let img = dialog_image(&h);
        if let Some(dd) = &dir {
            save(dd, &format!("{name}.png"), &img);
        }
        h.app.ui.dialog = None;
        h.step();
    }
}

/// Every dialog a command opens keeps each of its rows inside its window's sides, at a normal window size
/// (no label, key or field runs out past the card's edge).
#[test]
fn no_dialog_row_passes_its_card() {
    let mut h = app(true, [1366.0, 768.0]);
    h.app.session.trash = Some(std::sync::Arc::new(|_| Ok(())));
    h.settle(Duration::from_secs(60));
    let listed: Vec<String> = crate::menus::ui_commands().map(|c| c.0.to_string()).filter(|id| id.starts_with("dialog.")).collect();
    let mut bad: Vec<String> = Vec::new();
    for id in listed.iter().map(String::as_str).chain(["view.viewOptions", "app.about"]) {
        let _ = h.request("engine.execute", json!({"command": "module.library", "params": {}}), T);
        h.settle(Duration::from_secs(60));
        // (what the window behind the dialog already shows is not the dialog's)
        let behind: Vec<(String, egui::Rect)> = h.app.widgets.clone();
        let _ = h.request("engine.execute", json!({"command": id, "params": {}}), T);
        h.settle(Duration::from_secs(60));
        if id != "dialog.print"
            && h.app.ui.dialog.is_some()
            && let Some(window) = h.app.widgets.iter().find(|(w, _)| w == "dialog:window").map(|(_, r)| *r)
        {
            for (w, r) in h.app.widgets.iter() {
                // (the rows a dialog draws: ticks, fields, drop-downs, sliders, radios and its own keys)
                let mine =
                    ["check:", "field:", "combo:", "radio:", "slider:", "formBand:", "button:dialog", "dropdown:"].iter().any(|p| w.starts_with(p));
                let skip = !mine || w.starts_with("dialog:");
                if skip
                    || behind.iter().any(|(b, br)| b == w && br == r)
                    || !window.contains(r.center())
                    || r.width() < 2.0
                    || r.width() > window.width() * 0.95
                    || r.height() > window.height() * 0.95
                {
                    continue;
                }
                if r.right() > window.right() - 6.0 || r.left() < window.left() + 6.0 {
                    bad.push(format!("{id}: {w} {r:?} past the window {window:?}"));
                }
            }
        }
        h.app.ui.dialog = None;
        let _ = h.request("engine.execute", json!({"command": "dialog.identityPlateSetup", "params": {"close": "cancel"}}), T);
        let _ = h.request("ui.key", json!({"key": "Escape"}), T);
        h.step();
    }
    assert!(bad.is_empty(), "rows past their card:\n{}", bad.join("\n"));
}

/// Messages, the Activity list and the quit prompt in the Compact layout: an Undo message with a kit key, and Activity
/// rows with a Cancel key. With `NUI_SHOTS` set, writes `messages.png` and `quit-prompt.png`.
#[test]
fn messages_and_activity_draw_in_the_compact_look() {
    let dir = std::env::var_os("NUI_SHOTS").map(std::path::PathBuf::from);
    let mut h = app(true, [1100.0, 760.0]);
    let now = h.time();
    h.app.ui.show_toast(crate::toast::Toast::new(crate::ToastKind::Message, "12 photos added to Album Picks", now));
    h.app.ui.toast_action = Some(crate::state::ToastAction {
        text: "Moved 12 photos to Album Picks".into(),
        button: "Undo".into(),
        command: "edit.undo".into(),
        params: json!({}),
        until: now + 600.0,
        users_go_back: false,
    });
    let g1 = h.app.session.activity.start("export", "Exporting 412 photos", lcc_engine::activity::Cancel::Yes);
    g1.progress(177, 412);
    std::thread::sleep(Duration::from_millis(700));
    h.step();
    h.step();
    h.app.activity_list = true;
    h.step();
    h.settle(Duration::from_secs(60));
    let has = |h: &Headless, id: &str| h.app.widgets.iter().any(|(w, _)| w == id);
    assert!(has(&h, "button:toastAction"), "the Undo message has its key");
    assert!(has(&h, &format!("activity:cancel:{}", g1.id())), "the task has a Cancel key");
    if let Some(d) = &dir {
        save(d, "messages.png", &h.paint());
    }
    h.app.ui.toasts.clear();
    h.app.ui.toast_action = None;
    h.app.activity_list = false;
    h.app.quit_prompt = Some(crate::QuitPrompt::Tasks("1 task is still running: Exporting. Quitting stops it.".into()));
    h.settle(Duration::from_secs(60));
    if let Some(d) = &dir {
        save(d, "quit-prompt.png", &h.paint());
    }
    h.app.quit_prompt = None;
    h.step();
}
