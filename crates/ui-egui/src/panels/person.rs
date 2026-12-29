//! A person's page in the People view: only cropped faces, never whole photos. First the faces already named, then a
//! "More" section with the unnamed faces that look like them (best first), to be confirmed one at a time or in a
//! user-chosen batch. Ctrl/⌘-click (or Shift-click for a range, or the tick at a tile's corner) selects "More" faces;
//! a bar then assigns them all to someone else (typing offers the people already named, or creates a new one) or
//! rejects them (`faces.nameFaces`, `faces.ignore`: one undo step each). A tile's context menu does the same for one face.
//!
//! The engine does the looking (`faces.person`); this draws it. Only the rows on screen ask for a face render.

use crate::popup_typeahead::PopupItems;
use crate::widgets::FollowFocus as _;
use std::sync::Arc;

use egui::{Align2, Color32, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2};
use serde_json::{Value, json};

use crate::LccApp;
use crate::json_ext::JsonExt;
use crate::theme::Tokens;
use crate::widgets::register;

const PAD: f32 = 20.0;
const SECTION_H: f32 = 56.0;

/// One face: which photo, which of its regions, the display crop (`rect`), the exact catalog
/// region box (`region_rect`, for validated confirmed-face commands), and (for "More") how alike.
#[derive(Clone, Debug, PartialEq)]
pub struct Face {
    pub photo: u64,
    pub index: usize,
    pub rect: lcc_geom::Rect,
    pub region_rect: lcc_geom::Rect,
    pub score: f32,
}

/// Summary of the persisted trained identity prototype for this person (if trained).
#[derive(Clone, Debug, PartialEq)]
pub struct PrototypeInfo {
    /// The confirmed faces recognition matches them against.
    pub faces: usize,
    /// The faces the training chose, embedded or not.
    pub selected: usize,
    /// The confirmed faces the training left out of matching (a cap, or a picked subset).
    pub excluded: usize,
    pub trained_at: String,
    /// A face the training used has since been renamed, moved or removed: the prototype no longer fits the
    /// person's faces, and retraining brings it back in line.
    pub stale: bool,
}

/// What `faces.person` said about one person.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PersonPage {
    pub name: String,
    pub total: usize,
    pub confirmed: Vec<Face>,
    pub more: Vec<Face>,
    /// Recognition is on, so an empty "More" means "none yet" and not "not looking".
    pub ready: bool,
    pub pending: usize,
    pub prototype: Option<PrototypeInfo>,
}

fn face_of(v: &Value) -> Option<Face> {
    let rect = |r: &Value| Some(lcc_geom::Rect { x0: r["x0"].as_f64()?, y0: r["y0"].as_f64()?, x1: r["x1"].as_f64()?, y1: r["y1"].as_f64()? });
    let raw_rect = rect(&v["rect"]);
    let view_rect = rect(&v["view"]);
    // shown by the detector's box when the scan has one: every face equally close
    let display = view_rect.or(raw_rect)?;
    let region = raw_rect.unwrap_or(display);
    Some(Face {
        photo: v["photo"].as_u64()?,
        index: usize::try_from(v["index"].as_u64()?).ok()?,
        rect: display,
        region_rect: region,
        score: v["score"].as_f64().unwrap_or(0.0) as f32,
    })
}

/// The engine's answer as a page (anything that does not make sense is left out).
pub fn parse(v: &Value) -> PersonPage {
    let faces = |k: &str| v[k].as_array().map(|a| a.iter().filter_map(face_of).collect()).unwrap_or_default();
    let prototype = v.get("prototype").filter(|p| p.is_object()).and_then(|p| {
        let faces = usize::try_from(p["faces"].as_u64()?).ok()?;
        let selected = usize::try_from(p["selected"].as_u64().unwrap_or(faces as u64)).ok().unwrap_or(faces);
        let excluded = usize::try_from(p["excluded"].as_u64().unwrap_or(0)).unwrap_or(0);
        let trained_at = p["trainedAt"].as_str().unwrap_or("").to_string();
        let stale = p["stale"].as_bool().unwrap_or(false);
        Some(PrototypeInfo { faces, selected, excluded, trained_at, stale })
    });
    PersonPage {
        name: v["name"].as_str().unwrap_or("").to_string(),
        total: v["total"].as_u64().map_or(0, |n| usize::try_from(n).unwrap_or(0)),
        confirmed: faces("confirmed"),
        more: faces("more"),
        ready: v["ready"] == true,
        pending: v["pendingPhotos"].as_u64().map_or(0, |n| usize::try_from(n).unwrap_or(0)),
        prototype,
    }
}

/// Forgets the cached face lists when the library filter changed since they were asked for, so they follow the sidebar.
pub(crate) fn follow_filter(app: &mut LccApp) {
    // the sidebar's source (a folder, a collection) as well as the filter (issue #685)
    let now = app.session.people_filter();
    match &app.caches.faces_filter {
        Some(was) if *was == now => {}
        Some(_) => {
            app.caches.unnamed = None;
            app.caches.person_page = None;
            app.caches.faces_filter = Some(now);
        }
        None => app.caches.faces_filter = Some(now),
    }
}

/// The page for `name`, asked for again only when the catalog or the sort changed, or (while the scan runs) at most
/// once a second as it learns more faces.
fn page_for(app: &mut LccApp, name: &str, now: f64) -> Arc<PersonPage> {
    follow_filter(app);
    let (rev, indexed, sort) = (app.session.catalog.revision, app.caches.faces_indexed, app.ui.person_sort);
    if let Some((n, r, i, at, cached_sort, page)) = &app.caches.person_page
        && n == name
        && *r == rev
        && *cached_sort == sort
        && (*i == indexed || now - *at < 1.0)
    {
        return page.clone();
    }
    let v = app.session.execute("faces.person", &json!({"name": name, "scope": "filter", "sort": sort.id()})).unwrap_or(Value::Null);
    let page = Arc::new(parse(&v));
    app.caches.person_page = Some((name.to_string(), rev, indexed, now, sort, page.clone()));
    page
}

#[derive(PartialEq)]
enum Hit {
    Nothing,
    Open,
    Confirm,
    ConfirmAbove,
    Dismiss,
    /// Ctrl/⌘-click or the tick on a "More" tile: add or take away from the selection; `true` with Shift: a range.
    Select(bool),
    /// Ctrl/⌘-click, Shift-click, or corner tick on a Confirmed tile.
    SelectConfirmed(bool),
    /// Confirmed face context menu: train prototype from this face.
    TrainConfirmedOne,
    /// Confirmed face context menu: open Face Maintenance for this face.
    MaintainConfirmedOne,
    /// The context menu's "Assign to Someone Else…": select this face alone and type a name.
    AssignOne,
    /// The context menu's "Reject".
    RejectOne,
}

/// What the name box offers for `typed`: the people already named whose name holds it (those starting with it first,
/// at most eight, not `current`), and the name to create when nobody has that name yet.
pub(crate) fn assign_offers(people: &[String], typed: &str, current: &str) -> (Vec<String>, Option<String>) {
    let typed = typed.trim();
    if typed.is_empty() {
        return (Vec::new(), None);
    }
    let low = typed.to_lowercase();
    let current = current.trim().to_lowercase();
    let mut hits: Vec<&String> = people.iter().filter(|p| p.to_lowercase().contains(&low) && p.trim().to_lowercase() != current).collect();
    hits.sort_by_key(|p| !p.to_lowercase().starts_with(&low));
    let offers = hits.into_iter().take(8).cloned().collect();
    let exists = people.iter().any(|p| p.trim().to_lowercase() == low);
    (offers, (!exists && low != current).then(|| typed.to_string()))
}

/// The name Return assigns for `typed`: an existing person's own spelling when the name matches one, else the typed
/// name (a new person). `None` for nothing, or for the page's own person.
pub(crate) fn assign_target(people: &[String], typed: &str, current: &str) -> Option<String> {
    let typed = typed.trim();
    let low = typed.to_lowercase();
    if typed.is_empty() || low == current.trim().to_lowercase() {
        return None;
    }
    Some(people.iter().find(|p| p.trim().to_lowercase() == low).cloned().unwrap_or_else(|| typed.to_string()))
}

fn faces_json(faces: &[(u64, usize)]) -> Value {
    Value::Array(faces.iter().map(|(photo, index)| json!({"photo": photo, "index": index})).collect())
}

fn clear_selection(app: &mut LccApp) {
    app.ui.person_selected.clear();
    app.ui.person_assign.clear();
    app.ui.person_anchor = None;
    app.ui.person_assign_focus = false;
}

pub(crate) fn clear_confirmed_selection(app: &mut LccApp) {
    app.ui.person_confirmed_selected.clear();
    app.ui.person_confirmed_anchor = None;
}

fn confirmed_face_area(f: &Face) -> f64 {
    let w = (f.region_rect.x1 - f.region_rect.x0).max(0.0);
    let h = (f.region_rect.y1 - f.region_rect.y0).max(0.0);
    let area = w * h;
    if area.is_finite() { area } else { 0.0 }
}

/// Toggle confirmed face `i` of `confirmed`, or with `range` select every confirmed face from the
/// anchor through `i` (Shift-click).
pub(crate) fn select_confirmed(app: &mut LccApp, confirmed: &[Face], i: usize, range: bool) {
    let Some(f) = confirmed.get(i) else { return };
    match app.ui.person_confirmed_anchor.filter(|_| range) {
        Some(a) => {
            for f in confirmed.get(a.min(i)..=a.max(i)).unwrap_or_default() {
                app.ui.person_confirmed_selected.insert((f.photo, f.index));
            }
        }
        None => {
            let key = (f.photo, f.index);
            if !app.ui.person_confirmed_selected.remove(&key) {
                app.ui.person_confirmed_selected.insert(key);
            }
            app.ui.person_confirmed_anchor = Some(i);
        }
    }
}

/// Select the top `count` largest confirmed faces (by region area) for high-count prototype training.
pub(crate) fn select_top_confirmed(app: &mut LccApp, confirmed: &[Face], count: usize) {
    let mut ranked: Vec<(f64, u64, usize)> = confirmed.iter().map(|f| (confirmed_face_area(f), f.photo, f.index)).collect();
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| (a.1, a.2).cmp(&(b.1, b.2))));
    app.ui.person_confirmed_selected.clear();
    for (_, photo, index) in ranked.into_iter().take(count) {
        app.ui.person_confirmed_selected.insert((photo, index));
    }
    app.ui.person_confirmed_anchor = None;
}

/// Snapshot of selected confirmed faces with exact catalog `rect` coordinates, ready for
/// `faces.maintain`, `faces.trainPrototypes`, or `dialog.faceMaintenance`.
pub(crate) fn confirmed_selection_snapshot(confirmed: &[Face], selected: &std::collections::HashSet<(u64, usize)>) -> Vec<Value> {
    let mut out: Vec<(&Face, (u64, usize))> =
        confirmed.iter().filter(|f| selected.contains(&(f.photo, f.index))).map(|f| (f, (f.photo, f.index))).collect();
    out.sort_unstable_by_key(|(_, key)| *key);
    out.into_iter()
        .map(|(f, _)| {
            json!({
                "photo": f.photo,
                "index": f.index,
                "rect": {"x0": f.region_rect.x0, "y0": f.region_rect.y0, "x1": f.region_rect.x1, "y1": f.region_rect.y1},
            })
        })
        .collect()
}

/// Run `faces.maintain` in `trainPrototypes` mode, refresh face caches, and show clear progress or
/// completion feedback (confirmed faces trained and people updated).
pub(crate) fn run_prototype_training(app: &mut LccApp, ctx: &egui::Context, params: Value) {
    match app.run("faces.maintain", params) {
        Ok(r) => {
            app.caches.faces_epoch = app.caches.faces_epoch.wrapping_add(1);
            app.caches.person_page = None;
            app.caches.unnamed = None;
            app.caches.face_hints = None;
            app.caches.faces_next_pump = 0.0;
            if let (Some(trained), Some(people)) = (r.field("trainedFaces").as_u64(), r.field("peopleUpdated").as_u64())
                && r.field("state").as_str() == Some("complete")
            {
                app.caches.faces_maintenance_notified = r.field("taskId").as_u64();
                app.toast(
                    ctx,
                    crate::i18n::tr_format!(
                        "Trained prototypes from {faces} confirmed faces across {people} people.",
                        faces = trained,
                        people = people
                    ),
                );
            } else if let Some(why) = r.field("problem").as_str() {
                app.caches.faces_maintenance_notified = r.field("taskId").as_u64();
                app.toast_error(ctx, why.to_string());
            } else if r.field("state").as_str() == Some("scanning") {
                let total = r.field("total").as_u64().unwrap_or(0);
                app.toast(ctx, crate::i18n::tr_format!("Training prototypes ({photos} photos to embed)…", photos = total));
            }
        }
        Err(error) => app.toast_error(ctx, error),
    }
}

/// Toolbar above the confirmed faces grid: quick Select All / Top-N bulk helpers, live selected count
/// indicator, direct Train Prototype action, and Face Maintenance hand-off (issue #1886).
fn confirmed_bar(app: &mut LccApp, ui: &mut egui::Ui, shown_name: &str, confirmed: &[Face]) {
    if confirmed.is_empty() {
        return;
    }
    let t = Tokens::get(ui.ctx());
    let selected_count = app.ui.person_confirmed_selected.len();
    ui.horizontal_wrapped(|ui| {
        ui.add_space(PAD - 4.0);
        if selected_count > 0 {
            let text = crate::i18n::tr_format!("{count} confirmed faces selected", count = selected_count);
            ui.label(RichText::new(text).font(t.semibold(12.5)).color(t.text));
        } else {
            let text = crate::i18n::tr("Select confirmed faces for prototype training:");
            ui.label(RichText::new(text).color(t.text_dim));
        }
        let all_picked = selected_count == confirmed.len();
        let all_btn = ui.add_enabled(!all_picked, egui::Button::new(crate::i18n::tr("Select All")));
        register(ui.ctx(), "person:selectAllConfirmed", all_btn.rect);
        if all_btn.clicked() {
            app.ui.person_confirmed_selected = confirmed.iter().map(|f| (f.photo, f.index)).collect();
            app.ui.person_confirmed_anchor = None;
        }
        let top_tip = crate::i18n::tr("Select the largest confirmed faces for prototype training");
        for cap in [25usize, 50, 100, 250] {
            if confirmed.len() > cap {
                let top_btn = ui.button(crate::i18n::tr_format!("Top {count}", count = cap)).on_hover_text(top_tip);
                register(ui.ctx(), format!("person:selectTopConfirmed:{cap}"), top_btn.rect);
                if top_btn.clicked() {
                    select_top_confirmed(app, confirmed, cap);
                }
            }
        }
        if selected_count == 0 {
            let tip = crate::i18n::tr("Train this person's recognition prototype from their confirmed faces");
            let train_btn = ui.button(crate::i18n::tr("Train Prototype")).on_hover_text(tip);
            register(ui.ctx(), "person:trainAllConfirmed", train_btn.rect);
            if train_btn.clicked() {
                let params = json!({"mode": "trainPrototypes", "people": [shown_name], "recognizeAfter": true});
                run_prototype_training(app, ui.ctx(), params);
            }
            let tip = crate::i18n::tr("Open Face Maintenance for this person's confirmed faces");
            let maint_btn = ui.button(crate::i18n::tr("Face Maintenance…")).on_hover_text(tip);
            register(ui.ctx(), "person:maintenanceAllConfirmed", maint_btn.rect);
            if maint_btn.clicked() {
                let count = confirmed.len();
                let params = json!({"mode": "trainPrototypes", "people": [shown_name], "confirmedCount": count});
                let _ = app.run("dialog.faceMaintenance", params);
            }
            return;
        }
        let tip = crate::i18n::tr("Train this person's recognition prototype from the selected confirmed faces");
        let train_btn = ui.button(crate::i18n::tr("Train Prototype")).on_hover_text(tip);
        register(ui.ctx(), "person:trainSelectedConfirmed", train_btn.rect);
        if train_btn.clicked() {
            let faces = confirmed_selection_snapshot(confirmed, &app.ui.person_confirmed_selected);
            let params = json!({"mode": "trainPrototypes", "faces": faces, "recognizeAfter": true});
            run_prototype_training(app, ui.ctx(), params);
        }
        let tip = crate::i18n::tr("Open Face Maintenance scoped to the selected confirmed faces");
        let maint_btn = ui.button(crate::i18n::tr("Face Maintenance…")).on_hover_text(tip);
        register(ui.ctx(), "person:maintenanceSelectedConfirmed", maint_btn.rect);
        if maint_btn.clicked() {
            let faces = confirmed_selection_snapshot(confirmed, &app.ui.person_confirmed_selected);
            let params = json!({"mode": "trainPrototypes", "faces": faces});
            let _ = app.run("dialog.faceMaintenance", params);
        }
        let clear_btn = ui.button(crate::i18n::tr("Clear"));
        register(ui.ctx(), "person:clearConfirmedSelection", clear_btn.rect);
        if clear_btn.clicked() {
            clear_confirmed_selection(app);
        }
    });
}

/// Toggle face `i` of `more`, or with `range` select every face from the last one clicked.
fn select(app: &mut LccApp, more: &[&Face], i: usize, range: bool) {
    let Some(f) = more.get(i) else { return };
    match app.ui.person_anchor.filter(|_| range) {
        Some(a) => {
            for f in more.get(a.min(i)..=a.max(i)).unwrap_or_default() {
                app.ui.person_selected.insert((f.photo, f.index));
            }
        }
        None => {
            let key = (f.photo, f.index);
            if !app.ui.person_selected.remove(&key) {
                app.ui.person_selected.insert(key);
            }
            app.ui.person_anchor = Some(i);
        }
    }
}

/// The bar above the faces while some "More" faces are selected: how many, a name box with the matching people and
/// "+ Create", Assign, Reject and Clear.
fn batch_bar(app: &mut LccApp, ui: &mut egui::Ui, current: &str) {
    if app.ui.person_selected.is_empty() {
        app.ui.person_assign.clear();
        return;
    }
    let t = Tokens::get(ui.ctx());
    let mut selected: Vec<(u64, usize)> = app.ui.person_selected.iter().copied().collect();
    selected.sort_unstable();
    let people = app.caches.person_names(&app.session.catalog);
    let target = assign_target(&people, &app.ui.person_assign, current);
    let (mut assign, mut reject, mut clear) = (None::<String>, false, false);
    ui.horizontal(|ui| {
        ui.add_space(PAD - 4.0);
        let n = selected.len();
        ui.label(RichText::new(if n == 1 { "1 face selected".to_string() } else { format!("{n} faces selected") }).color(t.text));
        let field = crate::text_field::TextField::singleline("field:personAssign", &mut app.ui.person_assign)
            .hint(crate::i18n::tr("Assign to…"))
            .width(220.0)
            .show(ui);
        if std::mem::take(&mut app.ui.person_assign_focus) {
            field.response.request_focus();
        }
        if field.ending == Some(crate::text_field::Ending::Return) {
            assign = target.clone();
        }
        let label = if n == 1 { "Assign face".to_string() } else { format!("Assign {n} faces") };
        let b = ui.add_enabled(target.is_some(), egui::Button::new(label));
        register(ui.ctx(), "person:assign", b.rect);
        if b.clicked() {
            assign = target.clone();
        }
        let r = ui.button(crate::i18n::tr("Reject")).on_hover_text(crate::i18n::tr("Leave these faces out of People; they are not suggested again"));
        register(ui.ctx(), "person:reject", r.rect);
        reject = r.clicked();
        let c = ui.button(crate::i18n::tr("Clear"));
        register(ui.ctx(), "person:clearSelection", c.rect);
        clear = c.clicked() || field.cancelled();
    });
    let (offers, create) = assign_offers(&people, &app.ui.person_assign, current);
    if !offers.is_empty() || create.is_some() {
        ui.horizontal_wrapped(|ui| {
            ui.add_space(PAD - 4.0);
            for p in offers {
                let b = ui.add(egui::Button::new(RichText::new(p.as_str()).color(t.text_label)).frame(false));
                register(ui.ctx(), format!("person:pick:{p}"), b.rect);
                if b.clicked() {
                    assign = Some(p);
                }
            }
            if let Some(new) = create {
                let b =
                    ui.add(egui::Button::new(RichText::new(crate::i18n::tr_format!("+ Create “{new}”", new = new)).color(t.text_label)).frame(false));
                register(ui.ctx(), "person:create", b.rect);
                if b.clicked() {
                    assign = Some(new);
                }
            }
        });
    }
    if let Some(who) = assign {
        if let Err(error) = app.run("faces.nameFaces", json!({"faces": faces_json(&selected), "name": who})) {
            app.toast_error(ui.ctx(), error);
        }
        clear_selection(app);
    } else if reject {
        if let Err(error) = app.run("faces.ignore", json!({"faces": faces_json(&selected)})) {
            app.toast_error(ui.ctx(), error);
        }
        clear_selection(app);
    } else if clear {
        clear_selection(app);
    }
}

/// The current, session-visible candidates at or above the selected score. The score, not the tile position, is the
/// boundary: a later tile with an equal score belongs to the batch too.
fn at_or_above(more: &[&Face], score: f32) -> Vec<(u64, usize)> {
    more.iter().filter(|f| f.score >= score).map(|f| (f.photo, f.index)).collect()
}

fn confirm_above(app: &mut LccApp, ctx: &egui::Context, name: &str, more: &[&Face], score: f32) {
    let faces: Vec<Value> = at_or_above(more, score).into_iter().map(|(photo, index)| json!({"photo": photo, "index": index})).collect();
    if !faces.is_empty()
        && let Err(error) = app.run("faces.nameFaces", json!({"faces": faces, "name": name}))
    {
        app.toast_error(ctx, error);
    }
}

/// The page-scoped A key takes precedence over View ▸ Visualize Spots only for a visible More tile. Called before the
/// general shortcut dispatcher, using the previous frame's registered rectangles as the pointer's target.
pub(crate) fn handle_bulk_key(app: &mut LccApp, ctx: &egui::Context) -> bool {
    if app.ui.view != crate::state::ViewMode::People || app.ui.dialog.is_some() || ctx.text_edit_focused() {
        return false;
    }
    let Some(name) = app.ui.person_page.clone() else { return false };
    if !ctx.input(|i| i.modifiers == egui::Modifiers::NONE && i.key_pressed(egui::Key::A)) {
        return false;
    }
    let Some((cached_name, cached_revision, _, _, _, page)) = &app.caches.person_page else { return false };
    if *cached_name != name || *cached_revision != app.session.catalog.revision {
        return false;
    }
    let page = page.clone();
    let pointer = ctx.pointer_hover_pos();
    let target = page
        .more
        .iter()
        .filter(|f| !app.ui.dismissed_faces.contains(&(f.photo, f.index)))
        .find(|f| {
            let widget = format!("more-face:{}:{}", f.photo, f.index);
            app.widgets.iter().any(|(id, rect)| id == &widget && pointer.is_some_and(|p| rect.contains(p)))
        })
        .or_else(|| {
            page.more.iter().filter(|f| !app.ui.dismissed_faces.contains(&(f.photo, f.index))).find(|f| {
                ctx.memory(|m| {
                    m.has_focus(egui::Id::new(("more-face", f.photo, f.index))) || m.has_focus(egui::Id::new(("more-face-above", f.photo, f.index)))
                })
            })
        });
    let Some(target) = target else { return false };
    let more: Vec<&Face> = page.more.iter().filter(|f| !app.ui.dismissed_faces.contains(&(f.photo, f.index))).collect();
    confirm_above(app, ctx, &name, &more, target.score);
    true
}

pub fn show(app: &mut LccApp, ui: &mut egui::Ui, name: &str) {
    let t = Tokens::get(ui.ctx());
    let now = ui.input(|i| i.time);
    let page = page_for(app, name, now);
    let shown_name = if page.name.is_empty() { name.to_string() } else { page.name.clone() };
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.add_space(PAD - 4.0);
        let back = crate::widgets::arrow_button(ui, crate::i18n::tr("People"), crate::icons::Icon::ChevronLeft, true);
        register(ui.ctx(), "person:back", back.rect);
        if back.clicked() {
            clear_confirmed_selection(app);
            let _ = app.run("view.people", json!({}));
        }
        ui.label(RichText::new(&shown_name).font(t.semibold(15.0)).color(t.text));
        let rename = ui.button(crate::i18n::tr("Rename Person…"));
        register(ui.ctx(), "person:rename", rename.rect);
        if rename.clicked() {
            super::people::open_rename(app, &shown_name);
        }
        let count = if page.total == 1 { "1 face".to_string() } else { format!("{} faces", page.total) };
        ui.label(RichText::new(count).color(t.text_dim));
        if let Some(proto) = &page.prototype {
            let badge = ui.label(RichText::new(crate::i18n::tr_format!("Prototype: {faces} faces", faces = proto.faces)).color(t.accent));
            let tip = if proto.excluded > 0 {
                crate::i18n::tr_format!(
                    "Trained on {date} from {faces} confirmed faces; {excluded} of their confirmed faces are left out of matching",
                    date = proto.trained_at,
                    faces = proto.faces,
                    excluded = proto.excluded
                )
            } else {
                crate::i18n::tr_format!("Trained on {date} from {faces} confirmed faces", date = proto.trained_at, faces = proto.faces)
            };
            badge.on_hover_text(tip);
            if proto.stale {
                let mark = ui.label(RichText::new(crate::i18n::tr("Stale")).color(t.caution));
                let hint =
                    crate::i18n::tr("A face it was trained on has since been renamed, moved or removed: retrain to match the faces as they are now");
                mark.on_hover_text(hint);
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_space(PAD - 4.0);
            let photos = ui.button(crate::i18n::tr("Show photos")).on_hover_text(crate::i18n::tr("Their photos in the grid"));
            register(ui.ctx(), "person:photos", photos.rect);
            if photos.clicked() {
                let _ = app.run("library.filter", json!({"person": shown_name}));
                let _ = app.run("view.photoGrid", json!({}));
            }
            // the faces' order (issue #1691): picking one asks for the page again with `faces.person`'s `sort`
            let combo =
                crate::widgets::combo_box("person:sort").selected_text(crate::i18n::tr(app.ui.person_sort.title())).width(130.0).show_ui(ui, |ui| {
                    for s in crate::state::PersonSort::ALL {
                        let r = ui.pick_value(&mut app.ui.person_sort, s, crate::i18n::tr(s.title()));
                        register(ui.ctx(), format!("person:sort:{}", s.id()), r.rect);
                    }
                });
            register(ui.ctx(), "combo:personSort", combo.response.rect);
        });
    });
    ui.add_space(6.0);
    if page.total == 0 {
        super::empty_message(
            ui,
            ui.available_rect_before_wrap(),
            "No faces by that name",
            "They may have been renamed or removed. Go back to People",
        );
        return;
    }
    let dismissed = &app.ui.dismissed_faces;
    let more: Vec<&Face> = page.more.iter().filter(|f| !dismissed.contains(&(f.photo, f.index))).collect();
    // what the "More" section says when it has no faces to show
    let recognising = app.caches.faces_active || !more.is_empty();
    // with a model installed the button switches recognition on; without one it opens Settings ▸ Faces
    let step = if recognising { super::faces::Setup::Running } else { super::faces::setup(app, ui.ctx()) };
    let note: Option<String> = if step == super::faces::Setup::TurnOn {
        Some(format!("Face recognition is off. Turn it on to find more photos of {shown_name}."))
    } else if matches!(step, super::faces::Setup::GetModel | super::faces::Setup::Unavailable) {
        Some(format!("Face recognition needs a model, in Settings, to find more photos of {shown_name}."))
    } else if more.is_empty() && page.pending > 0 {
        Some(format!("Looking through your photos… {} left", page.pending))
    } else if more.is_empty() {
        Some(format!("No other faces look like {shown_name} yet. Faces appear here as your photos are scanned."))
    } else {
        None
    };
    // what was selected and has since been named, rejected or hidden is no longer selected
    let present: std::collections::HashSet<(u64, usize)> = more.iter().map(|f| (f.photo, f.index)).collect();
    app.ui.person_selected.retain(|k| present.contains(k));
    if app.ui.person_selected.is_empty() {
        app.ui.person_anchor = None;
    }
    let confirmed_present: std::collections::HashSet<(u64, usize)> = page.confirmed.iter().map(|f| (f.photo, f.index)).collect();
    app.ui.person_confirmed_selected.retain(|k| confirmed_present.contains(k));
    if app.ui.person_confirmed_selected.is_empty() {
        app.ui.person_confirmed_anchor = None;
    }
    confirmed_bar(app, ui, &shown_name, &page.confirmed);
    batch_bar(app, ui, &shown_name);
    let selecting = !app.ui.person_selected.is_empty();
    let confirmed_selecting = !app.ui.person_confirmed_selected.is_empty();
    let ppp = ui.ctx().pixels_per_point();
    let edge = super::people::tile_edge(app.ui.thumb_size);
    let mut hit: Option<(Hit, Face, usize)> = None;
    egui::ScrollArea::vertical().auto_shrink(false).show_viewport_following(ui, |ui, viewport| {
        let width = ui.available_width();
        let cols = super::people::columns(width, edge);
        let row_h = edge + super::people::TILE_GAP;
        let confirmed_rows = page.confirmed.len().div_ceil(cols);
        let more_rows = more.len().div_ceil(cols);
        let more_top = PAD + confirmed_rows as f32 * row_h + 12.0;
        let total_h = more_top + SECTION_H + more_rows as f32 * row_h + PAD;
        let (area, _) = ui.allocate_exact_size(vec2(width, total_h), Sense::hover());
        let visible = |top: f32, rows: usize| {
            let first = ((viewport.top() - top) / row_h).floor().max(0.0) as usize;
            let last = (((viewport.bottom() - top) / row_h).ceil().max(0.0) as usize).min(rows);
            first..last
        };
        let mut shown = 0;
        for row in visible(PAD, confirmed_rows) {
            for col in 0..cols {
                let i = row * cols + col;
                let Some(f) = page.confirmed.get(i) else { break };
                shown += 1;
                let min = area.min + vec2(PAD + col as f32 * (edge + super::people::TILE_GAP), PAD + row as f32 * row_h);
                let mut h = tile(app, ui, Rect::from_min_size(min, vec2(edge, edge)), f, ppp, false, &shown_name, 0, confirmed_selecting);
                if confirmed_selecting && h == Hit::Open {
                    h = Hit::SelectConfirmed(false);
                }
                if h != Hit::Nothing {
                    hit = Some((h, f.clone(), i));
                }
            }
        }
        // the "More" section
        let heading = pos2(area.left() + PAD, area.top() + more_top + 14.0);
        ui.painter().text(heading, Align2::LEFT_CENTER, "More", t.semibold(15.0), t.text);
        let sub = match &note {
            Some(n) => n.clone(),
            None => format!(
                "Faces that look like {shown_name}. Click to confirm one, ↑ for all above, × to hide, or Ctrl/⌘-click to select some and assign or reject them."
            ),
        };
        ui.painter().text(pos2(area.left() + PAD, area.top() + more_top + 36.0), Align2::LEFT_CENTER, sub, t.font(12.0), t.text_dim);
        if matches!(step, super::faces::Setup::TurnOn | super::faces::Setup::GetModel) {
            let r = Rect::from_min_size(pos2(area.left() + PAD + 330.0, area.top() + more_top + 8.0), vec2(120.0, 24.0));
            let label = if step == super::faces::Setup::TurnOn { "Turn on" } else { "Open Settings" };
            let b = ui.put(r, egui::Button::new(label));
            register(ui.ctx(), "faces:setup", b.rect);
            if b.clicked() {
                if step == super::faces::Setup::TurnOn {
                    super::faces::take_step(app, ui.ctx(), step);
                } else {
                    let _ = app.run("app.settings", json!({"tab": "faces"}));
                }
            }
        }
        let grid_top = more_top + SECTION_H;
        for row in visible(grid_top, more_rows) {
            for col in 0..cols {
                let Some(f) = more.get(row * cols + col) else { break };
                shown += 1;
                let min = area.min + vec2(PAD + col as f32 * (edge + super::people::TILE_GAP), grid_top + row as f32 * row_h);
                let above_count = more.iter().filter(|candidate| candidate.score >= f.score).count();
                let i = row * cols + col;
                let mut h = tile(app, ui, Rect::from_min_size(min, vec2(edge, edge)), f, ppp, true, &shown_name, above_count, selecting);
                // while some are selected a plain click adds to (or takes from) the selection
                if selecting && h == Hit::Confirm {
                    h = Hit::Select(false);
                }
                if !matches!(h, Hit::Nothing | Hit::Open) {
                    hit = Some((h, (*f).clone(), i));
                }
            }
        }
        // the picture cache keeps every face on screen
        app.renderer.want_variants(shown);
    });
    if let Some((what, f, i)) = hit {
        match what {
            Hit::Open => {
                let _ = app.run("library.select", json!({"ids": [f.photo], "active": f.photo}));
                let _ = app.run("view.detail", json!({}));
                // Escape comes back to this page; the People button to everyone, with this person next to its title
                app.ui.person_from = Some((Some(shown_name.clone()), f.photo));
                app.ui.last_person = Some(shown_name.clone());
                app.ui.person_page = None;
            }
            Hit::Confirm => {
                let _ = app.run("faces.setName", json!({"id": f.photo, "index": f.index, "name": shown_name}));
            }
            Hit::ConfirmAbove => confirm_above(app, ui.ctx(), &shown_name, &more, f.score),
            Hit::Dismiss => {
                app.ui.dismissed_faces.insert((f.photo, f.index));
            }
            Hit::Select(range) => select(app, &more, i, range),
            Hit::SelectConfirmed(range) => select_confirmed(app, &page.confirmed, i, range),
            Hit::TrainConfirmedOne => {
                let single = json!([{
                    "photo": f.photo,
                    "index": f.index,
                    "rect": {"x0": f.region_rect.x0, "y0": f.region_rect.y0, "x1": f.region_rect.x1, "y1": f.region_rect.y1},
                }]);
                // `merge` adds this face to what the person was trained on, instead of training from this one face
                run_prototype_training(app, ui.ctx(), json!({"mode": "trainPrototypes", "faces": single, "merge": true, "recognizeAfter": true}));
            }
            Hit::MaintainConfirmedOne => {
                let single = json!([{
                    "photo": f.photo,
                    "index": f.index,
                    "rect": {"x0": f.region_rect.x0, "y0": f.region_rect.y0, "x1": f.region_rect.x1, "y1": f.region_rect.y1},
                }]);
                let _ = app.run("dialog.faceMaintenance", json!({"mode": "trainPrototypes", "faces": single}));
            }
            Hit::AssignOne => {
                clear_selection(app);
                app.ui.person_selected.insert((f.photo, f.index));
                app.ui.person_anchor = Some(i);
                app.ui.person_assign_focus = true;
            }
            Hit::RejectOne => {
                if let Err(error) = app.run("faces.ignore", json!({"faces": faces_json(&[(f.photo, f.index)])})) {
                    app.toast_error(ui.ctx(), error);
                }
                app.ui.person_selected.remove(&(f.photo, f.index));
            }
            Hit::Nothing => {}
        }
    }
}

/// One face tile. A confirmed one opens its photo when clicked; a "More" one is confirmed when clicked, and has a × that
/// hides it.
#[allow(clippy::too_many_arguments)]
fn tile(app: &mut LccApp, ui: &mut egui::Ui, r: Rect, f: &Face, ppp: f32, more: bool, name: &str, above_count: usize, selecting: bool) -> Hit {
    let t = Tokens::get(ui.ctx());
    let salt = if more { "more-face" } else { "person-face" };
    let resp = ui.interact(r, egui::Id::new((salt, f.photo, f.index)), Sense::click());
    crate::widgets::announce(&resp, name.to_string());
    register(ui.ctx(), format!("{salt}:{}:{}", f.photo, f.index), r);
    // the × is added after the tile, so it wins where they overlap
    let x_rect = Rect::from_min_size(pos2(r.right() - 24.0, r.top() + 4.0), vec2(20.0, 20.0));
    let x_resp = more.then(|| ui.interact(x_rect, egui::Id::new(("more-face-x", f.photo, f.index)), Sense::click()));
    let above_rect = Rect::from_min_size(pos2(r.left() + 4.0, r.top() + 4.0), vec2(24.0, 20.0));
    let above_resp = more.then(|| ui.interact(above_rect, egui::Id::new(("more-face-above", f.photo, f.index)), Sense::click()));
    let tick_rect = Rect::from_min_size(pos2(r.left() + 4.0, r.bottom() - 26.0), vec2(22.0, 22.0));
    let tick_salt = if more { "more-face-tick" } else { "person-face-tick" };
    let tick_resp = ui.interact(tick_rect, egui::Id::new((tick_salt, f.photo, f.index)), Sense::click());
    if more {
        register(ui.ctx(), format!("more-face-above:{}:{}", f.photo, f.index), above_rect);
    }
    register(ui.ctx(), format!("{tick_salt}:{}:{}", f.photo, f.index), tick_rect);
    let picked =
        if more { app.ui.person_selected.contains(&(f.photo, f.index)) } else { app.ui.person_confirmed_selected.contains(&(f.photo, f.index)) };
    let hovered =
        resp.hovered() || x_resp.as_ref().is_some_and(|x| x.hovered()) || above_resp.as_ref().is_some_and(|x| x.hovered()) || tick_resp.hovered();
    // the new look: the grey of a grid cell round the face, a white border on a picked one
    let framed = super::grid_look::face_frame(app, ui, r, 3.0, picked, hovered);
    let face = framed.unwrap_or(r);
    let p = ui.painter();
    if framed.is_none() {
        p.rect_filled(r, 3.0, t.canvas);
    }
    if let Some(job) = app.session.face_job(lcc_catalog::PhotoId(f.photo), f.rect, (r.width() * ppp).ceil() as usize)
        && let Some(tex) = app.renderer.variant(job)
    {
        p.image(tex.id(), face, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    }
    // which face this tile is about, when another shares it (#1147)
    super::face_preview::outline(app, p, r, f.photo, f.rect);
    if framed.is_some() {
        if picked {
            super::grid_look::face_border(ui, face);
        }
    } else {
        if hovered {
            p.rect_stroke(r, 3.0, Stroke::new(1.5, Color32::WHITE), StrokeKind::Outside);
        }
        if picked {
            p.rect_stroke(r, 3.0, Stroke::new(3.0, t.accent), StrokeKind::Inside);
        }
    }
    let p = ui.painter();
    if hovered || picked || selecting {
        // the tick that selects: filled when selected
        let c = tick_rect.center();
        let fill = if picked { t.accent } else { Color32::from_rgba_unmultiplied(30, 30, 30, 200) };
        p.circle_filled(c, 10.0, fill);
        p.circle_stroke(c, 10.0, Stroke::new(1.2, Color32::WHITE));
        if picked {
            p.line_segment([pos2(c.x - 4.5, c.y), pos2(c.x - 1.0, c.y + 3.5)], Stroke::new(1.8, Color32::WHITE));
            p.line_segment([pos2(c.x - 1.0, c.y + 3.5), pos2(c.x + 4.5, c.y - 3.5)], Stroke::new(1.8, Color32::WHITE));
        }
    }
    let mut hit = Hit::Nothing;
    if more && hovered && !selecting {
        // a check at the bottom right says a click confirms; × hides and ↑ names all above this score
        let badge = Rect::from_min_size(pos2(r.right() - 28.0, r.bottom() - 28.0), vec2(24.0, 24.0));
        p.circle_filled(badge.center(), 12.0, Color32::from_rgba_unmultiplied(30, 30, 30, 220));
        let c = badge.center();
        let check = [pos2(c.x - 5.0, c.y), pos2(c.x - 1.5, c.y + 4.0), pos2(c.x + 5.5, c.y - 4.0)];
        p.line_segment([check[0], check[1]], Stroke::new(2.0, Color32::WHITE));
        p.line_segment([check[1], check[2]], Stroke::new(2.0, Color32::WHITE));
        p.circle_filled(x_rect.center(), 10.0, Color32::from_rgba_unmultiplied(30, 30, 30, 220));
        let xc: Pos2 = x_rect.center();
        p.line_segment([pos2(xc.x - 3.5, xc.y - 3.5), pos2(xc.x + 3.5, xc.y + 3.5)], Stroke::new(1.6, Color32::WHITE));
        p.line_segment([pos2(xc.x - 3.5, xc.y + 3.5), pos2(xc.x + 3.5, xc.y - 3.5)], Stroke::new(1.6, Color32::WHITE));
        p.rect_filled(above_rect, 4.0, Color32::from_rgba_unmultiplied(30, 30, 30, 220));
        let ac = above_rect.center();
        let arrow = Stroke::new(2.0, Color32::WHITE);
        p.line_segment([pos2(ac.x, ac.y + 5.0), pos2(ac.x, ac.y - 5.0)], arrow);
        p.line_segment([pos2(ac.x - 4.0, ac.y - 1.0), pos2(ac.x, ac.y - 5.0)], arrow);
        p.line_segment([pos2(ac.x, ac.y - 5.0), pos2(ac.x + 4.0, ac.y - 1.0)], arrow);
    }
    if more {
        let percent = if f.score.is_finite() { f.score.clamp(0.0, 1.0) * 100.0 } else { 0.0 };
        let tip = format!("Looks like {name} (similarity {percent:.0}%). Click to confirm.");
        super::face_preview::on_hover(app, &resp, f.photo, f.rect, Some(tip));
        if let Some(above) = above_resp.as_ref() {
            let _ = above.clone().on_hover_text(format!(
                "All above: confirm {above_count} faces as {name} (this face and every shown face with equal or higher similarity). Press A."
            ));
        }
        resp.context_menu(|ui| {
            if ui.button(crate::i18n::tr("Assign to Someone Else…")).clicked() {
                hit = Hit::AssignOne;
                ui.close();
            }
            if ui.button(crate::i18n::tr("Reject")).clicked() {
                hit = Hit::RejectOne;
                ui.close();
            }
        });
        let modifiers = ui.input(|i| i.modifiers);
        if hit != Hit::Nothing {
            // chosen from the menu
        } else if tick_resp.clicked() || (resp.clicked() && (modifiers.command || modifiers.shift)) {
            hit = Hit::Select(modifiers.shift);
        } else if x_resp.as_ref().is_some_and(|x| x.clicked()) {
            hit = Hit::Dismiss;
        } else if above_resp.as_ref().is_some_and(|x| x.clicked()) {
            hit = Hit::ConfirmAbove;
        } else if resp.clicked() {
            hit = Hit::Confirm;
        }
    } else {
        let tip = crate::i18n::tr_format!("{name}: click to open this photo", name = name);
        super::face_preview::on_hover(app, &resp, f.photo, f.rect, Some(tip));
        resp.context_menu(|ui| {
            let pick_label = if picked { crate::i18n::tr("Deselect Face") } else { crate::i18n::tr("Select Face") };
            if ui.button(pick_label).clicked() {
                hit = Hit::SelectConfirmed(false);
                ui.close();
            }
            if ui.button(crate::i18n::tr("Train Prototype")).clicked() {
                hit = Hit::TrainConfirmedOne;
                ui.close();
            }
            if ui.button(crate::i18n::tr("Face Maintenance…")).clicked() {
                hit = Hit::MaintainConfirmedOne;
                ui.close();
            }
        });
        let modifiers = ui.input(|i| i.modifiers);
        if hit != Hit::Nothing {
            // chosen from the menu
        } else if tick_resp.clicked() || (resp.clicked() && (modifiers.command || modifiers.shift)) {
            hit = Hit::SelectConfirmed(modifiers.shift);
        } else if resp.clicked() {
            hit = Hit::Open;
        }
    }
    hit
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_above_uses_score_including_later_ties_and_only_visible_faces() {
        let r = lcc_geom::Rect { x0: 0.0, y0: 0.0, x1: 1.0, y1: 1.0 };
        let face = |photo, score| Face { photo, index: 0, rect: r, region_rect: r, score };
        // The tie is deliberately after a lower-score tile: an index slice would miss it.
        let candidates = [face(1, 0.95), face(2, 0.80), face(3, 0.70), face(4, 0.80), face(5, 0.60)];
        let dismissed = (2_u64, 0_usize);
        let shown: Vec<&Face> = candidates.iter().filter(|f| (f.photo, f.index) != dismissed).collect();
        assert_eq!(at_or_above(&shown, 0.80), vec![(1, 0), (4, 0)], "the dismissed face is excluded and the late tie included");
        assert_eq!(at_or_above(&shown, 0.95), vec![(1, 0)], "the highest choice names only itself");
        assert_eq!(at_or_above(&shown, 0.60), vec![(1, 0), (3, 0), (4, 0), (5, 0)], "the lowest choice names the full displayed range");
    }

    #[test]
    fn the_name_box_offers_people_and_creates_a_new_one_only_when_nobody_has_the_name() {
        let people: Vec<String> = ["Alex Smith", "Jane Doe", "Malex", "alexandra"].iter().map(|s| s.to_string()).collect();
        let (offers, create) = assign_offers(&people, " ale", "Jane Doe");
        assert_eq!(offers.first().map(String::as_str), Some("Alex Smith"), "a name starting with what is typed comes first");
        assert!(offers.contains(&"Malex".to_string()), "a name holding it is offered too");
        assert_eq!(create.as_deref(), Some("ale"));
        let (offers, create) = assign_offers(&people, "ALEX SMITH", "Jane Doe");
        assert_eq!((offers.len(), create), (1, None), "an existing name is not created again");
        assert_eq!(assign_target(&people, "alex smith", "Jane Doe").as_deref(), Some("Alex Smith"), "the existing spelling is kept");
        assert_eq!(assign_target(&people, "Alex", "Jane Doe").as_deref(), Some("Alex"), "a new name makes a new person");
        assert!(assign_offers(&people, "jane", "Jane Doe").0.is_empty(), "the page's own person is not offered");
        // nothing, the page's own person, or odd text: no target and no crash
        for odd in ["", "   ", " jane doe ", "\u{0}", "\u{1F600}\u{0301}"] {
            let _ = assign_offers(&people, odd, "Jane Doe");
            let _ = assign_offers(&[], odd, "");
        }
        assert_eq!(assign_target(&people, "   ", "Jane Doe"), None);
        assert_eq!(assign_target(&people, " JANE doe", "Jane Doe"), None);
    }

    #[test]
    fn the_engines_answer_becomes_a_page_and_odd_entries_are_left_out() {
        let v = json!({
            "name": "Jane Doe", "total": 2, "ready": true, "pendingPhotos": 7,
            "confirmed": [
                {"photo": 3, "index": 0, "rect": {"x0": 0.1, "y0": 0.2, "x1": 0.3, "y1": 0.5}},
                {"photo": 4, "index": 1},
                {"photo": "x", "index": 0, "rect": {"x0": 0.1, "y0": 0.2, "x1": 0.3, "y1": 0.5}},
            ],
            "more": [{"photo": 9, "index": 2, "score": 0.5, "rect": {"x0": 0.0, "y0": 0.0, "x1": 1.0, "y1": 1.0}}],
            "prototype": {"faces": 12, "selected": 15, "excluded": 3, "trainedAt": "2026-12-04", "stale": true},
        });
        let page = parse(&v);
        assert_eq!((page.name.as_str(), page.total, page.ready, page.pending), ("Jane Doe", 2, true, 7));
        assert_eq!(page.confirmed.len(), 1, "a face without a box or a photo is dropped");
        assert_eq!((page.confirmed[0].photo, page.confirmed[0].index), (3, 0));
        assert_eq!((page.more.len(), page.more[0].score), (1, 0.5));
        assert_eq!(page.prototype, Some(PrototypeInfo { faces: 12, selected: 15, excluded: 3, trained_at: "2026-12-04".to_string(), stale: true }));
        // a prototype trained before `excluded` and `stale` existed still reads: nothing left out, and current
        let older = parse(&json!({"prototype": {"faces": 4, "selected": 4, "trainedAt": "2026-12-01"}}));
        assert_eq!(older.prototype.map(|p| (p.excluded, p.stale)), Some((0, false)));
        // nothing, or nonsense, is an empty page and not a crash
        for bad in [Value::Null, json!([]), json!({"confirmed": "x", "more": 5, "total": -1})] {
            assert_eq!(parse(&bad), PersonPage::default(), "{bad}");
        }
    }

    #[test]
    fn confirmed_multi_select_supports_range_top_n_and_exact_region_rect_snapshot() {
        let mut app = LccApp::new(lcc_engine::Session::new(), crate::Services { png: None, ..Default::default() });
        let make = |photo: u64, size: f64| {
            let region = lcc_geom::Rect { x0: 0.1, y0: 0.1, x1: 0.1 + size, y1: 0.1 + size };
            let view = lcc_geom::Rect { x0: 0.0, y0: 0.0, x1: 1.0, y1: 1.0 };
            Face { photo, index: 0, rect: view, region_rect: region, score: 0.0 }
        };
        let confirmed = [make(1, 0.1), make(2, 0.5), make(3, 0.2), make(4, 0.6), make(5, 0.3)];
        select_confirmed(&mut app, &confirmed, 1, false);
        select_confirmed(&mut app, &confirmed, 3, true);
        assert_eq!(app.ui.person_confirmed_selected.len(), 3);
        assert!(app.ui.person_confirmed_selected.contains(&(2, 0)));
        assert!(app.ui.person_confirmed_selected.contains(&(3, 0)));
        assert!(app.ui.person_confirmed_selected.contains(&(4, 0)));
        // Top-N selects the largest faces by region_rect area.
        select_top_confirmed(&mut app, &confirmed, 2);
        assert_eq!(app.ui.person_confirmed_selected.len(), 2);
        assert!(app.ui.person_confirmed_selected.contains(&(4, 0)));
        assert!(app.ui.person_confirmed_selected.contains(&(2, 0)));
        // Snapshot emits region_rect (catalog box), not display view crop.
        let snap = confirmed_selection_snapshot(&confirmed, &app.ui.person_confirmed_selected);
        assert_eq!(snap.len(), 2);
        assert_eq!(snap[0]["photo"], 2);
        assert!((snap[0]["rect"]["x1"].as_f64().unwrap() - 0.6).abs() < 1e-6);
        assert_eq!(snap[1]["photo"], 4);
        assert!((snap[1]["rect"]["x1"].as_f64().unwrap() - 0.7).abs() < 1e-6);
    }
}
