//! Auto Locate This Photo (`photo.autoLocate`) and the missing-photo badge's words.
//!
//! A missing photo's file is looked for where the rest of the library is now, on a worker thread: first the folder
//! its library neighbours live in (with the folders inside it), then the folder above it, then the one above that
//! (each with theirs). The file is told by name and size, and by content where the library knows the hash, as
//! Find Missing Photos does ([`lcc_engine::cmd::missing::plan_find_missing`]); the photo is relinked in one undo
//! step. A file with several look-alikes is never guessed.

use std::collections::HashMap;
use std::path::Path;

use lcc_catalog::{PhotoId, Source};
use serde_json::{Value, json};

use crate::LccApp;

const LABEL: &str = lcc_brand::msgid("Auto Locate This Photo");

/// How many photos each side of the missing one are asked where they live.
const NEIGHBOURS: usize = 8;

/// How many levels above the neighbours' folder are searched.
const LEVELS_UP: usize = 2;

/// The folders to search for photo `id`'s file, in order: where its neighbours are now, then up to [`LEVELS_UP`]
/// levels above it. Neighbours are the photos around it in the current view whose files are there (the grid's
/// order is the shoot's order); with none in view, the photos of the library. A folder that isn't one is skipped.
pub(crate) fn search_folders(app: &mut LccApp, id: PhotoId) -> Vec<String> {
    let view = app.session.visible_cloned();
    let at = view.iter().position(|v| *v == id);
    let around: Vec<PhotoId> = match at {
        Some(i) => view
            .get(i.saturating_sub(NEIGHBOURS)..(i + NEIGHBOURS + 1).min(view.len()))
            .unwrap_or_default()
            .iter()
            .copied()
            .filter(|v| *v != id)
            .collect(),
        None => view.iter().copied().take(200).collect(),
    };
    let mut homes: HashMap<String, usize> = HashMap::new();
    for n in around {
        let Some(Source::File { path }) = app.session.catalog.photo(n).map(|p| &p.source) else { continue };
        // (a photo whose original was never sent here says nothing about where files are)
        if app.session.original_elsewhere(n) || app.session.media.availability.is_offline(path) {
            continue;
        }
        if let Some(dir) = Path::new(path).parent().filter(|d| d.is_dir()) {
            *homes.entry(dir.to_string_lossy().to_string()).or_default() += 1;
        }
    }
    // the folder most of them are in (the first by name among equals, so the answer doesn't change between frames)
    let Some((home, _)) = homes.iter().max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0))) else { return Vec::new() };
    let mut folders = vec![home.clone()];
    let mut up = Path::new(home).parent();
    for _ in 0..LEVELS_UP {
        let Some(dir) = up else { break };
        folders.push(dir.to_string_lossy().to_string());
        up = dir.parent();
    }
    folders
}

/// `photo.autoLocate {id?, wait?, timeout?}`: the photo (default the active one) is looked for, in the background
/// (with `wait`, until the search ends: `{found, ...}` or an error saying nothing was found).
pub(crate) fn run(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let id = match p.get("id").and_then(Value::as_u64) {
        Some(n) => PhotoId(n),
        None => app.session.active().ok_or("no photo selected")?,
    };
    let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(false);
    let timeout = std::time::Duration::from_secs_f64(
        p.get("timeout").and_then(Value::as_f64).filter(|t| t.is_finite() && *t >= 0.0 && *t < 86_400.0).unwrap_or(600.0),
    );
    if app.tasks.is_running(LABEL) {
        return Err("Auto Locate is already searching".into());
    }
    match app.session.catalog.photo(id).map(|p| &p.source) {
        Some(Source::File { .. }) => {}
        Some(_) => return Err("only photos from files can be located".into()),
        None => return Err(format!("no photo {}", id.0)),
    }
    let folders = search_folders(app, id);
    let all = lcc_engine::cmd::missing::sought(&app.session);
    app.ui.last_find_missing_result = None;
    let work = move || -> Result<(Option<lcc_engine::cmd::missing::FindPlan>, bool), String> {
        let mut unsure = false;
        for folder in &folders {
            // the photo, and those whose files are in the folder (their files are not this photo's)
            let here: Vec<_> = all.iter().filter(|c| c.id == id || lcc_catalog::query::folder_within(&c.path, folder)).cloned().collect();
            let Ok(mut plan) = lcc_engine::cmd::missing::plan_find_missing(&here, folder) else { continue };
            unsure |= plan.ambiguous.iter().any(|a| a.id == id);
            plan.found.retain(|f| f.id == id);
            if !plan.found.is_empty() {
                return Ok((Some(plan), unsure));
            }
        }
        Ok((None, unsure))
    };
    let done = move |app: &mut LccApp, ctx: &egui::Context, result: Result<(Option<lcc_engine::cmd::missing::FindPlan>, bool), String>| {
        let answer = match result {
            Ok((Some(plan), _)) => app.run("library.findMissing", plan.to_json()).map(|v| {
                app.toast(ctx, crate::i18n::tr("Found the file for this photo").to_string());
                json!({"found": v.get("found").cloned().unwrap_or(Value::Null), "id": id.0})
            }),
            Ok((None, unsure)) => {
                app.toast(ctx, crate::i18n::tr("This photo's file isn't near the rest of the library. Try Locate Missing File…").to_string());
                Err(if unsure {
                    "several files look like this photo's; use Locate Missing File…"
                } else {
                    "this photo's file was not found near the rest of the library"
                }
                .to_string())
            }
            Err(e) => Err(e),
        };
        app.ui.last_find_missing_result = Some(answer);
    };
    crate::tasks::spawn(
        app,
        LABEL,
        crate::tasks::Row::Show("findMissing", lcc_engine::activity::Cancel::Drop("searches folders; the UI thread relinks the photo")),
        work,
        done,
    )?;
    if wait {
        let ctx = app.tasks.repaint.clone().unwrap_or_default();
        if !crate::tasks::wait_for(app, &ctx, LABEL, timeout) {
            return Err("Auto Locate: the search timed out (it continues in the background)".into());
        }
        return app.ui.last_find_missing_result.take().unwrap_or_else(|| Err("Auto Locate: the search ended without an answer".into()));
    }
    Ok(json!({"background": true}))
}

/// How many photos of the library were found missing. With a sync group some of the files found gone belong to photos
/// whose original was never sent here, so the photos are counted: once per change, however many cells ask.
fn missing_in_library(app: &LccApp) -> usize {
    let availability = &app.session.media.availability;
    if !app.session.sync_in_group() {
        return availability.gone_len();
    }
    let at = (availability.gone_generation(), app.session.catalog.revision);
    if let Some((was, n)) = app.missing_counted.get()
        && was == at
    {
        return n;
    }
    let n = app
        .session
        .catalog
        .photos()
        .filter(|p| lcc_engine::cmd::missing::checked_path(p).is_some_and(|f| availability.is_gone(f)) && !app.session.original_elsewhere(p.id))
        .count();
    app.missing_counted.set(Some((at, n)));
    n
}

/// What the missing-photo badge's hover says for photo `id`, line by line: what is wrong, where the photo was last
/// seen (its stored path), and how many photos of the library are missing. `None` while the photo's file is there
/// (or not known to be gone).
pub(crate) fn badge_lines(app: &LccApp, id: PhotoId) -> Option<Vec<String>> {
    let Some(Source::File { path }) = app.session.catalog.photo(id).map(|p| &p.source) else { return None };
    if !app.session.original_offline(id) {
        return None;
    }
    let missing = missing_in_library(app).max(1);
    Some(vec![
        crate::i18n::tr("File not found").to_string(),
        format!("{}: {path}", crate::i18n::tr("Last seen at")),
        format!("{}: {missing}", crate::i18n::tr("Missing photos in this library")),
    ])
}

/// The badge on a thumbnail whose original is missing: an exclamation mark in the picture's top-left corner, with
/// [`badge_lines`] on hover. `pic` is the thumbnail's rectangle.
pub(crate) fn badge(app: &LccApp, ui: &egui::Ui, id: PhotoId, pic: egui::Rect) {
    // (not `badge_lines`: its count of the library is made only for the tooltip on screen)
    let Some(Source::File { path }) = app.session.catalog.photo(id).map(|p| &p.source) else { return };
    if !app.session.original_offline(id) {
        return;
    }
    let size = 18.0_f32.min(pic.width() * 0.4).min(pic.height() * 0.4);
    if size < 8.0 {
        return;
    }
    let r = egui::Rect::from_min_size(pic.min + egui::vec2(4.0, 4.0), egui::vec2(size, size));
    let t = crate::theme::Tokens::get(ui.ctx());
    let painter = ui.painter();
    painter.circle_filled(r.center(), size / 2.0, egui::Color32::from_rgb(214, 59, 48));
    painter.text(r.center(), egui::Align2::CENTER_CENTER, "!", t.semibold(size * 0.75), egui::Color32::WHITE);
    crate::widgets::register(ui.ctx(), format!("badge:missing:{}", id.0), r);
    let resp = ui.interact(r, egui::Id::new(("missing-badge", id.0)), egui::Sense::hover());
    resp.widget_info(|| {
        let text = format!("{}. {}: {path}", crate::i18n::tr("File not found"), crate::i18n::tr("Last seen at"));
        egui::WidgetInfo::labeled(egui::WidgetType::Label, true, text)
    });
    resp.on_hover_ui(|ui| {
        let lines = badge_lines(app, id).unwrap_or_default();
        ui.label(egui::RichText::new(lines.first().cloned().unwrap_or_default()).strong());
        for line in lines.iter().skip(1) {
            ui.label(line);
        }
    });
}
