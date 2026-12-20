//! The new look's Masks panel pieces (kinds, the action row, the overlay card, the brush pair) and the marks masks
//! and Remove spots leave on the photo. Everything here only runs when the look is on; the commands and state it
//! reads and writes are the same as Classic's and Modern's, which keep their own drawing.

use egui::{Color32, Painter, Pos2, Rect, Sense, Stroke, Ui, pos2, vec2};
use lcc_develop::{ControlSpec, Mask, Section, Track};
use serde_json::json;

use super::look_rows::{self, Lay};
use super::masking::{self, MaskKind};
use crate::LccApp;
use crate::icons::Icon;
use crate::look::{self, Draw, Is, Mark, PLAIN, parts};
use crate::widgets::{register, slider};

/// Create New Mask: the kinds of mask in three columns, the icon beside the name.
pub(super) fn kinds(app: &mut LccApp, ui: &mut Ui, lay: Lay) {
    let g = lay.s.grid;
    let kinds: Vec<&MaskKind> = masking::offered().collect();
    let n = kinds.len();
    let rows = n.div_ceil(3);
    let row = lay.row(ui, rows as f32 * g.control_h + g.step);
    let area = lay.whole(row);
    let area = Rect::from_min_size(area.min, vec2(area.width(), rows as f32 * g.control_h));
    let counts: Vec<usize> = (0..rows).map(|r| (n - r * 3).min(3)).collect();
    let d = Draw::of(ui);
    let cells = d.joined(area, &counts);
    let active: Vec<bool> = kinds.iter().map(|k| masking::kind_active(app, k.id)).collect();
    let chosen = active.iter().position(|a| *a);
    let order = (0..cells.len()).filter(|i| Some(*i) != chosen).chain(chosen);
    for i in order {
        let (Some(cell), Some(&&MaskKind { id: kind, tile: label, .. })) = (cells.get(i), kinds.get(i)) else { continue };
        let on = active.get(i).copied().unwrap_or(false);
        let label = crate::i18n::tr(label);
        let resp = ui.interact(cell.content, ui.id().with(("maskKind", kind)), Sense::click());
        crate::widgets::announce_selected(&resp, label.to_string(), on);
        register(ui.ctx(), format!("maskNew:{kind}"), cell.content);
        register(ui.ctx(), format!("maskNewLabel:{kind}"), cell.content.shrink2(vec2(g.pad, 0.0)));
        d.joint(cell, Mark::Both(masking::kind_icon(kind), label), parts::state_of(&resp, Is { selected: on, enabled: true }));
        if resp.clicked() {
            masking::click_kind(app, ui.ctx(), kind, on);
        }
    }
}

/// The key that opens the list of kinds for a mask of its own.
fn new_menu(app: &mut LccApp, ui: &mut Ui) {
    for MaskKind { id: kind, tile: label, .. } in masking::offered().copied() {
        let r = ui.button(crate::i18n::tr(label));
        register(ui.ctx(), format!("maskNewMenu:{kind}"), r.rect);
        if r.clicked() {
            masking::click_kind(app, ui.ctx(), kind, false);
            ui.close();
        }
    }
}

/// New, then Add, Subtract, Intersect and Invert, on the row under the masks. They act on the chosen mask.
pub(super) fn action_row(app: &mut LccApp, ui: &mut Ui, lay: Lay, m: Option<&Mask>) {
    let g = lay.s.grid;
    ui.add_space(g.pad / 2.0);
    let line = lay.line(ui);
    let new = Rect::from_min_size(pos2(line.left() + lay.cols.margin, line.top()), vec2(lay.cols.label_w, g.control_h));
    let resp = lay
        .key(ui, new, "maskNew", Mark::Both(Icon::Plus, crate::i18n::tr("New")), PLAIN)
        .on_hover_text(crate::i18n::tr("Make a new mask: choose its kind"));
    egui::Popup::menu(&resp).show(|ui| new_menu(app, ui));
    let ctl = lay.control(line);
    let have = m.is_some();
    let invert = m.is_some_and(|m| m.invert);
    let marks = [
        Mark::Both(Icon::MaskAdd, crate::i18n::tr("Add")),
        Mark::Both(Icon::MaskSubtract, crate::i18n::tr("Subtract")),
        Mark::Both(Icon::MaskIntersect, crate::i18n::tr("Intersect")),
        Mark::Both(Icon::MaskInvert, crate::i18n::tr("Invert")),
    ];
    let ids = ["maskAddComp", "maskSubComp", "maskIntComp", "maskInvert"];
    let resps = lay.keys(ui, ctl, &[&marks], &ids, invert.then_some(3), &|_| have);
    for (i, resp) in resps.iter().enumerate() {
        if let Some(id) = ids.get(i) {
            register(ui.ctx(), format!("icon:{id}"), resp.rect);
        }
        match i {
            0 => {
                egui::Popup::menu(resp).show(|ui| masking::component_menu(app, ui, "add"));
            }
            1 => {
                egui::Popup::menu(resp).show(|ui| masking::component_menu(app, ui, "subtract"));
            }
            2 => {
                egui::Popup::menu(resp).show(|ui| masking::component_menu(app, ui, "intersect"));
            }
            _ => {
                if resp.clicked() {
                    let _ = app.run("mask.invert", json!({}));
                }
            }
        }
    }
}

/// Refine Edges and Feather of the chosen mask.
pub(super) fn refine_card(app: &mut LccApp, ui: &mut Ui, m: &Mask) {
    look_rows::card(ui, None, |ui| {
        let refine = ControlSpec {
            id: "refine",
            label: "Refine Edges",
            section: Section::Light,
            min: 0.0,
            max: 100.0,
            default: 0.0,
            step: 1.0,
            decimals: 0,
            track: Track::Plain,
            shade: lcc_develop::Shade::Plain,
        };
        let out = slider(ui, &refine, m.refine, true, None);
        super::edit::apply_slider_out(app, &refine, out, |app, v| app.run("mask.refine", json!({"value": v})));
        let feather = ControlSpec { id: "maskFeather", label: "Feather", ..refine };
        let out = slider(ui, &feather, m.feather, true, None);
        super::edit::apply_slider_out(app, &feather, out, |app, v| app.run("mask.feather", json!({"value": v})));
    });
    look_rows::between(ui);
}

/// Show Overlay with its colour, all-overlays and options keys; then Effect and Amount of the chosen mask.
pub(super) fn overlay_card(app: &mut LccApp, ui: &mut Ui, lay: Lay, shown: Option<(usize, &Mask)>) {
    let g = lay.s.grid;
    look_rows::card(ui, None, |ui| {
        let line = lay.line(ui);
        let ctl = lay.control(line);
        let mut on = app.ui.mask_overlay;
        // from the margin when the control column has no room for the name beside the three keys
        let room = lay.cols.track_w - 3.0 * g.form_row - g.tick - g.pad;
        let from = if look::Draw::of(ui).wide(crate::i18n::tr("Show Overlay")) <= room { ctl.left() } else { line.left() + lay.cols.margin };
        let r = lay.tick(ui, line, from, "maskOverlay", crate::i18n::tr("Show Overlay"), &mut on);
        register(ui.ctx(), "maskOverlay", r.rect);
        register(ui.ctx(), "icon:maskOverlayOn", r.rect);
        if r.clicked() {
            let _ = app.run("view.maskOverlay", json!({"show": on}));
        }
        let w = 3.0 * g.form_row;
        let keys = Rect::from_min_size(pos2(ctl.left() + lay.cols.track_w - w, line.top()), vec2(w, g.control_h));
        let [cr, cg, cb] = app.ui.mask_overlay_color;
        let all = app.ui.mask_overlay_all;
        let all_mac = ui.ctx().os() == egui::os::OperatingSystem::Mac;
        let all_base = crate::i18n::tr("Show all overlays");
        let all_tip = match crate::shortcuts::shortcut_of(&app.ui.settings.keymap, "view.maskOverlayAll") {
            Some(sc) => format!("{all_base} ({})", crate::menubar::shortcut_text(sc, all_mac)),
            None => all_base.to_string(),
        };
        let marks = [
            Mark::Chip(Color32::from_rgb(cr, cg, cb), crate::i18n::tr("Overlay Color and Opacity")),
            Mark::Icon(Icon::Stack, &all_tip),
            Mark::Icon(Icon::More, crate::i18n::tr("Mask Overlay Options")),
        ];
        let ids = ["maskOverlayColor", "maskOverlayAll", "maskOverlayMenu"];
        let resps = lay.keys(ui, keys, &[&marks], &ids, all.then_some(1), &|_| true);
        for (i, resp) in resps.iter().enumerate() {
            match i {
                0 => {
                    register(ui.ctx(), "maskOverlayColor", resp.rect);
                    egui::Popup::menu(resp).show(|ui| masking::color_overlay_popup(app, ui));
                }
                1 => {
                    register(ui.ctx(), "icon:maskOverlayAll", resp.rect);
                    if resp.clicked() {
                        let _ = app.run("view.maskOverlayAll", json!({}));
                    }
                }
                _ => {
                    register(ui.ctx(), "maskOverlayMode", resp.rect);
                    egui::Popup::menu(resp).show(|ui| masking::overlay_menu(app, ui));
                }
            }
        }
        if let Some((index, m)) = shown {
            super::mask_effects::effect_row(app, ui, m, true);
            masking::amount_slider(app, ui, index, m);
        }
    });
    look_rows::between(ui);
}

/// The brush: Paint and Erase side by side, each with its own Size, Feather, Flow and Auto Mask; Density and Pen
/// Pressure below. Painting and erasing keep the values they always had; the one in use has the light key.
pub(super) fn brush_pair(app: &mut LccApp, ui: &mut Ui, lay: Lay, erasing: bool) {
    let g = lay.s.grid;
    let painter = ui.painter().clone();
    let d = Draw::new(&painter, lay.s);
    let bar = lay.row(ui, g.header_h);
    let state = if ui.rect_contains_pointer(bar) { look::State::Hover } else { look::State::Normal };
    d.header(bar, crate::i18n::tr("Brush"), true, state);
    let done = Rect::from_min_size(
        pos2(bar.right() - lay.cols.margin - lay.cols.label_w, bar.top() + g.seam + (g.header_h - g.seam - g.control_h) / 2.0),
        vec2(lay.cols.label_w, g.control_h),
    );
    if lay.key(ui, done, "brushDone", Mark::Text(crate::i18n::tr("Done")), PLAIN).clicked() {
        masking::disarm(app);
    }
    ui.add_space(g.step);

    let width = ui.available_width();
    let half = ((width + g.step) / 2.0).floor();
    let top = ui.cursor().top();
    let left = ui.cursor().left();
    let mut bottom = top;
    for side in [false, true] {
        let from = if side { left + width - half } else { left };
        let mut child =
            ui.new_child(egui::UiBuilder::new().id_salt(("brushHalf", side)).max_rect(Rect::from_min_size(pos2(from, top), vec2(half, 1000.0))));
        brush_half(app, &mut child, side, erasing);
        bottom = bottom.max(child.min_rect().bottom());
    }
    ui.allocate_rect(Rect::from_min_max(pos2(left, top), pos2(left + width, bottom)), Sense::hover());

    // what serves both
    look_rows::card(ui, None, |ui| {
        let set = app.ui.brush_set(erasing);
        let spec = ControlSpec {
            id: "ui.brushDensity",
            label: "Density",
            section: Section::Light,
            min: 0.0,
            max: 100.0,
            default: 0.0,
            step: 1.0,
            decimals: 0,
            track: Track::Plain,
            shade: lcc_develop::Shade::Plain,
        };
        let out = slider(ui, &spec, f64::from(set.density), true, None);
        if let Some(v) = out.value {
            app.ui.set_brush_set(erasing, crate::state::BrushPreset { density: v as f32, ..set });
        }
        if set.auto_mask {
            masking::auto_range_slider(app, ui);
        }
        let line = lay.line(ui);
        let mut pressure = app.ui.brush_pressure;
        let r = lay.tick(ui, line, line.left() + lay.cols.control_x, "brushPressure", crate::i18n::tr("Pen Pressure"), &mut pressure);
        let r = r.on_hover_text(crate::i18n::tr("A pen's pressure sets the size and flow of the brush"));
        if r.clicked() {
            app.ui.brush_pressure = pressure;
        }
    });
}

/// One half of the brush pair: the key that picks it, its Size, Feather and Flow, and its Auto Mask.
fn brush_half(app: &mut LccApp, ui: &mut Ui, side_erase: bool, erasing: bool) {
    let in_use = side_erase == erasing;
    let s = look::style_of(ui);
    let g = s.grid;
    // the names of this narrower card are shorter
    let label_w = 44.0_f32.min(s.grid.label_w);
    crate::widgets::begin_label_width(ui.ctx(), label_w);
    let cols = s.cols_with(ui.available_width(), label_w);
    let lay = Lay { s, cols };
    look_rows::card(ui, None, |ui| {
        let line = lay.line(ui);
        let ctl = lay.control(line);
        let (name, icon, id) = if side_erase { ("Erase", Icon::Eraser, "brushErase") } else { ("Paint", Icon::Brush, "brushAdd") };
        // the key takes the half's width; Paint leaves the A / B keys their place at the right
        let whole = lay.whole(line);
        let slots_w = if in_use && !side_erase { g.number_w + g.step } else { 0.0 };
        let key = Rect::from_min_size(whole.min, vec2(whole.width() - slots_w, g.control_h));
        let r = lay.key(ui, key, id, Mark::Both(icon, crate::i18n::tr(name)), Is { selected: in_use, enabled: true });
        if r.clicked() {
            app.ui.brush_erase = side_erase;
        }
        if in_use && !side_erase {
            // Lightroom's brush A / B: two presets, each with its own size, feather, flow, density
            let slots = Rect::from_min_size(pos2(ctl.right() - g.number_w, ctl.top()), vec2(g.number_w, g.control_h));
            let marks = [Mark::Text("A"), Mark::Text("B")];
            let resps = lay.keys(ui, slots, &[&marks], &["brushA", "brushB"], Some(usize::from(app.ui.brush_slot.min(1))), &|_| true);
            for (slot, r) in resps.iter().enumerate() {
                if r.clicked() && usize::from(app.ui.brush_slot) != slot {
                    let _ = app.run("brush.preset", json!({"slot": if slot == 0 { "a" } else { "b" }}));
                }
            }
        }
        let set = app.ui.brush_set(side_erase);
        let rows: [(&str, &str, f64, f64, f64); 3] = [
            (
                if in_use {
                    "ui.brushSize"
                } else if side_erase {
                    "ui.brushSizeErase"
                } else {
                    "ui.brushSizePaint"
                },
                "Size",
                1.0,
                100.0,
                f64::from(set.size),
            ),
            (
                if in_use {
                    "ui.brushFeather"
                } else if side_erase {
                    "ui.brushFeatherErase"
                } else {
                    "ui.brushFeatherPaint"
                },
                "Feather",
                0.0,
                100.0,
                f64::from(set.feather),
            ),
            (
                if in_use {
                    "ui.brushFlow"
                } else if side_erase {
                    "ui.brushFlowErase"
                } else {
                    "ui.brushFlowPaint"
                },
                "Flow",
                1.0,
                100.0,
                f64::from(set.flow),
            ),
        ];
        for (n, (id, label, min, max, v)) in rows.into_iter().enumerate() {
            let spec = ControlSpec {
                id,
                label,
                section: Section::Light,
                min,
                max,
                default: min,
                step: 1.0,
                decimals: 0,
                track: Track::Plain,
                shade: lcc_develop::Shade::Plain,
            };
            let out = slider(ui, &spec, v, true, None);
            if let Some(v) = out.value {
                let mut s = app.ui.brush_set(side_erase);
                let v = v as f32;
                match n {
                    0 => s.size = v,
                    1 => s.feather = v,
                    _ => s.flow = v,
                }
                app.ui.set_brush_set(side_erase, s);
            }
        }
        // painting and erasing each keep their own
        let line = lay.line(ui);
        let mut auto = set.auto_mask;
        let r = lay.tick(
            ui,
            line,
            line.left() + lay.cols.control_x,
            // the one in use keeps the id it always had; the other side's has its name
            if in_use {
                "brushAutoMask"
            } else if side_erase {
                "brushAutoMaskErase"
            } else {
                "brushAutoMaskPaint"
            },
            crate::i18n::tr("Auto Mask"),
            &mut auto,
        );
        let r = r.on_hover_text(crate::i18n::tr("Paint only areas like the one under the brush"));
        if r.clicked() {
            let s = app.ui.brush_set(side_erase);
            app.ui.set_brush_set(side_erase, crate::state::BrushPreset { auto_mask: auto, ..s });
        }
    });
    crate::widgets::end_label_width(ui.ctx());
}

// ---------------------------------------------------------------------------------------------------
// On the photo
// ---------------------------------------------------------------------------------------------------

/// The light of a line over the photo, and the dark that edges it.
const GUIDE: Color32 = Color32::WHITE;
const GUIDE_SHADE: Color32 = Color32::from_black_alpha(0x90);

fn snap(p: &Painter, v: f32) -> f32 {
    let ppp = p.pixels_per_point();
    (v * ppp).round() / ppp
}

/// A thin crisp line that reads on any photo: light, with a dark line on either side. `alpha` dims the lines of a
/// mask that is not selected.
pub(crate) fn guide(p: &Painter, points: &[Pos2], dashed: bool, alpha: f32) {
    let (light, dark) = (GUIDE.gamma_multiply(alpha), GUIDE_SHADE.gamma_multiply(alpha));
    if dashed {
        p.extend(egui::Shape::dashed_line(points, Stroke::new(3.0, dark), 8.0, 8.0));
        p.extend(egui::Shape::dashed_line(points, Stroke::new(1.0, light), 8.0, 8.0));
    } else {
        p.add(egui::Shape::line(points.to_vec(), Stroke::new(3.0, dark)));
        p.add(egui::Shape::line(points.to_vec(), Stroke::new(1.0, light)));
    }
}

/// A square handle: a light block with a dark edge.
pub(crate) fn handle(p: &Painter, at: Pos2) {
    let s = look::style_ctx(p.ctx());
    let side = s.grid.handle;
    let r = Rect::from_min_size(pos2(snap(p, at.x - side / 2.0), snap(p, at.y - side / 2.0)), vec2(side, side));
    p.add(look::paint::block(p, r.expand(s.grid.line), GUIDE_SHADE));
    p.add(look::paint::block(p, r, GUIDE));
}

/// A mask's or a spot's pin: a small round key with the kind's icon, filled blue while it is selected.
pub(crate) fn pin(p: &Painter, at: Pos2, icon: Icon, selected: bool, hovered: bool, tint: Option<Color32>) {
    let s = look::style_ctx(p.ctx());
    let g = s.grid;
    let side = g.pin;
    let r = Rect::from_min_size(pos2(snap(p, at.x - side / 2.0), snap(p, at.y - side / 2.0)), vec2(side, side));
    let round = egui::CornerRadius::same((side / 2.0) as u8);
    let fill = match (tint, selected, hovered) {
        (_, true, _) => s.accent,
        (Some(t), _, _) => t,
        (_, _, true) => s.row[2],
        _ => s.panel,
    };
    p.add(look::paint::plate(p, r.expand(g.line), round, GUIDE_SHADE, GUIDE_SHADE));
    p.add(look::paint::plate(p, r, round, GUIDE, GUIDE));
    p.add(look::paint::plate(p, r.shrink(g.line), round, fill, fill));
    crate::icons::paint(p, Rect::from_center_size(r.center(), vec2(g.tick, g.tick)), icon, Color32::WHITE);
}

/// The name of a pin, in a small tag by it.
pub(crate) fn name_tag(p: &Painter, at: Pos2, name: &str) {
    let s = look::style_ctx(p.ctx());
    Draw::new(p, s).tip(pos2(at.x + s.grid.pin, at.y + s.grid.pad / 2.0).floor(), name, "");
}
