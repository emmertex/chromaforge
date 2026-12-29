use crate::json_ext::JsonExt as _;
use crate::widgets::FollowFocus as _;
use egui::RichText;

use crate::LccApp;
use crate::shortcuts::{self, Bindable};
use crate::theme::Tokens;
use crate::widgets::register;

const SEARCH: &str = "shortcuts-search";
const SHOW_ALL: &str = "shortcuts-show-all";
const MODULE_ONLY: &str = "shortcuts-module-only";

/// `room`: how wide the list may get.
pub fn body(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, room: f32) {
    let mac = ui.ctx().os() == egui::os::OperatingSystem::Mac;
    capture(app, ui.ctx());
    let dense = crate::look::active(ui.ctx());
    if !dense {
        ui.set_min_width(560.0);
    }
    // the new look: one table over the width, its columns the same in every list
    let name_w = if dense { ((ui.available_width() - 40.0) * 0.4).floor().max(120.0) } else { 0.0 };
    ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("keymap-name-w"), name_w));
    if dense {
        ui.spacing_mut().interact_size.y = crate::look::style_of(ui).grid.control_h;
    }
    let (search_id, all_id) = (egui::Id::new(SEARCH), egui::Id::new(SHOW_ALL));
    let mut search: String = ui.data(|d| d.get_temp(search_id)).unwrap_or_default();
    let mut show_all: bool = ui.data(|d| d.get_temp(all_id)).unwrap_or(false);
    let module_id = egui::Id::new(MODULE_ONLY);
    let mut module_only: bool = ui.data(|d| d.get_temp(module_id)).unwrap_or(true);
    let module = app.ui.module;
    ui.horizontal_wrapped(|ui| {
        let r = ui.add(
            egui::TextEdit::singleline(&mut search)
                .hint_text(crate::i18n::tr("Search commands or keys"))
                .desired_width(super::settings::combo_w(ui, 220.0)),
        );
        register(ui.ctx(), "field:shortcutsSearch", r.rect);
        if search.is_empty() {
            crate::text_field::whole_hint(ui, &r, crate::i18n::tr("Search commands or keys"));
        }
        let r = ui.checkbox(&mut show_all, crate::i18n::tr("Show commands without a shortcut"));
        register(ui.ctx(), "check:shortcuts.showAll", r.rect);
        let r = ui.checkbox(&mut module_only, crate::i18n::tr_format!("Only {} keys", crate::i18n::tr(module.label())));
        register(ui.ctx(), "check:shortcuts.moduleOnly", r.rect);
    });
    ui.data_mut(|d| {
        d.insert_temp(search_id, search.clone());
        d.insert_temp(all_id, show_all);
        d.insert_temp(module_id, module_only);
    });
    let module_only = module_only && search.trim().is_empty();
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let r = ui.add_enabled(!app.ui.settings.keymap.is_empty(), egui::Button::new(crate::i18n::tr("Reset All")));
            register(ui.ctx(), "button:shortcutsResetAll", r.rect);
            if r.clicked() {
                let _ = app.run("app.resetShortcuts", serde_json::json!({}));
                app.recording_shortcut = None;
            }
            // (beside the key, in the room it leaves)
            let how = RichText::new(crate::i18n::tr("Click a shortcut, then press the new keys (Esc cancels).")).size(11.0).color(t.text_dim);
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| ui.add(egui::Label::new(how).wrap()));
        });
    });
    ui.add_space(4.0);

    let needle = search.trim().to_lowercase();
    let mut rows: Vec<(&'static Bindable, Option<String>)> = shortcuts::bindable()
        .iter()
        .map(|b| (b, shortcuts::binding(&app.ui.settings.keymap, b.id, b.default()).map(str::to_string)))
        .filter(|(b, sc)| show_all || sc.is_some() || app.recording_shortcut.as_deref() == Some(b.id))
        .filter(|(b, _)| !module_only || in_module(module, b.id))
        .filter(|(b, sc)| {
            needle.is_empty()
                || crate::i18n::tr(b.label).to_lowercase().contains(&needle)
                || b.id.to_lowercase().contains(&needle)
                || sc.as_deref().is_some_and(|sc| sc.to_lowercase().contains(&needle) || menu_text(sc, mac).to_lowercase().contains(&needle))
        })
        .collect();
    rows.sort_by_cached_key(|(b, _)| lcc_catalog::names::name_key(crate::i18n::tr(b.label)));

    // (a long name wraps: the keys and the command's id beside it stay in view)
    // The key column is as wide as its longest key: "Ctrl+Alt+Shift+…" (Windows, Linux) is wider than the button's
    // least width, and the name and id columns give up what it takes beyond that.
    let font = egui::TextStyle::Button.resolve(ui.style());
    let pad = 2.0 * ui.spacing().button_padding.x;
    let wider = rows
        .iter()
        .filter_map(|(_, sc)| sc.as_deref())
        .map(|sc| ui.painter().layout_no_wrap(menu_text(sc, mac), font.clone(), t.text).size().x + pad - 110.0)
        .fold(0.0_f32, f32::max);
    let name_max = (room - 340.0 - wider).max(160.0).min(room * 0.45);
    // (wider keys leave nothing to spare for the window's margins beside the list: those come off the id too)
    let spare = if wider > 0.0 { wider + 40.0 } else { 0.0 };
    let id_max = (room - name_max - 210.0 - spare).max(80.0);
    let h = crate::panels::dialogs::list_height(ui, 400.0);
    let h = if crate::dialog_frame::plain(ui) { (ui.clip_rect().bottom() - ui.cursor().top() - 8.0).max(h) } else { h };
    egui::ScrollArea::vertical().max_height(h).min_scrolled_height(h).auto_shrink([false, false]).id_salt("shortcuts-list").show_following(
        ui,
        |ui| {
            module_keys(app, ui, t, mac, &needle);
            egui::Grid::new("shortcuts").striped(true).num_columns(if dense { 3 } else { 4 }).spacing([12.0, if dense { 0.0 } else { 4.0 }]).show(
                ui,
                |ui| {
                    for (b, sc) in &rows {
                        row(app, ui, t, b, sc.as_deref(), mac, [name_max, id_max]);
                    }
                    if rows.is_empty() {
                        ui.label(RichText::new(crate::i18n::tr("No matching commands")).color(t.text_dim));
                        ui.end_row();
                    }
                },
            );
            fixed_keys(app, ui, t, mac, &needle);
            speed_keys(app, ui, t, mac, &needle);
        },
    );
}

pub(crate) fn in_module(module: crate::module::ModuleId, id: &str) -> bool {
    use crate::module::ModuleId;
    const SHELL: &[&str] = &[
        "app.",
        "module.",
        "panel.sides",
        "panel.all",
        "panel.top",
        "panel.bottom",
        "panel.left",
        "panel.right",
        "panel.toolbar",
        "file.",
        "catalog.",
        "edit.",
        "undo",
        "redo",
        "second.",
        "dialog.export",
        "library.next",
        "library.previous",
        "library.first",
        "library.last",
        "library.select",
        "view.lightsOut",
        "view.screenMode",
        "view.enterFullScreen",
        "view.filmstrip",
        "view.secondWindow",
        "view.section",
    ];
    const LIBRARY: &[&str] = &[
        "view.",
        "library.",
        "photo.",
        "album.",
        "stack.",
        "keyword.",
        "metadata.",
        "dialog.",
        "panel.keywords",
        "panel.info",
        "compare.",
        "develop.quick",
        "develop.auto",
        "develop.copy",
        "develop.paste",
        "develop.sync",
    ];
    const DEVELOP: &[&str] = &[
        "develop.",
        "pluginFilter.",
        "panel.",
        "tool.",
        "brush.",
        "section.",
        "crop.",
        "spot.",
        "mask.",
        "wb.",
        "light.",
        "version.",
        "view.beforeAfter",
        "view.showOriginal",
        "view.clipping",
        "view.softProof",
        "view.zoom",
        "view.maskOverlay",
        "view.cropOverlay",
        "view.visualizeSpots",
        "view.reference",
        "view.loupe",
        "view.gridToggle",
        "view.histogram",
        "view.infoOverlay",
        "photo.",
    ];
    let has = |list: &[&str]| list.iter().any(|p| id.starts_with(p));
    has(SHELL)
        || match module {
            ModuleId::Library => has(LIBRARY),
            ModuleId::Develop => has(DEVELOP),
            other => has(crate::module::get(other).command_prefixes()),
        }
}

fn module_keys(app: &LccApp, ui: &mut egui::Ui, t: &Tokens, mac: bool, needle: &str) {
    if shortcuts::active_set() != shortcuts::KeymapSet::Classic {
        return;
    }
    let module = app.ui.module;
    let keys: Vec<(&str, &str)> = crate::module::get(module)
        .keymap()
        .iter()
        .map(|(sc, id, params)| {
            let label = match (*id, *params) {
                ("develop.wb", _) => "Auto White Balance",
                ("develop.auto", _) => "Auto Tone",
                _ => shortcuts::find_bindable(id).map_or(*id, |b| b.label),
            };
            (*sc, label)
        })
        .filter(|(sc, label)| {
            needle.is_empty() || crate::i18n::tr(label).to_lowercase().contains(needle) || menu_text(sc, mac).to_lowercase().contains(needle)
        })
        .collect();
    if keys.is_empty() {
        return;
    }
    ui.label(RichText::new(crate::i18n::tr_format!("{} keys", crate::i18n::tr(module.label()))).font(t.semibold(12.5)).color(t.text));
    let row_gap = if crate::look::active(ui.ctx()) { 0.0 } else { 4.0 };
    egui::Grid::new("shortcuts-module").striped(true).num_columns(2).spacing([12.0, row_gap]).show(ui, |ui| {
        let name_w = ui.ctx().data(|d| d.get_temp::<f32>(egui::Id::new("keymap-name-w"))).unwrap_or(0.0);
        for (sc, label) in keys {
            if name_w > 0.0 {
                ui.allocate_ui_with_layout(egui::vec2(name_w, 20.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.set_min_size(egui::vec2(name_w, 20.0));
                    ui.add(egui::Label::new(RichText::new(crate::i18n::tr(label)).color(t.text_label)).truncate())
                });
            } else {
                ui.label(RichText::new(crate::i18n::tr(label)).color(t.text_label));
            }
            if name_w > 0.0 {
                // one row height and the same columns as the list below
                ui.allocate_ui_with_layout(egui::vec2(150.0, 20.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.set_min_size(egui::vec2(150.0, 20.0));
                    ui.add_space(6.0);
                    ui.label(RichText::new(menu_text(sc, mac)).color(t.text))
                });
            } else {
                ui.label(RichText::new(menu_text(sc, mac)).color(t.text));
            }
            ui.end_row();
        }
    });
    ui.add_space(8.0);
}

fn menu_text(sc: &str, mac: bool) -> String {
    crate::menubar::shortcut_text(sc, mac)
}

fn row(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens, b: &Bindable, sc: Option<&str>, mac: bool, [name_max, id_max]: [f32; 2]) {
    let changed = app.ui.settings.keymap.contains_key(b.id) || (sc.is_none() && b.default().is_some());
    let mut name = RichText::new(crate::i18n::tr(b.label)).color(t.text);
    if changed {
        name = name.strong();
    }
    let hover = match b.id {
        "view.softProof" => format!("{}: {}", b.id, crate::i18n::tr("In Photo Grid and Square Grid: expand or collapse the stack")),
        _ => b.id.to_string(),
    };
    let name_w = ui.ctx().data(|d| d.get_temp::<f32>(egui::Id::new("keymap-name-w"))).unwrap_or(0.0);
    let dense = name_w > 0.0;
    if dense {
        ui.allocate_ui_with_layout(egui::vec2(name_w, 20.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_min_size(egui::vec2(name_w, 20.0));
            ui.add(egui::Label::new(name).truncate())
        })
        .inner
        .on_hover_text(hover);
    } else {
        ui.scope(|ui| {
            ui.set_max_width(name_max);
            ui.add(egui::Label::new(name).wrap())
        })
        .inner
        .on_hover_text(hover);
    }
    let recording = app.recording_shortcut.as_deref() == Some(b.id);
    let text = if recording {
        RichText::new(crate::i18n::tr("Press keys…")).color(egui::Color32::WHITE)
    } else {
        match sc {
            Some(sc) => RichText::new(menu_text(sc, mac)).color(t.text),
            None => RichText::new(crate::i18n::tr("None")).color(t.text_dim),
        }
    };
    let r =
        ui.add(egui::Button::new(text).min_size(egui::vec2(if dense { 150.0 } else { 110.0 }, if dense { 20.0 } else { 0.0 })).selected(recording));
    register(ui.ctx(), format!("button:shortcut-{}", b.id), r.rect);
    if r.clicked() {
        app.recording_shortcut = if recording { None } else { Some(b.id.to_string()) };
    }
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        let r = ui.add_enabled(sc.is_some(), egui::Button::new("×").small()).on_hover_text(crate::i18n::tr("Remove shortcut"));
        register(ui.ctx(), format!("button:shortcutClear-{}", b.id), r.rect);
        if r.clicked() {
            apply(app, ui.ctx(), serde_json::json!({"id": b.id, "shortcut": null}));
        }
        let r = ui.add_enabled(changed, egui::Button::new("↺").small()).on_hover_text(match b.default() {
            Some(d) => crate::i18n::tr_format!("Restore {}", menu_text(d, mac)),
            None => crate::i18n::tr("Restore (no shortcut)").to_string(),
        });
        register(ui.ctx(), format!("button:shortcutReset-{}", b.id), r.rect);
        if r.clicked() {
            apply(app, ui.ctx(), serde_json::json!({"id": b.id, "reset": true}));
        }
    });
    if !dense {
        ui.scope(|ui| {
            ui.set_max_width(id_max);
            ui.add(egui::Label::new(RichText::new(b.id).size(10.5).color(t.text_dim)).truncate());
        });
    }
    ui.end_row();
}

fn fixed_keys(app: &LccApp, ui: &mut egui::Ui, t: &Tokens, mac: bool, needle: &str) {
    let mut fixed: Vec<(String, &str)> = Vec::new();
    for (sc, id, _) in shortcuts::ALIASES {
        let label = shortcuts::find_bindable(id).map_or(*id, |b| b.label);
        fixed.push((sc.to_string(), label));
    }
    const RATE: [&str; 6] = ["Clear rating", "Rate ★", "Rate ★★", "Rate ★★★", "Rate ★★★★", "Rate ★★★★★"];
    const RATE_ADVANCE: [&str; 6] = [
        "Clear rating and advance",
        "Rate ★ and advance",
        "Rate ★★ and advance",
        "Rate ★★★ and advance",
        "Rate ★★★★ and advance",
        "Rate ★★★★★ and advance",
    ];
    for (n, (rate, advance)) in RATE.into_iter().zip(RATE_ADVANCE).enumerate() {
        fixed.push((n.to_string(), rate));
        fixed.push((format!("Shift+{n}"), advance));
    }
    for (sc, label) in [("6", "Red label"), ("7", "Yellow label"), ("8", "Green label"), ("9", "Blue label")] {
        fixed.push((sc.to_string(), label));
    }
    for (sc, label) in [
        ("Home", "Grid: first photo of the view"),
        ("End", "Grid: last photo of the view"),
        ("Shift+Left", "Grid: add the previous photo to the selection"),
        ("Shift+Right", "Grid: add the next photo to the selection"),
        ("Shift+Up", "Grid: add the photos up to the row above to the selection"),
        ("Shift+Down", "Grid: add the photos down to the row below to the selection"),
        ("Ctrl+Shift+Left", "Grid: Ctrl+Shift+arrows extend the selection like Shift+arrows"),
    ] {
        fixed.push((sc.to_string(), label));
    }
    // a clip in the loupe (`video_ui::handle_keys`): its playback controls take Space and the arrows
    // only once given the keys (a click in the frame or on the scrubber, or Return)
    for (sc, label) in [
        ("Enter", "Video: the playback controls take the keys, or give them back"),
        ("Escape", "Video: the playback controls give the keys back"),
        ("Space", "Video, controls with the keys: play / pause"),
        ("Left", "Video, controls with the keys: previous frame"),
        ("Right", "Video, controls with the keys: next frame"),
    ] {
        fixed.push((sc.to_string(), label));
    }
    let fixed: Vec<_> = fixed
        .into_iter()
        .filter(|(sc, label)| {
            needle.is_empty() || crate::i18n::tr(label).to_lowercase().contains(needle) || menu_text(sc, mac).to_lowercase().contains(needle)
        })
        .collect();
    if fixed.is_empty() {
        return;
    }
    ui.add_space(8.0);
    ui.label(RichText::new(crate::i18n::tr("Fixed keys")).font(t.semibold(12.5)).color(t.text));
    let taken: Vec<_> = shortcuts::saved_keys(&app.ui.settings.keymap).map(|(_, k)| k).collect();
    egui::Grid::new("shortcuts-fixed").striped(true).num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
        for (sc, label) in fixed {
            ui.label(RichText::new(crate::i18n::tr(label)).color(t.text_label));
            let mut text = RichText::new(menu_text(&sc, mac)).color(t.text_dim);
            if shortcuts::parse(&sc).is_some_and(|k| taken.contains(&k)) {
                text = text.strikethrough();
            }
            ui.label(text);
            ui.end_row();
        }
    });
}

fn speed_keys(app: &LccApp, ui: &mut egui::Ui, t: &Tokens, mac: bool, needle: &str) {
    let rows: Vec<_> = crate::speed_edit::rows(&app.ui.settings.speed_keys)
        .into_iter()
        .filter(|(key, _, label)| {
            needle.is_empty() || crate::i18n::tr(label).to_lowercase().contains(needle) || menu_text(key, mac).to_lowercase().contains(needle)
        })
        .collect();
    if rows.is_empty() {
        return;
    }
    ui.add_space(8.0);
    ui.label(RichText::new(crate::i18n::tr("Speed-Edit Keys")).font(t.semibold(12.5)).color(t.text));
    ui.label(
        RichText::new(crate::i18n::tr(
            "In Develop, hold a key and drag sideways or scroll on the photo to move its slider; a tap still runs its shortcut.",
        ))
        .size(11.0)
        .color(t.text_dim),
    );
    egui::Grid::new("shortcuts-speed").striped(true).num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
        for (key, id, label) in rows {
            let r = ui.label(RichText::new(crate::i18n::tr(label)).color(t.text_label));
            register(ui.ctx(), format!("speedKey:{id}"), r.rect);
            ui.label(RichText::new(crate::i18n::tr_format!("Hold {} and drag or scroll", menu_text(&key, mac))).color(t.text_dim));
            ui.end_row();
        }
    });
}

fn apply(app: &mut LccApp, ctx: &egui::Context, params: serde_json::Value) {
    match app.run("app.setShortcut", params) {
        Ok(r) => {
            let lost: Vec<String> = r
                .field("removedFrom")
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str())
                .map(|id| shortcuts::find_bindable(id).map_or(id, |b| crate::i18n::tr(b.label)).to_string())
                .collect();
            if !lost.is_empty() {
                app.toast(ctx, crate::i18n::tr_format!("Removed from {}", lost.join(", ")));
            }
        }
        Err(e) => app.toast_error(ctx, e),
    }
}

fn capture(app: &mut LccApp, ctx: &egui::Context) {
    let Some(id) = app.recording_shortcut.clone() else { return };
    let pressed = ctx.input(|i| {
        i.events.iter().find_map(|e| match e {
            egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. } if !shortcuts::is_modifier(*key) => Some((*key, *modifiers)),
            egui::Event::Copy => Some((egui::Key::C, i.modifiers)),
            egui::Event::Cut => Some((egui::Key::X, i.modifiers)),
            egui::Event::Paste(_) => Some((egui::Key::V, i.modifiers)),
            _ => None,
        })
    });
    let Some((key, modifiers)) = pressed else { return };
    ctx.input_mut(|i| {
        i.events
            .retain(|e| !matches!(e, egui::Event::Key { .. } | egui::Event::Text(_) | egui::Event::Copy | egui::Event::Cut | egui::Event::Paste(_)));
    });
    app.recording_shortcut = None;
    if key == egui::Key::Escape && modifiers.is_none() {
        return;
    }
    match shortcuts::format(modifiers, key) {
        Some(sc) => apply(app, ctx, serde_json::json!({"id": id, "shortcut": sc})),
        None => app.toast(ctx, crate::i18n::tr("That key can't be used as a shortcut")),
    }
}
