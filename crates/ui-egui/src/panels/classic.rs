//! Classic panel columns: a module side drawn as a stack of collapsible panels (Library's
//! Navigator / Catalog / Folders / Collections on the left; Quick Develop / Keywording / Keyword
//! List / Metadata on the right). Each panel has a header that folds it; Solo Mode (`panel.solo`)
//! keeps one open per side; the header's context menu shows or hides panels (`panel.show`), and
//! the order is the user's (`panel.order`). Open/closed state is remembered in `ui.json`.

use egui::{Align2, Color32, Rect, Sense, Stroke, pos2, vec2};
use serde_json::json;

use crate::LccApp;
use crate::look;
use crate::module::PanelId;
use crate::theme::Tokens;
use crate::widgets::register;

fn state_key(p: PanelId) -> String {
    format!("panel:{}", p.key())
}

/// Whether a Classic panel is unfolded.
pub fn is_open(app: &LccApp, p: PanelId) -> bool {
    is_open_with_key(app, &state_key(p))
}

/// Whether the panel folded under `key` is unfolded: a panel drawn in more than one place (the
/// presets, in the left column and in their own column) keeps a state per place.
pub fn is_open_with_key(app: &LccApp, key: &str) -> bool {
    match edit_section(key) {
        // an Edit section's panel: folded unless it is one that starts open (`UiState::section_open`)
        Some(id) => app.ui.section_open(id),
        None => !app.ui.sidebar_section_collapsed(key),
    }
}

/// The Edit section whose panel folds under `key`, if it is one.
fn edit_section(key: &str) -> Option<&str> {
    key.strip_prefix("panel:").filter(|id| PanelId::parse(id).is_some_and(PanelId::is_edit_section))
}

/// Fold or unfold a Classic panel; in Solo Mode, unfolding one folds the others on its side.
pub fn set_open(app: &mut LccApp, p: PanelId, open: bool) {
    set_open_with_key(app, p, &state_key(p), open);
}

/// [`set_open`] for a panel with a state of its own (`key`): the side's other panels are still the
/// ones Solo Mode folds.
pub fn set_open_with_key(app: &mut LccApp, p: PanelId, key: &str, open: bool) {
    if open == is_open_with_key(app, key) {
        return;
    }
    if let Some(id) = edit_section(key) {
        // Solo Mode folds the other sections in there
        app.ui.set_section_open(id, open);
        return;
    }
    if open && app.ui.single_panel {
        let m = crate::module::get(app.ui.module);
        let side: &[PanelId] = if m.left_panels().contains(&p) { m.left_panels() } else { m.right_panels() };
        for other in side.iter().filter(|o| **o != p) {
            if is_open(app, *other) {
                app.ui.toggle_sidebar_section(&state_key(*other));
            }
        }
    }
    app.ui.toggle_sidebar_section(key);
}

pub fn toggle(app: &mut LccApp, p: PanelId) {
    let open = is_open(app, p);
    set_open(app, p, !open);
}

/// The panels of one side, in the user's order, without hidden ones.
pub fn ordered(app: &LccApp, declared: &[PanelId]) -> Vec<PanelId> {
    let mut out = ordered_all(app, declared);
    out.retain(|p| !app.ui.hidden_panels.contains(p));
    out
}

/// The panels of one side in the user's order, hidden ones included.
pub fn ordered_all(app: &LccApp, declared: &[PanelId]) -> Vec<PanelId> {
    crate::module::arrange(&app.ui.panel_order, declared)
}

/// The panel's title. (The new modules' titles go through `tr` here, which is what the i18n scan reads; the callers
/// translate again, which leaves a translated title as it is.)
pub fn title(p: PanelId) -> &'static str {
    match p {
        PanelId::Navigator => "Navigator",
        PanelId::Catalog => "Catalog",
        PanelId::Dates => "By Date",
        PanelId::Folders => "Folders",
        PanelId::Collections => "Collections",
        PanelId::Publish => "Publish Services",
        PanelId::Local => "Favorites",
        PanelId::Histogram => "Histogram",
        PanelId::QuickDevelop => "Quick Develop",
        PanelId::Keywording => "Keywording",
        PanelId::KeywordList => "Keyword List",
        PanelId::Metadata => "Metadata",
        PanelId::Sources => "My Photos",
        PanelId::Presets => "Presets",
        PanelId::Edit => "Edit",
        PanelId::Crop => "Crop",
        PanelId::Remove => "Remove",
        PanelId::Masking => "Masking",
        PanelId::RedEye => "Red Eye",
        PanelId::Versions => "Versions",
        PanelId::History => "History",
        PanelId::Activity => "Activity",
        PanelId::Keywords => "Keywords",
        PanelId::Info => "Info",
        PanelId::Profiles => "Browse Profiles",
        PanelId::Reset => "Reset",
        PanelId::WebTemplates => crate::i18n::tr("Template Browser"),
        PanelId::WebSite => crate::i18n::tr("Site Info"),
        PanelId::WebPalette => crate::i18n::tr("Color Palette"),
        PanelId::WebAppearance => crate::i18n::tr("Appearance"),
        PanelId::WebImageInfo => crate::i18n::tr("Image Info"),
        PanelId::WebOutput => crate::i18n::tr("Output Settings"),
        PanelId::WebUpload => crate::i18n::tr("Upload Settings"),
        PanelId::WebShare => crate::i18n::tr("Share via Immich"),
        PanelId::WebGalleries => crate::i18n::tr("Saved Galleries"),
        PanelId::PrintTemplates => crate::i18n::tr("Template Browser"),
        PanelId::PrintSaved => crate::i18n::tr("Saved Prints"),
        PanelId::PrintGuides => crate::i18n::tr("Guides"),
        PanelId::PrintStyle => crate::i18n::tr("Layout Style"),
        PanelId::PrintImage => crate::i18n::tr("Image Settings"),
        PanelId::PrintLayout => crate::i18n::tr("Layout"),
        PanelId::PrintCells => crate::i18n::tr("Cells"),
        PanelId::PrintMargins => crate::i18n::tr("Margins"),
        PanelId::PrintPage => crate::i18n::tr("Page"),
        PanelId::PrintJob => crate::i18n::tr("Print Job"),
        PanelId::SlideTemplates => crate::i18n::tr("Template Browser"),
        PanelId::SlideSaved => crate::i18n::tr("Saved Slideshows"),
        PanelId::SlideOptions => crate::i18n::tr("Options"),
        PanelId::SlideLayout => crate::i18n::tr("Layout"),
        PanelId::SlideOverlays => crate::i18n::tr("Overlays"),
        PanelId::SlideBackdrop => crate::i18n::tr("Backdrop"),
        PanelId::SlideTitles => crate::i18n::tr("Titles"),
        PanelId::SlidePlayback => crate::i18n::tr("Playback"),
        PanelId::SlideMusic => crate::i18n::tr("Music"),
        PanelId::BookTemplates => crate::i18n::tr("Page Templates"),
        PanelId::BookSaved => crate::i18n::tr("Saved Books"),
        PanelId::BookSettings => crate::i18n::tr("Book Settings"),
        PanelId::BookAuto => crate::i18n::tr("Auto Layout"),
        PanelId::BookPage => crate::i18n::tr("Page"),
        PanelId::BookGuides => crate::i18n::tr("Guides"),
        PanelId::BookCell => crate::i18n::tr("Cell"),
        PanelId::BookText => crate::i18n::tr("Text"),
        PanelId::BookType => crate::i18n::tr("Type"),
        PanelId::BookBackground => crate::i18n::tr("Background"),
        PanelId::MapStyle => crate::i18n::tr("Map Style"),
        PanelId::MapMetadata => crate::i18n::tr("Metadata"),
        PanelId::MapLocations => crate::i18n::tr("Saved Locations"),
        PanelId::MapTrack => crate::i18n::tr("Tracklog"),
        PanelId::MapGeocode => crate::i18n::tr("Reverse Geocoding"),
        PanelId::MapResults => crate::i18n::tr("Search Results"),
        PanelId::Custom
        | PanelId::Light
        | PanelId::Primaries
        | PanelId::Hsl
        | PanelId::Levels
        | PanelId::ToneEq
        | PanelId::Curve
        | PanelId::Mixer
        | PanelId::Grading
        | PanelId::Detail
        | PanelId::Retouch
        | PanelId::Optics
        | PanelId::LensBlur
        | PanelId::Geometry
        | PanelId::Effects
        | PanelId::Calibration
        | PanelId::PluginFilters => super::edit::section_title(p),
    }
}

/// A Classic panel header: a disclosure triangle and the title, the full width; a click folds the
/// panel, the context menu lists the side's panels (show/hide) and Solo Mode. Returns the header
/// rect and whether the panel is open. `widget id`: `classicPanel:<key>`.
pub fn header(app: &mut LccApp, ui: &mut egui::Ui, p: PanelId, side: &[PanelId]) -> (Rect, bool) {
    let key = state_key(p);
    header_inset(app, ui, p, side, &key, 0.0)
}

/// [`header`] for a panel that folds under a state of its own (`key`): the presets in the left
/// column fold there without touching the same panel in its own column (see `PanelId::Presets`).
/// `right_inset` points at the bar's right end are kept for what the panel draws there (the presets
/// put their Create and More buttons at the edge, as the sections of upstream's sidebar do with
/// their own), so the disclosure triangle does not land on them.
pub fn header_inset(app: &mut LccApp, ui: &mut egui::Ui, p: PanelId, side: &[PanelId], key: &str, right_inset: f32) -> (Rect, bool) {
    let t = Tokens::get(ui.ctx());
    let dense = crate::look::dense(ui);
    let height = dense.map_or(28.0, |s| s.grid.header_h);
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click_and_drag());
    register(ui.ctx(), format!("classicPanel:{}", p.key()), r);
    if resp.clicked() {
        let open = is_open_with_key(app, key);
        set_open_with_key(app, p, key, !open);
    }
    drag_to_reorder(app, ui, p, side, r, &resp);
    let open = is_open_with_key(app, key);
    let name = crate::i18n::tr(title(p));
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::CollapsingHeader, true, open, name));
    if dense.is_some() {
        // the new look's one header: the seam, a raised bar, the chevron at the left, the title; what a
        // panel keeps at the right (its keys) is drawn by the panel over the bar
        let state = crate::look::parts::state_of(&resp, crate::look::PLAIN);
        let placed = crate::look::Draw::of(ui).header(r, name, open, state);
        let resp = if placed.elided { resp.on_hover_text(name) } else { resp };
        side_menu(app, &resp, side);
        return (r, open);
    }
    let painter = ui.painter();
    painter.line_segment([pos2(r.left(), r.top()), pos2(r.right(), r.top())], Stroke::new(1.0, t.divider));
    let col = if resp.hovered() { t.text } else { t.text_dim };
    // at the visible edge when the column scrolls sideways
    let right = ui.clip_rect().right().min(r.right()) - right_inset;
    triangle(painter, pos2(right - 16.0, r.center().y), open, col);
    painter.text(pos2(r.left() + 14.0, r.center().y), Align2::LEFT_CENTER, name, t.semibold(12.5), t.text);
    side_menu(app, &resp, side);
    (r, open)
}

/// Where a panel's keys at the end of its header go, and how big each is. In the new look: the kit's
/// keys (`control_h` square) from the right margin, centred under the header's seam, with a step between
/// them; `right` is the visible edge. Classic keeps the `classic` rectangle and its own key sizes (`None`).
pub fn key_area(ui: &egui::Ui, header: Rect, right: f32, keys: usize, classic: Rect) -> (Rect, Option<f32>) {
    let Some(s) = crate::look::dense(ui) else { return (classic, None) };
    let g = &s.grid;
    let w = keys as f32 * g.control_h + keys.saturating_sub(1) as f32 * g.step;
    let y = header.top() + g.seam + (g.header_h - g.seam - g.control_h) / 2.0;
    (Rect::from_min_size(pos2(right.min(header.right()) - g.margin - w, y), vec2(w, g.control_h)), Some(g.control_h))
}

/// The layout a panel's keys are added in (right to left; the new look spaces them by a step).
pub fn key_layout(ui: &mut egui::Ui, area: Rect) -> egui::Ui {
    let mut keys = ui.new_child(egui::UiBuilder::new().max_rect(area).layout(egui::Layout::right_to_left(egui::Align::Center)));
    if let Some(s) = crate::look::dense(ui) {
        keys.spacing_mut().item_spacing.x = s.grid.step;
    }
    keys
}

/// Where each header of a side was drawn, and in which pass (for dropping a dragged header).
fn rect_id(p: PanelId) -> egui::Id {
    egui::Id::new(("classic-header-rect", p.key()))
}

/// Drag a header up or down its side to move the panel: an insertion line shows where it lands;
/// on release the side's new order goes through `panel.order`. Only the headers drawn in this pass or the
/// last count: a panel not drawn (hidden, or an Edit section that doesn't apply to the photo) keeps its place.
pub(crate) fn drag_to_reorder(app: &mut LccApp, ui: &egui::Ui, p: PanelId, side: &[PanelId], r: Rect, resp: &egui::Response) {
    let pass = ui.ctx().cumulative_pass_nr();
    ui.data_mut(|d| d.insert_temp(rect_id(p), (r, pass)));
    if !(resp.dragged() || resp.drag_stopped()) {
        return;
    }
    let Some(y) = ui.ctx().pointer_latest_pos().map(|pos| pos.y) else { return };
    let shown = ordered(app, side);
    let drawn = |q: PanelId| ui.data(|d| d.get_temp::<(Rect, u64)>(rect_id(q))).filter(|(_, at)| *at + 1 >= pass).map(|(r, _)| r);
    let rects: Vec<(PanelId, Rect)> = shown.iter().filter_map(|q| drawn(*q).map(|r| (*q, r))).collect();
    // the slot: before the first header whose middle is below the pointer, else at the end
    let slot = rects.iter().position(|(_, r)| y < r.center().y).unwrap_or(rects.len());
    if resp.dragged() {
        let t = Tokens::get(ui.ctx());
        let line_y = rects.get(slot).map(|(_, r)| r.top()).or_else(|| rects.last().map(|(_, r)| r.bottom())).unwrap_or(r.top());
        let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("classic-reorder")));
        painter.line_segment([pos2(r.left(), line_y), pos2(r.right(), line_y)], Stroke::new(2.0, t.accent));
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        return;
    }
    let names: Vec<PanelId> = rects.iter().map(|(q, _)| *q).collect();
    if reorder(&names, p, slot).is_some() {
        // the panel goes just before the header it was dropped on (or after the last one drawn); every other panel
        // of the side, drawn or not, keeps its place
        let order = move_before(&ordered_all(app, side), p, names.get(slot).copied(), names.last().copied());
        let keys: Vec<String> = order.iter().map(|q| q.key()).collect();
        match crate::module::group_of(side) {
            Some(g) => {
                // (a column of part of the group moves its own panels among the places they hold)
                let whole = crate::module::fill_places(&ordered_all(app, g.members), &order);
                let keys: Vec<String> = whole.iter().map(|q| q.key()).collect();
                let _ = app.run("panel.order", json!({"order": keys, "group": g.name}));
            }
            None => {
                // a list that is no group (none today): the other panels keep their place in the saved order
                let mut full = keys;
                full.extend(app.ui.panel_order.iter().filter(|q| !side.contains(q)).map(|q| q.key()));
                let _ = app.run("panel.order", json!({"order": full}));
            }
        }
    }
}

/// `list` with `p` moved to `slot` (an index into `list` before the move); `None` when it
/// doesn't move or isn't there.
pub fn reorder(list: &[PanelId], p: PanelId, slot: usize) -> Option<Vec<PanelId>> {
    let from = list.iter().position(|q| *q == p)?;
    let slot = slot.min(list.len());
    if slot == from || slot == from + 1 {
        return None;
    }
    let mut out = list.to_vec();
    out.remove(from);
    let at = if slot > from { slot - 1 } else { slot };
    out.insert(at.min(out.len()), p);
    Some(out)
}

/// `all` with `p` taken out and put back just before `before`, or, with no `before`, just after `last`.
pub fn move_before(all: &[PanelId], p: PanelId, before: Option<PanelId>, last: Option<PanelId>) -> Vec<PanelId> {
    let mut out: Vec<PanelId> = all.iter().copied().filter(|q| *q != p).collect();
    let at = match before {
        Some(b) => out.iter().position(|q| *q == b),
        None => last.and_then(|l| out.iter().position(|q| *q == l)).map(|i| i + 1),
    };
    out.insert(at.unwrap_or(out.len()).min(out.len()), p);
    out
}

/// Window edge a side's panels sit on: a module's declared left column (Library/Develop/Map) is left, any other
/// group right. Compared by content: a `const` slice has no guaranteed single address, so `std::ptr::eq` could miss.
fn side_edge(side: &[PanelId]) -> crate::module::Edge {
    // a column is on the left when its group says so (`<module>.left`); a list that is no group is a right one
    let left = crate::module::group_of(side).is_some_and(|g| g.name.ends_with(".left"));
    if left { crate::module::Edge::Left } else { crate::module::Edge::Right }
}

/// The header context menu: every panel of the side with a check (show/hide), Solo Mode, expand /
/// collapse all, and the side's hiding mode (manual, auto hide, auto hide & show).
pub fn side_menu(app: &mut LccApp, resp: &egui::Response, side: &[PanelId]) {
    resp.context_menu(|ui| {
        let drawn: Vec<PanelId> = side.iter().copied().filter(|q| crate::module::panel_applies(app, *q)).collect();
        for q in &drawn {
            let mut shown = !app.ui.hidden_panels.contains(q);
            if ui.checkbox(&mut shown, crate::i18n::tr(title(*q))).changed() {
                let _ = app.run("panel.show", json!({"panel": q.key(), "visible": shown}));
            }
        }
        ui.separator();
        side_menu_items(app, ui, side);
    });
}

/// The part of [`side_menu`] after the panels' checks: Solo Mode, expand / collapse all, and the side's hiding
/// mode (Develop's tool row shares it under its own entries).
pub fn side_menu_items(app: &mut LccApp, ui: &mut egui::Ui, side: &[PanelId]) {
    let mut solo = app.ui.single_panel;
    if ui.checkbox(&mut solo, crate::i18n::tr("Solo Mode")).changed() {
        let _ = app.run("panel.solo", json!({"on": solo}));
    }
    fold_and_hide_items(app, ui, side);
}

/// Expand / collapse all of the side's panels, and the side's hiding mode: the end of a side's header menu
/// (the Edit sections' menu has its own Solo Mode item before it).
pub fn fold_and_hide_items(app: &mut LccApp, ui: &mut egui::Ui, side: &[PanelId]) {
    if ui.button(crate::i18n::tr("Expand All Panels")).clicked() {
        for q in side {
            set_open(app, *q, true);
        }
    }
    if ui.button(crate::i18n::tr("Collapse All Panels")).clicked() {
        for q in side {
            set_open(app, *q, false);
        }
    }
    ui.separator();
    let e = side_edge(side);
    let edge = e.key();
    let (hide, show) = (app.ui.auto_hide.get(e), app.ui.auto_show.get(e));
    if ui.radio(!hide && !show, crate::i18n::tr("Manual")).clicked() {
        let _ = app.run("panel.autoShow", json!({"edge": edge, "on": false}));
        let _ = app.run("panel.autoHide", json!({"edge": edge, "on": false}));
    }
    if ui.radio(hide, crate::i18n::tr("Auto Hide")).clicked() {
        let _ = app.run("panel.autoHide", json!({"edge": edge, "on": true}));
    }
    if ui.radio(show, crate::i18n::tr("Auto Hide & Show")).clicked() {
        let _ = app.run("panel.autoShow", json!({"edge": edge, "on": true}));
    }
}

/// A column of panels a module places itself (Web, Print, Slideshow, Book and Map draw their own sides): the panels of
/// `side` in the user's order, each under the shared header (fold, drag to reorder, the side's menu), in a scroll area
/// that is `salt`'s. `applies` says whether a panel has anything to show now (a panel that doesn't is not drawn, and
/// keeps its place); `body` draws one open panel. What a panel holds stays the module's.
pub fn stack(
    app: &mut LccApp,
    ui: &mut egui::Ui,
    side: &[PanelId],
    salt: &str,
    applies: impl Fn(&LccApp, PanelId) -> bool,
    mut body: impl FnMut(&mut LccApp, &mut egui::Ui, PanelId),
) {
    egui::ScrollArea::vertical().id_salt(salt).auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for p in ordered(app, side) {
            if !applies(app, p) {
                continue;
            }
            let (_, open) = header(app, ui, p, side);
            if !open {
                continue;
            }
            // the new look insets a body by its margin; the classic look by 10 points, as the modules' own columns did
            let (across, above, below) = match look::dense(ui) {
                Some(s) => (s.grid.margin as i8, s.grid.step as i8, s.grid.step as i8),
                None => (10, 4, 10),
            };
            egui::Frame::NONE.inner_margin(egui::Margin { left: across, right: across, top: above, bottom: below }).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                body(app, ui, p);
            });
        }
        crate::widgets::follow_focus(ui);
    });
}

/// A small disclosure triangle (down when `open`), painted.
pub fn triangle(p: &egui::Painter, c: egui::Pos2, open: bool, col: Color32) {
    let pts = if open {
        vec![c + vec2(-4.0, -2.0), c + vec2(4.0, -2.0), c + vec2(0.0, 3.0)]
    } else {
        vec![c + vec2(-2.0, -4.0), c + vec2(3.0, 0.0), c + vec2(-2.0, 4.0)]
    };
    p.add(egui::Shape::convex_polygon(pts, col, Stroke::NONE));
}

/// Library's right column: the Classic panels stacked, each under its header.
pub fn right_column(app: &mut LccApp, ui: &mut egui::Ui, pair: Option<f32>) {
    let t = Tokens::get(ui.ctx());
    let frame = egui::Frame::NONE.fill(t.chrome).stroke(egui::Stroke::new(1.0, t.divider));
    let width = app.ui.right_width;
    let declared = crate::module::get(app.ui.module).right_panels();
    let drag = super::side_column(ui, false, "right_panel", frame, width, crate::state::RIGHT_WIDTH, pair, |ui| {
        // Library: Sync Metadata / Sync Settings under the panels, as Lightroom Classic has them
        let full = ui.available_rect_before_wrap();
        let bar_h = look::dense(ui).map_or(44.0, |s| s.grid.footer_h);
        let bar = egui::Rect::from_min_max(pos2(full.left(), full.bottom() - bar_h), full.max);
        ui.scope_builder(egui::UiBuilder::new().max_rect(bar), |ui| library_sync_bar(app, ui, bar));
        let mut rest = egui::Rect::from_min_max(full.min, pos2(full.right(), bar.top()));
        // the histogram pinned above the scrolling panels, as in Develop's Edit panel (folded or
        // floating: the bar that brings it back)
        if let Some(id) = app.session.active() {
            let pinned = ui.scope_builder(egui::UiBuilder::new().max_rect(rest), |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                super::edit::pinned_histogram(app, ui, id);
            });
            let bottom = pinned.response.rect.bottom().clamp(rest.top(), rest.bottom());
            rest = egui::Rect::from_min_max(pos2(rest.left(), bottom), rest.max);
        }
        ui.scope_builder(egui::UiBuilder::new().max_rect(rest), |ui| {
            egui::ScrollArea::vertical().id_salt("classic-right-scroll").auto_shrink([false, false]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for p in ordered(app, declared) {
                    if look::dense(ui).is_some() {
                        let (r, open) = right_header(app, ui, p, declared);
                        if p == PanelId::KeywordList {
                            super::keyword_list::header_drop(app, ui, r);
                            super::keyword_list::header_keys(app, ui, r);
                        }
                        if open {
                            // the new look: sunken cards on the form's columns, no margin of its own
                            let g = look::style_of(ui).grid;
                            ui.add_space(g.pad - g.step);
                            ui.scope(|ui| {
                                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                                body(app, ui, p);
                            });
                        }
                        continue;
                    }
                    let (r, open) = header(app, ui, p, declared);
                    if p == PanelId::KeywordList {
                        super::keyword_list::header_drop(app, ui, r);
                    }
                    if open {
                        // Quick Develop has no margin of its own; the others pad themselves as
                        // they do in the right panel, so the column adds none to them
                        let side = if matches!(p, PanelId::QuickDevelop | PanelId::KeywordList) { 12 } else { 0 };
                        egui::Frame::NONE.inner_margin(egui::Margin { left: side, right: side, top: 4, bottom: 10 }).show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 4.0;
                            body(app, ui, p);
                        });
                    }
                }
                if look::dense(ui).is_some() {
                    // room under the last row, clear of the foot
                    ui.add_space(look::style_of(ui).grid.footer_h);
                }
                crate::widgets::follow_focus(ui);
            });
        });
    });
    if let Some(d) = drag {
        app.ui.set_side_width(false, d);
    }
}

/// Library's Sync Metadata and Sync Settings buttons, for the active photo and the rest of the
/// selection (disabled with one photo selected).
fn library_sync_bar(app: &mut LccApp, ui: &mut egui::Ui, r: Rect) {
    if let Some(s) = look::dense(ui) {
        return dense_sync_bar(app, ui, s, r);
    }
    let t = Tokens::get(ui.ctx());
    ui.painter().rect_filled(r, 0.0, t.chrome);
    ui.painter().hline(r.x_range(), r.top() + 0.5, Stroke::new(1.0, t.divider));
    let several = app.session.active().is_some() && app.session.selection.ids.len() > 1;
    // the two buttons share the bar's width, as the left column's Import… / Export… do (issue #221)
    let (margin, gap) = (12.0, 8.0);
    let w = crate::widgets::shared_width(r.width() - 2.0 * margin, 2, gap);
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.add_space(margin);
        ui.spacing_mut().item_spacing.x = gap;
        ui.add_enabled_ui(several, |ui| {
            if crate::widgets::text_button_wide(ui, "syncMetadata", crate::i18n::tr("Sync Metadata"), false, w).clicked()
                && let Err(e) = app.run("photo.syncMetadata", json!({}))
            {
                app.toast_error(ui.ctx(), e);
            }
            if crate::widgets::text_button_wide(ui, "syncSettings", crate::i18n::tr("Sync Settings"), false, w).clicked() {
                let _ = app.run("dialog.syncSettings", json!({}));
            }
        });
    });
}

/// The new look's foot of the column: a raised bar with two keys as wide as the column allows.
fn dense_sync_bar(app: &mut LccApp, ui: &mut egui::Ui, s: &'static look::Style, r: Rect) {
    let g = s.grid;
    let d = look::Draw::of(ui);
    d.bar(r);
    let several = app.session.active().is_some() && app.session.selection.ids.len() > 1;
    let w = crate::widgets::shared_width(r.width() - 2.0 * g.margin, 2, g.step);
    let y = r.top() + (r.height() - g.footer_key) / 2.0;
    for (i, (id, name)) in [("syncMetadata", "Sync Metadata"), ("syncSettings", "Sync Settings")].into_iter().enumerate() {
        let key = Rect::from_min_size(pos2(r.left() + g.margin + (w + g.step) * i as f32, y), vec2(w, g.footer_key));
        let label = crate::i18n::tr(name);
        let resp = look::parts::key(ui, key, ("library-sync", id), look::Mark::Text(label), look::Is::when(several));
        register(ui.ctx(), format!("button:{id}"), key);
        if resp.clicked() {
            if i == 0 {
                if let Err(e) = app.run("photo.syncMetadata", json!({})) {
                    app.toast_error(ui.ctx(), e);
                }
            } else {
                let _ = app.run("dialog.syncSettings", json!({}));
            }
        }
    }
}

/// A section's bar of the right column in the new look: the same folding, dragging and menu as the classic
/// header (`classicPanel:<key>`), drawn with the look's bar.
fn right_header(app: &mut LccApp, ui: &mut egui::Ui, p: PanelId, side: &[PanelId]) -> (Rect, bool) {
    let key = state_key(p);
    let r = super::lib_form::header_rect(ui);
    let resp = ui.interact(r, ui.id().with(("right-header", p.key())), Sense::click_and_drag());
    register(ui.ctx(), format!("classicPanel:{}", p.key()), r);
    if resp.clicked() {
        let open = is_open_with_key(app, &key);
        set_open_with_key(app, p, &key, !open);
    }
    drag_to_reorder(app, ui, p, side, r, &resp);
    let open = is_open_with_key(app, &key);
    let name = crate::i18n::tr(title(p));
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::CollapsingHeader, true, open, name));
    look::Draw::of(ui).header(r, name, open, look::parts::state_of(&resp, look::PLAIN));
    side_menu(app, &resp, side);
    (r, open)
}

/// A right-column panel's contents.
fn body(app: &mut LccApp, ui: &mut egui::Ui, p: PanelId) {
    match p {
        PanelId::QuickDevelop => super::quick_develop::show(app, ui),
        PanelId::Keywording => super::right::keywording(app, ui),
        PanelId::KeywordList => super::keyword_list::show_body(app, ui),
        PanelId::Metadata => super::right::metadata_panel(app, ui),
        _ => {}
    }
}

#[cfg(test)]
mod tests_ordered {
    use super::*;

    /// A saved panel order from before a panel existed keeps its own order, and the new panel goes where it is
    /// declared, not last.
    #[test]
    fn a_new_panel_takes_its_declared_place_in_a_saved_order() {
        let mut app = LccApp::new(lcc_engine::Session::new(), crate::Services { png: None, ..Default::default() });
        app.ui.panel_order = vec![PanelId::Metadata, PanelId::Keywording, PanelId::KeywordList];
        assert_eq!(
            ordered(&app, crate::module::LIBRARY_RIGHT),
            [PanelId::Metadata, PanelId::QuickDevelop, PanelId::Keywording, PanelId::KeywordList]
        );
        app.ui.panel_order.clear();
        assert_eq!(ordered(&app, crate::module::LIBRARY_RIGHT), crate::module::LIBRARY_RIGHT);
    }
}

#[cfg(test)]
mod side_edge_tests {
    use crate::module::{DEVELOP_LEFT, Edge, LIBRARY_LEFT, MAP_LEFT};

    /// Header-menu hiding mode follows the column's own edge: every module's left column is `Left`, so a pick in
    /// Map's column never changes the right one.
    #[test]
    fn every_modules_left_column_is_the_left_edge() {
        for side in [LIBRARY_LEFT, DEVELOP_LEFT, MAP_LEFT] {
            assert_eq!(super::side_edge(side), Edge::Left, "{side:?} is a left column");
        }
        assert_eq!(super::side_edge(&[crate::module::PanelId::Keywording]), Edge::Right);
    }
}
