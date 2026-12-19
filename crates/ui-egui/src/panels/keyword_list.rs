//! Keyword List panel: hierarchical library keywords with photo counts, assignment checkboxes,
//! and filter arrows.

use egui::{Align2, Color32, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use lcc_catalog::keywords::{KeywordInfo, KeywordNode, same};
use lcc_catalog::{Catalog, PhotoId};
use serde_json::json;

use crate::LccApp;
use crate::icons::{Icon, paint};
use crate::state::Dialog;
use crate::theme::Tokens;
use crate::widgets::register;

/// Rows are this tall; each level is indented this much.
const ROW_H: f32 = 24.0;
const INDENT: f32 = 14.0;

/// A row's height: the look's list row when the new look is on.
fn row_h(ui: &egui::Ui) -> f32 {
    crate::look::dense(ui).map_or(ROW_H, |s| s.grid.list_row)
}

/// The Keyword List section with its own collapsible section header (for embedders like `RightPanel::Keywords`).
pub fn show(app: &mut LccApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    crate::widgets::divider(ui);
    // the title, where a dragged keyword goes back to the top level
    let (title, title_resp) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::click());
    register(ui.ctx(), "keywordList:topLevel", title);
    let dragging = app.ui.dragging_keyword.clone();
    let (pointer, released) = ui.input(|i| (i.pointer.latest_pos(), i.pointer.any_released()));
    let over_title = shown_under(ui, title, pointer);
    if dragging.is_some() && over_title {
        ui.painter().rect_stroke(title.shrink2(vec2(16.0, 6.0)), 4.0, Stroke::new(1.5, t.accent), StrokeKind::Inside);
    }
    // (it folds the list shut; while a keyword is dragged it says where the drop goes)
    let heading = if dragging.is_some() { crate::i18n::tr("Drop here for the top level") } else { crate::i18n::tr("Keyword List") };
    let open = super::right::fold_title(app, ui, "keywordList", title, &title_resp, heading);
    if released
        && over_title
        && let Some(k) = dragging.clone()
    {
        drop_keyword(app, ui.ctx(), &k, None);
    }
    if !open {
        return;
    }
    show_body(app, ui);
}

/// When rendered under a Classic panel header, the header can accept a dropped keyword to move it
/// to the top level.
pub(crate) fn header_drop(app: &mut LccApp, ui: &mut egui::Ui, r: Rect) {
    register(ui.ctx(), "keywordList:topLevel", r);
    let Some(k) = app.ui.dragging_keyword.clone() else { return };
    let (pointer, released) = ui.input(|i| (i.pointer.latest_pos(), i.pointer.any_released()));
    if shown_under(ui, r, pointer) {
        let t = Tokens::get(ui.ctx());
        ui.painter().rect_stroke(r.shrink2(vec2(8.0, 2.0)), 4.0, Stroke::new(1.5, t.accent), StrokeKind::Inside);
        if released {
            drop_keyword(app, ui.ctx(), &k, None);
        }
    }
}

fn category_proposals(raw: &serde_json::Value) -> Vec<crate::state::KeywordCategoryProposal> {
    raw.get("groups")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(index, items)| {
            let keywords = items
                .as_array()?
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(|path| crate::state::KeywordCategoryMember { path: path.to_string(), included: true })
                .collect::<Vec<_>>();
            (keywords.len() >= 2).then_some(crate::state::KeywordCategoryProposal {
                name: crate::i18n::tr_format!("Suggested Category {n}", n = index + 1),
                included: true,
                keywords,
            })
        })
        .collect()
}

fn open_category_review(app: &mut LccApp, proposed: Vec<crate::state::KeywordCategoryProposal>) {
    let groups = if proposed.is_empty() { suggest_categories(&app.session.catalog) } else { proposed };
    if !groups.is_empty() {
        app.ui.dialog = Some(Dialog::KeywordCategories { groups });
    }
}

/// The Keyword List panel body without a section header (for Classic panel stack `PanelId::KeywordList`).
pub fn show_body(app: &mut LccApp, ui: &mut egui::Ui) {
    if let Some(s) = crate::look::dense(ui) {
        return show_body_dense(app, ui, s);
    }
    let t = Tokens::get(ui.ctx());
    let fid = egui::Id::new("keyword-list-filter");
    let mut filter: String = ui.data(|d| d.get_temp(fid)).unwrap_or_default();
    ui.horizontal(|ui| {
        crate::text_field::TextField::singleline("field:keywordFilter", &mut filter)
            .hint(crate::i18n::tr("Filter Keywords"))
            .width(ui.available_width() - 82.0)
            .show(ui);
        // + creates a keyword (inside the picked one), − deletes the picked one
        let plus = ui.button("+").on_hover_text(crate::i18n::tr("Create Keyword Tag"));
        register(ui.ctx(), "keywordList:create", plus.rect);
        if plus.clicked() {
            app.ui.dialog = Some(create_dialog(app));
        }
        let picked = app.ui.keyword_list_selected.clone().filter(|k| in_tree(&app.caches.keyword_tree(&app.session.catalog), k));
        let minus = ui.add_enabled(picked.is_some(), egui::Button::new("−")).on_hover_text(crate::i18n::tr("Delete Keyword"));
        register(ui.ctx(), "keywordList:delete", minus.rect);
        if minus.clicked()
            && let Some(k) = picked
        {
            app.ui.dialog = Some(delete_dialog(app, &k));
        }
    });
    ui.data_mut(|d| d.insert_temp(fid, filter.clone()));
    let grouped = app.ui.keyword_list_grouping == crate::state::KeywordListGrouping::WordCount;
    // wrapped: the two buttons side by side are wider than a narrow panel, and a row wider than the
    // panel pushes the arrows under its scroll bar
    ui.horizontal_wrapped(|ui| {
        let label = crate::i18n::tr("Group by Word Count");
        let response = ui.selectable_label(grouped, label);
        register(ui.ctx(), "keywordList:groupByWordCount", response.rect);
        if response.clicked() {
            app.ui.keyword_list_grouping =
                if grouped { crate::state::KeywordListGrouping::Tree } else { crate::state::KeywordListGrouping::WordCount };
        }
        let suggest = ui
            .button(crate::i18n::tr("Suggest Categories"))
            .on_hover_text(crate::i18n::tr("Use CLIP text similarity when available, or local photo co-occurrence"));
        register(ui.ctx(), "keywordList:suggestCategories", suggest.rect);
        let running_id = egui::Id::new("keyword-list:category-suggestions-running");
        if suggest.clicked() {
            match app.run("keyword.suggestCategories", json!({})) {
                Ok(result) if result.get("running").and_then(serde_json::Value::as_bool) == Some(true) => {
                    ui.ctx().data_mut(|data| data.insert_temp(running_id, true));
                }
                Ok(result) => {
                    ui.ctx().data_mut(|data| data.insert_temp(running_id, false));
                    open_category_review(app, category_proposals(&result));
                }
                Err(_) => {
                    ui.ctx().data_mut(|data| data.insert_temp(running_id, false));
                    open_category_review(app, Vec::new());
                }
            }
        }
        let running = ui.ctx().data(|data| data.get_temp::<bool>(running_id).unwrap_or(false));
        if running {
            match app.run("keyword.suggestCategories", json!({"poll": true})) {
                Ok(result) if result.get("running").and_then(serde_json::Value::as_bool) == Some(true) => {
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
                }
                Ok(result) => {
                    ui.ctx().data_mut(|data| data.insert_temp(running_id, false));
                    open_category_review(app, category_proposals(&result));
                }
                Err(error) => {
                    ui.ctx().data_mut(|data| data.insert_temp(running_id, false));
                    if !error.to_lowercase().contains("cancelled") {
                        open_category_review(app, Vec::new());
                    }
                }
            }
        }
    });
    ui.add_space(6.0);
    let tree = app.caches.keyword_tree(&app.session.catalog);
    let selection = app.session.selected();
    let ticks = app.caches.keyword_ticks(&app.session.catalog, &selection);
    if grouped {
        let groups = word_count_groups(&tree, &filter);
        if groups.is_empty() {
            show_empty(ui, &filter, &t);
        }
        for (bucket, group_rows) in groups {
            let (group_id, label) = match bucket {
                1 => ("oneWord", "1 word"),
                2 => ("twoWords", "2 words"),
                _ => ("threeOrMoreWords", "3+ words"),
            };
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                let header = ui.add_sized(
                    vec2(ui.available_width(), ROW_H),
                    egui::Label::new(egui::RichText::new(crate::i18n::tr(label)).color(t.text_dim).font(t.semibold(12.0))),
                );
                register(ui.ctx(), format!("keywordList:wordCount:{group_id}"), header.rect);
            });
            for r in &group_rows {
                if !out_of_sight(ui, r) {
                    row(app, ui, r, &selection, &ticks, false);
                }
            }
        }
    } else {
        let open = app.ui.keyword_list_open.clone();
        let rows = rows(&tree, &filter, &|p| open.iter().any(|o| same(o, p)));
        if rows.is_empty() {
            show_empty(ui, &filter, &t);
        }
        for r in &rows {
            if !out_of_sight(ui, r) {
                row(app, ui, r, &selection, &ticks, filter.trim().is_empty());
            }
        }
    }
    ui.add_space(12.0);
}

/// Suggest groups from photo co-occurrence: tags applied to the same photos are related. The
/// result is a proposal only; neither the catalog nor its hierarchy changes until reviewed.
/// Sources: own design; Jaccard similarity over per-keyword photo sets.
fn suggest_categories(catalog: &Catalog) -> Vec<crate::state::KeywordCategoryProposal> {
    const MAX_CANDIDATES: usize = 4_000;
    const MIN_SHARED_PHOTOS: usize = 2;
    const MIN_JACCARD: f64 = 0.20;

    fn leaves(nodes: &[KeywordNode], out: &mut Vec<String>) {
        for node in nodes {
            if node.children.is_empty() && node.count > 0 {
                out.push(node.path.clone());
            }
            leaves(&node.children, out);
        }
    }
    let mut paths = Vec::new();
    leaves(&catalog.keyword_tree(), &mut paths);
    if paths.len() > MAX_CANDIDATES {
        return Vec::new();
    }
    paths.sort_by_cached_key(|path| lcc_catalog::names::name_key(path));
    let indices: std::collections::HashMap<String, usize> = paths.iter().enumerate().map(|(i, p)| (p.to_lowercase(), i)).collect();
    let mut use_count = vec![0usize; paths.len()];
    let mut pair_count: std::collections::HashMap<(usize, usize), usize> = Default::default();
    for photo in catalog.photos().filter(|photo| photo.in_library()) {
        let mut used = std::collections::HashSet::new();
        for keyword in &photo.meta.keywords {
            let normalized = lcc_catalog::keywords::clean(keyword).to_lowercase();
            if let Some(index) = indices.get(&normalized) {
                used.insert(*index);
            }
        }
        // Avoid quadratic work on malformed or unusually tag-heavy metadata records.
        if used.len() > 250 {
            continue;
        }
        let mut list: Vec<usize> = used.into_iter().collect();
        list.sort_unstable();
        for index in &list {
            if let Some(count) = use_count.get_mut(*index) {
                *count = count.saturating_add(1);
            }
        }
        for left in 0..list.len() {
            for right in left + 1..list.len() {
                if let (Some(a), Some(b)) = (list.get(left), list.get(right)) {
                    let key = (*a, *b);
                    let count = pair_count.entry(key).or_default();
                    *count = count.saturating_add(1);
                }
            }
        }
    }
    let mut adjacency = vec![Vec::new(); paths.len()];
    for ((a, b), shared) in pair_count {
        let (Some(a_count), Some(b_count)) = (use_count.get(a), use_count.get(b)) else { continue };
        let union = a_count.saturating_add(*b_count).saturating_sub(shared);
        if shared >= MIN_SHARED_PHOTOS && union > 0 && shared as f64 / union as f64 >= MIN_JACCARD {
            if let Some(items) = adjacency.get_mut(a) {
                items.push(b);
            }
            if let Some(items) = adjacency.get_mut(b) {
                items.push(a);
            }
        }
    }
    let mut visited = vec![false; paths.len()];
    let mut groups = Vec::new();
    for start in 0..paths.len() {
        if visited.get(start).copied().unwrap_or(true) || adjacency.get(start).is_none_or(Vec::is_empty) {
            continue;
        }
        let mut stack = vec![start];
        let mut members = Vec::new();
        if let Some(value) = visited.get_mut(start) {
            *value = true;
        }
        while let Some(index) = stack.pop() {
            if let Some(path) = paths.get(index) {
                members.push(path.clone());
            }
            if let Some(neighbors) = adjacency.get(index) {
                for neighbor in neighbors {
                    if !visited.get(*neighbor).copied().unwrap_or(true) {
                        if let Some(value) = visited.get_mut(*neighbor) {
                            *value = true;
                        }
                        stack.push(*neighbor);
                    }
                }
            }
        }
        if members.len() >= 2 {
            members.sort_by_cached_key(|path| lcc_catalog::names::name_key(path));
            let number = groups.len().saturating_add(1);
            groups.push(crate::state::KeywordCategoryProposal {
                name: crate::i18n::tr_format!("Suggested Category {n}", n = number),
                included: true,
                keywords: members.into_iter().map(|path| crate::state::KeywordCategoryMember { path, included: true }).collect(),
            });
        }
    }
    groups
}

fn show_empty(ui: &mut egui::Ui, filter: &str, t: &Tokens) {
    let none = if filter.trim().is_empty() { "No keywords yet" } else { "No keywords match" };
    ui.horizontal(|ui| {
        ui.add_space(24.0);
        ui.label(egui::RichText::new(crate::i18n::tr(none)).color(t.text_dim));
    });
}

/// Group every existing keyword by the number of whitespace-delimited words in its leaf name.
/// Sources: own design. This is a presentation-only view: paths and assignments stay untouched, and
/// filtering keeps matching leaf names just as it does in the normal tree.
fn word_count_groups(tree: &[KeywordNode], filter: &str) -> Vec<(usize, Vec<Row>)> {
    fn collect(nodes: &[KeywordNode], filter: &str, groups: &mut [Vec<Row>; 3]) {
        for node in nodes {
            if filter.is_empty() || node.name.to_lowercase().contains(filter) {
                let words = node.name.split_whitespace().count();
                let bucket = match words {
                    0 | 1 => 0,
                    2 => 1,
                    _ => 2,
                };
                if let Some(group) = groups.get_mut(bucket) {
                    group.push(Row {
                        path: node.path.clone(),
                        name: node.name.clone(),
                        depth: 0,
                        count: node.count,
                        has_children: false,
                        open: false,
                    });
                }
            }
            collect(&node.children, filter, groups);
        }
    }
    let filter = filter.trim().to_lowercase();
    let mut groups: [Vec<Row>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    collect(tree, &filter, &mut groups);
    for group in &mut groups {
        group.sort_by_cached_key(|row| (lcc_catalog::names::name_key(&row.name), lcc_catalog::names::name_key(&row.path)));
    }
    groups.into_iter().enumerate().filter_map(|(i, rows)| (!rows.is_empty()).then_some((i + 1, rows))).collect()
}

/// The new look's keys at the end of the section bar `r`: + creates a keyword (inside the picked one), - deletes the
/// picked one. Joined, as the picture draws them; the ids are the classic buttons'.
pub(crate) fn header_keys(app: &mut LccApp, ui: &mut egui::Ui, r: Rect) {
    use crate::look::{Draw, Is, Mark, parts};
    let Some(s) = crate::look::dense(ui) else { return };
    let g = s.grid;
    let d = Draw::of(ui);
    let w = g.control_h * 2.0;
    let y = r.top() + g.seam + (g.header_h - g.seam - g.control_h) / 2.0;
    let keys = Rect::from_min_size(pos2(r.right() - g.margin - w, y), vec2(w, g.control_h));
    let picked = app.ui.keyword_list_selected.clone().filter(|k| in_tree(&app.caches.keyword_tree(&app.session.catalog), k));
    let joints = d.joined(keys, &[2]);
    let items =
        [(Icon::Plus, "Create Keyword Tag", "keywordList:create", true), (Icon::Minus, "Delete Keyword", "keywordList:delete", picked.is_some())];
    for ((icon, name, id, enabled), j) in items.into_iter().zip(joints.iter()) {
        let resp =
            ui.interact(j.content, ui.id().with(("keyword-header-key", id)), if enabled { egui::Sense::click() } else { egui::Sense::hover() });
        register(ui.ctx(), id, j.content);
        let name = crate::i18n::tr(name);
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, name));
        d.joint(j, Mark::Icon(icon, name), parts::state_of(&resp, Is::when(enabled)));
        if resp.on_hover_text(name).clicked() {
            if id == "keywordList:create" {
                app.ui.dialog = Some(create_dialog(app));
            } else if let Some(k) = picked.clone() {
                app.ui.dialog = Some(delete_dialog(app, &k));
            }
        }
    }
}

/// The Keyword List in the new look: one sunken card with the filter field and the tree.
fn show_body_dense(app: &mut LccApp, ui: &mut egui::Ui, s: &'static crate::look::Style) {
    let g = s.grid;
    let fid = egui::Id::new("keyword-list-filter");
    let mut filter: String = ui.data(|d| d.get_temp(fid)).unwrap_or_default();
    let tree = app.caches.keyword_tree(&app.session.catalog);
    let open = app.ui.keyword_list_open.clone();
    let rows = rows(&tree, &filter, &|p| open.iter().any(|o| same(o, p)));
    let selection = app.session.selected();
    let ticks = app.caches.keyword_ticks(&app.session.catalog, &selection);
    crate::panels::lib_form::card(ui, None, |ui| {
        crate::panels::lib_form::bare(ui, g.control_h, |ui, rect| {
            search_field(ui, s, rect, &mut filter);
        });
        // (the tree touches the card's sides: a row spans the column)
        if rows.is_empty() {
            let none = if filter.trim().is_empty() { "No keywords yet" } else { "No keywords match" };
            crate::panels::lib_form::bare(ui, g.list_row, |ui, rect| {
                let d = crate::look::Draw::of(ui);
                let dim = crate::look::parts::Text { color: s.ink_dim, ..d.body() };
                d.text(rect, egui::Align::Min, rect.center().y, dim, crate::i18n::tr(none));
            });
        }
        for r in &rows {
            if !out_of_sight(ui, r) {
                row_dense(app, ui, s, r, &selection, &ticks, filter.trim().is_empty());
            }
        }
    });
    ui.data_mut(|d| d.insert_temp(fid, filter));
}

/// The sunken filter field with its magnifier: the shared text field draws inside it.
fn search_field(ui: &mut egui::Ui, s: &'static crate::look::Style, rect: Rect, filter: &mut String) {
    let g = s.grid;
    let d = crate::look::Draw::of(ui);
    d.search(rect, "", "", crate::look::State::Normal);
    let inner = Rect::from_min_max(pos2(rect.left() + 1.5 * g.pad + g.tick, rect.top()), pos2(rect.right() - g.pad - g.tick, rect.bottom()));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::left_to_right(egui::Align::Center)));
    crate::text_field::TextField::singleline("field:keywordFilter", filter)
        .hint(crate::i18n::tr("Filter Keywords"))
        .frame(false)
        .margin(egui::Margin::ZERO)
        .width(inner.width())
        .show(&mut child);
}

/// After the keyword `from` became `to` (renamed, moved or merged), the list's pick and open
/// levels follow it, and the levels containing it open so that it stays in sight.
pub(crate) fn follow(app: &mut LccApp, from: &str, to: &str) {
    use lcc_catalog::keywords::{is_under, reparent};
    let to = app.session.catalog.keyword_path(to).unwrap_or_else(|| to.to_string());
    if let Some(k) = app.ui.keyword_list_selected.clone()
        && is_under(&k, from)
    {
        app.ui.keyword_list_selected = Some(reparent(&k, from, &to));
    }
    for o in &mut app.ui.keyword_list_open {
        if is_under(o, from) {
            *o = reparent(o, from, &to).to_lowercase();
        }
    }
    let levels: Vec<&str> = to.split('|').collect();
    for n in 1..levels.len() {
        let parent = levels.get(..n).map(|l| l.join("|").to_lowercase()).unwrap_or_default();
        if !app.ui.keyword_list_open.iter().any(|o| same(o, &parent)) {
            app.ui.keyword_list_open.push(parent);
        }
    }
}

/// The pointer is on the part of `rect` that is shown: inside it and inside the panel's visible
/// (scrolled) area, so a drop never lands on a row or title hidden under the top bar.
fn shown_under(ui: &egui::Ui, rect: Rect, pointer: Option<egui::Pos2>) -> bool {
    crate::docking::drop_target(ui, rect, pointer)
}

/// A keyword being dragged, each frame (after the panels, which take the drop): its name follows
/// the pointer, and the drag ends with the button's release wherever it is (the list may be gone
/// by then) or with Esc.
pub fn drag_feedback(app: &mut LccApp, ctx: &egui::Context) {
    let Some(keyword) = app.ui.dragging_keyword.clone() else { return };
    let (released, down, at, esc) =
        ctx.input(|i| (i.pointer.any_released(), i.pointer.any_down(), i.pointer.latest_pos(), i.key_pressed(egui::Key::Escape)));
    if released || !down || esc {
        app.ui.dragging_keyword = None;
        return;
    }
    let Some(at) = at else { return };
    let t = Tokens::get(ctx);
    ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
    let name = keyword.rsplit('|').next().unwrap_or(&keyword).to_string();
    egui::Area::new(egui::Id::new("drag-keyword")).order(egui::Order::Tooltip).interactable(false).fixed_pos(at + vec2(14.0, 10.0)).show(ctx, |ui| {
        egui::Frame::NONE.fill(t.accent).corner_radius(10.0).inner_margin(egui::Margin::symmetric(9, 3)).show(ui, |ui| {
            ui.label(egui::RichText::new(name).color(Color32::WHITE).font(t.semibold(12.0)));
        });
    });
}

/// Drop the dragged `keyword` inside `parent` (`None`: the top level). Where one of its name is
/// already, ask before merging the two; where it is already, nothing happens.
fn drop_keyword(app: &mut LccApp, ctx: &egui::Context, keyword: &str, parent: Option<&str>) {
    app.ui.dragging_keyword = None;
    let cat = &app.session.catalog;
    let leaf = keyword.rsplit('|').next().unwrap_or(keyword);
    let parent = parent.map(|p| cat.keyword_path(p).unwrap_or_else(|| p.to_string()));
    if parent.as_deref().is_some_and(|p| lcc_catalog::keywords::is_under(p, keyword)) {
        return;
    }
    let to = parent.as_deref().map_or_else(|| leaf.to_string(), |p| format!("{p}|{leaf}"));
    if same(&to, keyword) {
        return;
    }
    if cat.has_keyword(&to) {
        app.ui.dialog = Some(Dialog::MoveKeyword { keyword: keyword.to_string(), parent });
        return;
    }
    match app.run("keyword.move", json!({"keyword": keyword, "parent": parent})) {
        Ok(_) => follow(app, keyword, &to),
        Err(e) => app.toast_error(ctx, e),
    }
}

/// The review step for suggested categories. Names and membership are editable; nothing is
/// applied until the dialog's confirmation dispatches one atomic catalog command.
pub(crate) fn categorize_review(ui: &mut egui::Ui, groups: &mut [crate::state::KeywordCategoryProposal]) {
    crate::dialog_frame::note(
        ui,
        egui::RichText::new(crate::i18n::tr("Choose groups and keywords to include, and edit each new category name. Accepted tags keep their photo assignments; this is one undoable catalog edit."))
            .color(Tokens::get(ui.ctx()).text_dim),
    );
    for (group_index, group) in groups.iter_mut().enumerate() {
        ui.separator();
        ui.horizontal(|ui| {
            let id = format!("keywordCategory:enabled:{group_index}");
            let response = ui.checkbox(&mut group.included, "");
            register(ui.ctx(), id, response.rect);
            crate::text_field::TextField::singleline(&format!("field:keywordCategory:{group_index}"), &mut group.name)
                .hint(crate::i18n::tr("New group name"))
                .width(f32::INFINITY)
                .show(ui);
        });
        for (member_index, member) in group.keywords.iter_mut().enumerate() {
            let id = format!("keywordCategory:member:{group_index}:{member_index}");
            let response = ui.checkbox(&mut member.included, member.path.replace('|', " › "));
            register(ui.ctx(), id, response.rect);
        }
    }
}

/// Whether the row `r` about to be drawn is out of sight: then it only takes its room and is listed
/// for the control channel, and the caller skips it. A library can have thousands of keywords, and
/// drawing them all every frame slows the whole app down. (A row out of sight can't take a click
/// or a drop: [`drop_target`] only takes what is shown.) Such a row isn't announced to screen
/// readers until it scrolls into sight, and a keyword dragged from a row that scrolls away stays
/// dragged through `dragging_keyword` (egui's own drag on the row ends).
fn out_of_sight(ui: &mut egui::Ui, r: &Row) -> bool {
    let rect = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), row_h(ui)));
    if ui.is_rect_visible(rect) {
        return false;
    }
    ui.allocate_space(rect.size());
    register(ui.ctx(), format!("keywordRow:{}", r.path), rect);
    true
}

/// One keyword's row: the triangle, the tick box, the name, the count, and on hover the arrow.
/// `can_fold`: the triangle opens and closes the level (not while a filter opens it).
fn row(app: &mut LccApp, ui: &mut egui::Ui, r: &Row, selection: &[PhotoId], ticks: &Ticks, can_fold: bool) {
    let t = Tokens::get(ui.ctx());
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::click_and_drag());
    crate::widgets::announce(&resp, r.path.clone());
    register(ui.ctx(), format!("keywordRow:{}", r.path), rect);
    if resp.drag_started() {
        app.ui.dragging_keyword = Some(r.path.clone());
    }
    drop_target(app, ui, rect, &r.path);
    let picked = app.ui.keyword_list_selected.as_deref().is_some_and(|k| same(k, &r.path));
    let inner = Rect::from_min_max(rect.min + vec2(16.0, 0.0), rect.max - vec2(16.0, 0.0));
    if picked {
        ui.painter().rect_filled(inner, 4.0, t.canvas);
    } else if resp.hovered() {
        ui.painter().rect_filled(inner, 4.0, t.hover.gamma_multiply(0.6));
    }
    let x = inner.left() + 4.0 + r.depth as f32 * INDENT;
    let cy = rect.center().y;
    // the triangle
    if r.has_children {
        let c = pos2(x + 6.0, cy);
        let tri = Rect::from_center_size(c, vec2(16.0, 16.0));
        let tr = ui.interact(tri, egui::Id::new(("keyword-list-tri", r.path.to_lowercase())), Sense::click());
        crate::widgets::announce(&tr, crate::i18n::tr(if r.open { "Collapse" } else { "Expand" }));
        register(ui.ctx(), format!("keywordRowToggle:{}", r.path), tri);
        // while a filter opens the levels the triangle does nothing: it doesn't light up either
        let lit = tr.hovered() && can_fold;
        paint(ui.painter(), tri, if r.open { Icon::ChevronDown } else { Icon::ChevronRight }, if lit { t.text } else { t.text_dim });
        if tr.clicked() && can_fold {
            let key = r.path.to_lowercase();
            if r.open {
                app.ui.keyword_list_open.retain(|o| !same(o, &key));
            } else {
                app.ui.keyword_list_open.push(key);
            }
        }
    }
    // the tick box: does the selection have it?
    let state = ticks.tick(&r.path);
    let inside = ticks.inside(&r.path);
    let boxr = Rect::from_center_size(pos2(x + 22.0, cy), vec2(13.0, 13.0));
    let on = !selection.is_empty();
    // (it senses drags too, so a press there that moves doesn't pick the keyword up)
    let sense = if on { Sense::click_and_drag() } else { Sense::hover() };
    let tb = ui.interact(boxr.expand(3.0), egui::Id::new(("keyword-list-tick", r.path.to_lowercase())), sense);
    crate::widgets::announce(&tb, format!("{} {}", crate::i18n::tr("Keyword"), r.path));
    register(ui.ctx(), format!("keywordCheck:{}", r.path), boxr);
    let edge = if on { t.text_label } else { t.text_dim.gamma_multiply(0.5) };
    match state {
        Tick::All => {
            ui.painter().rect_filled(boxr, 2.0, t.accent);
            let pts = vec![boxr.left_center() + vec2(2.5, 0.0), boxr.center_bottom() + vec2(-1.0, -3.0), boxr.right_top() + vec2(-2.5, 3.0)];
            ui.painter().add(egui::Shape::line(pts, Stroke::new(1.6, Color32::WHITE)));
        }
        Tick::Some => {
            ui.painter().rect_stroke(boxr, 2.0, Stroke::new(1.0, edge), StrokeKind::Inside);
            ui.painter().line_segment([boxr.left_center() + vec2(3.0, 0.0), boxr.right_center() - vec2(3.0, 0.0)], Stroke::new(1.6, t.text));
        }
        Tick::No => {
            ui.painter().rect_stroke(boxr, 2.0, Stroke::new(1.0, edge), StrokeKind::Inside);
            // the selection has a keyword inside this one: a dot in the empty box, so a folded
            // keyword shows that it holds something applied (a shape of its own beside the tick
            // and the dash, which are about the keyword itself)
            if !inside.is_empty() {
                let dot = Rect::from_center_size(boxr.center(), vec2(5.0, 5.0));
                ui.painter().circle_filled(dot.center(), 2.5, t.text);
                register(ui.ctx(), format!("keywordInside:{}", r.path), dot);
            }
        }
    }
    // (with nothing selected it does nothing, and says nothing)
    let tb = if on {
        let does = crate::i18n::tr(match state {
            Tick::All => "Remove from Selected Photos",
            _ => "Add to Selected Photos",
        });
        // what is inside comes first: it is what the box shows
        match inside_said(inside) {
            Some(said) => tb.on_hover_text(format!("{said}\n{does}")),
            None => tb.on_hover_text(does),
        }
    } else {
        tb
    };
    if tb.clicked() {
        let key = if state == Tick::All { "removeKeywords" } else { "addKeywords" };
        let _ = app.run("photo.setMeta", json!({key: [r.path]}));
    }
    // the count, then the arrow left of it (shown on hover)
    let count = ui.painter().layout_no_wrap(r.count.to_string(), t.font(12.0), t.text_dim);
    let count_rect = Rect::from_min_size(pos2(inner.right() - 6.0 - count.size().x, cy - count.size().y / 2.0), count.size());
    register(ui.ctx(), format!("keywordCount:{}", r.path), count_rect);
    ui.painter().galley(count_rect.min, count, t.text_dim);
    let arrow = Rect::from_center_size(pos2(count_rect.left() - 12.0, cy), vec2(16.0, 16.0));
    let ar = ui.interact(arrow, egui::Id::new(("keyword-list-show", r.path.to_lowercase())), Sense::click());
    crate::widgets::announce(&ar, crate::i18n::tr("Show photos"));
    register(ui.ctx(), format!("keywordShow:{}", r.path), arrow);
    if resp.hovered() || ar.hovered() {
        paint(ui.painter(), arrow, Icon::ChevronRight, if ar.hovered() { t.text } else { t.text_dim });
    }
    if ar.on_hover_text(crate::i18n::tr("Show Photos with Keyword")).clicked() {
        super::left::browse_all_photos(app, true);
        let _ = app.run("library.filter", json!({"keyword": r.path}));
    }
    // the name, cut short before the arrow
    let room = (arrow.left() - 4.0 - (x + 34.0)).max(0.0);
    let font = t.font(13.0);
    let measure = |s: &str| ui.painter().layout_no_wrap(s.to_string(), font.clone(), t.text_label).size().x;
    let flat = lcc_catalog::keywords::one_line(&r.name);
    let name = if measure(&flat) <= room { flat.to_string() } else { crate::widgets::elide_head(&flat, room, measure) };
    let label = ui.painter().text(pos2(x + 34.0, cy), Align2::LEFT_CENTER, name, font.clone(), if picked { t.text } else { t.text_label });
    // where new keywords go (Put New Keywords Inside This Keyword): a dot after the name
    let mut after = label.right();
    if app.session.catalog.default_keyword_parent().as_deref().is_some_and(|k| same(k, &r.path)) {
        let dot = Rect::from_center_size(pos2(label.right() + 7.0, cy), vec2(6.0, 6.0));
        ui.painter().circle_filled(dot.center(), 3.0, t.accent);
        register(ui.ctx(), format!("keywordDefault:{}", r.path), dot);
        after = dot.right();
    }
    // a keyword of the keyword shortcut (⇧K): a + after the name
    if app.session.keyword_shortcut.iter().any(|k| same(k, &r.path)) {
        let plus = ui.painter().text(pos2(after + 5.0, cy), Align2::LEFT_CENTER, "+", font.clone(), t.accent);
        register(ui.ctx(), format!("keywordShortcut:{}", r.path), plus);
    }
    let resp = resp.on_hover_text(r.path.replace('|', " › "));
    if resp.clicked() {
        app.ui.keyword_list_selected = Some(r.path.clone());
    }
    if resp.double_clicked() {
        app.ui.dialog = Some(edit_dialog(app, &r.path));
    }
    crate::widgets::context_menu(&resp, |ui| menu(app, ui, &r.path, selection));
}

/// One keyword's row in the new look: the look's tree row (fold, tick box, name, count), with the classic row's
/// clicks, drag, drop, tooltips, ids and menu.
fn row_dense(app: &mut LccApp, ui: &mut egui::Ui, s: &'static crate::look::Style, r: &Row, selection: &[PhotoId], ticks: &Ticks, can_fold: bool) {
    use crate::look::{Draw, State};
    let g = s.grid;
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.max_rect().width(), g.list_row), Sense::click_and_drag());
    crate::widgets::announce(&resp, r.path.clone());
    register(ui.ctx(), format!("keywordRow:{}", r.path), rect);
    if resp.drag_started() {
        app.ui.dragging_keyword = Some(r.path.clone());
    }
    drop_target(app, ui, rect, &r.path);
    let picked = app.ui.keyword_list_selected.as_deref().is_some_and(|k| same(k, &r.path));
    let cy = rect.center().y;
    let x0 = rect.left() + g.margin + r.depth as f32 * g.gutter;
    let state = ticks.tick(&r.path);
    let inside = ticks.inside(&r.path);
    let mark = match state {
        Tick::All => Some(Icon::Check),
        Tick::Some => Some(Icon::Minus),
        Tick::No => None,
    };
    let flat = lcc_catalog::keywords::one_line(&r.name).to_string();
    let count = r.count.to_string();
    let look_state = if picked {
        State::Selected
    } else if resp.hovered() || resp.dragged() {
        State::Hover
    } else {
        State::Normal
    };
    let painter = ui.painter().clone();
    let d = Draw::new(&painter, s);
    d.row(
        rect,
        &crate::look::Row {
            depth: r.depth.min(255) as u8,
            fold: r.has_children.then_some(r.open),
            tick: Some(mark),
            name: &flat,
            end: &count,
            ..Default::default()
        },
        look_state,
    );
    // the fold
    if r.has_children {
        let tri = Rect::from_center_size(pos2(x0 + g.tick / 2.0, cy), vec2(g.list_row, g.list_row));
        let tr = ui.interact(tri, egui::Id::new(("keyword-list-tri", r.path.to_lowercase())), Sense::click());
        crate::widgets::announce(&tr, crate::i18n::tr(if r.open { "Collapse" } else { "Expand" }));
        register(ui.ctx(), format!("keywordRowToggle:{}", r.path), tri);
        if tr.clicked() && can_fold {
            let key = r.path.to_lowercase();
            if r.open {
                app.ui.keyword_list_open.retain(|o| !same(o, &key));
            } else {
                app.ui.keyword_list_open.push(key);
            }
        }
    }
    // the tick box: does the selection have it?
    let from = x0 + g.tick + g.step;
    let boxr = Rect::from_min_size(pos2(from, cy - g.tick / 2.0), vec2(g.tick, g.tick));
    let on = !selection.is_empty();
    let sense = if on { Sense::click_and_drag() } else { Sense::hover() };
    let tb = ui.interact(boxr.expand(3.0), egui::Id::new(("keyword-list-tick", r.path.to_lowercase())), sense);
    crate::widgets::announce(&tb, format!("{} {}", crate::i18n::tr("Keyword"), r.path));
    register(ui.ctx(), format!("keywordCheck:{}", r.path), boxr);
    if state == Tick::No && !inside.is_empty() {
        // a dot in the empty box: the selection has a keyword inside this one
        let dot = Rect::from_center_size(boxr.center(), vec2(g.tick / 2.0, g.tick / 2.0));
        ui.painter().circle_filled(dot.center(), g.tick / 4.0, s.ink);
        register(ui.ctx(), format!("keywordInside:{}", r.path), dot);
    }
    let tb = if on {
        let does = crate::i18n::tr(match state {
            Tick::All => "Remove from Selected Photos",
            _ => "Add to Selected Photos",
        });
        match inside_said(inside) {
            Some(said) => tb.on_hover_text(format!("{said}\n{does}")),
            None => tb.on_hover_text(does),
        }
    } else {
        tb
    };
    if tb.clicked() {
        let key = if state == Tick::All { "removeKeywords" } else { "addKeywords" };
        let _ = app.run("photo.setMeta", json!({key: [r.path]}));
    }
    // the count at the right end, and on hover an arrow left of it that shows the photos
    let count_w = d.wide(&count);
    let count_rect = Rect::from_min_size(pos2(rect.right() - g.margin - count_w, rect.top()), vec2(count_w, rect.height()));
    register(ui.ctx(), format!("keywordCount:{}", r.path), count_rect);
    let arrow = Rect::from_center_size(pos2(count_rect.left() - g.pad - g.tick / 2.0, cy), vec2(g.list_row, g.list_row));
    let ar = ui.interact(arrow, egui::Id::new(("keyword-list-show", r.path.to_lowercase())), Sense::click());
    crate::widgets::announce(&ar, crate::i18n::tr("Show photos"));
    register(ui.ctx(), format!("keywordShow:{}", r.path), arrow);
    if resp.hovered() || ar.hovered() {
        d.icon(arrow.center(), g.tick, Icon::ChevronRight, if ar.hovered() { s.ink } else { s.icon });
    }
    if ar.on_hover_text(crate::i18n::tr("Show Photos with Keyword")).clicked() {
        super::left::browse_all_photos(app, true);
        let _ = app.run("library.filter", json!({"keyword": r.path}));
    }
    // marks after the name: where new keywords go (a dot), and the keyword shortcut (+)
    let name_x = x0 + 2.0 * (g.tick + g.step) + 2.0 * g.line;
    let mut after = name_x + d.wide(&flat).min((arrow.left() - name_x).max(0.0));
    if app.session.catalog.default_keyword_parent().as_deref().is_some_and(|k| same(k, &r.path)) {
        let dot = Rect::from_center_size(pos2(after + g.step + 3.0, cy), vec2(6.0, 6.0));
        ui.painter().circle_filled(dot.center(), 3.0, s.accent);
        register(ui.ctx(), format!("keywordDefault:{}", r.path), dot);
        after = dot.right();
    }
    if app.session.keyword_shortcut.iter().any(|k| same(k, &r.path)) {
        let at = Rect::from_min_size(pos2(after + g.step, rect.top()), vec2(g.list_row, rect.height()));
        let plus = d.text(at, egui::Align::Min, cy, crate::look::parts::Text { color: s.accent, ..d.body() }, "+");
        register(ui.ctx(), format!("keywordShortcut:{}", r.path), plus.rect);
    }
    let resp = resp.on_hover_text(r.path.replace('|', " › "));
    if resp.clicked() {
        app.ui.keyword_list_selected = Some(r.path.clone());
    }
    if resp.double_clicked() {
        app.ui.dialog = Some(edit_dialog(app, &r.path));
    }
    crate::widgets::context_menu(&resp, |ui| menu(app, ui, &r.path, selection));
}

/// How many of the keywords inside one are named before the rest are counted.
const INSIDE_NAMED: usize = 4;

/// "Inside: Rome, Venice": the applied keywords inside a keyword, the first few by name.
fn inside_said(inside: &[String]) -> Option<String> {
    let named = inside.iter().take(INSIDE_NAMED).map(String::as_str).collect::<Vec<_>>().join(", ");
    let more = inside.len().saturating_sub(INSIDE_NAMED);
    let names = if more > 0 { format!("{named} {}", crate::i18n::tr_format!("+{n} more", n = more)) } else { named };
    (!inside.is_empty()).then(|| crate::i18n::tr_format!("Inside: {names}", names = names))
}

/// A row while a keyword or photos are dragged: outlined under the pointer when the drop would
/// do something (a keyword never goes inside itself), and a release there does it: nests the
/// keyword inside this one, or gives this keyword to the photos.
fn drop_target(app: &mut LccApp, ui: &mut egui::Ui, rect: Rect, path: &str) {
    let (pointer, released) = ui.input(|i| (i.pointer.latest_pos(), i.pointer.any_released()));
    if !shown_under(ui, rect, pointer) {
        return;
    }
    let t = Tokens::get(ui.ctx());
    let outline = |ui: &egui::Ui| ui.painter().rect_stroke(rect.shrink2(vec2(16.0, 1.0)), 4.0, Stroke::new(1.5, t.accent), StrokeKind::Inside);
    if let Some(k) = app.ui.dragging_keyword.clone() {
        if lcc_catalog::keywords::is_under(path, &k) {
            return;
        }
        outline(ui);
        if released {
            drop_keyword(app, ui.ctx(), &k, Some(path));
        }
    } else if let Some(ids) = app.ui.dragging_photos.clone() {
        outline(ui);
        if released {
            app.ui.dragging_photos = None;
            // the overlay says what changed and how many photos; only a refusal is a toast
            if let Err(e) = app.run("photo.setMeta", json!({"ids": ids, "addKeywords": [path]})) {
                app.toast_error(ui.ctx(), e);
            }
        }
    }
}

/// A keyword's context menu.
fn menu(app: &mut LccApp, ui: &mut egui::Ui, path: &str, selection: &[PhotoId]) {
    let name = path.replace('|', " › ");
    let item = |ui: &mut egui::Ui, id: &str, label: &str, enabled: bool| {
        let r = ui.add_enabled(enabled, egui::Button::new(label));
        register(ui.ctx(), format!("keywordMenu:{id}"), r.rect);
        r.clicked()
    };
    if item(ui, "create", &crate::i18n::tr_format!("Create Keyword Tag Inside “{name}”…", name = name), true) {
        let mut d = create_dialog(app);
        if let Dialog::KeywordTag { parent, inside, .. } = &mut d {
            *parent = Some(path.to_string());
            *inside = true;
        }
        app.ui.dialog = Some(d);
    }
    if item(ui, "edit", crate::i18n::tr("Edit Keyword Tag…"), true) {
        app.ui.dialog = Some(edit_dialog(app, path));
    }
    let is_default = app.session.catalog.default_keyword_parent().as_deref().is_some_and(|k| same(k, path));
    let label = format!("{}{}", if is_default { "✓ " } else { "" }, crate::i18n::tr("Put New Keywords Inside This Keyword"));
    if item(ui, "defaultParent", &label, true) {
        let _ = app.run("keyword.setDefaultParent", json!({"keyword": if is_default { serde_json::Value::Null } else { json!(path) }}));
    }
    let in_shortcut = app.session.keyword_shortcut.iter().any(|k| same(k, path));
    let label = format!("{}{}", if in_shortcut { "✓ " } else { "" }, crate::i18n::tr("Use This as Keyword Shortcut"));
    if item(ui, "keywordShortcut", &label, true) {
        let keywords: Vec<&str> = if in_shortcut { Vec::new() } else { vec![path] };
        let _ = app.run("keyword.setShortcut", json!({"keywords": keywords}));
    }
    ui.separator();
    let some = !selection.is_empty();
    if item(ui, "add", crate::i18n::tr("Add to Selected Photos"), some) {
        let _ = app.run("photo.setMeta", json!({"addKeywords": [path]}));
    }
    if item(ui, "remove", crate::i18n::tr("Remove from Selected Photos"), some) {
        let _ = app.run("photo.setMeta", json!({"removeKeywords": [path]}));
    }
    if item(ui, "show", crate::i18n::tr("Show Photos with Keyword"), true) {
        super::left::browse_all_photos(app, true);
        let _ = app.run("library.filter", json!({"keyword": path}));
    }
    ui.separator();
    if item(ui, "purge", crate::i18n::tr("Purge Unused Keywords"), true) {
        let _ = app.run("keyword.purgeUnused", json!({}));
    }
    if item(ui, "delete", crate::i18n::tr("Delete Keyword…"), true) {
        app.ui.dialog = Some(delete_dialog(app, path));
    }
}

/// Create Keyword Tag: inside the keyword picked in the list, else the default parent.
pub(crate) fn create_dialog(app: &LccApp) -> Dialog {
    let picked = app.ui.keyword_list_selected.clone().filter(|k| app.session.catalog.has_keyword(k));
    create_dialog_inside(app, picked)
}

/// Create Keyword Tag for a keyword inside `parent`, else inside the default parent (Put New
/// Keywords Inside This Keyword), else at the top level.
pub(crate) fn create_dialog_inside(app: &LccApp, parent: Option<String>) -> Dialog {
    let parent = parent.or_else(|| app.session.catalog.default_keyword_parent());
    let d = KeywordInfo::default();
    Dialog::KeywordTag {
        editing: None,
        name: String::new(),
        inside: parent.is_some(),
        parent,
        synonyms: String::new(),
        include_on_export: d.include_on_export,
        export_containing: d.export_containing,
        export_synonyms: d.export_synonyms,
        person: d.person,
        add_to_selected: false,
        reveal: false,
    }
}

/// Edit Keyword Tag for `path`, showing its name and attributes.
pub(crate) fn edit_dialog(app: &LccApp, path: &str) -> Dialog {
    let path = app.session.catalog.keyword_path(path).unwrap_or_else(|| path.to_string());
    let info = app.session.catalog.keyword_info(&path).cloned().unwrap_or_default();
    Dialog::KeywordTag {
        name: path.rsplit('|').next().unwrap_or(&path).to_string(),
        editing: Some(path),
        parent: None,
        inside: false,
        synonyms: info.synonyms.join(", "),
        include_on_export: info.include_on_export,
        export_containing: info.export_containing,
        export_synonyms: info.export_synonyms,
        person: info.person,
        add_to_selected: false,
        reveal: false,
    }
}

/// Delete Keyword, saying how many photos have it.
pub(crate) fn delete_dialog(app: &LccApp, path: &str) -> Dialog {
    let keyword = app.session.catalog.keyword_path(path).unwrap_or_else(|| path.to_string());
    let count = app
        .session
        .catalog
        .photos()
        .filter(|p| p.in_library() && p.meta.keywords.iter().any(|k| lcc_catalog::keywords::is_under(k, &keyword)))
        .count();
    Dialog::DeleteKeyword { keyword, count }
}

/// One row of the Keyword List as drawn.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Row {
    pub path: String,
    pub name: String,
    /// Levels below the top (0 = a top-level keyword).
    pub depth: usize,
    pub count: usize,
    pub has_children: bool,
    /// Its children are shown.
    pub open: bool,
}

/// The rows to draw: the tree with its levels open as `open` says (by path, any case). With a
/// `filter`, the keywords whose name contains it (any case) and the keywords containing them,
/// opened so that they show.
pub(crate) fn rows(tree: &[KeywordNode], filter: &str, open: &dyn Fn(&str) -> bool) -> Vec<Row> {
    let filter = filter.trim().to_lowercase();
    let mut out = Vec::new();
    add_rows(tree, 0, &filter, open, &mut out);
    out
}

/// A node holds a match: its name, or a name below it.
fn holds(n: &KeywordNode, filter: &str) -> bool {
    n.name.to_lowercase().contains(filter) || n.children.iter().any(|c| holds(c, filter))
}

fn add_rows(nodes: &[KeywordNode], depth: usize, filter: &str, open: &dyn Fn(&str) -> bool, out: &mut Vec<Row>) {
    for n in nodes {
        // filtering: a match, or a keyword containing one, opened down to it
        let below = n.children.iter().any(|c| holds(c, filter));
        if !filter.is_empty() && !below && !n.name.to_lowercase().contains(filter) {
            continue;
        }
        let is_open = if filter.is_empty() { open(&n.path) } else { below };
        out.push(Row { path: n.path.clone(), name: n.name.clone(), depth, count: n.count, has_children: !n.children.is_empty(), open: is_open });
        if is_open {
            add_rows(&n.children, depth + 1, filter, open, out);
        }
    }
}

/// Whether the selected photos have a keyword: the tick box's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tick {
    /// None of them (or nothing is selected).
    No,
    /// Some of them: the box shows a dash.
    Some,
    /// All of them.
    All,
}

/// How many of a selection's photos have each keyword itself, counted once per selection (and
/// library change) rather than per row and frame: a long list with thousands of photos selected
/// stays fast.
#[derive(Debug, Default)]
pub(crate) struct Ticks {
    photos: usize,
    /// Photos with it, by cleaned lower-case keyword.
    counts: std::collections::HashMap<String, usize>,
    /// Keywords some photo has a keyword below (but maybe not the keyword itself), cleaned and
    /// lower-case: their box shows a dash.
    above: std::collections::HashSet<String>,
    /// The applied keywords inside each keyword (by cleaned lower-case keyword): their own names,
    /// in order, each once. What a folded keyword's box says of what it holds.
    inside: std::collections::HashMap<String, Vec<String>>,
}

/// How many levels up from a photo's keyword the dash reaches: a bound on the walk for hostile
/// keyword paths.
const MAX_LEVELS: usize = 64;

impl Ticks {
    pub(crate) fn of(catalog: &Catalog, photos: &[PhotoId]) -> Ticks {
        let photos = super::keywording::distinct(catalog, photos);
        let mut counts: std::collections::HashMap<String, usize> = Default::default();
        // (each keyword as it was first written, to name it by)
        let mut shown: std::collections::HashMap<String, String> = Default::default();
        let mut seen = std::collections::HashSet::new();
        let mut above = std::collections::HashSet::new();
        for p in &photos {
            seen.clear();
            for k in &p.meta.keywords {
                let clean = lcc_catalog::keywords::clean(k);
                let key = clean.to_lowercase();
                let mut up = key.as_str();
                for _ in 0..MAX_LEVELS {
                    let Some(i) = up.rfind('|') else { break };
                    up = up.get(..i).unwrap_or_default();
                    if !above.insert(up.to_string()) {
                        break; // this one and the levels above it are in already
                    }
                }
                if seen.insert(key.clone()) {
                    *counts.entry(key.clone()).or_default() += 1;
                    shown.entry(key).or_insert(clean);
                }
            }
        }
        // every keyword above an applied one holds it: worked out here, once per selection, from the
        // keywords the selection has (not per row and frame)
        let mut inside: std::collections::HashMap<String, Vec<String>> = Default::default();
        let mut applied: Vec<(&String, &String)> = shown.iter().collect();
        applied.sort();
        for (key, as_written) in applied {
            let name = as_written.rsplit('|').next().unwrap_or(as_written);
            for (at, _) in key.match_indices('|') {
                let Some(above) = key.get(..at) else { continue };
                let names = inside.entry(above.to_string()).or_default();
                if !names.iter().any(|n| same(n, name)) {
                    names.push(name.to_string());
                }
            }
        }
        Ticks { photos: photos.len(), counts, above, inside }
    }

    /// The applied keywords inside `path` (their own names): what the selection has of the
    /// keywords below it, at any depth. Empty for a keyword with nothing applied inside.
    pub(crate) fn inside(&self, path: &str) -> &[String] {
        self.inside.get(&lcc_catalog::keywords::clean(path).to_lowercase()).map_or(&[], Vec::as_slice)
    }

    /// The tick box of `path`: ticked when every photo has the keyword itself (any case); a dash
    /// when some do, or when a photo has only a keyword below it (clicking the dash adds the
    /// keyword itself, as any dash does).
    pub(crate) fn tick(&self, path: &str) -> Tick {
        let key = lcc_catalog::keywords::clean(path).to_lowercase();
        match self.counts.get(&key).copied().unwrap_or(0) {
            0 if self.photos > 0 && self.above.contains(&key) => Tick::Some,
            0 => Tick::No,
            n if n >= self.photos => Tick::All,
            _ => Tick::Some,
        }
    }
}

/// The keyword is in the tree (any case).
fn in_tree(tree: &[KeywordNode], path: &str) -> bool {
    tree.iter().any(|n| same(&n.path, path) || (lcc_catalog::keywords::is_under(path, &n.path) && in_tree(&n.children, path)))
}

/// The labels the Keyword List and its dialogs pass to `tr` through variables, out of reach of a
/// literal search: the translation gaps report (`i18n`) checks them.
#[cfg(test)]
pub(crate) const VARIABLE_LABELS: &[&str] = &[
    "Include on Export",
    "Export Containing Keywords",
    "Export Synonyms",
    "Person",
    "Merge Keywords",
    "No keywords yet",
    "No keywords match",
    "Add to Selected Photos",
    "Remove from Selected Photos",
    "Keywords",
    "& Containing",
    "Will Export",
    "No keywords are exported",
    "Add to All Selected Photos",
    "Set name",
    "Edit Set…",
    "Edit Keyword Set",
    "A keyword set needs a name",
    "Recent Keywords",
    "Keywords (⌥1–⌥9)",
    "Save as a new set",
    "Import Keywords…",
    "Export Keywords…",
];

#[cfg(test)]
mod tests {
    use lcc_catalog::{Op, Photo, Source};

    use super::*;

    fn library(keywords: &[&[&str]]) -> (Catalog, Vec<PhotoId>) {
        let mut c = Catalog::new();
        let mut ids = Vec::new();
        for k in keywords {
            let id = c.alloc_photo_id();
            let mut p = Photo::new(id, Source::Demo { scene: 1 }, "a.jpg", "JPEG", 3, 2, "2026-01-01");
            p.meta.keywords = k.iter().map(|s| s.to_string()).collect();
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            ids.push(id);
        }
        (c, ids)
    }

    fn shown(rows: &[Row]) -> Vec<(String, usize, usize)> {
        rows.iter().map(|r| (r.path.clone(), r.depth, r.count)).collect()
    }

    /// The list shows the top level, and the keywords below a level once it is open.
    #[test]
    fn the_list_shows_the_levels_that_are_open() {
        let (c, _) = library(&[&["travel|Italy|Rome", "beach"], &["travel|Spain"]]);
        let tree = c.keyword_tree();
        let closed = rows(&tree, "", &|_| false);
        assert_eq!(shown(&closed), [("beach".to_string(), 0, 1), ("travel".to_string(), 0, 2)]);
        assert!(closed[1].has_children && !closed[1].open && !closed[0].has_children);
        let open = rows(&tree, "", &|p| p.eq_ignore_ascii_case("TRAVEL"));
        assert_eq!(
            shown(&open),
            [("beach".to_string(), 0, 1), ("travel".to_string(), 0, 2), ("travel|Italy".to_string(), 1, 1), ("travel|Spain".to_string(), 1, 1)]
        );
    }

    /// Offline category suggestions connect leaf tags repeatedly used on the same photos, without
    /// changing the catalog while the proposal is built.
    #[test]
    fn cooccurrence_suggestions_are_review_only() {
        let (catalog, _) = library(&[&["Nature|Fern", "Nature|Moss"], &["Nature|Fern", "Nature|Moss"]]);
        let before = catalog.keyword_tree();
        let groups = suggest_categories(&catalog);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].keywords.iter().map(|member| member.path.as_str()).collect::<Vec<_>>(), ["Nature|Fern", "Nature|Moss"]);
        assert!(groups[0].included && groups[0].keywords.iter().all(|member| member.included));
        assert_eq!(catalog.keyword_tree(), before, "suggestions do not modify the catalog");
    }

    /// Word-count grouping flattens the existing hierarchy into stable, read-only buckets, keeps
    /// full paths for row actions, and filters matching names without losing the buckets.
    #[test]
    fn word_count_groups_existing_keywords_without_changing_their_paths() {
        let (c, _) = library(&[&["golden hour", "Places|New York City", "Birds|red fox"]]);
        let tree = c.keyword_tree();
        let groups = word_count_groups(&tree, "");
        assert_eq!(groups.iter().map(|(count, rows)| (*count, rows.len())).collect::<Vec<_>>(), [(1, 2), (2, 2), (3, 1)]);
        assert_eq!(
            groups.iter().flat_map(|(_, rows)| rows.iter().map(|row| row.path.as_str())).collect::<Vec<_>>(),
            ["Birds", "Places", "golden hour", "Birds|red fox", "Places|New York City"]
        );
        assert!(groups.iter().flat_map(|(_, rows)| rows).all(|row| row.depth == 0 && !row.has_children));
        let filtered = word_count_groups(&tree, "red");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].0, 2);
        assert_eq!(filtered[0].1[0].path, "Birds|red fox");
        assert!(c.has_keyword("Places|New York City"), "the view does not change catalog hierarchy");
    }

    /// Filtering shows the keywords whose name holds the text, whatever its case, with the keywords
    /// containing them opened down to them; keywords below a match aren't shown unless they match.
    #[test]
    fn filtering_shows_the_matches_with_their_parents() {
        let (c, _) = library(&[&["travel|Italy|Rome", "travel|Spain|Ronda", "beach"]]);
        let tree = c.keyword_tree();
        let found = rows(&tree, "RO", &|_| false);
        assert_eq!(
            found.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
            ["travel", "travel|Italy", "travel|Italy|Rome", "travel|Spain", "travel|Spain|Ronda"]
        );
        assert!(found.iter().filter(|r| r.has_children).all(|r| r.open));
        assert_eq!(rows(&tree, "italy", &|_| false).iter().map(|r| r.path.as_str()).collect::<Vec<_>>(), ["travel", "travel|Italy"]);
        assert!(rows(&tree, "lisbon", &|_| false).is_empty());
    }

    /// The tick box: ticked when every selected photo has the keyword itself, a dash when some do,
    /// empty when none do or nothing is selected. Counted once per selection.
    #[test]
    fn the_tick_box_says_how_many_selected_photos_have_the_keyword() {
        let (c, ids) = library(&[&["Travel|Italy"], &["travel|italy", "beach"], &["travel|spain"]]);
        assert_eq!(Ticks::of(&c, &ids[..2]).tick("travel|Italy"), Tick::All, "whatever the case");
        let all = Ticks::of(&c, &ids);
        assert_eq!(all.tick("travel|Italy"), Tick::Some);
        assert_eq!(all.tick("travel"), Tick::Some, "a keyword below gives its parents a dash");
        assert_eq!(Ticks::of(&c, &ids[..2]).tick("travel"), Tick::Some, "not a tick: no photo has the parent itself");
        assert_eq!(all.tick("travel|Italy|Rome"), Tick::No, "nor does it mark the keywords below it");
        assert_eq!(Ticks::of(&c, &[]).tick("beach"), Tick::No);
        assert_eq!(Ticks::of(&c, &ids[2..]).tick("beach"), Tick::No);
        // any letter's case, not only ASCII; a photo with it twice counts once
        let (c, ids) = library(&[&["Ärzte", "ÄRZTE"], &[]]);
        assert_eq!(Ticks::of(&c, &ids).tick("ärzte"), Tick::Some);
    }

    /// Given photos that have keywords inside other keywords, when the list is asked what is
    /// inside a keyword for the selection, then every keyword above an applied one names it (by
    /// its own name, once, in order), whichever case it was written in and however deep; a keyword
    /// with nothing applied inside, a keyword that is itself the applied one, and an empty
    /// selection name nothing.
    #[test]
    fn a_keyword_names_the_applied_keywords_inside_it() {
        let (c, ids) = library(&[&["Travel|Italy|Rome", "beach"], &["travel|italy|venice", "travel|Spain"], &["travel|italy|ROME"]]);
        let all = Ticks::of(&c, &ids);
        assert_eq!(all.inside("travel"), ["Italy|Rome", "Italy|venice", "Spain"].map(|k| k.rsplit('|').next().unwrap()));
        assert_eq!(all.inside("Travel|Italy"), ["Rome", "venice"]);
        assert_eq!(all.inside("travel|italy|rome"), [] as [&str; 0], "nothing is inside the applied keyword itself");
        assert_eq!(all.inside("travel|spain"), [] as [&str; 0]);
        assert_eq!(all.inside("beach"), [] as [&str; 0]);
        assert_eq!(all.inside("weddings"), [] as [&str; 0], "a keyword no photo has anything of");
        // the selection decides: the third photo alone has nothing of Spain or Venice
        assert_eq!(Ticks::of(&c, &ids[2..]).inside("travel"), ["ROME"]);
        assert_eq!(Ticks::of(&c, &[]).inside("travel"), [] as [&str; 0]);
        // a keyword applied itself and with one inside: the tick is its own, and what is inside is still named
        let (c, ids) = library(&[&["travel", "travel|Italy"]]);
        let t = Ticks::of(&c, &ids);
        assert_eq!((t.tick("travel"), t.inside("travel")), (Tick::All, &["Italy".to_string()][..]));
        // a name that only starts like another is not inside it
        let (c, ids) = library(&[&["travelling|Rome"]]);
        assert_eq!(Ticks::of(&c, &ids).inside("travel"), [] as [&str; 0]);
    }
}
