use crate::popup_typeahead::PopupItems;
use crate::widgets::FollowFocus as _;
use egui::{Id, Rect, RichText, Sense, pos2, vec2};
use lcc_catalog::{Album, AlbumId};
use lcc_engine::LibrarySource;
use serde_json::json;

use crate::LccApp;
use crate::theme::Tokens;
use crate::widgets::register;

const WIDTH: f32 = 320.0;

const MAX_DEPTH: usize = 8;

fn open_id() -> Id {
    Id::new("modern-sources-open")
}

pub(crate) fn is_open(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(open_id()).unwrap_or(false))
}

pub(crate) fn set_open(ctx: &egui::Context, on: bool) {
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| {
        d.insert_temp(open_id(), on);
        d.insert_temp(Id::new("modern-sources-toggled"), frame);
    });
}

pub(crate) fn owns_tap(ctx: &egui::Context, p: egui::Pos2) -> bool {
    let (header, toggled) =
        ctx.data(|d| (d.get_temp::<Rect>(Id::new("modern-sources-header")), d.get_temp::<u64>(Id::new("modern-sources-toggled"))));
    is_open(ctx) || toggled == Some(ctx.cumulative_frame_nr()) || header.is_some_and(|h| h.contains(p))
}

pub(crate) fn title(app: &mut LccApp, ui: &mut egui::Ui, title_rect: Rect, header: Rect) {
    let t = Tokens::get(ui.ctx());

    let c = pos2(title_rect.right() + 12.0, header.center().y + 1.0);
    let chevron = Rect::from_center_size(c, vec2(10.0, 6.0));
    ui.painter().add(egui::Shape::convex_polygon(
        vec![pos2(chevron.left(), chevron.top()), pos2(chevron.right(), chevron.top()), pos2(c.x, chevron.bottom())],
        t.text_dim,
        egui::Stroke::NONE,
    ));
    let hit = title_rect.union(chevron).expand2(vec2(8.0, 6.0));
    let r = ui.interact(hit, Id::new("modern-sources-title"), Sense::click()).on_hover_text(crate::i18n::tr("Show a collection"));

    // (Modern's canvas lies over the grid and may take the click, so the pointer is read too; not where something else,
    // such as Settings, a menu or a popup, is in front of the title)
    let at = ui.input(|i| if i.pointer.primary_clicked() { i.pointer.interact_pos() } else { None });
    let tapped = at.is_some_and(|p| hit.contains(p) && ui.ctx().layer_id_at(p).is_none_or(|l| l == ui.layer_id()));
    register(ui.ctx(), "button:modernSources", hit);
    ui.ctx().data_mut(|d| {
        d.insert_temp(Id::new("modern-sources-title"), hit);
        d.insert_temp(Id::new("modern-sources-header"), header);
    });

    let frame = ui.ctx().cumulative_frame_nr();
    let last = ui.ctx().data(|d| d.get_temp::<u64>(Id::new("modern-sources-toggled")));
    if (r.clicked() || tapped) && last != Some(frame) {
        set_open(ui.ctx(), !is_open(ui.ctx()));
    }
    // the list is a layer of its own: left open it would lie over a dialog
    if is_open(ui.ctx()) && crate::keyboard::modal_open(app) {
        set_open(ui.ctx(), false);
    }
    if is_open(ui.ctx()) {
        picker(app, ui.ctx(), pos2(header.left() + 12.0, header.bottom()));
    }
}

struct Item {
    kind: Option<AlbumId>,
    fixed: Option<(&'static str, LibrarySource)>,
    label: String,
    depth: usize,
    heading: bool,
}

fn tree(albums: &[&Album], parent: Option<AlbumId>, depth: usize, out: &mut Vec<Item>) {
    if depth > MAX_DEPTH {
        return;
    }
    let mut here: Vec<&&Album> = albums.iter().filter(|a| a.parent == parent).collect();
    here.sort_by_cached_key(|a| (!a.folder, lcc_catalog::names::name_key(&a.name)));
    for a in here {
        let at = out.len();
        out.push(Item { kind: (!a.folder).then_some(a.id), fixed: None, label: a.name.clone(), depth, heading: a.folder });
        if a.folder {
            tree(albums, Some(a.id), depth + 1, out);

            if out.len() == at + 1 {
                out.truncate(at);
            }
        }
    }
}

fn items(app: &LccApp) -> Vec<Item> {
    let fixed = [
        ("all", LibrarySource::All, "All Photographs"),
        ("picks", LibrarySource::Picks, "Picks"),
        ("memories", LibrarySource::Memories, "On This Day"),
        ("recentlyAdded", LibrarySource::RecentlyAdded, "Recently Added"),
        ("recentlyDeleted", LibrarySource::RecentlyDeleted, "Recently Deleted"),
    ];
    let mut out: Vec<Item> = fixed
        .into_iter()
        .map(|(k, s, label)| Item { kind: None, fixed: Some((k, s)), label: crate::i18n::tr(label).to_string(), depth: 0, heading: false })
        .collect();
    let albums: Vec<&Album> = app.session.catalog.albums().filter(|a| !a.quick).collect();
    let mut tail = Vec::new();
    tree(&albums, None, 0, &mut tail);
    if !tail.is_empty() {
        out.push(Item { kind: None, fixed: None, label: crate::i18n::tr("Collections").to_string(), depth: 0, heading: true });
        out.extend(tail.into_iter().map(|mut i| {
            i.depth += 1;
            i
        }));
    }
    out
}

fn picker(app: &mut LccApp, ctx: &egui::Context, at: egui::Pos2) {
    let t = Tokens::get(ctx);
    let screen = ctx.content_rect();
    let width = WIDTH.min(screen.width() - 24.0).max(160.0);
    let max_h = (screen.bottom() - at.y - 24.0).max(160.0);
    let list = items(app);
    use crate::source_pick::Section;
    let session = &app.session;
    let mut chosen: Option<(Section, serde_json::Value, egui::Response)> = None;
    let area = egui::Area::new(Id::new("modern-sources")).order(egui::Order::Foreground).fixed_pos(at).show(ctx, |ui| {
        egui::Frame::popup(ui.style()).show(ui, |ui| {
            ui.set_width(width);
            egui::ScrollArea::vertical().max_height(max_h).show_following(ui, |ui| {
                for (n, it) in list.iter().enumerate() {
                    let indent = it.depth as f32 * 14.0;
                    if it.heading {
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.add_space(indent);
                            ui.label(RichText::new(&it.label).size(11.5).strong().color(t.text_label));
                        });
                        continue;
                    }
                    let on = match (it.fixed, it.kind) {
                        (Some((_, s)), _) => crate::source_pick::source_shown(session, s),
                        (_, Some(id)) => crate::source_pick::album_shown(session, id),
                        _ => false,
                    };
                    let r = ui
                        .horizontal(|ui| {
                            ui.add_space(indent);

                            ui.with_layout(egui::Layout::top_down_justified(egui::Align::LEFT), |ui| {
                                ui.spacing_mut().button_padding.y = 8.0;
                                ui.pick_label(on, RichText::new(&it.label).size(15.0))
                            })
                            .inner
                        })
                        .inner;
                    let key = match (it.fixed, it.kind) {
                        (Some((k, _)), _) => k.to_string(),
                        (_, Some(id)) => format!("album{}", id.0),
                        _ => n.to_string(),
                    };
                    register(ui.ctx(), format!("button:modernSource-{key}"), r.rect);
                    let (section, params) = match (it.fixed, it.kind) {
                        (Some((k, _)), _) => (Section::Catalog, json!({"kind": k})),
                        (_, Some(id)) => (Section::Collections, json!({"kind": "album", "id": id.0})),
                        _ => continue,
                    };
                    crate::source_pick::drawn(ui.ctx(), section, &params);
                    if r.clicked() {
                        chosen = Some((section, params, r));
                    }
                }
            });
        });
    });
    register(ctx, "panel:modernSources", area.response.rect);

    let outside = ctx.input(|i| i.pointer.any_click() && i.pointer.interact_pos().is_some_and(|p| !area.response.rect.contains(p)));
    let title = ctx.data(|d| d.get_temp::<Rect>(Id::new("modern-sources-title")));
    let on_title = ctx.input(|i| i.pointer.interact_pos()).is_some_and(|p| title.is_some_and(|r| r.contains(p)));
    if let Some((section, params, r)) = chosen {
        // Cmd or Shift picks more than one: the list stays open for the next
        let more = crate::source_pick::adds(ctx);
        if !more {
            set_open(ctx, false);
        }
        crate::source_pick::clicked(app, &r, section, params);
    } else if outside && !on_title {
        set_open(ctx, false);
    }
}
