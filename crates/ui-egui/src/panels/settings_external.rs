//! Settings ▸ External Editing (its own page): the editors Photo ▸ Edit In offers — the default
//! (the operating system's application for the file), PhotoCraft, and as many saved editors as
//! the user adds, each with the file it hands over — and the question Edit In asks. The saved
//! editors are the engine's Edit In presets (`editors.json`), the same list the Photo ▸ Edit In
//! menu shows, so the page and the menu never disagree.

use egui::RichText;
use serde_json::json;

use super::settings::{choices, heading_help, hint, row};
use crate::LccApp;
use crate::edit_in::Draft;
use crate::i18n::tr;
use crate::state::{EditFormat, EditInMode, EditSpace};
use crate::theme::Tokens;

/// The page's local state: which editor row is open for editing, what it is being edited to, and
/// the photo editors the host found (asked for once, when a form first opens its application).
#[derive(Default)]
struct Page {
    open: Option<String>,
    draft: Option<Draft>,
    detected: Option<Vec<crate::DetectedEditor>>,
}

thread_local! {
    static PAGE: std::cell::RefCell<Page> = std::cell::RefCell::new(Page::default());
}

fn page<R>(f: impl FnOnce(&mut Page) -> R) -> R {
    PAGE.with_borrow_mut(f)
}

/// The format choices the form shows. `original` is not a file format: the editor gets the
/// photo's own file (or its copy) plus an XMP sidecar, whatever the format is.
const FORMATS: &[(&str, &str)] =
    &[("tiff", "TIFF"), ("psd", "PSD (layered)"), ("png", "PNG"), ("exr", "OpenEXR"), ("dng", "DNG (+XMP)"), ("original", "Original (+XMP)")];

/// The colour spaces a rendered copy takes ([`lcc_engine::cmd::edit_in::space`] parses them).
const SPACES: &[(&str, &str)] =
    &[("proPhoto", "ProPhoto RGB"), ("adobeRgb", "Adobe RGB"), ("displayP3", "DisplayP3"), ("srgb", "sRGB"), ("rec2020", "Rec. 2020")];

/// The bit-depth label a format's depth shows.
fn depth_label(format: &str, depth: u8) -> &'static str {
    match (format, depth) {
        ("exr", 16) => "16-bit half float",
        (_, 32) => "32-bit float",
        (_, 16) => "16-bit",
        _ => "8-bit",
    }
}

/// The colour space's name as the summary shows it (the same keys the engine accepts).
fn space_label(s: &str) -> &'static str {
    match s {
        "srgb" | "sRGB" => "sRGB",
        "adobeRgb" => "Adobe RGB",
        "displayP3" => "DisplayP3",
        "proPhoto" | "prophoto" => "ProPhoto RGB",
        _ => "Rec. 2020",
    }
}

/// What a saved editor shows on its row when it is closed: the file it hands over.
fn summary(p: &lcc_engine::cmd::edit_in::EditorPreset) -> String {
    use lcc_engine::cmd::edit_in::{Format, Mode};
    match p.mode {
        Mode::Original => return tr("the original, with an XMP sidecar").to_string(),
        Mode::Copy => return tr("a copy of the original, with an XMP sidecar").to_string(),
        _ => (),
    }
    let f = match p.format {
        Format::Tiff => "TIFF",
        Format::Psd => "PSD",
        Format::Png => "PNG",
        Format::Exr => "OpenEXR",
        Format::Dng => "DNG",
    };
    let depth = match (p.format, p.bit_depth) {
        (Format::Exr, 16) => "16-bit half",
        (_, 32) => "32-bit float",
        (_, 16) => "16-bit",
        _ => "8-bit",
    };
    match p.format {
        Format::Exr | Format::Dng => format!("{f} · {depth}"),
        _ => format!("{f} · {depth} · {}", space_label(&p.color_space)),
    }
}

pub(crate) fn settings_tab(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens) {
    // Photo ▸ Edit In (#616): the window that asks which file to edit, or the remembered choice
    heading_help(ui, t, "Edit In", "externalEditing");
    row(ui, t, "Edit In", |ui| {
        choices(
            ui,
            "settingsEditInMode",
            &[
                (EditInMode::Ask, "Ask"),
                (EditInMode::CopyWithAdjustments, "Edit a Copy with Adjustments"),
                (EditInMode::Copy, "Edit a Copy"),
                (EditInMode::Original, "Edit Original"),
            ],
            &mut app.ui.settings.edit_in_mode,
        );
    });

    heading_help(ui, t, "Editors", "externalEditing");
    hint(
        ui,
        t,
        "Photo ▸ Edit In lists every editor here. The first two are built in; add as many as you like, and click a row to change what it hands over.",
    );
    editor_row(app, ui, t, "default", "Default editor", |app, ui, t| {
        hint(ui, t, "the operating system's application for the file type: Edit in Default Editor renders the copy and hands it over");
        file_rows(ui, t, "defaultFile", &mut app.ui.settings.default_file);
    });
    editor_row(app, ui, t, "photocraft", "PhotoCraft", |app, ui, t| {
        row(ui, t, "Location", |ui| {
            crate::text_field::TextField::singleline("field:photocraftPath", &mut app.ui.settings.photocraft_path)
                .hint(tr("Found automatically"))
                .width(220.0)
                .show(ui);
        });
        file_rows(ui, t, "photocraftFile", &mut app.ui.settings.photocraft_file);
        hint(
            ui,
            t,
            "Photo ▸ Edit In ▸ Edit in PhotoCraft (⇧⌘E, or right-click a photo) renders a copy with your edits, stacks it with the original and opens it in PhotoCraft. Save there and the copy updates here. As PSD, PhotoCraft saves straight back to it. Leave the location empty unless you use a portable copy.",
        );
    });

    // the saved editors: the engine's Edit In presets, the Photo ▸ Edit In menu's list
    let presets = lcc_engine::cmd::edit_in::presets_of(&app.session).unwrap_or_default();
    for p in &presets {
        if p.name.is_empty() {
            continue;
        }
        let name = p.name.clone();
        let row_name = name.clone();
        let line = summary(p);
        let open = page(|pg| pg.open.as_deref() == Some(name.as_str()));
        let draft = open.then(|| page(|pg| pg.draft.take())).flatten();
        row(ui, t, "", |ui| {
            let mut text = format!("{} {name}", if open { "▾" } else { "▸" });
            if !line.is_empty() {
                text.push_str(&format!("   ·   {line}"));
            }
            let r = ui.add(egui::Button::new(RichText::new(text).strong()).frame(false));
            crate::widgets::register(ui.ctx(), format!("button:editorRow-{row_name}"), r.rect);
            if r.clicked() {
                page(|pg| {
                    if pg.open.as_deref() == Some(row_name.as_str()) {
                        pg.open = None;
                        pg.draft = None;
                    } else {
                        pg.open = Some(row_name.clone());
                        pg.detected = None;
                    }
                });
            }
        });
        if open {
            let mut draft = draft.unwrap_or_else(|| {
                Draft::from_preset(&serde_json::to_value(presets.iter().find(|x| x.name == name).unwrap_or(p)).unwrap_or_default())
            });
            form(app, ui, t, &name, &mut draft);
            page(|pg| pg.draft = Some(draft));
            ui.add_space(4.0);
        }
    }

    row(ui, t, "", |ui| {
        let r = ui.button(tr("Add Editor"));
        crate::widgets::register(ui.ctx(), "button:editorAdd", r.rect);
        if r.clicked() {
            let presets = lcc_engine::cmd::edit_in::presets_of(&app.session).unwrap_or_default();
            let mut name = tr("New editor").to_string();
            let mut n = 2;
            while presets.iter().any(|p| p.name == name) {
                name = format!("{name} {n}");
                n += 1;
            }
            let draft = Draft { name: name.clone(), ..Draft::default() };
            match app.session.execute("editIn.savePreset", &draft.to_params()) {
                Ok(_) => page(|pg| {
                    pg.open = Some(name);
                    pg.draft = Some(draft);
                    pg.detected = None;
                }),
                Err(e) => app.toast_error(ui.ctx(), e.to_string()),
            }
        }
    });
    hint(ui, t, "adds an editor; click its row to name it and choose its program and file");

    heading_help(ui, t, "Other editor", "externalEditing");
    row(ui, t, "Application", |ui| {
        crate::text_field::TextField::singleline("field:externalEditor", &mut app.ui.settings.external_editor)
            .hint(tr("System default"))
            .width(220.0)
            .show(ui);
    });
    file_rows(ui, t, "externalFile", &mut app.ui.settings.external_file);
    hint(
        ui,
        t,
        "Edit in Other Editor (⌥⌘E) opens the copy in this application (an app name on macOS, a program path elsewhere). With the location empty the system's default application opens it.",
    );
    hint(
        ui,
        t,
        "To hand this editor the original file itself instead (the raw, without a copy: DxO PhotoLab, for example), right-click a photo → Edit In → Open Original in Other Editor (RAW, no copy).",
    );
}

/// One row of the editors list: a name that opens its form below (`add` draws the form).
fn editor_row(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, key: &str, label: &str, add: impl FnOnce(&mut LccApp, &mut egui::Ui, &Tokens)) {
    let open = page(|pg| pg.open.as_deref() == Some(key));
    row(ui, t, "", |ui| {
        let text = RichText::new(format!("{} {label}", if open { "▾" } else { "▸" })).strong();
        let r = ui.add(egui::Button::new(text).frame(false));
        crate::widgets::register(ui.ctx(), format!("button:editorRow-{key}"), r.rect);
        if r.clicked() {
            page(|pg| {
                if pg.open.as_deref() == Some(key) {
                    pg.open = None;
                    pg.draft = None;
                } else {
                    pg.open = Some(key.to_string());
                    pg.detected = None;
                }
            });
        }
    });
    if open {
        add(app, ui, t);
        ui.add_space(4.0);
    }
}

/// The file a built-in editor hands over: format, bit depth and colour space. The saved editors'
/// richer form is [`form`]; these rows are the built-ins', which the menu commands read
/// (`defaultFile` backs Edit in Default Editor, `photocraftFile` Edit in PhotoCraft,
/// `externalFile` Edit in Other Editor).
fn file_rows(ui: &mut egui::Ui, t: &Tokens, id: &str, file: &mut crate::state::EditFile) {
    row(ui, t, "", |ui| {
        choices(ui, &format!("{id}Format"), &[(EditFormat::Psd, "PSD"), (EditFormat::Tiff, "TIFF")], &mut file.format);
        ui.separator();
        choices(ui, &format!("{id}Depth"), &[(16u8, "16-bit"), (8, "8-bit")], &mut file.bit_depth);
    });
    row(ui, t, "", |ui| {
        choices(
            ui,
            &format!("{id}Space"),
            &[
                (EditSpace::AdobeRgb, "Adobe RGB"),
                (EditSpace::ProPhoto, "ProPhoto RGB"),
                (EditSpace::DisplayP3, "DisplayP3"),
                (EditSpace::Srgb, "sRGB"),
            ],
            &mut file.color_space,
        );
    });
}

/// The form of a saved editor: its name, application, launch options and the file it hands over.
fn form(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, old_name: &str, draft: &mut Draft) {
    row(ui, t, "Name", |ui| {
        crate::text_field::TextField::singleline("field:editorName", &mut draft.name).width(220.0).show(ui);
    });
    row(ui, t, "Application", |ui| {
        crate::text_field::TextField::singleline("field:editorApp", &mut draft.app).hint(tr("System default")).width(220.0).show(ui);
        application_combo(ui, draft, app);
        if app.services.pick_executable.is_some() {
            let r = ui.button(tr("Browse…"));
            crate::widgets::register(ui.ctx(), "button:editorBrowse", r.rect);
            if r.clicked()
                && let Some(path) = app.services.pick_executable.as_mut().and_then(|pick| pick().into_iter().next())
            {
                draft.app = path;
            }
        }
    });
    row(ui, t, "Launch Options", |ui| {
        crate::text_field::TextField::singleline("field:editorArgs", &mut draft.args).hint("{file}").width(220.0).show(ui);
    });
    hint(ui, t, "the arguments before the file; `{file}` places the file's path where it stands");
    format_row(ui, t, draft);
    depth_row(ui, t, draft);
    space_row(ui, t, draft);
    xmp_row(ui, t, draft);
    row(ui, t, "", |ui| {
        let save = ui.button(tr("Save"));
        crate::widgets::register(ui.ctx(), "button:editorSave", save.rect);
        if save.clicked()
            && let Err(e) = save_preset(app, old_name, draft)
        {
            app.toast_error(ui.ctx(), e.to_string());
        }
        let delete = ui.button(tr("Delete"));
        crate::widgets::register(ui.ctx(), "button:editorDelete", delete.rect);
        if delete.clicked() {
            match app.session.execute("editIn.deletePreset", &json!({"name": old_name})) {
                Ok(_) => page(|pg| {
                    pg.open = None;
                    pg.draft = None;
                }),
                Err(e) => app.toast_error(ui.ctx(), e.to_string()),
            }
        }
        let cancel = ui.button(tr("Cancel"));
        crate::widgets::register(ui.ctx(), "button:editorCancel", cancel.rect);
        if cancel.clicked() {
            page(|pg| {
                pg.open = None;
                pg.draft = None;
            });
        }
    });
    ui.add_space(4.0);
}

/// Save the draft under its (possibly new) name; a rename removes the row it was edited from.
fn save_preset(app: &mut LccApp, old_name: &str, draft: &Draft) -> Result<(), String> {
    let params = draft.to_params();
    app.session.execute("editIn.savePreset", &params).map_err(|e| e.to_string())?;
    if params.get("name").and_then(|v| v.as_str()).is_some_and(|n| n != old_name) {
        app.session.execute("editIn.deletePreset", &json!({"name": old_name})).map_err(|e| e.to_string())?;
    }
    page(|pg| {
        pg.open = params.get("name").and_then(|v| v.as_str()).map(str::to_string);
        pg.draft = Some(draft.clone());
    });
    Ok(())
}

/// The photo editors the host found on this machine, asked for once and kept for the page.
fn detected(app: &mut LccApp) -> Vec<crate::DetectedEditor> {
    page(|pg| pg.detected.clone()).unwrap_or_else(|| {
        let found = app.services.detect_editors.as_ref().map(|f| f()).unwrap_or_default();
        page(|pg| pg.detected = Some(found.clone()));
        found
    })
}

/// The application combo: the editors found on this machine, one click instead of a browse.
fn application_combo(ui: &mut egui::Ui, draft: &mut Draft, app: &mut LccApp) {
    let detected = detected(app);
    if detected.is_empty() {
        return;
    }
    let current = detected.iter().find(|d| d.app == draft.app).map(|d| d.name.clone()).unwrap_or_else(|| tr("Installed editors…").to_string());
    egui::ComboBox::from_id_salt("combo:editorApp").selected_text(RichText::new(current).weak()).show_ui(ui, |ui| {
        for d in &detected {
            if ui.selectable_label(d.app == draft.app, tr(&d.name)).clicked() {
                draft.app = d.app.clone();
            }
        }
    });
}

/// The file the editor hands over: a rendered copy's format, or the original itself (+XMP).
fn format_row(ui: &mut egui::Ui, t: &Tokens, draft: &mut Draft) {
    row(ui, t, "Format Options", |ui| {
        let hand_over = matches!(draft.mode.as_str(), "copy" | "original");
        let shown = if draft.mode == "original" {
            tr("Original (+XMP)").to_string()
        } else if hand_over {
            tr("a copy of the original").to_string()
        } else {
            draft.format.clone()
        };
        egui::ComboBox::from_id_salt("combo:editorFormat").selected_text(shown).show_ui(ui, |ui| {
            if hand_over {
                // picking a rendered format moves the preset back to a rendered copy
                for (v, l) in FORMATS.iter().filter(|(v, _)| *v != "original") {
                    if ui.selectable_label(draft.format == *v, tr(l)).clicked() {
                        draft.mode = "copyWithAdjustments".into();
                        draft.format = (*v).to_string();
                    }
                }
                if ui.selectable_label(draft.mode == "original", tr("Original (+XMP)")).clicked() {
                    draft.mode = "original".into();
                    draft.xmp = true;
                }
            } else {
                for (v, l) in FORMATS {
                    let current = if *v == "original" { draft.mode == "original" } else { draft.format == *v };
                    if ui.selectable_label(current, tr(l)).clicked() {
                        if *v == "original" {
                            draft.mode = "original".into();
                            draft.xmp = true;
                        } else {
                            draft.mode = "copyWithAdjustments".into();
                            draft.format = (*v).to_string();
                        }
                    }
                }
            }
        });
    });
}

/// The bit level the copy is written with, as its format offers.
fn depth_row(ui: &mut egui::Ui, t: &Tokens, draft: &mut Draft) {
    row(ui, t, "Bit Level", |ui| {
        let depths = lcc_engine::cmd::edit_in::Format::bit_depths(lcc_engine::cmd::edit_in::Format::parse(&draft.format).unwrap_or_default());
        if matches!(draft.mode.as_str(), "copy" | "original") {
            ui.label(RichText::new(tr("the file's own")).weak());
        } else if depths.is_empty() {
            ui.label(RichText::new(tr("the raw data's own")).weak());
        } else {
            if !depths.contains(&draft.bit_depth) {
                draft.bit_depth = depths.first().copied().unwrap_or(16);
            }
            egui::ComboBox::from_id_salt("combo:editorDepth").selected_text(tr(depth_label(&draft.format, draft.bit_depth))).show_ui(ui, |ui| {
                for d in depths {
                    ui.selectable_value(&mut draft.bit_depth, *d, tr(depth_label(&draft.format, *d)));
                }
            });
        }
    });
}

/// The colour space of a rendered copy (a DNG and the original have no choice to make).
fn space_row(ui: &mut egui::Ui, t: &Tokens, draft: &mut Draft) {
    row(ui, t, "Colour Space", |ui| match draft.format.as_str() {
        "exr" if !matches!(draft.mode.as_str(), "copy" | "original") => {
            ui.label(RichText::new(tr("scene-linear Rec. 2020")).weak());
        }
        "dng" if !matches!(draft.mode.as_str(), "copy" | "original") => {
            ui.label(RichText::new(tr("the raw data's own")).weak());
        }
        _ if matches!(draft.mode.as_str(), "copy" | "original") => {
            ui.label(RichText::new(tr("the file's own")).weak());
        }
        _ => {
            egui::ComboBox::from_id_salt("combo:editorSpace")
                .selected_text(
                    SPACES.iter().find(|(v, _)| *v == draft.color_space).map(|(_, l)| tr(l).to_string()).unwrap_or_else(|| draft.color_space.clone()),
                )
                .show_ui(ui, |ui| {
                    for (v, l) in SPACES {
                        ui.selectable_value(&mut draft.color_space, (*v).to_string(), tr(l));
                    }
                });
        }
    });
}

/// A copy of, or the, original file can also carry an XMP sidecar (a raw developer that reads
/// Lightroom-style sidecars).
fn xmp_row(ui: &mut egui::Ui, t: &Tokens, draft: &mut Draft) {
    if matches!(draft.mode.as_str(), "copy" | "original") {
        row(ui, t, "XMP Sidecar", |ui| {
            ui.checkbox(&mut draft.xmp, tr("write the edits beside the file"));
        });
    }
}
