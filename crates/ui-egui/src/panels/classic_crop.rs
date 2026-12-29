use lcc_catalog::PhotoId;
use serde_json::json;

use super::{aspect_label, aspect_menu, cmd_icon, header, padded};
use crate::LccApp;
use crate::icons::Icon;
use crate::state::RightPanel;
use crate::theme::Tokens;
use crate::widgets::{slider, text_button};

pub(super) fn show(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId) {
    let d = app.session.develop_of(id).unwrap_or_default();
    if crate::look::active(ui.ctx()) {
        return dense_show(app, ui, id, &d);
    }
    header(ui, "Crop & Straighten");
    padded(ui, |ui| {
        let original = app.session.catalog.photo(id).map(|p| {
            let (w, h) = (p.width.max(1) as f64, p.height.max(1) as f64);
            if d.orientation.swaps_axes() { h / w } else { w / h }
        });
        ui.horizontal(|ui| {
            ui.label(crate::i18n::tr("Aspect"));
            let cur = aspect_label(app.crop_tool_aspect(), original, &app.session.crop_aspects.custom);
            let t = Tokens::get(ui.ctx());
            let saved = app.session.crop_aspects.custom.iter().any(|a| a.name == cur);
            let text = if saved { cur.as_str() } else { crate::i18n::tr(&cur) };
            let r = crate::widgets::dropdown(ui, "cropAspect", text, t.font(12.5), t.text);
            if r.clicked() {
                ui.data_mut(|d| d.insert_temp(egui::Id::new(super::ASPECT_EDITING), false));
            }
            egui::Popup::menu(&r).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| aspect_menu(app, ui));
            let locked = app.crop_tool_aspect().is_some();
            let (icon, label) = if locked { (Icon::Link, "Aspect Locked") } else { (Icon::Unlink, "Lock Aspect") };
            if cmd_icon(app, ui, "cropLock", icon, label, None, locked).clicked() {
                app.run_reported(ui.ctx(), "crop.aspect", json!({"aspect": "toggle"}));
            }
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let row_w = 5.0 * 28.0 + 4.0 * 2.0;
            ui.add_space(((ui.available_width() - row_w) / 2.0).max(0.0));
            let row = [
                ("cropRotateLeft", Icon::RotateLeft, "Rotate Left", "photo.rotateLeft", false),
                ("cropRotateRight", Icon::RotateRight, "Rotate Right", "photo.rotateRight", false),
                ("cropFlipH", Icon::FlipH, "Flip Horizontal", "photo.flipHorizontal", d.crop.flip_h),
                ("cropFlipV", Icon::FlipV, "Flip Vertical", "photo.flipVertical", d.crop.flip_v),
                ("cropSwapAspect", Icon::SwapAspect, "Rotate Crop Aspect", "crop.rotateAspect", false),
            ];
            for (wid, icon, label, command, on) in row {
                if cmd_icon(app, ui, wid, icon, label, Some(command), on).clicked() {
                    app.run_reported(ui.ctx(), command, json!({}));
                }
            }
        });
    });
    if let Some(spec) = lcc_develop::controls::find("crop.angle").copied() {
        let out = slider(ui, &spec, d.crop.geometry.angle, true, Some("Angle"));
        super::super::edit::apply_slider_out(app, &spec, out, |app, v| app.run("crop.straighten", json!({"angle": v})));
    }
    padded(ui, |ui| {
        ui.horizontal(|ui| {
            let on = app.ui.tool == "straighten";
            if cmd_icon(app, ui, "straightenTool", Icon::Straighten, "Straighten Tool", None, on)
                .on_hover_text(crate::i18n::tr("Drag along the horizon; double-click for Auto"))
                .clicked()
            {
                app.ui.tool = if on { String::new() } else { "straighten".into() };
            }
            if text_button(ui, "straightenAuto", crate::i18n::tr("Auto"), false).clicked() {
                app.auto_straighten(ui.ctx());
            }
        });
        ui.add_space(4.0);
        let mut c = d.geometry.constrain_crop;
        if ui.checkbox(&mut c, crate::i18n::tr("Constrain to Image")).changed() {
            app.run_reported(ui.ctx(), "develop.merge", json!({"settings": {"geometry": {"constrain_crop": c}}, "label": "Constrain to Image"}));
        }
        extend_controls(app, ui, &d);
    });
    padded(ui, |ui| {
        ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 28.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if text_button(ui, "cropClose", crate::i18n::tr("Close"), false).clicked() {
                app.ui.right = RightPanel::Edit;
                app.ui.tool = String::new();
            }
            if text_button(ui, "cropReset", crate::i18n::tr("Reset"), false).clicked() {
                app.run_reported(ui.ctx(), "crop.reset", json!({}));
            }
        });
    });
    // Transform lives here as well as in the Edit panel (issues #1603, #1684): crop and perspective are one
    // geometry job. It sits under Close and Reset so the crop's own controls stay in view, and Constrain to
    // Image above is Transform's Constrain Crop, so it is not repeated.
    if super::fold_header(app, ui, "cropTransform", "Transform") {
        transform_controls(app, ui, &d, false);
    }
}

fn extend_controls(app: &mut LccApp, ui: &mut egui::Ui, d: &lcc_develop::DevelopSettings) {
    let mut e = d.crop.extend;
    let r = ui.checkbox(&mut e, crate::i18n::tr("Extend Past the Edge"));
    crate::widgets::register(ui.ctx(), "check:cropExtend", r.rect);
    if r.changed() {
        app.run_reported(ui.ctx(), "crop.extend", json!({"on": e}));
    }
    if !d.crop.extend {
        return;
    }
    let t = Tokens::get(ui.ctx());
    if app.session.edge_fill.running() {
        ui.horizontal(|ui| {
            ui.add(egui::Spinner::new().size(12.0));
            ui.label(egui::RichText::new(crate::i18n::tr("Filling edges…")).size(11.0).color(t.text_label));
        });
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        return;
    }
    ui.label(egui::RichText::new(crate::i18n::tr("Fill Edges")).size(11.0).color(t.text_label));
    ui.horizontal_wrapped(|ui| {
        if text_button(ui, "fillEdgesContentAware", crate::i18n::tr("Content-Aware"), false)
            .on_hover_text(crate::i18n::tr("Fill the area past the photo from the photo itself, on this computer"))
            .clicked()
        {
            let filled =
                app.run("crop.fillEdges", json!({"mode": "contentAware"})).map_err(|e| crate::i18n::tr_format!("Fill Edges failed: {e}", e = e));
            app.report_once(ui.ctx(), filled);
        }
        if text_button(ui, "fillEdgesGenerative", crate::i18n::tr("Generative"), false)
            .on_hover_text(crate::i18n::tr("Fill the area past the photo with your generative fill service (Settings → Generative Fill)"))
            .clicked()
        {
            super::super::genfill::fill_edges(app, ui.ctx());
        }
        if d.edge_fill.is_some() && text_button(ui, "fillEdgesClear", crate::i18n::tr("Clear Fill"), false).clicked() {
            app.run_reported(ui.ctx(), "crop.clearFill", json!({}));
        }
    });
}

pub(crate) fn transform_body(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId) {
    let d = app.session.develop_of(id).unwrap_or_default();
    transform_controls(app, ui, &d, true);
}

/// Upright and the Transform sliders, for the Edit panel's Transform section and the Crop & Straighten
/// drawer. `constrain` adds Constrain Crop, which the drawer already shows as Constrain to Image.
fn transform_controls(app: &mut LccApp, ui: &mut egui::Ui, d: &lcc_develop::DevelopSettings, constrain: bool) {
    use super::super::edit::plain_card;
    let look = crate::look::active(ui.ctx());
    crate::video_ui::video_gate(ui, false, |ui| {
        // the new look: Upright, its keys and Constrain Crop in one card, the sliders in another
        if look {
            plain_card(ui, |ui| look_upright(app, ui, d, constrain));
        } else {
            padded(ui, |ui| {
                upright_controls(app, ui, d);
                if constrain {
                    ui.add_space(6.0);
                    let mut c = d.geometry.constrain_crop;
                    if ui.checkbox(&mut c, crate::i18n::tr("Constrain Crop")).changed() {
                        app.run_reported(
                            ui.ctx(),
                            "develop.merge",
                            json!({"settings": {"geometry": {"constrain_crop": c}}, "label": "Constrain Crop"}),
                        );
                    }
                }
            });
        }
        let sliders = |app: &mut LccApp, ui: &mut egui::Ui| {
            for spec in lcc_develop::controls::in_section(lcc_develop::Section::Geometry).filter(|c| c.id != "crop.angle") {
                if !super::super::edit::shown_here(app, ui, spec.id) {
                    continue;
                }
                let v = lcc_develop::controls::get(d, spec.id).unwrap_or(spec.default);
                let out = slider(ui, spec, v, true, None);
                super::super::edit::apply_slider_out(app, spec, out, |app, v| app.run("develop.set", json!({"control": spec.id, "value": v})));
            }
        };
        if look {
            plain_card(ui, |ui| sliders(app, ui));
        } else {
            sliders(app, ui);
        }
    });
}

/// The new look's Upright rows: the six keys, the Update / Guided keys, the guide count and Constrain Crop.
fn look_upright(app: &mut LccApp, ui: &mut egui::Ui, d: &lcc_develop::DevelopSettings, constrain: bool) {
    use super::super::edit::look_rows;
    let look = true;
    {
        use lcc_develop::Upright;
        let modes = [
            ("Off", Upright::Off, "off"),
            ("Auto", Upright::Auto, "auto"),
            ("Guided", Upright::Guided, "guided"),
            ("Level", Upright::Level, "level"),
            ("Vertical", Upright::Vertical, "vertical"),
            ("Full", Upright::Full, "full"),
        ];
        let items: Vec<(&str, &str)> = modes.iter().map(|(l, _, k)| (*l, *k)).collect();
        let active = modes.iter().position(|(_, m, _)| *m == d.geometry.upright);
        let chosen = if look {
            // six keys in a line while each has room for its word, else two lines of three
            let track = crate::look::style_of(ui).cols(ui.available_width()).track_w;
            look_rows::choice_row(ui, "upright", &items, active, Some("Upright"), if track / 6.0 >= 58.0 { 6 } else { 3 })
        } else {
            crate::widgets::row_caption(ui, "upright", "Upright");
            crate::widgets::segmented(ui, "upright", &items, active, 3)
        };
        if let Some(i) = chosen
            && let Some((_, mode, key)) = modes.get(i)
        {
            app.run_reported(ui.ctx(), "geometry.upright", json!({"mode": key, "again": Some(i) == active}));
            app.ui.tool = if *mode == Upright::Guided { "guidedUpright".into() } else { String::new() };
        }
    }
    let guided = d.geometry.upright == lcc_develop::Upright::Guided;
    let update = !guided && d.geometry.upright != lcc_develop::Upright::Off;
    let keys = |app: &mut LccApp, ui: &mut egui::Ui| {
        let button = |ui: &mut egui::Ui, id: &str, label: &str, on: bool| {
            if look { look_rows::key_row(ui, id, crate::i18n::tr(label), on, None) } else { text_button(ui, id, crate::i18n::tr(label), on) }
        };
        if update && button(ui, "uprightUpdate", "Update", false).clicked() {
            let mode = serde_json::to_value(d.geometry.upright).unwrap_or_default();
            app.run_reported(ui.ctx(), "geometry.upright", json!({"mode": mode}));
        }
        if guided {
            let drawing = app.ui.tool == "guidedUpright";
            if button(ui, "uprightDraw", "Draw Guides", drawing).clicked() {
                app.ui.tool = if drawing { String::new() } else { "guidedUpright".into() };
            }
            if !d.geometry.guides.is_empty() && button(ui, "uprightClear", "Clear Guides", false).clicked() {
                app.run_reported(ui.ctx(), "geometry.guides", json!({"guides": []}));
            }
        }
    };
    if look {
        keys(app, ui);
    } else {
        ui.horizontal_wrapped(|ui| keys(app, ui));
    }
    if guided {
        let text = crate::i18n::tr_format!("{} of 4 guides. Drag along lines that should be vertical or horizontal.", d.geometry.guides.len());
        if look {
            look_rows::note(ui, &text);
        } else {
            ui.label(egui::RichText::new(text).size(11.0).color(Tokens::get(ui.ctx()).text_dim));
        }
    }
    if !constrain {
        return;
    }
    if !look {
        ui.add_space(4.0);
    }
    let mut c = d.geometry.constrain_crop;
    let changed = if look {
        look_rows::tick_row(ui, "geometry.constrainCrop", crate::i18n::tr("Constrain Crop"), c).inspect(|on| c = *on).is_some()
    } else {
        ui.checkbox(&mut c, crate::i18n::tr("Constrain Crop")).changed()
    };
    if changed {
        app.run_reported(ui.ctx(), "develop.merge", json!({"settings": {"geometry": {"constrain_crop": c}}, "label": "Constrain Crop"}));
    }
}

pub(crate) fn upright_controls(app: &mut LccApp, ui: &mut egui::Ui, d: &lcc_develop::DevelopSettings) {
    use lcc_develop::Upright;
    let modes = [
        ("Off", Upright::Off, "off"),
        ("Auto", Upright::Auto, "auto"),
        ("Guided", Upright::Guided, "guided"),
        ("Level", Upright::Level, "level"),
        ("Vertical", Upright::Vertical, "vertical"),
        ("Full", Upright::Full, "full"),
    ];
    let mode = d.geometry.upright;
    let guided = mode == Upright::Guided;
    let drawing = app.ui.tool == "guidedUpright";
    let t = Tokens::get(ui.ctx());
    let row_h = 26.0;
    ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), row_h), egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.set_min_height(row_h);
        if cmd_icon(app, ui, "uprightGuidedTool", Icon::GuidedUpright, "Guided Upright", Some("tool.guidedUpright"), drawing).clicked() {
            if drawing {
                app.ui.tool = String::new();
            } else {
                if !guided {
                    let r = app.run_reported(ui.ctx(), "geometry.upright", json!({"mode": "guided"}));
                    super::upright_note(app, ui.ctx(), r.as_ref());
                }
                app.ui.tool = "guidedUpright".into();
            }
        }
        if guided {
            if !d.geometry.guides.is_empty() && text_button(ui, "uprightClear", crate::i18n::tr("Clear Guides"), false).clicked() {
                app.run_reported(ui.ctx(), "geometry.guides", json!({"guides": []}));
            }
        } else if mode != Upright::Off && text_button(ui, "uprightUpdate", crate::i18n::tr("Update"), false).clicked() {
            let key = serde_json::to_value(mode).unwrap_or_default();
            let r = app.run_reported(ui.ctx(), "geometry.upright", json!({"mode": key}));
            super::upright_note(app, ui.ctx(), r.as_ref());
        }
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            let name = modes.iter().find(|(_, m, _)| *m == mode).map_or("Off", |(l, ..)| *l);
            let color = if mode == Upright::Off { t.text_dim } else { t.text };
            let r = ui.add(egui::Label::new(egui::RichText::new(crate::i18n::tr(name)).font(t.semibold(12.0)).color(color)).truncate());
            crate::widgets::register(ui.ctx(), "label:uprightMode".to_string(), r.rect);
        });
    });
    ui.add_space(4.0);
    let items: Vec<(&str, &str)> = modes.iter().map(|(l, _, k)| (*l, *k)).collect();
    let active = modes.iter().position(|(_, m, _)| *m == mode);
    if let Some(i) = crate::widgets::segmented(ui, "upright", &items, active, 3)
        && let Some(&(_, picked, key)) = modes.get(i)
    {
        let r = app.run_reported(ui.ctx(), "geometry.upright", json!({"mode": key, "again": Some(i) == active}));
        super::upright_note(app, ui.ctx(), r.as_ref());
        app.ui.tool = if picked == Upright::Guided { "guidedUpright".into() } else { String::new() };
    }
    if guided {
        ui.add_space(2.0);
        ui.label(
            egui::RichText::new(crate::i18n::tr_format!(
                "{} of 4 guides. Drag along lines that should be vertical or horizontal.",
                d.geometry.guides.len()
            ))
            .size(11.0)
            .color(t.text_dim),
        );
    }
}
/// The crop tool's panel in the new look: a bar with the title, a card with Aspect, the rotate and flip keys,
/// a card with Angle, the straighten key, Auto and Constrain to Image, and Reset and Close at the end.
fn dense_show(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId, d: &lcc_develop::DevelopSettings) {
    use super::super::edit::{look_rows as lr, plain_card};
    use crate::look::{Is, Mark, PLAIN, State, parts};
    let s = crate::look::style_of(ui);
    let g = &s.grid;
    let (bar, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), g.header_h), egui::Sense::hover());
    crate::widgets::register(ui.ctx(), "section:crop", bar);
    crate::look::Draw::of(ui).header(bar, crate::i18n::tr("Crop & Straighten"), true, State::Normal);
    ui.add_space(g.step);
    plain_card(ui, |ui| {
        let original = app.session.catalog.photo(id).map(|p| {
            let (w, h) = (p.width.max(1) as f64, p.height.max(1) as f64);
            if d.orientation.swaps_axes() { h / w } else { w / h }
        });
        let (row, cols, _) = lr::row(ui, g.control_h + g.step);
        crate::look::Draw::of(ui).label(&cols, row.left(), row.top() + g.control_h / 2.0, crate::i18n::tr("Aspect"), s.ink);
        let cur = aspect_label(app.crop_tool_aspect(), original, &app.session.crop_aspects.custom);
        let saved = app.session.crop_aspects.custom.iter().any(|a| a.name == cur);
        let text = if saved { cur.as_str() } else { crate::i18n::tr(&cur) };
        let lock_rect = lr::control(row, &cols, row.top(), cols.track_w - g.control_h, g.control_h, g.control_h);
        let dd = lr::control(row, &cols, row.top(), 0.0, cols.track_w - g.control_h - g.step, g.control_h);
        crate::widgets::register(ui.ctx(), "dropdown:cropAspect", dd);
        let r = parts::dropdown(ui, dd, "cropAspect", text, PLAIN);
        if r.clicked() {
            ui.data_mut(|d| d.insert_temp(egui::Id::new(super::ASPECT_EDITING), false));
        }
        egui::Popup::menu(&r).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| aspect_menu(app, ui));
        let locked = app.crop_tool_aspect().is_some();
        let (icon, label) = if locked { (Icon::Link, "Aspect Locked") } else { (Icon::Unlink, "Lock Aspect") };
        if cmd_key(app, ui, lock_rect, "cropLock", icon, label, None, locked) {
            app.run_reported(ui.ctx(), "crop.aspect", json!({"aspect": "toggle"}));
        }
        // rotate and flip, here as well as in Photo > Rotate & Flip
        let (row, cols, _) = lr::row(ui, g.control_h + g.step);
        let keys = [
            ("cropRotateLeft", Icon::RotateLeft, "Rotate Left", "photo.rotateLeft", false),
            ("cropRotateRight", Icon::RotateRight, "Rotate Right", "photo.rotateRight", false),
            ("cropFlipH", Icon::FlipH, "Flip Horizontal", "photo.flipHorizontal", d.crop.flip_h),
            ("cropFlipV", Icon::FlipV, "Flip Vertical", "photo.flipVertical", d.crop.flip_v),
            ("cropSwapAspect", Icon::SwapAspect, "Rotate Crop Aspect", "crop.rotateAspect", false),
        ];
        for (i, (wid, icon, label, command, on)) in keys.into_iter().enumerate() {
            let r = egui::Rect::from_min_size(
                egui::pos2(row.left() + cols.control_x + i as f32 * (g.control_h + g.step), row.top()),
                egui::vec2(g.control_h, g.control_h),
            );
            if cmd_key(app, ui, r, wid, icon, label, Some(command), on) {
                app.run_reported(ui.ctx(), command, json!({}));
            }
        }
    });
    plain_card(ui, |ui| {
        if let Some(spec) = lcc_develop::controls::find("crop.angle").copied() {
            let out = slider(ui, &spec, d.crop.geometry.angle, true, Some("Angle"));
            super::super::edit::apply_slider_out(app, &spec, out, |app, v| app.run("crop.straighten", json!({"angle": v})));
        }
        let (row, cols, _) = lr::row(ui, g.control_h + g.step);
        let on = app.ui.tool == "straighten";
        let tool = lr::control(row, &cols, row.top(), 0.0, g.control_h, g.control_h);
        if cmd_key(app, ui, tool, "straightenTool", Icon::Straighten, "Straighten Tool", None, on) {
            app.ui.tool = if on { String::new() } else { "straighten".into() };
        }
        let auto_w = crate::look::Draw::of(ui).key_w(crate::i18n::tr("Auto"));
        let auto = lr::control(row, &cols, row.top(), g.control_h + g.step, auto_w, g.control_h);
        crate::widgets::register(ui.ctx(), "button:straightenAuto", auto);
        if parts::key(ui, auto, "straightenAuto", Mark::Text(crate::i18n::tr("Auto")), PLAIN).clicked() {
            app.auto_straighten(ui.ctx());
        }
        if let Some(c) = lr::tick_row(ui, "geometry.constrainToImage", crate::i18n::tr("Constrain to Image"), d.geometry.constrain_crop) {
            app.run_reported(ui.ctx(), "develop.merge", json!({"settings": {"geometry": {"constrain_crop": c}}, "label": "Constrain to Image"}));
        }
    });
    // Reset and Close at the track's right end
    let (row, cols, _) = lr::row(ui, g.control_h + g.step);
    let dw = crate::look::Draw::of(ui);
    // the two keys of one width, as wide as the longer word needs (never narrower than the other keys' 52 px)
    let close_w = dw.key_w(crate::i18n::tr("Close")).max(dw.key_w(crate::i18n::tr("Reset"))).max(52.0);
    let reset_w = close_w;
    let end = row.left() + cols.control_x + cols.track_w;
    let close = egui::Rect::from_min_size(egui::pos2(end - close_w, row.top()), egui::vec2(close_w, g.control_h));
    let reset = egui::Rect::from_min_size(egui::pos2(close.left() - g.step - reset_w, row.top()), egui::vec2(reset_w, g.control_h));
    for (r, wid, label) in [(close, "cropClose", "Close"), (reset, "cropReset", "Reset")] {
        crate::widgets::register(ui.ctx(), format!("button:{wid}"), r);
        if parts::key(ui, r, wid, Mark::Text(crate::i18n::tr(label)), Is { selected: false, enabled: true }).clicked() {
            if wid == "cropClose" {
                app.ui.right = RightPanel::Edit;
                app.ui.tool = String::new();
            } else {
                app.run_reported(ui.ctx(), "crop.reset", json!({}));
            }
        }
    }
}

/// A square icon key of the crop panel in the new look, registered as `cmd_icon` does (`button:` and `icon:`);
/// its hover text is the label with the command's shortcut. True when pressed.
#[allow(clippy::too_many_arguments)]
fn cmd_key(app: &LccApp, ui: &mut egui::Ui, rect: egui::Rect, id: &str, icon: Icon, label: &str, command: Option<&str>, on: bool) -> bool {
    let sc = command.and_then(|c| crate::shortcuts::shortcut_of(&app.ui.settings.keymap, c));
    let tip = crate::widgets::command_tooltip(ui, label, sc);
    crate::widgets::register(ui.ctx(), format!("button:{id}"), rect);
    crate::widgets::register(ui.ctx(), format!("icon:{id}"), rect);
    let is = crate::look::Is { selected: on, enabled: ui.is_enabled() };
    crate::look::parts::key(ui, rect, id, crate::look::Mark::Icon(icon, crate::i18n::tr(label)), is).on_hover_text(tip).clicked()
}
