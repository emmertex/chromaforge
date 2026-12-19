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
    let has_photo = app.session.active().is_some();
    let dense = crate::theme::compact(ui.ctx());
    let entries: Vec<PanelId> =
        crate::panels::strip::strip_panels(app).into_iter().filter(|p| *p != PanelId::Edit && (dense || *p != PanelId::Reset)).collect();
    let develop = app.session.active().and_then(|id| app.session.develop_of(id));
    // the new look: one joined strip across the panel, Reset in its last cell
    if let Some(style) = crate::look::dense(ui) {
        let tools: Vec<PanelId> = entries.iter().copied().filter(|p| *p != PanelId::Reset).collect();
        dense_row(app, ui, style, has_photo, &tools, develop.as_deref());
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
        row_menu(app, &resp, PanelId::Edit);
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
            row_menu(app, &resp, *p);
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

fn customisable() -> Vec<PanelId> {
    crate::panels::strip::strip_declared(ModuleId::Develop).iter().copied().filter(|p| *p != PanelId::Edit).collect()
}

fn row_menu(app: &mut LccApp, resp: &egui::Response, p: PanelId) {
    resp.context_menu(|ui| {
        if p != PanelId::Edit {
            let shown: Vec<PanelId> = crate::panels::strip::strip_panels(app).into_iter().filter(|q| *q != PanelId::Edit).collect();
            let at = shown.iter().position(|q| *q == p);
            for (label, step) in [("Move Left", -1isize), ("Move Right", 1)] {
                let to = at.and_then(|i| i.checked_add_signed(step)).filter(|i| *i < shown.len());
                if ui.add_enabled(to.is_some(), egui::Button::new(crate::i18n::tr(label))).clicked()
                    && let (Some(from), Some(to)) = (at, to)
                {
                    move_entry(app, &shown, from, to);
                    ui.close();
                }
            }
            ui.separator();
        }
        for q in customisable() {
            let mut on = !app.ui.hidden_panels.contains(&q);
            if ui.checkbox(&mut on, crate::i18n::tr(crate::panels::classic::title(q))).changed() {
                let _ = app.run("panel.show", json!({"panel": q.key(), "visible": on}));
            }
        }
        ui.separator();
        crate::panels::classic::side_menu_items(app, ui, crate::panels::strip::strip_declared(ModuleId::Develop));
    });
}

fn move_entry(app: &mut LccApp, shown: &[PanelId], from: usize, to: usize) {
    let mut order: Vec<PanelId> = crate::panels::strip::strip_panels_all(app);
    let (Some(a), Some(b)) = (shown.get(from), shown.get(to)) else { return };
    let (Some(ia), Some(ib)) = (order.iter().position(|q| q == a), order.iter().position(|q| q == b)) else { return };
    order.swap(ia, ib);
    let declared = crate::panels::strip::strip_declared(ModuleId::Develop);
    let mut full: Vec<String> = order.iter().map(|q| q.key()).collect();
    full.extend(app.ui.panel_order.iter().filter(|q| !declared.contains(q)).map(|q| q.key()));
    let _ = app.run("panel.order", json!({"order": full}));
}

/// The joined tool strip of the new look: Edit, the tools in the user's order, then Reset, in cells that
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
    let count = tools.len() + 2;
    let joints = d.joined(strip, &[count]);
    let mac = ui.ctx().os() == egui::os::OperatingSystem::Mac;
    let mut cells: Vec<(String, Icon, bool, bool, String, String, Option<RightPanel>)> = Vec::new();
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
    ));
    for p in tools {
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
        ));
    }
    cells.push((
        "toolsReset".into(),
        Icon::Reset,
        false,
        has_photo,
        crate::i18n::tr("Reset").to_string(),
        super::super::edit::reset_tip(&app.ui.settings.keymap, mac),
        None,
    ));
    let last = cells.len().saturating_sub(1);
    let mut action: Option<String> = None;
    // the chosen cell is drawn last: it lies in front of its neighbours
    let order =
        (0..cells.len()).filter(|i| !cells.get(*i).is_some_and(|c| c.2)).chain((0..cells.len()).filter(|i| cells.get(*i).is_some_and(|c| c.2)));
    for i in order.collect::<Vec<_>>() {
        let (Some(j), Some((id, icon, on, enabled, name, tip, panel))) = (joints.get(i), cells.get(i)) else { continue };
        let resp = ui.interact(j.content, ui.id().with(("tool-strip", id)), if *enabled { egui::Sense::click() } else { egui::Sense::hover() });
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
                (n, _) if n == last => "develop.reset".into(),
                // the tool in use: its drawer closes, back to the panels
                (_, _) => {
                    let cmd = if id == "profileBrowser" { "profiles" } else { id.as_str() };
                    if *on { "panel.edit".into() } else { format!("panel.{cmd}") }
                }
            });
        }
        if panel.is_some() {
            crate::panels::classic::side_menu(app, &resp, crate::panels::strip::strip_declared(ModuleId::Develop));
        }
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
