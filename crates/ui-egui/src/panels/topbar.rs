use crate::popup_typeahead::PopupItems;
use egui::{Align2, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use serde_json::json;

use crate::LccApp;
use crate::icons::{Icon, paint};
use crate::theme::Tokens;
use crate::widgets::{icon_button, register};

fn window_handle(app: &LccApp, ui: &mut egui::Ui, bar: Rect, search_rect: Rect) {
    use crate::titlebar::{Gesture, WindowState, command_for};
    register(ui.ctx(), "region:titlebar", bar);
    let handle = egui::Id::new("titlebar-handle");
    let resp = ui.interact(bar, handle, Sense::click_and_drag());
    crate::widgets::announce(&resp, crate::i18n::tr("Title bar"));
    let ctx = ui.ctx().clone();
    let memo = egui::Id::new("titlebar-press-on-widget");
    if resp.is_pointer_button_down_on() && ctx.input(|i| i.pointer.primary_pressed()) {
        let hovered = ctx.interaction_snapshot(|s| s.hovered.clone());
        let on_widget =
            hovered.iter().any(|id| *id != handle && ctx.read_response(*id).is_some_and(|r| r.sense.senses_click() || r.sense.senses_drag()));
        ctx.data_mut(|d| d.insert_temp(memo, on_widget));
    }
    let on_widget = ctx.data(|d| d.get_temp::<bool>(memo)).unwrap_or(false);
    let on_search = ui.input(|i| i.pointer.press_origin().is_some_and(|p| search_rect.contains(p)));
    let gesture = if resp.double_clicked_by(egui::PointerButton::Primary) && !on_search {
        Some(Gesture::DoubleClicked)
    } else if resp.drag_started_by(egui::PointerButton::Primary) && !on_widget && !on_search {
        Some(Gesture::DragStarted)
    } else {
        None
    };
    if let Some(g) = gesture {
        let window =
            WindowState { maximized: ui.input(|i| i.viewport().maximized).unwrap_or(false), fullscreen: crate::screen_modes::no_title_bar(app) };
        if let Some(cmd) = command_for(g, window) {
            ui.ctx().send_viewport_cmd(cmd);
        }
    }
}

/// How tall this bar is.
fn height(ctx: &egui::Context) -> f32 {
    if crate::look::active(ctx) { crate::look::film::MENU_BAR } else { Tokens::get(ctx).top_bar_h }
}

/// How much of the window's top is its title bar: this bar, where the system draws the window buttons over it.
pub(crate) fn title_bar_height(app: &LccApp, ctx: &egui::Context) -> f32 {
    if app.integrated_titlebar && !crate::screen_modes::no_title_bar(app) { height(ctx) } else { 0.0 }
}

/// How much of the title bar's left the system's window buttons take, for a screen that covers the whole window.
pub(crate) fn window_buttons_width(app: &LccApp) -> f32 {
    if app.integrated_titlebar && !crate::screen_modes::no_title_bar(app) { 68.0 } else { 0.0 }
}

pub fn show(app: &mut LccApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let left = match (app.integrated_titlebar, crate::screen_modes::no_title_bar(app)) {
        (true, false) => 78,
        (true, true) => 16,
        (false, _) => 10,
    };
    let dense = crate::look::dense(ui);
    let left = if let Some(s) = dense { if app.integrated_titlebar { left } else { s.grid.margin as i8 } } else { left };
    egui::Panel::top("top_bar")
        .exact_size(height(ui.ctx()))
        .frame(egui::Frame::NONE.fill(dense.map_or(t.chrome, |s| s.panel)).inner_margin(egui::Margin { left, right: 12, top: 0, bottom: 0 }))
        .show(ui, |ui| {
            let full = ui.max_rect();
            let bar = Rect::from_min_max(pos2(full.left() - left as f32, full.top()), pos2(full.right() + 12.0, full.bottom()));
            let mut sw = 640.0f32.min(2.0 * (full.right() - 310.0 - bar.center().x)).max(190.0);
            let mut cx = bar.center().x;
            if !app.native_menu {
                let menus_right = full.left() + 140.0 + crate::menubar::bar_width(ui, app.ui.module) + 24.0;
                sw = sw.min(2.0 * (cx - menus_right)).max(190.0);
                if cx - sw / 2.0 < menus_right && menus_right + sw <= full.right() - 310.0 {
                    cx = menus_right + sw / 2.0;
                }
            }
            let search_left = cx - sw / 2.0;
            let (sw, sh) = match dense {
                Some(s) => (sw.min(s.grid.control_w), s.grid.control_h),
                None => (sw, 28.0),
            };
            let sr = Rect::from_center_size(pos2(cx, full.center().y), vec2(sw, sh));
            if app.integrated_titlebar {
                window_handle(app, ui, bar, sr);
            }
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let on = crate::module::edge_shown(app, crate::module::Edge::Left);
                let mut tip = crate::i18n::tr("Show/hide left panel").to_string();
                if let Some(key) = crate::shortcuts::shortcut_of(&app.ui.settings.keymap, "panel.left") {
                    tip = format!("{tip} ({})", crate::menubar::shortcut_text(key, cfg!(target_os = "macos")));
                }
                if icon_button(ui, "sidebar", Icon::Sidebar, vec2(30.0, 30.0), on, true, &tip).clicked() {
                    let _ = app.run("panel.left", json!({}));
                }
                if !app.native_menu {
                    ui.add_space(10.0);
                    let room = search_left - ui.cursor().left() - 16.0;
                    crate::menubar::show_in_window(app, ui, room);
                }
            });
            let semantic_on = app.session.semantic_search_on();
            if !semantic_on {
                app.ui.semantic_search = false;
            }
            let id = crate::text_field::id("field:search");
            if std::mem::take(&mut app.ui.focus_search) {
                ui.memory_mut(|m| m.request_focus(id));
            }
            let focused = ui.memory(|m| m.has_focus(id));
            let ai_r = if let Some(s) = dense {
                // the new look: the field is sunken, the AI key and the filter key stand beside it
                let painter = ui.painter().clone();
                let d = crate::look::Draw::new(&painter, s);
                d.face(sr, d.round(), s.field.at(if focused { crate::look::State::Focused } else { crate::look::State::Normal }));
                d.icon(pos2(sr.left() + s.grid.pad + s.grid.tick / 2.0, sr.center().y), s.grid.tick, Icon::Search, s.icon);
                let w = 2.0 * s.grid.control_h - s.grid.pad;
                Rect::from_min_size(pos2(sr.right() + s.grid.step, sr.center().y - s.grid.control_h / 2.0), vec2(w, s.grid.control_h))
            } else {
                ui.painter().rect(
                    sr,
                    4.0,
                    if focused { t.canvas } else { t.field },
                    Stroke::new(1.0, if focused { t.accent } else { t.field_border }),
                    StrokeKind::Inside,
                );
                Rect::from_min_size(pos2(sr.right() - 32.0, sr.center().y - 10.0), vec2(26.0, 20.0))
            };
            let text_sr = match dense {
                Some(s) => Rect::from_min_max(
                    pos2(sr.left() + 1.5 * s.grid.pad + s.grid.tick, sr.top() + 1.0),
                    pos2(sr.right() - s.grid.pad, sr.bottom() - 1.0),
                ),
                None => Rect::from_min_max(sr.min + vec2(10.0, 4.0), pos2(ai_r.left() - 4.0, sr.max.y - 4.0)),
            };
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(text_sr).layout(egui::Layout::left_to_right(egui::Align::Center)));
            let empty = app.ui.search.is_empty();
            let placeholder = if app.ui.semantic_search { crate::i18n::tr("Describe photos…") } else { crate::i18n::tr("Search Photos") };
            if empty && !focused && dense.is_none() {
                let g = child.painter().layout_no_wrap(placeholder.into(), t.font(13.5), t.text_dim);
                let w = g.size().x + 24.0;
                let x0 = (sr.center().x - w / 2.0).max(text_sr.left());
                paint(child.painter(), Rect::from_min_size(pos2(x0, sr.center().y - 8.0), vec2(16.0, 16.0)), Icon::Search, t.text_dim);
                child.painter().galley(pos2(x0 + 24.0, sr.center().y - g.size().y / 2.0), g, t.text_dim);
            }
            if let Some(s) = dense
                && empty
                && !focused
            {
                let painter = ui.painter().clone();
                crate::look::Draw::new(&painter, s).text(
                    text_sr,
                    egui::Align::Min,
                    sr.center().y,
                    crate::look::Draw::new(&painter, s).dim(),
                    placeholder,
                );
            }
            let field = crate::text_field::TextField::singleline("field:search", &mut app.ui.search)
                .label(placeholder)
                .frame(false)
                .width(text_sr.width().max(20.0))
                .font(t.font(13.5))
                .text_color(t.text)
                .show(&mut child);
            if field.ending.is_some() {
                app.session.end_typing();
            }
            let resp = field.response;
            if resp.changed() {
                let q = app.ui.search.clone();
                let p = if app.ui.semantic_search { json!({"semantic": q}) } else { json!({"text": q}) };
                if let Err(e) = app.run("library.filter", p) {
                    app.toast_error(ui.ctx(), e);
                } else if app.ui.semantic_search && !q.trim().is_empty() && app.session.selected_ml_model().is_none() {
                    app.toast_with_action(
                        ui.ctx(),
                        crate::i18n::tr("Download the semantic search model to search by description."),
                        crate::i18n::tr("AI Models…"),
                        "dialog.aiModels",
                        json!({}),
                    );
                }
            }
            if semantic_on {
                let ai_resp =
                    ui.interact(ai_r, egui::Id::new("search-ai-btn"), Sense::click()).on_hover_text(crate::i18n::tr("Natural-language search (AI)"));
                ai_resp.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::WidgetType::Button,
                        true,
                        app.ui.semantic_search,
                        crate::i18n::tr("Natural-language search (AI)"),
                    )
                });
                register(ui.ctx(), "search:ai", ai_r);
                if let Some(s) = dense {
                    let painter = ui.painter().clone();
                    let state = crate::look::parts::state_of(&ai_resp, crate::look::Is { selected: app.ui.semantic_search, enabled: true });
                    crate::look::Draw::new(&painter, s).key(ai_r, crate::look::Mark::Text(crate::i18n::tr("AI")), state);
                } else {
                    ui.painter().rect_filled(
                        ai_r,
                        3.0,
                        if app.ui.semantic_search {
                            t.accent
                        } else if ai_resp.hovered() {
                            t.hover
                        } else {
                            egui::Color32::TRANSPARENT
                        },
                    );
                    ui.painter().text(
                        ai_r.center(),
                        Align2::CENTER_CENTER,
                        crate::i18n::tr("AI"),
                        t.semibold(10.5),
                        if app.ui.semantic_search {
                            t.canvas
                        } else if ai_resp.hovered() {
                            t.text
                        } else {
                            t.text_dim
                        },
                    );
                }
                if ai_resp.clicked() {
                    app.ui.semantic_search = !app.ui.semantic_search;
                    let q = app.ui.search.clone();
                    if !q.trim().is_empty() {
                        let p = if app.ui.semantic_search {
                            json!({"text": "", "semantic": q})
                        } else {
                            json!({"semantic": serde_json::Value::Null, "text": q})
                        };
                        if let Err(e) = app.run("library.filter", p) {
                            app.toast_error(ui.ctx(), e);
                        } else if app.ui.semantic_search && app.session.selected_ml_model().is_none() {
                            app.toast_with_action(
                                ui.ctx(),
                                crate::i18n::tr("Download the semantic search model to search by description."),
                                crate::i18n::tr("AI Models…"),
                                "dialog.aiModels",
                                json!({}),
                            );
                        }
                    }
                }
            }
            let fr = match dense {
                Some(s) => {
                    let after = if semantic_on { ai_r.right() } else { sr.right() };
                    Rect::from_min_size(pos2(after + s.grid.step, sr.center().y - s.grid.control_h / 2.0), vec2(s.grid.control_h, s.grid.control_h))
                }
                None => Rect::from_center_size(pos2(sr.right() + 22.0, sr.center().y), vec2(28.0, 28.0)),
            };
            let fresp = ui.interact(fr, egui::Id::new("filter-btn"), Sense::click());
            crate::widgets::announce(&fresp, crate::i18n::tr("Filters"));
            register(ui.ctx(), "icon:filter", fr);
            let filtering = app.session.filter != Default::default() || app.ui.filter_bar_shown();
            if let Some(s) = dense {
                let painter = ui.painter().clone();
                let state = crate::look::parts::state_of(&fresp, crate::look::Is { selected: filtering, enabled: true });
                crate::look::Draw::new(&painter, s).key(fr, crate::look::Mark::Icon(Icon::Filter, "Filters"), state);
            } else {
                paint(
                    ui.painter(),
                    fr.shrink(6.0),
                    Icon::Filter,
                    if filtering {
                        t.accent
                    } else if fresp.hovered() {
                        t.text
                    } else {
                        t.icon
                    },
                );
            }
            let active = lcc_engine::filter_chips(&app.session.filter, &app.session.catalog).len();
            if active > 0 {
                let c = fr.right_top() + vec2(-3.0, 8.0);
                ui.painter().circle_filled(c, 7.0, t.accent);
                ui.painter().text(c, Align2::CENTER_CENTER, active.to_string(), t.semibold(9.5), t.canvas);
            }
            let fresp = fresp.on_hover_text(if active > 0 {
                crate::i18n::tr_format!("Filter bar: {active} active filter{}", if active == 1 { "" } else { "s" }, active = active)
            } else {
                crate::i18n::tr("Filter bar").into()
            });
            if fresp.clicked() {
                let _ = app.run("view.filterBar", json!({}));
            }
            let ch = dense.map_or(30.0, |s| s.grid.control_h);
            let step = dense.map_or(8.0, |s| s.grid.step);
            let mut x = full.right() - if dense.is_some() { ch / 2.0 } else { 18.0 };
            let (module_x, right_x) = if dense.is_some() { (x, x - ch - step) } else { (x, x - 38.0) };
            let r = Rect::from_center_size(pos2(module_x, full.center().y), vec2(30.0, 30.0));
            let mut top = ui.new_child(egui::UiBuilder::new().max_rect(r).layout(egui::Layout::left_to_right(egui::Align::Center)));
            if icon_button(&mut top, "moduleBar", Icon::SidebarTop, vec2(30.0, 30.0), app.ui.module_bar, true, crate::i18n::tr("Show/hide top panel"))
                .clicked()
            {
                let _ = app.run("panel.top", json!({}));
            }
            x = if dense.is_some() { right_x - ch / 2.0 - dense.map_or(0.0, |s| s.grid.gutter) } else { x - 38.0 };
            let r = Rect::from_center_size(pos2(right_x, full.center().y), vec2(30.0, 30.0));
            let mut right = ui.new_child(egui::UiBuilder::new().max_rect(r).layout(egui::Layout::left_to_right(egui::Align::Center)));
            let develop = app.ui.module == crate::module::ModuleId::Develop;
            let closed = develop && app.ui.right == crate::state::RightPanel::None;
            let open = crate::module::edge_visible(app, crate::module::Edge::Right) && !closed;
            if icon_button(&mut right, "collapseRight", Icon::SidebarRight, vec2(30.0, 30.0), open, true, crate::i18n::tr("Show/hide right panel"))
                .clicked()
            {
                let _ = app.run(if closed { "panel.edit" } else { "panel.collapseRight" }, json!({}));
            }
            x -= if dense.is_some() { 0.0 } else { 42.0 };
            let unsaved = app.session.unsaved().map(|(n, e)| {
                crate::i18n::tr_format!(
                    "{n} change{} saved in memory but not written to disk: {e}\n{app} retries automatically; quitting now would lose {}.",
                    if n == 1 { "" } else { "s" },
                    if n == 1 { "it" } else { "them" },
                    e = e,
                    n = n
                )
            });
            let cloud_tip = unsaved.as_deref().unwrap_or("Sync: Devices or Immich");
            #[cfg(not(target_arch = "wasm32"))]
            let sync_waiting = super::peer_sync::waiting(app);
            #[cfg(target_arch = "wasm32")]
            let sync_waiting = 0usize;
            let mac = ui.ctx().os() == egui::os::OperatingSystem::Mac;
            let import_tip = match crate::shortcuts::shortcut_of(&app.ui.settings.keymap, "dialog.import")
                .or_else(|| crate::shortcuts::shortcut_of(&app.ui.settings.keymap, "file.addPhotos"))
            {
                Some(sc) => format!("{} ({})", crate::i18n::tr("Import…"), crate::menubar::shortcut_text(sc, mac)),
                None => crate::i18n::tr("Import…").to_string(),
            };
            let group = Rect::from_min_size(pos2(x - 5.0 * ch, full.center().y - ch / 2.0), vec2(5.0 * ch, ch));
            let joints = dense.map(|s| crate::look::Draw::new(ui.painter(), s).joined(group, &[5])).unwrap_or_default();
            for (id, icon, tip, cmd) in [
                ("cloud", Icon::Cloud, cloud_tip, ""),
                ("help", Icon::Help, "Keyboard shortcuts", "app.shortcuts"),
                ("share", Icon::Share, "Export", "file.export"),
                ("import", Icon::Plus, import_tip.as_str(), "dialog.import"),
            ] {
                let joint = dense.and_then(|_| {
                    joints
                        .get(match id {
                            "import" => 1,
                            "share" => 2,
                            "help" => 3,
                            _ => 4,
                        })
                        .copied()
                });
                let r = joint.map_or_else(|| Rect::from_center_size(pos2(x, full.center().y), vec2(28.0, 28.0)), |j| j.content);
                let resp = ui.interact(r, egui::Id::new(("top", id)), Sense::click()).on_hover_text(crate::i18n::tr(tip));
                crate::widgets::announce(&resp, crate::i18n::tr(tip));
                register(ui.ctx(), format!("icon:{id}"), r);
                let warn = id == "cloud" && unsaved.is_some();
                let colour = if warn {
                    t.caution
                } else if resp.hovered() {
                    t.text
                } else {
                    t.icon
                };
                if let (Some(s), Some(j)) = (dense, joint) {
                    let painter = ui.painter().clone();
                    let state = crate::look::parts::state_of(&resp, crate::look::Is { selected: false, enabled: true });
                    crate::look::Draw::new(&painter, s).joint(&j, crate::look::Mark::Icon(if warn { Icon::Warning } else { icon }, tip), state);
                } else {
                    paint(ui.painter(), r.shrink(5.0), icon, colour);
                }
                if warn && dense.is_none() {
                    let c = r.right_top() + vec2(-5.0, 6.0);
                    ui.painter().circle_filled(c, 6.0, t.reject);
                    ui.painter().text(c, Align2::CENTER_CENTER, "!", t.semibold(9.5), t.canvas);
                    register(ui.ctx(), "indicator:unsaved", r);
                } else if id == "cloud" && sync_waiting > 0 {
                    let c = r.right_top() + vec2(-5.0, 6.0);
                    ui.painter().circle_filled(c, 6.0, t.accent);
                    ui.painter().text(c, Align2::CENTER_CENTER, sync_waiting.min(9).to_string(), t.semibold(9.5), t.canvas);
                    register(ui.ctx(), "indicator:syncWaiting", r);
                }
                if resp.clicked()
                    && !cmd.is_empty()
                    && let Err(e) = app.run(cmd, json!({}))
                {
                    app.toast_error(ui.ctx(), e);
                }
                #[cfg(not(target_arch = "wasm32"))]
                if id == "cloud" {
                    egui::Popup::menu(&resp).show(|ui| {
                        for (key, label, tab) in [("peerSync", "Device Sync…", "sync"), ("immich", "Immich…", "connections")] {
                            let b = ui.button(crate::i18n::tr(label));
                            register(ui.ctx(), format!("menu:cloud-{key}"), b.rect);
                            if b.clicked() {
                                let _ = app.run("app.settings", json!({"tab": tab}));
                                ui.close();
                            }
                        }
                    });
                }
                x -= 40.0;
            }
            let (icon, mode) = appearance_icon(app.ui.settings.appearance_mode);
            let joint = dense.and_then(|_| joints.first().copied());
            let r = joint.map_or_else(|| Rect::from_center_size(pos2(x, full.center().y), vec2(28.0, 28.0)), |j| j.content);
            let tip = format!("{}: {}", crate::i18n::tr("Appearance Mode"), crate::i18n::tr(mode));
            let resp = ui.interact(r, egui::Id::new(("top", "appearance")), Sense::click()).on_hover_text(tip.clone());
            crate::widgets::announce(&resp, tip.clone());
            register(ui.ctx(), "icon:appearance", r);
            if let (Some(s), Some(j)) = (dense, joint) {
                let painter = ui.painter().clone();
                let state = crate::look::parts::state_of(&resp, crate::look::Is { selected: false, enabled: true });
                crate::look::Draw::new(&painter, s).joint(&j, crate::look::Mark::Icon(icon, "Appearance"), state);
            } else {
                paint(ui.painter(), r.shrink(5.0), icon, if resp.hovered() { t.text } else { t.icon });
            }
            if resp.clicked() {
                let _ = app.run("view.appearance", json!({}));
            }
            crate::widgets::context_menu(&resp, |ui| {
                let settings = ui.button(crate::i18n::tr("Appearance Settings…"));
                register(ui.ctx(), "menu:appearanceSettings", settings.rect);
                if settings.clicked() {
                    let _ = app.run("app.settings", json!({"tab": "interface"}));
                    ui.close();
                }
                let favorites = app.ui.settings.favorite_themes.clone();
                for dark in [false, true] {
                    let group: Vec<_> =
                        crate::theme::ThemeKind::ALL.iter().filter(|k| k.is_dark() == dark && favorites.iter().any(|id| id == k.id())).collect();
                    if !group.is_empty() {
                        ui.separator();
                    }
                    for kind in group {
                        let r = ui.pick_label(app.ui.settings.theme(app.system_theme(ui.ctx())) == *kind, crate::i18n::tr(kind.label()));
                        register(ui.ctx(), format!("menu:themeFavorite-{}", kind.id()), r.rect);
                        if r.clicked() {
                            let _ = app.run("view.theme", json!({"theme": kind.id()}));
                            ui.close();
                        }
                    }
                }
            });
            let _ = Align2::CENTER_CENTER;
        });
}

pub fn appearance_icon(mode: crate::state::AppearanceMode) -> (Icon, &'static str) {
    use crate::state::AppearanceMode;
    match mode {
        AppearanceMode::Auto => (Icon::Monitor, "Sync with System"),
        AppearanceMode::Light => (Icon::Sun, "Light Mode"),
        AppearanceMode::Dark => (Icon::Moon, "Dark Mode"),
    }
}
