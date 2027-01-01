//! The file-name box shared by Rename Photos and Export.
//!
//! A name is a template (`{text:Couple}-{seq:4}`) shown as blocks (`[Couple] - [0001]`), with an Add
//! menu for the pieces. The couple's names and the start number are plain fields above it. The box
//! opens with what it held when it was last used ("like you never left"), and a naming preset keeps
//! the template only, never the typed names. Every template, old or hand-written, shows as blocks
//! and can still be edited as text.

use std::collections::BTreeMap;

use lcc_engine::cmd::manage::NamingMemory;
use lcc_engine::rename::{Block, join_blocks, split_blocks};
use serde_json::json;

use crate::LccApp;
use crate::theme::Tokens;

/// What a naming box edits.
pub(crate) struct Naming<'a> {
    /// `rename` or `export`: which remembered box this is, and the prefix of its widget ids.
    pub scope: &'a str,
    /// What the preset drop-down is called.
    pub preset_label: &'a str,
    pub template: &'a mut String,
    pub start: &'a mut u32,
    pub texts: &'a mut BTreeMap<String, String>,
    /// The text of a `{custom}` tag, for templates written before blocks existed.
    pub custom: Option<&'a mut String>,
    /// Whether the start number is asked even when the template has no number.
    pub always_start: bool,
}

/// The tag inside the braces, with a plain name for its block.
fn block_name(tag: &str, start: u32) -> String {
    let (head, arg) = tag.split_once(':').map_or((tag.trim(), ""), |(h, a)| (h.trim(), a.trim()));
    let t = |s: &str| crate::i18n::tr(s).to_string();
    match head.to_ascii_lowercase().as_str() {
        "name" | "filename" => t("Original name"),
        "num" => t("Number in name"),
        "seq" | "n" => {
            let width = arg.parse::<usize>().unwrap_or(1).clamp(1, 9);
            format!("{start:0width$}")
        }
        "date" => match arg {
            "" => t("Date"),
            "%Y" => t("Year"),
            "%m" => t("Month"),
            "%d" => t("Day"),
            "%H%M%S" => t("Time"),
            other => other.to_string(),
        },
        "folder" => t("Folder"),
        "camera" => t("Camera"),
        "lens" => t("Lens"),
        "iso" => t("ISO"),
        "rating" => t("Rating"),
        "title" => t("Title"),
        "creator" => t("Creator"),
        "ext" => t("Extension"),
        "custom" => t("Custom text"),
        "text" if !arg.is_empty() => arg.to_string(),
        _ => tag.to_string(),
    }
}

/// The built-in naming presets of a box: the app's four, and for Export the Lightroom-style names it
/// has always had (a number-less custom name, file name and sequence, date and file name).
fn builtins(scope: &str) -> Vec<lcc_engine::cmd::manage::NamingPreset> {
    let mut v = lcc_engine::cmd::manage::builtin_naming_presets();
    if scope == "export" {
        for (name, template) in [
            ("Filename - Sequence", "{name}-{seq:1}"),
            ("Custom Name", "{custom}"),
            ("Custom Name - Sequence", "{custom}-{seq:1}"),
            ("Date - Filename", "{date:%Y%m%d}-{name}"),
        ] {
            if !v.iter().any(|p| p.name == name) {
                v.push(lcc_engine::cmd::manage::NamingPreset { name: name.into(), template: template.into() });
            }
        }
    }
    v
}

/// The name of the preset whose template is `template`: the user's first, then the built-in ones.
fn preset_named(app: &LccApp, scope: &str, template: &str) -> Option<String> {
    let mine = app.session.naming_presets.iter().map(|p| (p.name.clone(), p.template.clone()));
    let built = builtins(scope).into_iter().map(|p| (p.name, p.template));
    mine.chain(built).find(|(_, t)| t.as_str() == template).map(|(n, _)| n)
}

/// What `scope` held when it was last used.
pub(crate) fn remembered(app: &LccApp, scope: &str) -> Option<NamingMemory> {
    app.session.naming_memory.get(scope).cloned()
}

/// Keeps what the box holds. The disk is written when `persist` (the box is left or a button
/// ends a field), so typing never writes a file per key.
pub(crate) fn remember(app: &mut LccApp, scope: &str, template: &str, start: u32, texts: &BTreeMap<String, String>, preset: &str, persist: bool) {
    let kept = app.session.naming_memory.get(scope).map(|m| m.preset.clone()).unwrap_or_default();
    let preset = if preset.is_empty() { kept.as_str() } else { preset };
    let mut m = NamingMemory { template: template.to_string(), start, texts: texts.clone(), preset: preset.to_string() };
    m.sanitize();
    if app.session.naming_memory.get(scope) != Some(&m) {
        app.session.naming_memory.insert(scope.to_string(), m);
        ui_dirty(app);
    }
    if persist && app.ui.naming_dirty {
        app.ui.naming_dirty = false;
        if let Err(e) = app.session.save_prefs() {
            log::warn!("naming memory: {e}");
            // the names the box held are not kept for next time: say so
            if let Some(ctx) = app.tasks.repaint.clone() {
                app.toast_error(&ctx, e.to_string());
            }
        }
    }
}

fn ui_dirty(app: &mut LccApp) {
    app.ui.naming_dirty = true;
}

/// A label for a new `{text:…}` block that no other block has.
fn new_text_label(template: &str) -> String {
    let have = lcc_engine::rename::text_labels(template);
    let base = crate::i18n::tr("Text").to_string();
    if !have.contains(&base) {
        return base;
    }
    (2..100).map(|i| format!("{base} {i}")).find(|l| !have.contains(l)).unwrap_or(base)
}

/// Puts `tag` into the template before the number (or last), with a dash between the blocks.
fn insert_tag(template: &mut String, tag: String) {
    let mut blocks = split_blocks(template);
    let at = blocks.iter().position(|b| matches!(b, Block::Tag(t) if t.starts_with("seq") || t.starts_with("n:") || t == "n"));
    match at {
        Some(i) => {
            blocks.insert(i, Block::Text("-".into()));
            blocks.insert(i, Block::Tag(tag));
        }
        None => {
            if !blocks.is_empty() {
                blocks.push(Block::Text("-".into()));
            }
            blocks.push(Block::Tag(tag));
        }
    }
    *template = join_blocks(&blocks);
}

/// The Add menu: text, number, date, the original file name and camera details. One click inserts.
fn add_menu(ui: &mut egui::Ui, scope: &str, template: &mut String) -> bool {
    let mut changed = false;
    let mut pick: Option<String> = None;
    let r = crate::widgets::text_button(ui, &format!("{scope}NamingAdd"), crate::i18n::tr("Add"), false);
    egui::Popup::menu(&r).show(|ui| {
        ui.set_min_width(150.0);
        if ui.button(crate::i18n::tr("Text")).clicked() {
            pick = Some(format!("text:{}", new_text_label(template)));
        }
        if ui.button(crate::i18n::tr("Number")).clicked() {
            pick = Some("seq:4".into());
        }
        ui.menu_button(crate::i18n::tr("Date"), |ui| {
            for (label, tag) in [("Year", "date:%Y"), ("Month", "date:%m"), ("Day", "date:%d"), ("Full Date", "date"), ("Time", "date:%H%M%S")] {
                if ui.button(crate::i18n::tr(label)).clicked() {
                    pick = Some(tag.into());
                }
            }
        });
        if ui.button(crate::i18n::tr("Original File Name")).clicked() {
            pick = Some("name".into());
        }
        ui.menu_button(crate::i18n::tr("Camera"), |ui| {
            for (label, tag) in [("Camera", "camera"), ("Lens", "lens"), ("ISO", "iso")] {
                if ui.button(crate::i18n::tr(label)).clicked() {
                    pick = Some(tag.into());
                }
            }
        });
        ui.menu_button(crate::i18n::tr("More"), |ui| {
            for (label, tag) in [
                ("Folder", "folder"),
                ("Title", "title"),
                ("Creator", "creator"),
                ("Rating", "rating"),
                ("Number in name", "num"),
                ("Extension", "ext"),
            ] {
                if ui.button(crate::i18n::tr(label)).clicked() {
                    pick = Some(tag.into());
                }
            }
        });
    });
    if let Some(tag) = pick {
        let numbered = tag.starts_with("seq") && template.contains("{seq");
        if !numbered {
            insert_tag(template, tag);
            changed = true;
        }
        egui::Popup::close_all(ui.ctx());
    }
    changed
}

/// A block as a pill: its text on a small rounded plate. A click opens the block's menu.
fn pill(ui: &mut egui::Ui, id: &str, text: &str) -> egui::Response {
    let t = crate::theme::Tokens::get(ui.ctx());
    let font = egui::FontId::proportional(12.5);
    let galley = ui.painter().layout_no_wrap(text.to_string(), font, t.text);
    let size = egui::vec2(galley.size().x + 16.0, 22.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let r = ui.interact(rect, ui.id().with(id), egui::Sense::click());
    let fill = if r.hovered() { t.pressed } else { t.button };
    ui.painter().rect_filled(rect, 11.0, fill);
    ui.painter().galley(egui::pos2(rect.left() + 8.0, rect.center().y - galley.size().y / 2.0), galley, t.text);
    crate::widgets::register(ui.ctx(), id, rect);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, text));
    r
}

/// The blocks of the template in a row. Text between tags is typed in place; a tag block opens a
/// menu to move or remove it.
fn blocks_row(ui: &mut egui::Ui, scope: &str, template: &mut String, start: u32) -> bool {
    let mut blocks = split_blocks(template);
    let mut changed = false;
    let mut action: Option<(usize, i8)> = None; // (block, -1 left / 1 right / 0 remove)
    ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
    for (i, b) in blocks.iter_mut().enumerate() {
        match b {
            Block::Tag(tag) => {
                let name = block_name(tag, start);
                let r = pill(ui, &format!("button:{scope}Block-{i}"), &name);
                egui::Popup::menu(&r).show(|ui| {
                    if ui.button(crate::i18n::tr("Move left")).clicked() {
                        action = Some((i, -1));
                    }
                    if ui.button(crate::i18n::tr("Move right")).clicked() {
                        action = Some((i, 1));
                    }
                    if ui.button(crate::i18n::tr("Remove")).clicked() {
                        action = Some((i, 0));
                    }
                });
            }
            Block::Text(text) => {
                let w = (text.chars().count() as f32 * 7.0 + 12.0).clamp(18.0, 200.0);
                let r = crate::text_field::TextField::singleline(&format!("field:{scope}Sep-{i}"), text).width(w).frame(false).show(ui);
                changed |= r.response.changed();
            }
        }
    }
    if let Some((i, how)) = action {
        match how {
            0 => {
                blocks.remove(i);
            }
            d => {
                let j = if d < 0 { i.checked_sub(1) } else { Some(i + 1) };
                if let Some(j) = j.filter(|j| *j < blocks.len()) {
                    blocks.swap(i, j);
                }
            }
        }
        changed = true;
        egui::Popup::close_all(ui.ctx());
    }
    if changed {
        *template = join_blocks(&blocks);
    }
    changed
}

/// The box. True when the template, a text or the start number changed this frame.
pub(crate) fn show(app: &mut LccApp, ui: &mut egui::Ui, mut n: Naming<'_>) -> bool {
    let t = Tokens::get(ui.ctx());
    let scope = n.scope.to_string();
    let mut changed = false;
    let stored = app.session.naming_memory.get(n.scope).map(|m| m.preset.clone()).unwrap_or_default();
    let by_template = preset_named(app, n.scope, n.template);
    let user_preset = |name: &str| app.session.naming_presets.iter().find(|p| p.name.eq_ignore_ascii_case(name)).cloned();
    // the preset the box is set from: the one whose template it still is, else the one it was loaded from
    let loaded = by_template.clone().or_else(|| user_preset(&stored).map(|p| p.name));
    let differs = loaded.as_ref().and_then(|l| user_preset(l)).is_some_and(|p| p.template != *n.template);

    // Preset: your presets, then the built-in ones; Save Changes when the template moved off the preset
    let mut chosen: Option<(String, String)> = None;
    let mut delete: Option<String> = None;
    let mut save_changes = false;
    crate::dialog_frame::form_row(ui, n.preset_label, |ui| {
        ui.horizontal(|ui| {
            // a built-in preset's name is the app's text; yours is shown as you typed it
            let shown = match &loaded {
                Some(name) => crate::i18n::builtin_label(name, user_preset(name).is_none()).to_string(),
                None => crate::i18n::tr("Custom").to_string(),
            };
            let width = (ui.available_width() - if differs { 124.0 } else { 0.0 }).max(120.0);
            let c = crate::widgets::combo_box(format!("{scope}NamingPreset")).width(width).selected_text(shown).show_ui(ui, |ui| {
                let mine: Vec<_> = app.session.naming_presets.iter().map(|p| (p.name.clone(), p.template.clone())).collect();
                for (name, tpl) in &mine {
                    let r = ui.selectable_label(loaded.as_deref() == Some(name.as_str()), name).on_hover_text(tpl.as_str());
                    if r.clicked() {
                        chosen = Some((name.clone(), tpl.clone()));
                    }
                    r.context_menu(|ui| {
                        if ui.button(crate::i18n::tr("Delete Preset")).clicked() {
                            delete = Some(name.clone());
                            ui.close();
                        }
                    });
                }
                if !mine.is_empty() {
                    ui.separator();
                }
                for p in builtins(&scope) {
                    let on = loaded.as_deref() == Some(p.name.as_str());
                    if ui.selectable_label(on, crate::i18n::tr(&p.name)).on_hover_text(p.template.as_str()).clicked() {
                        chosen = Some((p.name.clone(), p.template.clone()));
                    }
                }
            });
            crate::widgets::register(ui.ctx(), format!("combo:{scope}NamingPreset"), c.response.rect);
            if differs && crate::widgets::text_button(ui, &format!("{scope}NamingSaveChanges"), crate::i18n::tr("Save Changes"), false).clicked() {
                save_changes = true;
            }
        });
    });
    if let Some((name, tpl)) = chosen {
        *n.template = tpl;
        changed = true;
        let builtin_hit = builtins(n.scope).iter().any(|p| p.name == name);
        remember_preset(app, n.scope, if builtin_hit { "" } else { &name });
    }
    if let Some(name) = delete
        && let Err(e) = app.run("naming.deletePreset", json!({"name": name}))
    {
        app.toast_error(ui.ctx(), e);
    }
    if save_changes && let Some(name) = loaded.as_ref() {
        match app.run("naming.savePreset", json!({"name": name, "template": n.template.trim()})) {
            Ok(_) => app.toast(ui.ctx(), crate::i18n::tr_format!("Saved naming preset “{}”", name)),
            Err(e) => app.toast_error(ui.ctx(), e),
        }
    }

    // plain fields: one for each text block, the start number
    let labels = lcc_engine::rename::text_labels(n.template);
    n.texts.retain(|k, _| labels.contains(k));
    for (i, label) in labels.iter().enumerate() {
        let mut v = n.texts.get(label).cloned().unwrap_or_default();
        crate::dialog_frame::form_row(ui, label, |ui| {
            let r = crate::text_field::TextField::singleline(&format!("field:{scope}Text-{i}"), &mut v)
                .hint(crate::i18n::tr("typed for this time only"))
                .width(f32::INFINITY)
                .show(ui);
            if r.response.changed() {
                changed = true;
            }
        });
        n.texts.insert(label.clone(), v);
    }
    if n.template.contains("{custom}")
        && let Some(custom) = n.custom.as_deref_mut()
    {
        crate::dialog_frame::form_row(ui, "Custom text", |ui| {
            let r = crate::text_field::TextField::singleline(&format!("field:{scope}Custom"), custom).width(f32::INFINITY).show(ui);
            changed |= r.response.changed();
        });
    }
    let numbered = n.template.contains("{seq") || n.template.contains("{n}") || n.template.contains("{n:");
    if numbered || n.always_start {
        crate::dialog_frame::form_row(ui, "Start at", |ui| {
            let id = egui::Id::new(("naming-start", &scope));
            let mut text: String =
                ui.data(|d| d.get_temp::<(u32, String)>(id)).filter(|(v, _)| *v == *n.start).map_or_else(|| n.start.to_string(), |(_, s)| s);
            let r = crate::text_field::TextField::singleline(&format!("field:{scope}Start"), &mut text).width(96.0).show(ui);
            if r.response.changed() {
                if let Ok(v) = text.trim().parse::<u32>() {
                    *n.start = v.min(999_999);
                    changed = true;
                } else if text.trim().is_empty() {
                    *n.start = 0;
                    changed = true;
                }
            }
            ui.data_mut(|d| d.insert_temp(id, (*n.start, text)));
        });
    }

    // the name itself, as blocks; Code shows it as text
    let code_id = egui::Id::new(("naming-code", &scope));
    let mut code = ui.data(|d| d.get_temp::<bool>(code_id)).unwrap_or(false);
    crate::dialog_frame::form_row(ui, "Name", |ui| {
        ui.horizontal_wrapped(|ui| {
            changed |= blocks_row(ui, &scope, n.template, *n.start);
            changed |= add_menu(ui, &scope, n.template);
            if crate::widgets::text_button(ui, &format!("{scope}NamingCode"), crate::i18n::tr("Text"), code)
                .on_hover_text(crate::i18n::tr("Edit the name as text: {text:Couple}-{seq:4}"))
                .clicked()
            {
                code = !code;
            }
        });
    });
    ui.data_mut(|d| d.insert_temp(code_id, code));
    if code {
        let template_id = egui::Id::new(("naming-template", &scope));
        let tags_open = crate::dialog_frame::form_row(ui, "Template", |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let w = crate::import::tag_field_width(ui);
            let r = crate::widgets::named(
                ui.add(egui::TextEdit::singleline(n.template).id(template_id).hint_text("{name}").desired_width(w)),
                crate::i18n::tr("Template"),
            );
            crate::widgets::register(ui.ctx(), format!("field:{scope}Template"), r.rect);
            changed |= r.changed();
            crate::import::tag_toggle(ui, &format!("{scope}Template"))
        });
        if tags_open {
            crate::import::tag_help(ui, &format!("{scope}Template"), n.template, template_id, lcc_engine::rename::TemplateKind::Rename);
        }
    }
    crate::import::unknown_tags_warning(ui, n.template, lcc_engine::rename::TemplateKind::Rename);

    // Save as Preset: a name for the template as it is now
    if loaded.is_none() && !n.template.trim().is_empty() {
        let id = egui::Id::new(("naming-save-as", &scope));
        let mut name: Option<String> = ui.data(|d| d.get_temp(id));
        let mut save = false;
        crate::dialog_frame::form_row(ui, "", |ui| {
            ui.horizontal(|ui| match name.as_mut() {
                None => {
                    if crate::widgets::text_button(ui, &format!("{scope}NamingSaveAs"), crate::i18n::tr("Save as Preset…"), false).clicked() {
                        name = Some(String::new());
                    }
                }
                Some(text) => {
                    let r = crate::text_field::TextField::singleline(&format!("field:{scope}NamingPresetName"), text)
                        .hint(crate::i18n::tr("Preset name"))
                        .width(180.0)
                        .show(ui);
                    let named = !text.trim().is_empty();
                    if (crate::widgets::text_button(ui, &format!("{scope}NamingSave"), crate::i18n::tr("Save"), false).clicked()
                        || r.ending == Some(crate::text_field::Ending::Return))
                        && named
                    {
                        save = true;
                    }
                }
            });
        });
        if save && let Some(text) = name.clone() {
            match app.run("naming.savePreset", json!({"name": text.trim(), "template": n.template.trim()})) {
                Ok(_) => {
                    remember_preset(app, n.scope, text.trim());
                    name = None;
                }
                Err(e) => app.toast_error(ui.ctx(), e),
            }
        }
        ui.data_mut(|d| match name {
            Some(v) => {
                d.insert_temp(id, v);
            }
            None => d.remove::<String>(id),
        });
    }
    let _ = t;
    changed
}

/// Writes which preset the box was set from into its memory.
fn remember_preset(app: &mut LccApp, scope: &str, preset: &str) {
    let m = app.session.naming_memory.entry(scope.to_string()).or_default();
    if m.preset != preset {
        m.preset = preset.to_string();
        app.ui.naming_dirty = true;
    }
}

/// Rows of new names the Rename window lists before "and N more".
pub(crate) const PREVIEW_ROWS: usize = 6;

type Shared = std::sync::Arc<std::sync::Mutex<Option<lcc_engine::rename::RenameSummary>>>;
type Cancel = std::sync::Arc<std::sync::atomic::AtomicBool>;

/// How long the template, start number and photos stay the same before a new summary is planned.
const SUMMARY_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(250);
/// How often the disk is read again for the names in use while the box is open.
const SUMMARY_RECHECK: std::time::Duration = std::time::Duration::from_secs(5);

/// The summary last planned for the box: kept between frames.
#[derive(Clone)]
struct Plan {
    /// Hash of the template, start number, catalog revision and photos it was planned for.
    content: u64,
    /// What the box shows. A disk check leaves it on screen until the new one is in.
    shown: Option<lcc_engine::rename::RenameSummary>,
    /// Where the worker puts its result.
    run: Shared,
    /// Tells the worker to stop.
    cancel: Cancel,
    /// When the worker's result was taken; `None` while it is still running.
    done_at: Option<web_time::Instant>,
}

/// Whether the disk is due to be read again, `done` after the last plan finished (`None`: a plan is
/// still running).
fn recheck_due(done: Option<std::time::Duration>) -> bool {
    done.is_some_and(|d| d >= SUMMARY_RECHECK)
}

/// Plans a summary on a worker (inline on the web, where the result is in the returned plan).
fn start_plan(
    app: &LccApp,
    ctx: &egui::Context,
    photos: Vec<std::sync::Arc<lcc_catalog::Photo>>,
    template: &str,
    start: usize,
    content: u64,
    shown: Option<lcc_engine::rename::RenameSummary>,
) -> Plan {
    use std::sync::atomic::Ordering;
    let run: Shared = Default::default();
    let cancel: Cancel = Default::default();
    let (out, template, repaint, stop) = (run.clone(), template.to_string(), ctx.clone(), cancel.clone());
    let exists = app.session.media.availability.probe();
    let work = move || {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        // (a cancelled plan stops reading the disk)
        let s = lcc_engine::rename::summarize_rename(&photos, &template, start, PREVIEW_ROWS, &|f| !stop.load(Ordering::Relaxed) && exists(f));
        if stop.load(Ordering::Relaxed) {
            return;
        }
        *out.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(s);
        repaint.request_repaint();
    };
    #[cfg(not(target_arch = "wasm32"))]
    let plan = {
        let mut done_at = None;
        if let Err(e) = std::thread::Builder::new().name("lc-rename-summary".into()).spawn(work) {
            log::warn!("rename summary: {e}");
            // (tried again at the next disk check)
            done_at = Some(web_time::Instant::now());
        }
        Plan { content, shown, run, cancel, done_at }
    };
    #[cfg(target_arch = "wasm32")]
    let plan = {
        work();
        let shown = run.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone().or(shown);
        Plan { content, shown, run, cancel, done_at: Some(web_time::Instant::now()) }
    };
    // (the disk check comes round again)
    ctx.request_repaint_after(SUMMARY_RECHECK);
    plan
}

/// The batch's summary, planned on a worker (which names are taken is read from disk, and the whole
/// batch is checked). Planned again once the template, start number, photos or catalog have been the
/// same for [`SUMMARY_DEBOUNCE`], and [`SUMMARY_RECHECK`] after a plan finishes for the disk (not on
/// the web). A running plan is never restarted for the disk, however long it takes. A change tells
/// the running worker to stop at once; it reads no more of the disk and writes nothing.
fn summary(app: &mut LccApp, ctx: &egui::Context, template: &str, start: usize) -> (Option<lcc_engine::rename::RenameSummary>, usize) {
    use std::hash::{Hash, Hasher};
    use std::sync::atomic::Ordering;
    let ids = app.session.selected();
    let photos = lcc_engine::rename::rename_photos(&app.session.catalog, &ids);
    let total = photos.len();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (template, start, app.session.catalog.revision, &ids).hash(&mut h);
    let content = h.finish();
    let id = egui::Id::new("rename-summary");
    let pending_id = egui::Id::new("rename-summary-pending");
    let stored = ctx.data(|d| d.get_temp::<Plan>(id));
    if let Some(mut plan) = stored.clone()
        && plan.content == content
    {
        ctx.data_mut(|d| d.remove::<(u64, web_time::Instant)>(pending_id));
        let result = match plan.done_at {
            None => plan.run.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone(),
            Some(_) => None,
        };
        // (stopped by a change that was undone before it was planned: its result never comes)
        let stopped = plan.done_at.is_none() && result.is_none() && plan.cancel.load(Ordering::Relaxed);
        if let Some(result) = result {
            plan.shown = Some(result);
            plan.done_at = Some(web_time::Instant::now());
            ctx.data_mut(|d| d.insert_temp(id, plan.clone()));
            ctx.request_repaint_after(SUMMARY_RECHECK);
        } else if stopped || (recheck_due(plan.done_at.map(|t| t.elapsed())) && !cfg!(target_arch = "wasm32")) {
            plan = start_plan(app, ctx, photos, template, start, content, plan.shown);
            ctx.data_mut(|d| d.insert_temp(id, plan.clone()));
        } else if let Some(done) = plan.done_at
            && let Some(left) = SUMMARY_RECHECK.checked_sub(done.elapsed())
        {
            ctx.request_repaint_after(left);
        }
        return (plan.shown, total);
    }
    if let Some(old) = &stored {
        old.cancel.store(true, Ordering::Relaxed);
        // typing: wait until the input has stayed the same for a moment
        let now = web_time::Instant::now();
        let since = match ctx.data(|d| d.get_temp::<(u64, web_time::Instant)>(pending_id)) {
            Some((k, t)) if k == content => t,
            _ => {
                ctx.data_mut(|d| d.insert_temp(pending_id, (content, now)));
                now
            }
        };
        let waited = now.saturating_duration_since(since);
        if waited < SUMMARY_DEBOUNCE {
            ctx.request_repaint_after(SUMMARY_DEBOUNCE - waited);
            return (None, total);
        }
    }
    ctx.data_mut(|d| d.remove::<(u64, web_time::Instant)>(pending_id));
    let plan = start_plan(app, ctx, photos, template, start, content, None);
    ctx.data_mut(|d| d.insert_temp(id, plan.clone()));
    (plan.shown, total)
}

/// The Rename Photos window's body: the naming box, then the list of new names and what is in use.
pub(crate) fn rename_body(app: &mut LccApp, ui: &mut egui::Ui, template: &mut String, start: &mut u32, texts: &mut BTreeMap<String, String>) {
    let t = Tokens::get(ui.ctx());
    crate::dialog_frame::form(ui, 90.0, |ui| {
        show(
            app,
            ui,
            Naming {
                scope: "rename",
                preset_label: "Preset",
                template: &mut *template,
                start: &mut *start,
                texts: &mut *texts,
                custom: None,
                always_start: true,
            },
        );
    });
    let persist = ui.memory(|m| m.focused().is_none());
    remember(app, "rename", template, *start, texts, "", persist);

    let filled = lcc_engine::rename::fill_texts(template, &|l| texts.get(l).cloned());
    let (sum, total) = summary(app, ui.ctx(), &filled, *start as usize);
    ui.add_space(4.0);
    egui::Frame::NONE.fill(t.inset).stroke(egui::Stroke::new(1.0, t.divider)).corner_radius(4.0).inner_margin(8.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let Some(s) = &sum else {
            ui.horizontal(|ui| {
                crate::progress::spinner(ui, 12.0);
                crate::dialog_frame::note(ui, egui::RichText::new(crate::i18n::tr("Checking names…")).color(t.text_dim));
            });
            return;
        };
        let row = |ui: &mut egui::Ui, p: &lcc_engine::rename::RenamePlan, bumped: bool| {
            ui.horizontal(|ui| {
                ui.set_min_height(20.0);
                let (w, _) = (ui.available_width(), 0);
                let half = ((w - 24.0) / 2.0).max(60.0);
                ui.add_sized([half, 18.0], egui::Label::new(egui::RichText::new(&p.from).color(t.text_dim)).truncate());
                let (arrow, _) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::hover());
                crate::icons::paint(ui.painter(), arrow, crate::icons::Icon::ChevronRight, t.text_dim);
                let color = if bumped { t.caution } else { t.text };
                ui.add(egui::Label::new(egui::RichText::new(&p.to).color(color)).truncate());
            });
        };
        for (p, bumped) in s.first.iter().zip(&s.first_bumped) {
            row(ui, p, *bumped);
        }
        let shown = s.first.len() + usize::from(s.last.is_some() && s.total > s.first.len());
        let more = s.total.saturating_sub(shown);
        if more > 0 {
            ui.horizontal(|ui| {
                ui.add_space(ui.available_width() / 2.0 + 8.0);
                crate::dialog_frame::note(ui, egui::RichText::new(crate::i18n::tr_format!("and {more} more", more = more)).color(t.text_dim));
            });
        }
        if s.total > s.first.len()
            && let Some(last) = &s.last
        {
            row(ui, last, s.last_bumped);
        }
    });
    ui.add_space(4.0);
    match &sum {
        Some(s) if s.in_use == 0 => {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                crate::icons::paint(ui.painter(), r, crate::icons::Icon::Check, t.text);
                let c = s.total;
                crate::dialog_frame::note(ui, egui::RichText::new(crate::i18n::tr_format!("All {c} names are free", c = c)).color(t.text));
            });
        }
        Some(s) => {
            let in_use = s.in_use;
            let free = s.first_free;
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                crate::icons::paint(ui.painter(), r, crate::icons::Icon::Warning, t.caution);
                let line = crate::i18n::tr_format!("{in_use} names are in use. These files get -1 at the end.", in_use = in_use);
                ui.label(egui::RichText::new(line).color(t.caution));
                if let Some(free) = free {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let label = crate::i18n::tr_format!("Start at {free}", free = free);
                        if crate::widgets::text_button(ui, "renameStartAtFree", &label, false).clicked() {
                            *start = u32::try_from(free).unwrap_or(u32::MAX).min(999_999);
                        }
                    });
                }
            });
        }
        None => {}
    }
    let _ = total;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_have_plain_names() {
        assert_eq!(block_name("seq:4", 7), "0007");
        assert_eq!(block_name("seq", 7), "7");
        assert_eq!(block_name("text:Couple", 1), "Couple");
        assert_eq!(block_name("date:%Y", 1), "Year");
        assert_eq!(block_name("something:odd", 1), "something:odd");
    }

    #[test]
    fn a_new_block_goes_before_the_number_with_a_dash() {
        let mut t = "{text:Couple}-{seq:4}".to_string();
        insert_tag(&mut t, "date:%Y".into());
        assert_eq!(t, "{text:Couple}-{date:%Y}-{seq:4}");
        let mut t = "{name}".to_string();
        insert_tag(&mut t, "camera".into());
        assert_eq!(t, "{name}-{camera}");
        let mut t = String::new();
        insert_tag(&mut t, "name".into());
        assert_eq!(t, "{name}");
    }

    #[test]
    fn new_text_labels_do_not_repeat() {
        assert_eq!(new_text_label("{name}"), "Text");
        assert_eq!(new_text_label("{text:Text}-{name}"), "Text 2");
    }

    #[test]
    fn the_disk_is_read_again_only_after_a_finished_plan_has_aged() {
        use std::time::Duration;
        assert!(!recheck_due(None));
        assert!(!recheck_due(Some(Duration::from_secs(4))));
        assert!(recheck_due(Some(Duration::from_secs(5))));
    }
}
