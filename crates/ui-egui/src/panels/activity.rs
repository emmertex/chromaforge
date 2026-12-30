use crate::widgets::FollowFocus as _;
use egui::{Align, Layout, Margin, Rect, RichText, Sense, Stroke, pos2, vec2};
use lcc_engine::activity::{BatchSummary, Controls, TaskInfo, Unit, fill};
use serde_json::json;

use crate::LccApp;
use crate::i18n::{tr, tr_format};
use crate::icons::{Icon, paint};
use crate::state::Dialog;
use crate::theme::Tokens;
use crate::widgets::register;

pub const SHOW_AFTER_MS: u64 = 500;
pub const MAX_ROWS: usize = 3;
pub const WIDTH: f32 = 280.0;
pub const LIST: &str = "activity:list";
pub const PLATE: &str = "activity:plate";
const THIN: f32 = 4.0;
const THIN_GAP: f32 = 2.0;

const MARGIN: i8 = 8;
const CROSS: f32 = 16.0;
const INDENT: f32 = 12.0;
/// The list's width in the new look.
const DENSE_WIDTH: f32 = 350.0;

pub fn eta_text(ms: u64) -> String {
    let secs = ms / 1000;
    if secs < 60 {
        tr("less than a minute left").to_string()
    } else if secs < 90 * 60 {
        tr_format!("about {n} min left", n = secs.div_ceil(60))
    } else {
        let mins = secs.div_ceil(60);
        tr_format!("about {h} h {m} min left", h = mins / 60, m = mins % 60)
    }
}

pub fn summary_text(s: &BatchSummary) -> String {
    let mut m = format!("{}: {}", tr(&s.label), tr_format!("{n} done", n = s.done.saturating_sub(s.failed)));
    if s.failed > 0 {
        m += &tr_format!(", {n} failed", n = s.failed);
        if let Some(why) = s.reasons.first() {
            m += &format!(": {}", crate::command_error::in_language(why));
        }
    }
    if s.cancelled {
        m += &format!(" · {}", tr("cancelled"));
    }
    m
}

pub fn count_text(t: &TaskInfo) -> String {
    if t.total == 0 {
        return String::new();
    }
    match t.unit {
        Unit::Count => tr_format!("{done} of {total}", done = t.done, total = t.total),
        Unit::Bytes => tr_format!("{done} of {total} MB", done = megabytes(t.done), total = megabytes(t.total)),
        Unit::Percent => tr_format!("{pct} %", pct = t.done.saturating_mul(100) / t.total),
    }
}

fn megabytes(bytes: u64) -> String {
    let mb = bytes as f64 / 1_048_576.0;
    if mb < 10.0 { format!("{mb:.1}") } else { format!("{:.0}", mb.floor()) }
}

#[cfg(test)]
pub(crate) fn detail_line_for_tests(t: &TaskInfo) -> String {
    detail_line(t)
}

pub fn label_text(t: &TaskInfo) -> String {
    match &t.templates {
        Some(x) => fill(tr(&x.label), &x.names),
        None => tr(&t.label).to_string(),
    }
}

fn detail_text(t: &TaskInfo) -> String {
    match &t.templates {
        Some(x) if !x.detail.is_empty() => fill(tr(&x.detail), &x.names),
        _ => tr(&t.detail).to_string(),
    }
}

fn stop_warning_text(t: &TaskInfo) -> Option<String> {
    match t.templates.as_ref().and_then(|x| x.stop_warning.as_ref().map(|w| (w, &x.names))) {
        Some((w, names)) => Some(fill(tr(w), names)),
        None => t.stop_warning.as_deref().map(|w| tr(w).to_string()),
    }
}

fn detail_line(t: &TaskInfo) -> String {
    if t.cancelling {
        return tr("Stopping…").to_string();
    }
    let mut count = count_text(t);
    if t.batch {
        if let Some(ms) = t.eta_ms {
            count += &format!(" · {}", eta_text(ms));
        }
        if t.failed > 0 {
            count += &format!(" · {}", tr_format!("{n} failed", n = t.failed));
        }
    }
    let detail = detail_text(t);
    match (count.is_empty(), detail.is_empty()) {
        (false, false) => format!("{count} · {detail}"),
        (false, true) => count,
        (true, _) => detail,
    }
}

pub fn show(app: &mut LccApp, ctx: &egui::Context) {
    announce_finished(app, ctx);
    let plate = app.activity_plate_drawn.take();
    app.activity_plate = plate;
    let all = app.session.activity.list();
    if let Some(Dialog::StopWaiting { id, .. }) = &app.ui.dialog
        && !all.iter().any(|t| t.id == *id)
    {
        app.ui.dialog = None;
    }
    app.activity_bottom = None;
    if all.is_empty() {
        app.activity_expanded = false;
        app.activity_open.clear();
        app.activity_list = false;
        return;
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(100));
    let due: Vec<&TaskInfo> = all.iter().filter(|t| t.age_ms >= SHOW_AFTER_MS).collect();
    if due.is_empty() {
        app.activity_list = false;
        return;
    }
    app.activity_open.retain(|id| all.iter().any(|t| t.id == *id));
    let tasks = ordered(&due, &app.activity_open);
    if !crate::modern::on(app) {
        list(app, ctx, &tasks, plate);
        return;
    }
    app.activity_list = false;
    let t = Tokens::get(ctx);
    let shown = if app.activity_expanded { tasks.len() } else { tasks.len().min(MAX_ROWS) };
    let hidden = tasks.len().saturating_sub(shown);
    let origin = pos2(ctx.content_rect().center().x - WIDTH / 2.0, crate::modern::overlay_origin(app).y);
    let top = origin.y - 8.0;
    let max_height = (ctx.content_rect().height() - top - 60.0).max(80.0);
    let mut picked = Picked::default();
    let mut toggle = false;
    let open = app.activity_open.clone();
    let frame = egui::Frame::NONE.fill(t.chrome).stroke(Stroke::new(1.0, t.field_border)).corner_radius(6).inner_margin(Margin::same(MARGIN));
    let area = egui::Area::new(egui::Id::new("activity-stack")).order(egui::Order::Middle).fixed_pos(origin).show(ctx, |ui| {
        ui.set_max_height((ctx.content_rect().height() - top - 16.0).max(80.0));
        frame.show(ui, |ui| {
            picked = rows(ui, &t, tasks.get(..shown).unwrap_or(&tasks), &open, max_height);
            if any_stoppable(&tasks) && stop_all_link(ui, &t) {
                picked.stop_all = true;
            }
            if hidden > 0 || (app.activity_expanded && tasks.len() > MAX_ROWS) {
                ui.add_space(4.0);
                let text = if hidden > 0 { tr_format!("+{n} more", n = hidden) } else { tr("Show less").to_string() };
                let r = ui.add(egui::Label::new(RichText::new(text).font(t.font(11.0)).color(t.accent)).sense(Sense::click()));
                register(ui.ctx(), "activity:more", r.rect);
                toggle = r.clicked();
            }
        });
    });
    app.activity_bottom = Some(area.response.rect.bottom());
    apply(app, picked);
    if toggle {
        app.activity_expanded = !app.activity_expanded;
    }
}

#[derive(Default)]
struct Picked {
    /// "Stop all": every background action (`activity.cancel` with `all`).
    stop_all: bool,
    cancel: Option<u64>,
    stop: Option<(u64, String, String)>,
    fold: Option<u64>,
    control: Option<(Controls, Control)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Control {
    Toggle,
    Settings,
}

fn control(app: &mut LccApp, c: &Controls, what: Control) {
    let r = match what {
        Control::Toggle => app.run(if c.paused { c.resume } else { c.pause }, json!({})),
        Control::Settings => match c.settings_section {
            Some(section) => app.run("app.settings", json!({"section": section})),
            None => app.run("app.settings", json!({"tab": c.settings_tab})),
        },
    };
    if let Err(e) = r {
        app.ui.status = e;
    }
}

fn control_icons(ui: &mut egui::Ui, t: &Tokens, task: &TaskInfo) -> Option<Control> {
    let c = task.controls.as_ref()?;
    let mut clicked = None;
    let (icon, name, id) = if c.paused { (Icon::Play, "Resume", "resume") } else { (Icon::Pause, "Pause", "pause") };
    let (rect, r) = ui.allocate_exact_size(vec2(CROSS, CROSS), Sense::click());
    crate::widgets::announce(&r, tr(name));
    paint(ui.painter(), rect.shrink(2.0), icon, if r.hovered() { t.text } else { t.icon });
    register(ui.ctx(), format!("activity:{id}:{}", task.id), rect);
    if r.on_hover_text(tr(name)).clicked() {
        clicked = Some(Control::Toggle);
    }
    let (rect, r) = ui.allocate_exact_size(vec2(CROSS, CROSS), Sense::click());
    crate::widgets::announce(&r, tr("Settings"));
    paint(ui.painter(), rect.shrink(2.0), Icon::Gear, if r.hovered() { t.text } else { t.icon });
    register(ui.ctx(), format!("activity:settings:{}", task.id), rect);
    if r.on_hover_text(tr("Settings")).clicked() {
        clicked = Some(Control::Settings);
    }
    clicked
}

fn icons_width(task: &TaskInfo, cross: bool) -> f32 {
    let n = usize::from(cross) + if task.controls.is_some() { 2 } else { 0 };
    n as f32 * (CROSS + 6.0)
}

impl Picked {
    /// What `other` asked for, added to this.
    fn merge(&mut self, other: Picked) {
        self.stop_all |= other.stop_all;
        self.cancel = self.cancel.or(other.cancel);
        self.stop = self.stop.take().or(other.stop);
        self.fold = self.fold.or(other.fold);
        self.control = self.control.take().or(other.control);
    }
}

/// The new look's head of the list: "Activity" and, when something can be stopped, the Stop All key. `true` when pressed.
fn head(ui: &mut egui::Ui, stoppable: bool) -> bool {
    let s = crate::look::style_of(ui);
    let g = &s.grid;
    let mut pressed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = g.step;
        let key_w = crate::look::Draw::of(ui).key_w(tr("Stop all")).max(2.0 * g.number_w).ceil();
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), g.footer_key), Sense::hover());
        let d = crate::look::Draw::of(ui);
        let name = d.strong();
        d.text(rect.with_max_x(rect.right() - key_w - g.step), Align::Min, rect.center().y, name, tr("Activity"));
        if stoppable {
            let key = Rect::from_min_size(pos2(rect.right() - key_w, rect.top()), vec2(key_w, g.footer_key));
            let r = crate::look::parts::key(ui, key, "activity-stop-all", crate::look::Mark::Text(tr("Stop all")), crate::look::PLAIN);
            register(ui.ctx(), "activity:stopAll", key);
            pressed = r.clicked();
        }
    });
    pressed
}

fn apply(app: &mut LccApp, picked: Picked) {
    if picked.stop_all {
        stop_all(app);
    }
    if let Some(id) = picked.cancel {
        cancel(app, id);
    }
    if let Some((c, what)) = picked.control {
        control(app, &c, what);
    }
    if let Some((id, task, warning)) = picked.stop
        && app.ui.dialog.is_none()
    {
        app.ui.dialog = Some(Dialog::StopWaiting { id, task, warning });
    }
    if let Some(id) = picked.fold
        && !app.activity_open.remove(&id)
    {
        app.activity_open.insert(id);
    }
}

fn rows(ui: &mut egui::Ui, t: &Tokens, tasks: &[(&TaskInfo, u8, usize)], open: &std::collections::HashSet<u64>, max_height: f32) -> Picked {
    let mut picked = Picked::default();
    // the new look: the list is as wide as its picture, inside a window frame of one gutter
    let inner = match crate::look::dense(ui) {
        Some(s) => DENSE_WIDTH - 2.0 * (s.grid.gutter + s.grid.line),
        None => WIDTH - 2.0 * (f32::from(MARGIN) + 1.0),
    };
    ui.set_width(inner);
    ui.spacing_mut().item_spacing.y = 3.0;
    egui::ScrollArea::vertical().max_height(max_height).auto_shrink([false, true]).show_following(ui, |ui| {
        for (i, (task, depth, kids)) in tasks.iter().enumerate() {
            if i > 0 {
                ui.add_space(6.0);
            }
            let indent = if *depth > 0 { INDENT } else { 0.0 };
            let clicked = ui
                .horizontal(|ui| {
                    ui.add_space(indent);
                    ui.vertical(|ui| row(ui, t, task, inner - indent, *kids, open.contains(&task.id))).inner
                })
                .inner;
            if clicked.cross {
                picked.cancel = Some(task.id);
            }
            if clicked.stop
                && let Some(warning) = stop_warning_text(task)
            {
                picked.stop = Some((task.id, label_text(task), warning));
            }
            if clicked.fold {
                picked.fold = Some(task.id);
            }
            if let (Some(what), Some(c)) = (clicked.control, &task.controls) {
                picked.control = Some((c.clone(), what));
            }
        }
    });
    picked
}

fn list(app: &mut LccApp, ctx: &egui::Context, tasks: &[(&TaskInfo, u8, usize)], plate: Option<Rect>) {
    let Some(plate) = plate else {
        app.activity_list = false;
        return;
    };
    if !app.activity_list {
        return;
    }
    let id = egui::Id::new(LIST);
    let last = ctx.memory(|m| m.area_rect(id));
    let outside =
        ctx.input(|i| i.pointer.any_click() && i.pointer.interact_pos().is_some_and(|p| !plate.contains(p) && last.is_none_or(|r| !r.contains(p))));
    if outside || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        app.activity_list = false;
        return;
    }
    let t = Tokens::get(ctx);
    let origin = pos2(plate.left(), plate.bottom() + 8.0);
    let max_height = (ctx.content_rect().bottom() - origin.y - 60.0).max(80.0);
    let open = app.activity_open.clone();
    let mut picked = Picked::default();
    // Compact's sharper corners, as its other cards (Classic's otherwise)
    let frame = if crate::look::active(ctx) {
        let s = crate::look::style_ctx(ctx);
        crate::look::rows::window_frame(s).inner_margin(Margin::same(s.grid.gutter as i8))
    } else {
        egui::Frame::NONE.fill(t.chrome).stroke(Stroke::new(1.0, t.field_border)).corner_radius(t.radius(6.0)).inner_margin(Margin::same(MARGIN))
    };
    let area = egui::Area::new(id).order(egui::Order::Foreground).fixed_pos(origin).show(ctx, |ui| {
        ui.set_max_height((ctx.content_rect().bottom() - origin.y - 16.0).max(80.0));
        frame.show(ui, |ui| {
            let dense = crate::look::dense(ui).is_some();
            if dense && head(ui, any_stoppable(tasks)) {
                picked.stop_all = true;
            }
            picked.merge(rows(ui, &t, tasks, &open, max_height));
            if !dense && any_stoppable(tasks) && stop_all_link(ui, &t) {
                picked.stop_all = true;
            }
        });
    });
    register(ctx, LIST, area.response.rect);
    app.activity_bottom = Some(area.response.rect.bottom());
    apply(app, picked);
}

fn plate_tasks(app: &LccApp) -> Vec<TaskInfo> {
    if crate::modern::on(app) {
        return Vec::new();
    }
    due_tasks(app).into_iter().map(|(t, ..)| t).collect()
}

fn due_tasks(app: &LccApp) -> Vec<(TaskInfo, u8, usize)> {
    let all = app.session.activity.list();
    let due: Vec<&TaskInfo> = all.iter().filter(|t| t.age_ms >= SHOW_AFTER_MS).collect();
    ordered(&due, &std::collections::HashSet::new()).into_iter().map(|(t, a, b)| (t.clone(), a, b)).collect()
}

pub fn fullscreen(app: &mut LccApp, ctx: &egui::Context) {
    let tasks = due_tasks(app);
    let [first, rest @ ..] = tasks.as_slice() else { return };
    ctx.request_repaint_after(std::time::Duration::from_millis(100));
    let t = Tokens::get(ctx);
    let rect = ctx.content_rect();
    let width = WIDTH;
    let origin = pos2(rect.right() - width - MARGIN as f32, rect.top() + f32::from(MARGIN));
    let frame =
        egui::Frame::NONE.fill(t.chrome).stroke(Stroke::new(1.0, t.field_border)).corner_radius(t.radius(6.0)).inner_margin(Margin::same(MARGIN));
    let mut bars: Vec<egui::Rect> = Vec::new();
    let area = egui::Area::new(egui::Id::new("activity-fullscreen")).order(egui::Order::Middle).fixed_pos(origin).show(ctx, |ui| {
        frame.show(ui, |ui| {
            ui.set_width(width - 2.0 * (f32::from(MARGIN) + 1.0));
            ui.spacing_mut().item_spacing.y = 3.0;
            let caption = if rest.is_empty() { label_text(&first.0) } else { tr_format!("{n} operations in progress…", n = tasks.len()) };
            ui.add(egui::Label::new(RichText::new(caption).font(t.font(11.5)).color(t.text)).truncate().selectable(false));
            let shown = tasks.len().min(MAX_ROWS);
            for task in tasks.iter().take(shown) {
                let fraction = crate::progress::fraction_of(task.0.done, task.0.total);
                let r = crate::progress::Progress::new(fraction).width(ui.available_width()).height(THIN).dimmed(task.0.cancelling).show(ui);
                bars.push(r.rect);
            }
            if tasks.len() > shown {
                ui.add(
                    egui::Label::new(RichText::new(tr_format!("+{n} more", n = tasks.len() - shown)).font(t.font(11.0)).color(t.text_dim))
                        .truncate()
                        .selectable(false),
                );
            }
        })
    });
    register(ctx, "activity:fullscreen", area.response.rect);
    for (task, r) in tasks.iter().take(bars.len()).zip(&bars) {
        register(ctx, format!("activity:fullscreen:bar:{}", task.0.id), *r);
    }
}

pub fn in_plate(app: &LccApp) -> bool {
    !plate_tasks(app).is_empty()
}

pub fn plate(app: &mut LccApp, ui: &mut egui::Ui, area: Rect) {
    let top = plate_tasks(app);
    if top.is_empty() {
        return;
    }
    app.activity_plate_drawn = Some(area);
    let t = Tokens::get(ui.ctx());
    let resp = ui.interact(area, egui::Id::new(PLATE), Sense::click());
    crate::access::button(&resp, "Activity");
    register(ui.ctx(), PLATE, area);
    let resp = resp.on_hover_text(tr("Show running tasks"));
    let list_open = app.activity_list;
    let mut cancel = None;
    let mut controlled = None;
    ui.scope_builder(egui::UiBuilder::new().max_rect(area).layout(Layout::top_down(Align::Min)), |ui| {
        ui.spacing_mut().item_spacing.y = 3.0;
        let width = area.width();
        if let [task] = top.as_slice() {
            ui.add_space(((area.height() - 18.0 - 3.0 - 6.0) / 2.0).max(0.0));
            ui.horizontal(|ui| {
                let cross = task.cancellable && !task.cancelling && !list_open && task.stop_warning.is_none();
                let icons = if list_open { 0.0 } else { icons_width(task, cross) };
                let label_w = width - icons;
                ui.allocate_ui_with_layout(vec2(label_w, 18.0), Layout::left_to_right(Align::Center), |ui| {
                    ui.set_width(label_w);
                    ui.add(egui::Label::new(RichText::new(label_text(task)).font(t.font(12.0)).color(t.text)).truncate().selectable(false));
                });
                if !list_open
                    && let Some(what) = control_icons(ui, &t, task)
                    && let Some(c) = &task.controls
                {
                    controlled = Some((c.clone(), what));
                }
                if cross {
                    let (rect, r) = ui.allocate_exact_size(vec2(CROSS, CROSS), Sense::click());
                    crate::widgets::announce(&r, crate::i18n::tr("Cancel"));
                    paint(ui.painter(), rect.shrink(2.0), Icon::Close, if r.hovered() { t.text } else { t.icon });
                    register(ui.ctx(), format!("activity:cancel:{}", task.id), rect);
                    if r.on_hover_text(tr("Cancel")).clicked() {
                        cancel = Some(task.id);
                    }
                }
            });
            bar(ui, task, width);
        } else {
            let caption = tr_format!("{n} operations in progress…", n = top.len());
            let fit = (((area.height() - 14.0 - 3.0 + THIN_GAP) / (THIN + THIN_GAP)).floor().max(1.0)) as usize;
            let n = top.len().min(fit);
            let used = 14.0 + 3.0 + n as f32 * (THIN + THIN_GAP) - THIN_GAP;
            ui.add_space(((area.height() - used) / 2.0).max(0.0));
            ui.add(egui::Label::new(RichText::new(caption).font(t.font(11.5)).color(t.text)).truncate().selectable(false));
            ui.spacing_mut().item_spacing.y = THIN_GAP;
            for task in top.iter().take(n) {
                let fraction = crate::progress::fraction_of(task.done, task.total);
                let r = crate::progress::Progress::new(fraction).width(width).height(THIN).dimmed(task.cancelling).show(ui);
                crate::widgets::screen_reader_name(ui.ctx(), r.id, &label_text(task));
                register(ui.ctx(), format!("activity:bar:{}", task.id), r.rect);
            }
        }
    });
    if let Some(id) = cancel {
        self::cancel(app, id);
    } else if let Some((c, what)) = controlled {
        control(app, &c, what);
    } else if resp.clicked()
        && let Err(e) = app.run("view.activityList", serde_json::json!({}))
    {
        app.ui.status = e;
    }
}

fn ordered<'a>(tasks: &[&'a TaskInfo], open: &std::collections::HashSet<u64>) -> Vec<(&'a TaskInfo, u8, usize)> {
    let ids: std::collections::HashSet<u64> = tasks.iter().map(|t| t.id).collect();
    // (one pass over the rows, not one per row: a batch of hundreds of photos has hundreds of children; runs several
    // times a frame)
    let mut kids_of: std::collections::HashMap<u64, Vec<&'a TaskInfo>> = std::collections::HashMap::new();
    for k in tasks {
        if let Some(p) = k.parent {
            kids_of.entry(p).or_default().push(k);
        }
    }
    let mut out = Vec::with_capacity(tasks.len());
    for t in tasks.iter().filter(|t| t.parent.is_none_or(|p| !ids.contains(&p))) {
        let kids = kids_of.remove(&t.id).unwrap_or_default();
        out.push((*t, 0, kids.len()));
        if open.contains(&t.id) {
            out.extend(kids.into_iter().map(|k| (k, 1, 0)));
        }
    }
    out
}

fn announce_finished(app: &mut LccApp, ctx: &egui::Context) {
    let finished = app.session.activity.finished();
    let Some(last) = finished.last().map(|s| s.seq) else { return };
    if last <= app.activity_seen_seq {
        return;
    }
    let seen = app.activity_seen_seq;
    app.activity_seen_seq = last;
    let new: Vec<&BatchSummary> = finished.iter().filter(|s| s.seq > seen && !s.reported && s.done >= 2).collect();
    if let Some(s) = new.iter().find(|s| s.failed > 0).or(new.last()) {
        let text = summary_text(s);
        if s.failed > 0 {
            app.toast_error(ctx, text);
        } else {
            app.toast(ctx, text);
        }
    }
}

/// Stop all: every background action at once, the import finish included (`activity.cancel` with `all`). Flags and
/// queues only: the window never waits for the work to stop.
pub(crate) fn stop_all(app: &mut LccApp) {
    let _ = app.session.execute("activity.cancel", &json!({"all": true}));
}

/// Whether "Stop all" has anything to stop: a task that can be cancelled and isn't stopping yet.
fn any_stoppable(tasks: &[(&TaskInfo, u8, usize)]) -> bool {
    tasks.iter().any(|(t, _, _)| t.cancellable && !t.cancelling)
}

/// The "Stop all" link under the rows; `true` when clicked.
fn stop_all_link(ui: &mut egui::Ui, t: &Tokens) -> bool {
    ui.add_space(4.0);
    let r = ui.add(egui::Label::new(RichText::new(tr("Stop all")).font(t.font(11.0)).color(t.accent)).sense(Sense::click()));
    register(ui.ctx(), "activity:stopAll", r.rect);
    r.clicked()
}

/// ✕ on task `id`'s row. The task may have just finished or stopped being cancellable (nothing to tell the user), so
/// the command goes to the engine directly (`LccApp::run` would put its error in the status bar).
pub(crate) fn cancel(app: &mut LccApp, id: u64) {
    let _ = app.session.execute("activity.cancel", &json!({"id": id}));
}

struct RowClicks {
    cross: bool,
    stop: bool,
    fold: bool,
    control: Option<Control>,
}

fn row(ui: &mut egui::Ui, t: &Tokens, task: &TaskInfo, width: f32, kids: usize, open: bool) -> RowClicks {
    let mut clicked = false;
    let mut stop = false;
    let mut fold = false;
    let mut control = None;
    let stoppable = task.cancellable && !task.cancelling;
    let r = ui.vertical(|ui| {
        ui.set_width(width);
        ui.horizontal(|ui| {
            let cross = stoppable && task.stop_warning.is_none();
            let dense = crate::look::dense(ui);
            // the new look: a Cancel key in place of the cross
            let key_w = dense.map_or(0.0, |s| crate::look::Draw::of(ui).key_w(tr("Cancel")).max(2.0 * s.grid.number_w).ceil());
            let label_w = if cross && dense.is_some() { width - icons_width(task, false) - key_w - 8.0 } else { width - icons_width(task, cross) };
            let head_h = dense.map_or(18.0, |s| s.grid.footer_key);
            ui.allocate_ui_with_layout(vec2(label_w, head_h), Layout::left_to_right(Align::Center), |ui| {
                ui.set_width(label_w);
                let size = dense.map_or(12.5, |s| s.text.list);
                ui.add(egui::Label::new(RichText::new(label_text(task)).font(t.font(size)).color(t.text)).truncate());
            });
            control = control_icons(ui, t, task);
            if cross && dense.is_some() {
                let resp =
                    crate::button::Button::new("Cancel").widget(format!("activity:cancel:{}", task.id)).min_width(key_w).min_height(head_h).show(ui);
                clicked = resp.clicked();
            } else if cross {
                let (rect, resp) = ui.allocate_exact_size(vec2(CROSS, CROSS), Sense::click());
                crate::widgets::announce(&resp, crate::i18n::tr("Cancel"));
                paint(ui.painter(), rect.shrink(2.0), Icon::Close, if resp.hovered() { t.text } else { t.icon });
                register(ui.ctx(), format!("activity:cancel:{}", task.id), rect);
                clicked = resp.on_hover_text(tr("Cancel")).clicked();
            }
        });
        bar(ui, task, width);
        let line = detail_line(task);
        if !line.is_empty() {
            let size = crate::look::dense(ui).map_or(11.0, |s| s.text.body);
            let r = ui.add(egui::Label::new(RichText::new(line).font(t.font(size)).color(t.text_dim)).truncate());
            if let Some(why) = task.first_failure.as_deref().filter(|_| task.failed > 0) {
                r.on_hover_text(crate::command_error::in_language(why));
            }
        }
        if stoppable && task.stop_warning.is_some() {
            let r = ui.add(egui::Label::new(RichText::new(tr("Stop Waiting…")).font(t.font(11.0)).color(t.accent)).sense(Sense::click()));
            crate::widgets::announce(&r, tr("Stop Waiting…"));
            register(ui.ctx(), format!("activity:stop:{}", task.id), r.rect);
            stop = r.clicked();
        }
        if kids > 0 {
            let text = if open { tr("Hide each photo").to_string() } else { tr_format!("Show each photo ({n})", n = kids) };
            let r = ui.add(egui::Label::new(RichText::new(text).font(t.font(11.0)).color(t.accent)).sense(Sense::click()));
            register(ui.ctx(), format!("activity:children:{}", task.id), r.rect);
            fold = r.clicked();
        }
    });
    register(ui.ctx(), format!("activity:row:{}", task.id), r.response.rect);
    RowClicks { cross: clicked, stop, fold, control }
}

pub(crate) fn bar(ui: &mut egui::Ui, task: &TaskInfo, width: f32) -> egui::Response {
    let fraction = (task.total > 0).then_some((task.done as f64 / task.total as f64) as f32);
    if let (Some(share), Some(s)) = (fraction, crate::look::dense(ui)) {
        let (rect, response) = ui.allocate_exact_size(vec2(width, s.grid.control_h / 2.0), Sense::hover());
        crate::look::Draw::of(ui).progress(rect, share);
        crate::widgets::screen_reader_name(ui.ctx(), response.id, &label_text(task));
        return response;
    }
    let response = crate::progress::Progress::new(fraction).width(width).dimmed(task.cancelling).show(ui);
    crate::widgets::screen_reader_name(ui.ctx(), response.id, &label_text(task));
    response
}
