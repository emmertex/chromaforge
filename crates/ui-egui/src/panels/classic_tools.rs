use egui::vec2;
use serde_json::json;

use crate::LccApp;
use crate::icons::Icon;
use crate::module::{ModuleId, PanelId};
use crate::state::RightPanel;
use crate::theme::Tokens;
use crate::widgets::{DENSE_ROW_H, divider, icon_button_named};

const ROW_H: f32 = 34.0;
const BUTTON_W: f32 = 40.0;

pub(super) fn develop_tools(app: &LccApp) -> bool {
    app.ui.module == ModuleId::Develop && app.ui.right.is_edit_tool()
}

pub(super) fn row(app: &mut LccApp, ui: &mut egui::Ui) {
    unhide_in_use(app);
    let has_photo = app.session.active().is_some();
    let dense = crate::theme::compact(ui.ctx());
    let entries = buttons(app);
    let develop = app.session.active().and_then(|id| app.session.develop_of(id));
    // the new look: one joined strip across the panel
    if let Some(style) = crate::look::dense(ui) {
        dense_row(app, ui, style, has_photo, &entries, develop.as_deref());
        return;
    }
    let width = ui.available_width();
    let count = entries.len() + 1;
    let (row_h, button_w, gap) = if dense {
        let gap = 2.0;
        let room = width - crate::widgets::PAD_L - crate::widgets::PAD_R + 8.0;
        (DENSE_ROW_H + 6.0, ((room - gap * (count as f32 - 1.0)) / count as f32).clamp(16.0, BUTTON_W), gap)
    } else {
        let gap = 4.0;
        (ROW_H, ((width - gap * (count as f32 - 1.0)) / count as f32).floor().clamp(16.0, BUTTON_W), gap)
    };
    let size = vec2(button_w, row_h - 4.0);
    ui.allocate_ui_with_layout(vec2(width, row_h), egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = gap;
        ui.add_space(((width - count as f32 * (button_w + gap) + gap) / 2.0).max(0.0));
        let edit_on = app.ui.right == RightPanel::Edit;
        let sc = crate::shortcuts::shortcut_of(&app.ui.settings.keymap, "panel.edit");
        let tip = crate::widgets::command_tooltip(ui, "Edit", sc);
        let resp = icon_button_named(ui, "toolsEdit", Icon::Sliders, size, edit_on, has_photo, crate::i18n::tr("Edit"), &tip);
        if resp.clicked() && !edit_on {
            let _ = app.run("panel.edit", json!({}));
        }
        row_menu(app, &resp);
        for p in &entries {
            let resp = match p {
                PanelId::Profiles => profiles_button(app, ui, size, has_photo),
                PanelId::Reset => reset_button(app, ui, size, has_photo),
                _ => {
                    let Some(resp) = tool_button(app, ui, *p, size, has_photo) else { continue };
                    if let Some(panel) = p.right_panel()
                        && develop.as_ref().is_some_and(|d| applied(d, panel))
                    {
                        let t = Tokens::get(ui.ctx());
                        ui.painter().circle_filled(egui::pos2(resp.rect.center().x, resp.rect.bottom() - 1.0), 2.0, t.pick);
                    }
                    resp
                }
            };
            row_menu(app, &resp);
            if draggable(*p) {
                // (the same widget, also sensing a drag: a click still reaches the button)
                let grip = resp.interact(egui::Sense::drag());
                drag_along_row(app, ui, *p, &grip);
            }
        }
    });
    divider(ui);
}

fn tool_button(app: &mut LccApp, ui: &mut egui::Ui, p: PanelId, size: egui::Vec2, has_photo: bool) -> Option<egui::Response> {
    let (id, icon, panel, tip, needs_photo) = crate::panels::strip::entry(p)?;
    let on = app.ui.right == panel;
    let video = crate::video_ui::blocked(app, &format!("panel.{id}"));
    let sc = crate::shortcuts::shortcut_of(&app.ui.settings.keymap, &format!("panel.{id}"));
    let tip = if video { crate::i18n::tr(crate::video_ui::NOT_FOR_VIDEO).to_string() } else { crate::widgets::command_tooltip(ui, tip, sc) };
    let name = crate::i18n::tr(entry_name(p));
    let resp = icon_button_named(ui, id, icon, size, on, (has_photo || !needs_photo) && !video, name, &tip);
    if resp.clicked() {
        let cmd = if on { "panel.edit".to_string() } else { format!("panel.{id}") };
        let _ = app.run(&cmd, json!({}));
    }
    Some(resp)
}

fn profiles_button(app: &mut LccApp, ui: &mut egui::Ui, size: egui::Vec2, has_photo: bool) -> egui::Response {
    let on = app.ui.right == RightPanel::Profiles;
    let sc = crate::shortcuts::shortcut_of(&app.ui.settings.keymap, "panel.profiles");
    let tip = crate::widgets::command_tooltip(ui, "Browse Profiles", sc);
    let resp = icon_button_named(ui, "profileBrowser", Icon::ProfileGrid, size, on, has_photo, crate::i18n::tr("Browse Profiles"), &tip);
    if resp.clicked() {
        let _ = app.run(if on { "panel.edit" } else { "panel.profiles" }, json!({}));
    }
    resp
}

fn reset_button(app: &mut LccApp, ui: &mut egui::Ui, size: egui::Vec2, has_photo: bool) -> egui::Response {
    let tip = super::super::edit::reset_tip(&app.ui.settings.keymap, ui.ctx().os() == egui::os::OperatingSystem::Mac);
    let resp = icon_button_named(ui, "toolsReset", Icon::Reset, size, false, has_photo, crate::i18n::tr("Reset"), &tip);
    if resp.clicked() {
        let _ = app.run("develop.reset", json!({}));
    }
    resp
}

/// A tool in use has its button, however it was started (a key, a menu, a mask command): a hidden one is shown
/// again. Done where the row is drawn, so that no way into a tool can miss it.
fn unhide_in_use(app: &mut LccApp) {
    let right = app.ui.right;
    app.ui.hidden_panels.retain(|p| match p {
        PanelId::Profiles => right != RightPanel::Profiles,
        _ => p.right_panel() != Some(right),
    });
}

/// The row's buttons after Edit, in both layouts: the shown tools in the user's order, then Reset.
fn buttons(app: &LccApp) -> Vec<PanelId> {
    let mut out = crate::panels::strip::strip_panels(app);
    out.retain(|p| *p != PanelId::Edit);
    // Reset stays last whatever the saved order says
    out.sort_by_key(|p| *p == PanelId::Reset);
    out
}

fn customisable() -> Vec<PanelId> {
    crate::panels::strip::strip_declared(ModuleId::Develop).iter().copied().filter(|p| *p != PanelId::Edit).collect()
}

fn row_menu(app: &mut LccApp, resp: &egui::Response) {
    resp.context_menu(|ui| {
        for q in customisable() {
            let mut on = !app.ui.hidden_panels.contains(&q);
            let item = ui.checkbox(&mut on, crate::i18n::tr(crate::panels::classic::title(q)));
            crate::widgets::register(ui.ctx(), format!("menu:toolRow-{}", q.key()), item.rect);
            if item.changed() {
                let _ = app.run("panel.show", json!({"panel": q.key(), "visible": on}));
            }
        }
        ui.separator();
        crate::panels::classic::side_menu_items(app, ui, crate::panels::strip::strip_declared(ModuleId::Develop));
    });
}

/// The tool buttons the row lets you drag: every one but Edit (first) and Reset (last).
fn draggable(p: PanelId) -> bool {
    !matches!(p, PanelId::Edit | PanelId::Reset)
}

fn tool_rect_id(p: PanelId) -> egui::Id {
    egui::Id::new(("tool-row-rect", p.key()))
}

/// Drag a tool button along the row to move it, as a panel header is dragged along its column: an insertion line
/// shows where it lands, and on release the new order goes through `panel.order` for the tool group. Only the buttons
/// drawn in this pass or the last count: a hidden tool keeps its place. `grip` is the button's drag response.
fn drag_along_row(app: &mut LccApp, ui: &egui::Ui, p: PanelId, grip: &egui::Response) {
    let pass = ui.ctx().cumulative_pass_nr();
    ui.data_mut(|d| d.insert_temp(tool_rect_id(p), (grip.rect, pass)));
    if !(grip.dragged() || grip.drag_stopped()) {
        return;
    }
    let Some(x) = ui.ctx().pointer_latest_pos().map(|pos| pos.x) else { return };
    let drawn = |q: PanelId| ui.data(|d| d.get_temp::<(egui::Rect, u64)>(tool_rect_id(q))).filter(|(_, at)| *at + 1 >= pass).map(|(r, _)| r);
    let rects: Vec<(PanelId, egui::Rect)> =
        crate::panels::strip::strip_panels(app).into_iter().filter(|q| draggable(*q)).filter_map(|q| drawn(q).map(|r| (q, r))).collect();
    // the slot: before the first button whose middle is right of the pointer, else at the end
    let slot = rects.iter().position(|(_, r)| x < r.center().x).unwrap_or(rects.len());
    if grip.dragged() {
        let line_x = rects.get(slot).map(|(_, r)| r.left()).or_else(|| rects.last().map(|(_, r)| r.right())).unwrap_or(grip.rect.left());
        let t = Tokens::get(ui.ctx());
        let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("tool-row-reorder")));
        painter.line_segment(
            [egui::pos2(line_x, grip.rect.top() - 2.0), egui::pos2(line_x, grip.rect.bottom() + 2.0)],
            egui::Stroke::new(2.0, t.accent),
        );
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        return;
    }
    let names: Vec<PanelId> = rects.iter().map(|(q, _)| *q).collect();
    if crate::panels::classic::reorder(&names, p, slot).is_some() {
        let order =
            crate::panels::classic::move_before(&crate::panels::strip::strip_panels_all(app), p, names.get(slot).copied(), names.last().copied());
        let keys: Vec<String> = order.iter().map(|q| q.key()).collect();
        let _ = app.run("panel.order", json!({"order": keys, "group": "develop.tools"}));
    }
}

/// The joined tool strip of the new look: Edit, then `tools` (see [`buttons`]), in cells that
/// share the panel's width from margin to margin, with the room of one pad under it.
fn dense_row(
    app: &mut LccApp,
    ui: &mut egui::Ui,
    s: &'static crate::look::Style,
    has_photo: bool,
    tools: &[PanelId],
    develop: Option<&lcc_develop::DevelopSettings>,
) {
    use crate::look::{Draw, Is, Mark, parts::state_of};
    let g = &s.grid;
    let width = ui.available_width();
    let (row, _) = ui.allocate_exact_size(vec2(width, g.form_row + g.pad), egui::Sense::hover());
    let strip = egui::Rect::from_min_size(row.min + vec2(g.margin, 0.0), vec2((width - 2.0 * g.margin).max(1.0), g.form_row));
    let d = Draw::of(ui);
    let count = tools.len() + 1;
    let joints = d.joined(strip, &[count]);
    let mac = ui.ctx().os() == egui::os::OperatingSystem::Mac;
    let mut cells: Vec<(String, Icon, bool, bool, String, String, Option<RightPanel>, Option<PanelId>)> = Vec::new();
    // Edit: the Develop panels, with no tool's drawer over them
    let sc = crate::shortcuts::shortcut_of(&app.ui.settings.keymap, "panel.edit");
    cells.push((
        "toolsEdit".into(),
        Icon::Sliders,
        app.ui.right == RightPanel::Edit,
        has_photo,
        crate::i18n::tr("Edit").to_string(),
        crate::widgets::command_tooltip(ui, "Edit", sc),
        None,
        None,
    ));
    for p in tools {
        if *p == PanelId::Reset {
            cells.push((
                "toolsReset".into(),
                Icon::Reset,
                false,
                has_photo,
                crate::i18n::tr("Reset").to_string(),
                super::super::edit::reset_tip(&app.ui.settings.keymap, mac),
                None,
                None,
            ));
            continue;
        }
        if *p == PanelId::Profiles {
            let sc = crate::shortcuts::shortcut_of(&app.ui.settings.keymap, "panel.profiles");
            cells.push((
                "profileBrowser".into(),
                Icon::ProfileGrid,
                app.ui.right == RightPanel::Profiles,
                has_photo,
                crate::i18n::tr("Browse Profiles").to_string(),
                crate::widgets::command_tooltip(ui, "Browse Profiles", sc),
                None,
                Some(PanelId::Profiles),
            ));
            continue;
        }
        let Some((id, icon, panel, tip, needs_photo)) = crate::panels::strip::entry(*p) else { continue };
        let video = crate::video_ui::blocked(app, &format!("panel.{id}"));
        let sc = crate::shortcuts::shortcut_of(&app.ui.settings.keymap, &format!("panel.{id}"));
        let tip = if video { crate::i18n::tr(crate::video_ui::NOT_FOR_VIDEO).to_string() } else { crate::widgets::command_tooltip(ui, tip, sc) };
        cells.push((
            id.to_string(),
            icon,
            app.ui.right == panel,
            (has_photo || !needs_photo) && !video,
            crate::i18n::tr(entry_name(*p)).to_string(),
            tip,
            Some(panel),
            Some(*p),
        ));
    }
    let mut action: Option<String> = None;
    // the chosen cell is drawn last: it lies in front of its neighbours
    let order =
        (0..cells.len()).filter(|i| !cells.get(*i).is_some_and(|c| c.2)).chain((0..cells.len()).filter(|i| cells.get(*i).is_some_and(|c| c.2)));
    for i in order.collect::<Vec<_>>() {
        let (Some(j), Some((id, icon, on, enabled, name, tip, panel, tool))) = (joints.get(i), cells.get(i)) else { continue };
        // (Edit, first, and Reset, last, stay put; the tools between them can be dragged, as in Classic's row a
        // button with no photo behind it can't)
        let sense = match (*enabled, tool) {
            (true, Some(_)) => egui::Sense::click_and_drag(),
            (true, None) => egui::Sense::click(),
            (false, _) => egui::Sense::hover(),
        };
        let resp = ui.interact(j.content, ui.id().with(("tool-strip", id)), sense);
        if let Some(tool) = *tool {
            drag_along_row(app, ui, tool, &resp);
        }
        resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, *enabled, *on, name.as_str()));
        crate::widgets::register(ui.ctx(), format!("icon:{id}"), j.content);
        d.joint(j, Mark::Icon(*icon, name.as_str()), state_of(&resp, Is { selected: *on, enabled: *enabled }));
        if let Some(panel) = panel
            && develop.is_some_and(|dv| applied(dv, *panel))
        {
            // the tool has been applied to this photo: a dot under its icon
            ui.painter().circle_filled(egui::pos2(j.content.center().x, j.content.bottom() - 3.0), 1.5, Tokens::get(ui.ctx()).pick);
        }
        let resp = if tip.is_empty() { resp } else { resp.on_hover_text(tip.as_str()) };
        if resp.clicked() {
            action = Some(match (i, panel) {
                (0, _) => {
                    if *on {
                        String::new()
                    } else {
                        "panel.edit".into()
                    }
                }
                _ if id == "toolsReset" => "develop.reset".into(),
                // the tool in use: its drawer closes, back to the panels
                (_, _) => {
                    let cmd = if id == "profileBrowser" { "profiles" } else { id.as_str() };
                    if *on { "panel.edit".into() } else { format!("panel.{cmd}") }
                }
            });
        }
        row_menu(app, &resp);
    }
    if let Some(cmd) = action.filter(|c| !c.is_empty()) {
        let _ = app.run(&cmd, json!({}));
    }
}

/// Whether a tool has left something on the photo's settings.
fn applied(d: &lcc_develop::DevelopSettings, tool: RightPanel) -> bool {
    match tool {
        RightPanel::Crop => d.crop != lcc_develop::Crop::default(),
        RightPanel::Remove => !d.spots.is_empty(),
        RightPanel::Masking => !d.masks.is_empty(),
        RightPanel::RedEye => !d.red_eye.is_empty(),
        _ => false,
    }
}

fn entry_name(p: PanelId) -> &'static str {
    crate::panels::strip::entry(p).map_or("", |e| e.3)
}
