//! The secondary window (Window ▸ Secondary Display): for a second display while the main window
//! shows the grid or the tools. Its mode ([`crate::module::SecondMode`]) is Grid, Loupe (Normal:
//! the active photo; Live: the photo under the pointer; Locked: a fixed photo), Compare, Survey or
//! Slideshow; ⇧G / ⇧E / ⇧C / ⇧N / ⌘⇧↩ in the Classic keymap. The window has its own mode
//! switcher (top), filter bar (`second.filter`, Grid) and filmstrip (`second.filmstrip`), the
//! same in a native window and in the floating window egui uses where there are none.

use std::sync::Arc;

use egui::{Color32, Rect, Sense, pos2, vec2};
use lcc_catalog::{Catalog, Filter, Flag, Photo, PhotoId, RatingOp, Source};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::LccApp;
use crate::module::SecondMode;
use crate::render::Slot;
use crate::widgets::register;

/// Seconds per photo in the secondary slideshow.
const SLIDE_SECONDS: f64 = 4.0;
/// The most photos the secondary grid draws; "Showing n of m" says when there are more. (Survey shows
/// what the main window's does: [`super::compare::SURVEY_MAX`].)
const MAX_TILES: usize = 200;
/// The longest text the filter keeps, in characters.
const MAX_FILTER_TEXT: usize = 200;
const BAR_H: f32 = 30.0;
const FILM_H: f32 = 84.0;

/// The secondary window's filter: a search text, a minimum rating, picks only. It narrows the Grid, the
/// filmstrip and the Slideshow (not the Loupe, Compare or Survey), and it is the catalog's own filter
/// that decides what passes ([`SecondFilter::to_filter`]), so a text finds in this window what it finds
/// in the grid.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SecondFilter {
    pub text: String,
    pub rating: u8,
    pub picks: bool,
}

impl SecondFilter {
    fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.rating == 0 && !self.picks
    }

    /// The library filter that says the same: the text as the search box reads it (every word against the
    /// file name, title, caption, keywords, camera, lens… and `rating:3`-style fields), this rating or more,
    /// picks only.
    pub fn to_filter(&self) -> Filter {
        Filter {
            text: self.text.trim().to_string(),
            rating: self.rating,
            rating_op: RatingOp::AtLeast,
            flag: self.picks.then_some(Flag::Pick),
            ..Default::default()
        }
    }
}

/// `second.filter {text?, rating?: 0..5, picks?: bool, clear?: bool}`. Every value is checked before any is
/// applied, so a refusal leaves the filter as it was; `null` leaves a value alone. The result is the filter,
/// with `truncated: true` when the text was longer than [`MAX_FILTER_TEXT`] characters and was cut.
pub fn set_filter(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let given = |key: &str| p.get(key).filter(|v| !v.is_null());
    let clear = match given("clear") {
        None => false,
        Some(v) => v.as_bool().ok_or("second.filter: clear is true or false")?,
    };
    let text = match given("text") {
        None => None,
        Some(v) => Some(v.as_str().ok_or("second.filter: text is a string")?),
    };
    let rating = match given("rating") {
        None => None,
        Some(v) => Some(v.as_u64().filter(|r| *r <= 5).ok_or("second.filter: rating is 0..5")?),
    };
    let picks = match given("picks") {
        None => None,
        Some(v) => Some(v.as_bool().ok_or("second.filter: picks is true or false")?),
    };
    let mut f = if clear { SecondFilter::default() } else { app.ui.second_filter.clone() };
    let mut truncated = false;
    if let Some(t) = text {
        f.text = t.chars().take(MAX_FILTER_TEXT).collect();
        truncated = t.chars().nth(MAX_FILTER_TEXT).is_some();
    }
    if let Some(r) = rating {
        f.rating = u8::try_from(r).unwrap_or(5);
    }
    if let Some(b) = picks {
        f.picks = b;
    }
    app.ui.second_filter = f;
    let mut out = json!(app.ui.second_filter);
    if let (true, Value::Object(fields)) = (truncated, &mut out) {
        fields.insert("truncated".into(), json!(true));
    }
    Ok(out)
}

/// A [`SecondFilter`] ready to test photos with. The catalog's filter also decides what is in view
/// (Recently Deleted, a browsed folder); the list this window filters is the view already, so those two
/// questions are answered the way each photo needs, and only text, rating and pick are asked.
struct Matcher {
    live: Filter,
    deleted: Filter,
}

impl Matcher {
    fn new(f: &SecondFilter) -> Self {
        let live = f.to_filter();
        Matcher { deleted: Filter { deleted: true, ..live.clone() }, live }
    }

    fn passes(&self, p: &Photo, cat: &Catalog) -> bool {
        if p.deleted {
            return self.deleted.matches(p, cat);
        }
        // a browsed photo (Folder view) only matches a filter that names its folder
        if p.local
            && let Source::File { path } = &p.source
            && let Some((dir, _)) = path.rsplit_once(['/', '\\'])
        {
            return Filter { folder: Some(dir.to_string()), ..self.live.clone() }.matches(p, cat);
        }
        self.live.matches(p, cat)
    }
}

/// What the filter let through for one generation of the visible photos.
#[derive(Clone)]
struct Passed {
    generation: u64,
    filter: SecondFilter,
    ids: Arc<[PhotoId]>,
}

/// The library's visible photos that pass the secondary filter: all of them, shared rather than copied
/// (with no filter, the very list the library holds). A filter's answer is kept until the visible
/// photos change (any edit to the catalog is a new generation) or the filter does.
pub fn passing(app: &mut LccApp, ctx: &egui::Context) -> Arc<[PhotoId]> {
    let (generation, all) = app.session.visible_shared();
    if app.ui.second_filter.is_empty() {
        return all;
    }
    let key = egui::Id::new("second-window-passing");
    if let Some(kept) = ctx.data(|d| d.get_temp::<Passed>(key))
        && kept.generation == generation
        && kept.filter == app.ui.second_filter
    {
        return kept.ids;
    }
    let matcher = Matcher::new(&app.ui.second_filter);
    let cat = &app.session.catalog;
    let ids: Arc<[PhotoId]> = all.iter().copied().filter(|id| cat.photo(*id).is_some_and(|p| matcher.passes(p, cat))).collect();
    ctx.data_mut(|d| d.insert_temp(key, Passed { generation, filter: app.ui.second_filter.clone(), ids: ids.clone() }));
    ids
}

/// The first `max` of `ids` (all of them when there are fewer): what the grid draws.
fn first_of(ids: &[PhotoId], max: usize) -> &[PhotoId] {
    ids.get(..max).unwrap_or(ids)
}

/// Whether the filmstrip fits under a view `area_height` tall: only where the view stays more than
/// twice its height.
fn film_fits(area_height: f32) -> bool {
    area_height > FILM_H * 2.0
}

/// The cells of a filmstrip `fits` photos wide over `len` photos with the active one at `at`: where the
/// window starts (the active photo near its middle, the window kept inside the list) and how many
/// photos it holds. An active photo that isn't in the list (`None`) starts at the first.
fn film_window(len: usize, at: Option<usize>, fits: usize) -> (usize, usize) {
    let start = at.unwrap_or(0).saturating_sub(fits / 2).min(len.saturating_sub(fits));
    (start, fits.min(len.saturating_sub(start)))
}

/// Columns of the Grid's tiles: a near-square block for the shape of the area. Survey and Compare have
/// their own ([`super::compare::survey_columns`], two).
fn grid_columns(n: usize, area: Rect) -> usize {
    ((n as f32 * area.width() / area.height().max(1.0)).sqrt().ceil() as usize).clamp(1, n.max(1))
}

/// The columns the tiles of `mode` take.
fn tile_columns(mode: SecondMode, n: usize, area: Rect) -> usize {
    match mode {
        SecondMode::Compare => 2,
        SecondMode::Survey => super::compare::survey_columns(n, area),
        _ => grid_columns(n, area),
    }
}

/// Run a command from this window's controls; a refusal is shown, not dropped.
fn run(app: &mut LccApp, ctx: &egui::Context, command: &str, params: Value) {
    let r = app.run(command, params);
    app.report(ctx, r);
}

/// The Secondary Display's window between frames: what it was built with, and how its frame is
/// followed to be remembered (`UiState::second_display`).
#[derive(Debug)]
pub struct Host {
    /// What the open window was built with, kept as it was while it is open: egui moves and
    /// resizes a window whenever its builder differs from the last, so a builder made from each
    /// frame's place would fight a drag. Made again, from the place remembered, each time the
    /// window is shown (it is destroyed when hidden).
    builder: Option<egui::ViewportBuilder>,
    /// It has drawn a frame (it is built hidden and shown after it, so it never flashes empty).
    painted: bool,
    /// It was then asked to show.
    shown: bool,
    /// It had the keyboard focus at its last frame.
    focused: bool,
    /// It was reopened by a restore (launch, a catalog switch), not by the person: once it shows,
    /// the focus goes back to the Primary, whose shortcuts they are about to use.
    pub(crate) restored: bool,
    watch: crate::window_place::WindowWatch,
    /// Where another catalog left it, to move the open window to.
    pub(crate) move_to: Option<crate::window_place::WindowPlace>,
    /// Until when (its clock) its frame is not taken: it was just moved there.
    hold_until: Option<f64>,
}

impl Default for Host {
    fn default() -> Self {
        Host { builder: None, painted: false, shown: false, focused: false, restored: false, watch: second_watch(), move_to: None, hold_until: None }
    }
}

fn second_watch() -> crate::window_place::WindowWatch {
    crate::window_place::WindowWatch::default().at_least(crate::window_place::SECOND_MIN_SIZE)
}

/// The Secondary Display is about to be reopened by a restore, not by the person: it gives the
/// focus back to the Primary once it shows. Nothing changes when its window is already open.
pub fn restoring(app: &mut LccApp) {
    if app.ui.second_window && app.second_host.builder.is_none() {
        app.second_host.restored = true;
    }
}

/// Whether the Secondary Display's window has the focus (the app is in front, though the Primary
/// is not the window in front).
pub fn focused(app: &LccApp) -> bool {
    app.ui.second_window && app.second_host.focused
}

/// How long a window sent to another catalog's place is given to get there.
const MOVE_SETTLE_SECONDS: f64 = 1.0;

pub fn show(app: &mut LccApp, ctx: &egui::Context) {
    if !app.ui.second_window {
        // (closed: the next one is built from the place remembered)
        app.second_host = Host::default();
        return;
    }
    let vid = egui::ViewportId::from_hash_of("app-second-window");
    let place = app.ui.second_display;
    // (a builder's sizes and place are taken as the interface's points, which the zoom scales;
    // the remembered frame is in the system's)
    let zoom = Some(ctx.zoom_factor()).filter(|z| z.is_finite() && *z > 0.0).unwrap_or(1.0);
    let points = |v: [f32; 2]| [v[0] / zoom, v[1] / zoom];
    let builder = app.second_host.builder.get_or_insert_with(|| {
        let b = egui::ViewportBuilder::default()
            .with_inner_size(place.map_or([960.0, 640.0], |p| points(p.size)))
            .with_min_inner_size(points(crate::window_place::SECOND_MIN_SIZE))
            .with_visible(false);
        let b = match place.and_then(|p| p.position) {
            Some(at) => b.with_position(points(at)),
            None => b,
        };
        if place.is_some_and(|p| p.zoomed) { b.with_maximized(true) } else { b }
    });
    // (only the title follows the interface while it is open: it is the language's, and a title
    // changed moves nothing)
    builder.title = Some(crate::i18n::tr("{app}: Second Window").to_string());
    let builder = builder.clone();
    ctx.show_viewport_immediate(vid, builder, |ctx, class| {
        // (without native windows — web, headless — egui wraps this in a floating window)
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(Color32::BLACK)).show(ctx, |ui| body(app, ui));
        if class != egui::ViewportClass::EmbeddedWindow {
            follow(app, ctx);
            if ctx.input(|i| i.viewport().close_requested()) {
                app.ui.second_window = false;
            }
        }
    });
}

/// The open window, each frame: shown once it has drawn, moved where another catalog left it,
/// and otherwise its frame noted to be remembered.
fn follow(app: &mut LccApp, ctx: &egui::Context) {
    let host = &mut app.second_host;
    host.focused = ctx.input(|i| i.viewport().focused) == Some(true);
    if !std::mem::replace(&mut host.painted, true) {
        // (its first frame is drawn hidden: shown with the next, and its frame taken from then on)
        ctx.request_repaint();
        return;
    }
    if !std::mem::replace(&mut host.shown, true) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.request_repaint();
        return;
    }
    if std::mem::take(&mut host.restored) {
        // (shown in the frame before, and taking the focus as a new window does)
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Focus);
    }
    let zoom = ctx.zoom_factor();
    let (now, seen) = ctx.input(|i| (i.time, crate::window_place::Seen::of(i.viewport(), i.content_rect(), zoom)));
    if let Some(place) = host.move_to.take() {
        for command in crate::window_place::moved_to(place, seen.zoomed, zoom) {
            ctx.send_viewport_cmd(command);
        }
        host.watch = second_watch();
        host.hold_until = Some(now + MOVE_SETTLE_SECONDS);
    }
    if host.hold_until.is_some_and(|until| now < until) {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        return;
    }
    host.hold_until = None;
    let remembered = app.ui.second_display.and_then(|p| p.checked_at_least(crate::window_place::SECOND_MIN_SIZE));
    app.ui.second_display = host.watch.note(remembered, &seen, now);
    if let Some(wait) = host.watch.waits(now) {
        ctx.request_repaint_after(wait);
    }
}

/// The mode switcher's entries: (command, label, mode).
const MODES: &[(&str, &str, SecondMode)] = &[
    ("second.grid", "Grid", SecondMode::Grid),
    ("second.loupe", "Normal", SecondMode::Loupe),
    ("second.live", "Live", SecondMode::Live),
    ("second.locked", "Locked", SecondMode::Locked),
    ("second.compare", "Compare", SecondMode::Compare),
    ("second.survey", "Survey", SecondMode::Survey),
    ("second.slideshow", "Slideshow", SecondMode::Slideshow),
];

fn body(app: &mut LccApp, ui: &mut egui::Ui) {
    let full = ui.available_rect_before_wrap();
    ui.allocate_rect(full, Sense::hover());
    let mut area = full;
    // mode switcher
    let bar = Rect::from_min_size(full.min, vec2(full.width(), BAR_H));
    area.min.y = bar.bottom();
    mode_bar(app, ui, bar);
    // filter bar (Grid)
    if app.ui.second_mode == SecondMode::Grid {
        let fb = Rect::from_min_size(pos2(full.left(), area.top()), vec2(full.width(), BAR_H));
        area.min.y = fb.bottom();
        filter_bar(app, ui, fb);
    }
    // filmstrip (not under the grid or the slideshow)
    let film_on = app.ui.second_filmstrip && !matches!(app.ui.second_mode, SecondMode::Grid | SecondMode::Slideshow);
    if film_on && film_fits(area.height()) {
        let film = Rect::from_min_max(pos2(full.left(), full.bottom() - FILM_H), full.max);
        area.max.y = film.top();
        filmstrip(app, ui, film);
    }
    register(ui.ctx(), "view:secondWindow", area);
    view(app, ui, area);
}

fn mode_bar(app: &mut LccApp, ui: &mut egui::Ui, bar: Rect) {
    ui.painter().rect_filled(bar, 0.0, Color32::from_gray(24));
    let mut x = bar.left() + 8.0;
    for (cmd, label, mode) in MODES {
        let text = crate::i18n::tr(label);
        let w = 18.0 + ui.painter().layout_no_wrap(text.to_string(), egui::FontId::proportional(12.0), Color32::WHITE).size().x;
        let r = Rect::from_min_size(pos2(x, bar.top() + 4.0), vec2(w, BAR_H - 8.0));
        let on = app.ui.second_mode == *mode;
        let resp = ui.put(r, egui::Button::new(egui::RichText::new(text).size(12.0)).selected(on));
        register(ui.ctx(), format!("secondMode:{}", cmd.trim_start_matches("second.")), r);
        if resp.clicked() {
            run(app, ui.ctx(), cmd, json!({}));
        }
        x += w + 4.0;
        if *mode == SecondMode::Grid || *mode == SecondMode::Locked {
            x += 8.0;
        }
    }
    // the filmstrip toggle, right-aligned
    if !matches!(app.ui.second_mode, SecondMode::Grid | SecondMode::Slideshow) {
        let r = Rect::from_min_size(pos2(bar.right() - 90.0, bar.top() + 4.0), vec2(82.0, BAR_H - 8.0));
        let resp = ui.put(r, egui::Button::new(egui::RichText::new(crate::i18n::tr("Filmstrip")).size(12.0)).selected(app.ui.second_filmstrip));
        register(ui.ctx(), "secondFilmstripToggle", r);
        if resp.clicked() {
            run(app, ui.ctx(), "second.filmstrip", json!({}));
        }
    }
}

fn filter_bar(app: &mut LccApp, ui: &mut egui::Ui, fb: Rect) {
    ui.painter().rect_filled(fb, 0.0, Color32::from_gray(32));
    let mut f = app.ui.second_filter.clone();
    let mut x = fb.left() + 8.0;
    let r = Rect::from_min_size(pos2(x, fb.top() + 4.0), vec2(180.0, BAR_H - 8.0));
    ui.scope_builder(egui::UiBuilder::new().max_rect(r), |ui| {
        crate::text_field::TextField::singleline("field:secondFilterText", &mut f.text)
            .hint(crate::i18n::tr("Search Photos"))
            .width(r.width())
            .show(ui);
    });
    x = r.right() + 12.0;
    for n in 0..=5u8 {
        let label = if n == 0 { crate::i18n::tr("Any").to_string() } else { format!("≥{}", "★".repeat(n as usize)) };
        let w = 16.0 + ui.painter().layout_no_wrap(label.clone(), egui::FontId::proportional(11.0), Color32::WHITE).size().x;
        let r = Rect::from_min_size(pos2(x, fb.top() + 4.0), vec2(w, BAR_H - 8.0));
        if ui.put(r, egui::Button::new(egui::RichText::new(label).size(11.0)).selected(f.rating == n)).clicked() {
            f.rating = n;
        }
        register(ui.ctx(), format!("secondFilterRating:{n}"), r);
        x = r.right() + 3.0;
    }
    let r = Rect::from_min_size(pos2(x + 10.0, fb.top() + 4.0), vec2(90.0, BAR_H - 8.0));
    ui.put(r, egui::Checkbox::new(&mut f.picks, crate::i18n::tr("Picks only")));
    register(ui.ctx(), "check:secondFilterPicks", r);
    if f != app.ui.second_filter {
        run(app, ui.ctx(), "second.filter", json!({"text": f.text, "rating": f.rating, "picks": f.picks}));
    }
}

fn filmstrip(app: &mut LccApp, ui: &mut egui::Ui, film: Rect) {
    ui.painter().rect_filled(film, 0.0, Color32::from_gray(20));
    let photos = passing(app, ui.ctx());
    let side = film.height() - 12.0;
    let active = app.session.active();
    // keep the active photo in view: start the strip so it sits near the middle (it is looked for in the whole
    // list, however long)
    let per = side + 6.0;
    let fits = ((film.width() / per).floor() as usize).max(1);
    let at = active.and_then(|a| photos.iter().position(|p| *p == a));
    let (start, count) = film_window(photos.len(), at, fits);
    let ppp = ui.ctx().pixels_per_point();
    for (i, id) in photos.iter().skip(start).take(count).enumerate() {
        let cell = Rect::from_min_size(pos2(film.left() + 6.0 + i as f32 * per, film.top() + 6.0), vec2(side, side));
        super::grid::request_thumb(app, *id, (side * ppp) as usize, 3);
        if let Some(t) = app.renderer.thumb(*id) {
            fit(ui, cell, t);
        } else {
            ui.painter().rect_filled(cell, 2.0, Color32::from_gray(40));
        }
        if Some(*id) == active {
            ui.painter().rect_stroke(cell, 2.0, egui::Stroke::new(2.0, Color32::WHITE), egui::StrokeKind::Outside);
        }
        register(ui.ctx(), format!("secondFilm:{}", id.0), cell);
        if ui.interact(cell, egui::Id::new(("second-film", id.0)), Sense::click()).clicked() {
            run(app, ui.ctx(), "library.select", json!({"ids": [id.0]}));
        }
    }
}

/// What the window shows in its current mode: the photos, and how many there were before a cap cut them
/// (the Grid's [`MAX_TILES`], the Survey's [`super::compare::SURVEY_MAX`]).
struct Shown {
    photos: Vec<PhotoId>,
    total: usize,
}

/// The photos the window's mode shows, by the rules the main window follows: Compare's pair and Survey's
/// photos are [`super::compare::compare_pair`] and [`super::compare::survey_photos`], and a photo pinned or
/// hovered shows only while it is [`super::compare::live`] (in the catalog and not in Recently Deleted).
/// `now` (s) picks the Slideshow's photo.
fn shown(app: &mut LccApp, ctx: &egui::Context, now: f64) -> Shown {
    use super::compare::{live, survey_photos};
    let active = app.session.active();
    let one = |p: Option<PhotoId>| Shown { total: usize::from(p.is_some()), photos: p.into_iter().collect() };
    match app.ui.second_mode {
        SecondMode::Loupe => one(active),
        SecondMode::Live => one(app.ui.hovered_photo.map(PhotoId).filter(|p| live(app, *p)).or(active)),
        SecondMode::Locked => one(app.ui.second_locked.map(PhotoId).filter(|p| live(app, *p)).or(active)),
        SecondMode::Compare => match pair_without_pinning(app) {
            Some((a, b)) => Shown { photos: vec![a, b], total: 2 },
            None => one(active),
        },
        SecondMode::Survey => {
            let photos = survey_photos(app);
            // (a selection longer than the survey holds says so: the main window counts the same way)
            let total = app.session.selection.ids.len().max(photos.len());
            Shown { photos, total }
        }
        SecondMode::Grid => {
            let all = passing(app, ctx);
            Shown { photos: first_of(&all, MAX_TILES).to_vec(), total: all.len() }
        }
        SecondMode::Slideshow => {
            let all = passing(app, ctx);
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(SLIDE_SECONDS / 4.0));
            let i = ((now / SLIDE_SECONDS) as usize) % all.len().max(1);
            one(all.get(i).copied())
        }
    }
}

/// [`super::compare::compare_pair`] as a question: the main window's pair when it holds one that is still alive, else
/// the pair the selection makes, without writing that pair into the main window's `compare` (which is the main
/// window's own pin: writing it here, every frame, would stop this window following the selection and decide what the
/// main window's Compare opens with).
fn pair_without_pinning(app: &mut LccApp) -> Option<(PhotoId, PhotoId)> {
    let pinned = app.ui.compare;
    let pair = super::compare::compare_pair(app);
    app.ui.compare = pinned;
    pair
}

fn view(app: &mut LccApp, ui: &mut egui::Ui, area: Rect) {
    let now = ui.ctx().input(|i| i.time);
    let Shown { photos, total } = shown(app, ui.ctx(), now);
    let Some(first) = photos.first().copied() else {
        let msg = if app.ui.second_mode == SecondMode::Grid { "No photos match the filter" } else { "No photo selected" };
        ui.painter().text(area.center(), egui::Align2::CENTER_CENTER, crate::i18n::tr(msg), egui::FontId::proportional(14.0), Color32::GRAY);
        return;
    };
    if photos.len() == 1 && app.ui.second_mode != SecondMode::Grid {
        loupe(app, ui, area, first);
        return;
    }
    // tiles: Compare two side by side, a Survey as the main window tiles it, the Grid a near-square block
    let n = photos.len();
    let cols = tile_columns(app.ui.second_mode, n, area);
    let rows = n.div_ceil(cols);
    let cw = area.width() / cols as f32;
    let ch = area.height() / rows.max(1) as f32;
    let ppp = ui.ctx().pixels_per_point();
    for (i, id) in photos.into_iter().enumerate() {
        let cell = Rect::from_min_size(pos2(area.left() + (i % cols) as f32 * cw, area.top() + (i / cols) as f32 * ch), vec2(cw, ch)).shrink(4.0);
        super::grid::request_thumb(app, id, (cell.width().max(cell.height()) * ppp) as usize, 4);
        if let Some(t) = app.renderer.thumb(id) {
            fit(ui, cell, t);
        } else {
            ui.painter().rect_filled(cell, 2.0, Color32::from_gray(30));
        }
        // a grid tile selects its photo
        if app.ui.second_mode == SecondMode::Grid {
            register(ui.ctx(), format!("secondTile:{}", id.0), cell);
            if ui.interact(cell, egui::Id::new(("second-tile", id.0)), Sense::click()).clicked() {
                run(app, ui.ctx(), "library.select", json!({"ids": [id.0]}));
            }
        }
    }
    // a cap that cut the list says how many are shown of how many there are
    if total > n && matches!(app.ui.second_mode, SecondMode::Grid | SecondMode::Survey) {
        let text = crate::i18n::tr_format!("Showing {n} of {}", total, n = n);
        ui.painter().text(
            pos2(area.right() - 12.0, area.top() + 8.0),
            egui::Align2::RIGHT_TOP,
            text,
            egui::FontId::proportional(12.0),
            Color32::GRAY,
        );
    }
}

/// One photo, rendered for this window.
fn loupe(app: &mut LccApp, ui: &mut egui::Ui, area: Rect, id: PhotoId) {
    let ppp = ui.ctx().pixels_per_point();
    let side = super::detail::texture_side(ui.ctx()).clamp(64, 4096);
    let (w, h) = (((area.width() * ppp) as usize).clamp(64, side), ((area.height() * ppp) as usize).clamp(64, side));
    // an HDR edit on an HDR display: its HDR render, as in the loupe (drafts while it is edited)
    let hdr_key =
        app.session.render_job(id, w, h, false, true).and_then(|job| super::detail::request_hdr(app, crate::render::HDR_SECOND, job, true, 94));
    super::detail::upload_hdr_views(app);
    let hdr = super::detail::hdr_texture(app, crate::render::HDR_SECOND, id, hdr_key);
    // (while a drag shows its HDR frames here, no 8-bit render of each step as well)
    if !(hdr.is_some() && super::detail::editing(app, id))
        && let Some(job) = app.session.loupe_job(id, w, h, true)
        && app.renderer.textures.get(&Slot::Second).is_none_or(|t| t.key != job.key)
        && !app.renderer.is_pending(Slot::Second)
    {
        app.renderer.request(Slot::Second, job, 95);
    }
    if let Some(v) = hdr {
        ui.painter().image(v.tex, super::layout_overlay::fit(area, v.size), FULL_UV, Color32::WHITE);
        return;
    }
    let mine = |s: Slot| app.renderer.textures.get(&s).filter(|t| t.photo == id);
    if let Some(t) = mine(Slot::Second).or_else(|| mine(Slot::Main)).or_else(|| app.renderer.thumb(id)) {
        fit(ui, area, t);
    }
}

/// The whole texture, as the UV rectangle `image` takes.
const FULL_UV: Rect = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));

/// Where a render fits in `area`: by the picture's own size (`size`), which is not the size of its
/// `tex` for a render that stayed on the GPU (that holds a 1 x 1 stand-in).
fn tex_rect(area: Rect, t: &crate::render::Tex) -> Rect {
    super::layout_overlay::fit(area, t.size)
}

fn fit(ui: &egui::Ui, area: Rect, t: &crate::render::Tex) {
    ui.painter().image(t.id(), tex_rect(area, t), FULL_UV, Color32::WHITE);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Services;

    fn app() -> LccApp {
        LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() })
    }

    fn set(app: &mut LccApp, p: Value) -> Value {
        set_filter(app, &p).unwrap_or_else(|e| panic!("{p}: {e}"))
    }

    fn exec(app: &mut LccApp, command: &str, p: Value) {
        app.session.execute(command, &p).unwrap_or_else(|e| panic!("{command} {p}: {e}"));
    }

    /// What the library grid shows for the filter `p` (and nothing else asked).
    fn grid(app: &mut LccApp, p: Value) -> Vec<PhotoId> {
        exec(app, "library.clearFilter", json!({}));
        exec(app, "library.filter", p);
        let shown = app.session.visible_cloned();
        exec(app, "library.clearFilter", json!({}));
        shown
    }

    fn ids(n: usize) -> Vec<PhotoId> {
        (0..n as u64).map(PhotoId).collect()
    }

    /// The same query finds the same photos in this window as in the grid: text across title, keywords,
    /// camera and the rest (not the file name alone), a minimum rating, picks, and the three together.
    #[test]
    fn the_same_query_finds_the_same_photos_here_and_in_the_grid() {
        let mut app = app();
        let ctx = egui::Context::default();
        let all = app.session.visible_cloned();
        assert!(all.len() >= 8, "the demo library has photos to tell apart");
        let title = app.session.catalog.photo(all[2]).map(|p| p.meta.title.clone()).unwrap_or_default();
        let camera = app.session.catalog.photo(all[3]).map(|p| p.meta.camera.clone()).unwrap_or_default();
        let keyword = app.session.catalog.photo(all[4]).and_then(|p| p.meta.keywords.first().cloned()).unwrap_or_default();
        assert!(!title.is_empty() && !camera.is_empty() && !keyword.is_empty());
        let name = app.session.catalog.photo(all[1]).map(|p| p.file_name.clone()).unwrap_or_default();
        let mut differing = 0;
        for (text, rating, picks) in [
            (title.as_str(), 0u8, false),
            (camera.as_str(), 0, false),
            (keyword.as_str(), 0, false),
            (&name[..5], 0, false),
            ("", 3, false),
            ("", 0, true),
            ("", 4, true),
            (title.as_str(), 3, false),
            ("  lc  ", 0, false),
            ("rating:4", 0, false),
            ("no photo has this word", 0, false),
        ] {
            exec(&mut app, "library.clearFilter", json!({}));
            let (mut asked, mut want) = (json!({"clear": true, "text": text, "rating": rating, "picks": picks}), json!({"text": text}));
            if rating > 0 {
                want["rating"] = json!(rating);
            }
            if picks {
                want["flag"] = json!("pick");
            }
            set(&mut app, asked.take());
            let here = passing(&mut app, &ctx).to_vec();
            let there = grid(&mut app, want.clone());
            assert_eq!(here, there, "{text:?} rating {rating} picks {picks}: this window vs the grid");
            if here.len() != all.len() {
                differing += 1;
            }
        }
        assert!(differing >= 8, "the queries tell photos apart, so the comparison means something");
        // the old rule, a file-name search, found nothing for a title: this finds the photo
        set(&mut app, json!({"clear": true, "text": title}));
        assert!(passing(&mut app, &ctx).contains(&all[2]));
    }

    /// Recently Deleted is a view of its own: a filter set in this window still lists the deleted photos
    /// the view holds, not none.
    #[test]
    fn a_filter_keeps_the_deleted_photos_of_the_recently_deleted_view() {
        let mut app = app();
        let ctx = egui::Context::default();
        let all = app.session.visible_cloned();
        let doomed = all[1];
        let title = app.session.catalog.photo(doomed).map(|p| p.meta.title.clone()).unwrap_or_default();
        exec(&mut app, "photo.delete", json!({"ids": [doomed.0]}));
        exec(&mut app, "library.source", json!({"kind": "recentlyDeleted"}));
        assert_eq!(app.session.visible_cloned(), vec![doomed]);
        set(&mut app, json!({"clear": true, "text": title}));
        assert_eq!(passing(&mut app, &ctx).to_vec(), vec![doomed], "the deleted photo still passes its own query");
        set(&mut app, json!({"text": "no photo has this word"}));
        assert!(passing(&mut app, &ctx).is_empty());
    }

    /// The answer is kept for one generation of the visible photos and one filter, and recomputed when either
    /// changes; with no filter it is the library's own list, not a copy.
    #[test]
    fn the_filtered_list_is_shared_and_kept_until_the_photos_or_the_filter_change() {
        let mut app = app();
        let ctx = egui::Context::default();
        let own = app.session.visible_shared().1;
        assert!(Arc::ptr_eq(&passing(&mut app, &ctx), &own), "no filter: the library's own list");
        set(&mut app, json!({"rating": 3}));
        let a = passing(&mut app, &ctx);
        assert!(Arc::ptr_eq(&a, &passing(&mut app, &ctx)), "kept for the same photos and filter");
        set(&mut app, json!({"rating": 4}));
        let b = passing(&mut app, &ctx);
        assert!(!Arc::ptr_eq(&a, &b) && a.len() > b.len(), "another filter: another answer");
        // an edit to the catalog is a new generation: the photo that now has the rating passes
        let all = app.session.visible_cloned();
        let low = all.iter().copied().find(|id| app.session.catalog.photo(*id).is_some_and(|p| p.rating < 4)).unwrap_or(all[0]);
        exec(&mut app, "photo.rate", json!({"ids": [low.0], "rating": 5}));
        let c = passing(&mut app, &ctx);
        assert!(c.contains(&low) && c.len() == b.len() + 1, "{} then {}", b.len(), c.len());
    }

    /// `second.filter` checks every value before it changes any: a refusal leaves the filter as it was, a
    /// value of the wrong kind is refused (not ignored), `null` leaves a value alone, `clear` resets first.
    #[test]
    fn the_filter_command_is_all_or_nothing() {
        let mut app = app();
        set(&mut app, json!({"text": "abc", "rating": 2, "picks": true}));
        let was = app.ui.second_filter.clone();
        assert_eq!(was, SecondFilter { text: "abc".into(), rating: 2, picks: true });
        for bad in [
            json!({"text": "zzz", "rating": 9}),
            json!({"clear": true, "text": "zzz", "rating": 6}),
            json!({"picks": false, "rating": -1}),
            json!({"text": 5}),
            json!({"picks": "yes"}),
            json!({"clear": 1, "text": "zzz"}),
            json!({"text": "zzz", "rating": 2.5}),
        ] {
            assert!(set_filter(&mut app, &bad).is_err(), "{bad}");
            assert_eq!(app.ui.second_filter, was, "{bad}: refused with the filter unchanged");
        }
        // the edges of the rating
        assert_eq!(set(&mut app, json!({"rating": 5}))["rating"], 5);
        assert!(set_filter(&mut app, &json!({"rating": 6})).is_err());
        assert_eq!(set(&mut app, json!({"rating": 0}))["rating"], 0);
        // null leaves each alone; clear resets before the rest applies
        let kept = set(&mut app, json!({"text": null, "rating": null, "picks": null, "clear": null}));
        assert_eq!((kept["text"].as_str(), kept["picks"].as_bool()), (Some("abc"), Some(true)));
        let cleared = set(&mut app, json!({"clear": true, "rating": 3}));
        assert_eq!((cleared["text"].as_str(), cleared["rating"].as_u64(), cleared["picks"].as_bool()), (Some(""), Some(3), Some(false)));
        set(&mut app, json!({"clear": true}));
        assert_eq!(app.ui.second_filter, SecondFilter::default());
    }

    /// The filter's text is cut at 200 characters and the result says so: 199 and 200 are kept whole, 201 is cut
    /// to 200 with `truncated`.
    #[test]
    fn the_filter_text_is_cut_at_200_characters_and_says_so() {
        let mut app = app();
        for (n, kept, cut) in [(199, 199, false), (200, 200, false), (201, 200, true), (0, 0, false)] {
            let r = set(&mut app, json!({"text": "é".repeat(n)}));
            assert_eq!(r["text"].as_str().map(|t| t.chars().count()), Some(kept), "{n}");
            assert_eq!(r.get("truncated").and_then(Value::as_bool).unwrap_or(false), cut, "{n}");
        }
    }

    /// What a grid draws: the first `MAX_TILES` photos, all of them below that; one below the cap, at it, one over.
    #[test]
    fn the_grid_draws_at_most_its_cap_of_tiles_and_all_below_that() {
        for (n, shown) in
            [(0, 0), (1, 1), (MAX_TILES - 1, MAX_TILES - 1), (MAX_TILES, MAX_TILES), (MAX_TILES + 1, MAX_TILES), (MAX_TILES * 5, MAX_TILES)]
        {
            let all = ids(n);
            assert_eq!(first_of(&all, MAX_TILES).len(), shown, "{n} photos");
            assert_eq!(first_of(&all, MAX_TILES), &all[..shown], "the first ones");
        }
        assert!(first_of(&ids(5), 0).is_empty());
    }

    /// The filmstrip window keeps the active photo near its middle and inside the list, wherever the active
    /// photo is: at the start, the end, past the old 500 cut, in a list shorter than the strip, or not in the list.
    #[test]
    fn the_filmstrip_window_follows_the_active_photo_through_the_whole_list() {
        // (list length, active position, cells that fit) -> (first, how many)
        for ((len, at, fits), want) in [
            ((100, Some(0), 10), (0, 10)),
            ((100, Some(4), 10), (0, 10)),
            ((100, Some(5), 10), (0, 10)),
            ((100, Some(6), 10), (1, 10)),
            ((100, Some(50), 10), (45, 10)),
            ((100, Some(95), 10), (90, 10)),
            ((100, Some(99), 10), (90, 10)),
            ((1000, Some(700), 10), (695, 10)),
            ((100_000, Some(99_999), 10), (99_990, 10)),
            ((3, Some(1), 10), (0, 3)),
            ((0, None, 10), (0, 0)),
            ((100, None, 10), (0, 10)),
            ((10, Some(9), 10), (0, 10)),
            ((11, Some(10), 10), (1, 10)),
            ((100, Some(500), 10), (90, 10)),
            ((100, Some(50), 1), (50, 1)),
        ] {
            assert_eq!(film_window(len, at, fits), want, "{len} photos, active {at:?}, {fits} cells");
        }
    }

    /// The filmstrip shows only where the view stays more than twice its height: at that height it is
    /// off, just above it is on.
    #[test]
    fn the_filmstrip_needs_more_than_twice_its_height() {
        let h = FILM_H * 2.0;
        assert!(!film_fits(h - 0.5) && !film_fits(h), "at and below");
        assert!(film_fits(h + 0.5), "above");
        assert!(!film_fits(0.0) && !film_fits(f32::NAN));
    }

    /// Tile columns: one photo one column, an exact square in a square area its root, never more columns than
    /// photos, enough rows for all, Compare two, Survey the main window's rule.
    #[test]
    fn the_tiles_have_columns_for_every_photo() {
        let square = Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 600.0));
        let wide = Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 400.0));
        for (n, cols) in [(1, 1), (4, 2), (9, 3), (16, 4)] {
            assert_eq!(grid_columns(n, square), cols, "{n} in a square");
        }
        assert_eq!(grid_columns(2, square), 2);
        assert!(grid_columns(7, square) == 3);
        assert!(grid_columns(7, wide) >= grid_columns(7, square), "a wider area takes more columns");
        for area in [square, wide, Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 900.0))] {
            for n in 1..=60usize {
                let c = grid_columns(n, area);
                assert!((1..=n).contains(&c) && c * n.div_ceil(c) >= n, "{n} in {area:?}: {c}");
            }
        }
        assert_eq!(grid_columns(0, square), 1, "nothing to tile is still a column");
        assert_eq!(tile_columns(SecondMode::Compare, 2, wide), 2);
        assert_eq!(tile_columns(SecondMode::Survey, 7, wide), crate::panels::compare::survey_columns(7, wide));
        assert_eq!(tile_columns(SecondMode::Grid, 7, wide), grid_columns(7, wide));
    }

    /// A photo pinned or hovered shows only while it is in the catalog and out of Recently Deleted, and
    /// Compare's pair is the main window's: a deleted photo does not appear in the second window.
    #[test]
    fn a_deleted_photo_does_not_appear_in_the_second_window() {
        let mut app = app();
        let ctx = egui::Context::default();
        let all = app.session.visible_cloned();
        let (a, b, c) = (all[0], all[1], all[2]);
        exec(&mut app, "library.select", json!({"ids": [a.0, b.0, c.0], "active": a.0}));
        app.ui.compare = Some((a.0, b.0));
        app.ui.second_locked = Some(b.0);
        app.ui.hovered_photo = Some(b.0);
        let mode = |app: &mut LccApp, m: SecondMode| {
            app.ui.second_mode = m;
            shown(app, &ctx, 0.0)
        };
        assert_eq!(mode(&mut app, SecondMode::Compare).photos, vec![a, b], "pinned and alive: shown");
        assert_eq!(mode(&mut app, SecondMode::Locked).photos, vec![b]);
        assert_eq!(mode(&mut app, SecondMode::Live).photos, vec![b]);
        exec(&mut app, "photo.delete", json!({"ids": [b.0]}));
        for m in [SecondMode::Compare, SecondMode::Locked, SecondMode::Live, SecondMode::Survey, SecondMode::Grid, SecondMode::Slideshow] {
            let s = mode(&mut app, m);
            assert!(!s.photos.contains(&b), "{m:?}: shows the deleted photo");
            assert!(!s.photos.is_empty(), "{m:?}: still shows something");
        }
        let pair = mode(&mut app, SecondMode::Compare).photos;
        assert_eq!(pair.len(), 2, "Compare repairs its pair as the main window does");
    }

    /// Survey is the main window's survey (its cap and its order) and says how many were left out; the Grid says
    /// the same when its cap cuts it.
    #[test]
    fn survey_follows_the_main_windows_rules() {
        let mut app = app();
        let ctx = egui::Context::default();
        let all = app.session.visible_cloned();
        exec(&mut app, "library.select", json!({"ids": [all[3].0, all[1].0, all[2].0], "active": all[1].0}));
        app.ui.second_mode = SecondMode::Survey;
        let s = shown(&mut app, &ctx, 0.0);
        assert_eq!(s.photos, crate::panels::compare::survey_photos(&mut app), "the main window's survey");
        assert_eq!(s.photos, vec![all[1], all[2], all[3]], "in view order");
        assert_eq!(s.total, 3);
        app.ui.second_mode = SecondMode::Grid;
        let g = shown(&mut app, &ctx, 0.0);
        assert_eq!((g.photos.len(), g.total), (all.len().min(MAX_TILES), all.len()));
    }

    /// The slideshow picks a photo by the clock and never indexes past the list (an empty list shows none).
    #[test]
    fn the_slideshow_cycles_the_filtered_photos_by_the_clock() {
        let mut app = app();
        let ctx = egui::Context::default();
        app.ui.second_mode = SecondMode::Slideshow;
        let all = app.session.visible_cloned();
        for (now, i) in [(0.0, 0usize), (SLIDE_SECONDS - 0.01, 0), (SLIDE_SECONDS, 1), (SLIDE_SECONDS * all.len() as f64, 0)] {
            assert_eq!(shown(&mut app, &ctx, now).photos, vec![all[i]], "t = {now}");
        }
        set(&mut app, json!({"text": "no photo has this word"}));
        assert!(shown(&mut app, &ctx, 12.0).photos.is_empty());
    }

    /// A browsed photo (Folder view: `local`, never in the library) passes the filter by its own folder, as it does in
    /// the grid; the same photo is refused when it does not meet the filter, and a Windows path is cut at its `\\`.
    #[test]
    fn a_browsed_photo_passes_the_filter_by_its_own_folder() {
        use lcc_catalog::{Op, Photo};
        let mut app = app();
        let ctx = egui::Context::default();
        let browse = |app: &mut LccApp, path: &str, rating: u8| {
            let id = app.session.catalog.alloc_photo_id();
            let name = path.rsplit(['/', '\\']).next().unwrap_or(path).to_string();
            let mut p = Photo::new(id, Source::File { path: path.into() }, &name, "JPEG", 60, 40, "2026-01-01T10:00:00");
            p.local = true;
            p.rating = rating;
            app.session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap_or_else(|e| panic!("{path}: {e}"));
            id
        };
        let (good, poor, elsewhere) =
            (browse(&mut app, "/pics/trip/a.jpg", 4), browse(&mut app, "/pics/trip/b.jpg", 1), browse(&mut app, "/pics/other/c.jpg", 5));
        let (win_good, win_poor) = (browse(&mut app, "C:\\pics\\win\\w1.jpg", 5), browse(&mut app, "C:\\pics\\win\\w2.jpg", 0));
        for (folder, all, passes) in [("/pics/trip", vec![good, poor], vec![good]), ("C:\\pics\\win", vec![win_good, win_poor], vec![win_good])] {
            exec(&mut app, "library.clearFilter", json!({}));
            exec(&mut app, "library.filter", json!({"folder": folder}));
            let mut view = app.session.visible_cloned();
            view.sort();
            assert_eq!(view, all, "{folder}: the folder view holds the browsed photos (and not {elsewhere:?})");
            set(&mut app, json!({"clear": true}));
            assert_eq!(passing(&mut app, &ctx).len(), all.len(), "{folder}: no filter, all of them");
            set(&mut app, json!({"rating": 3}));
            assert_eq!(passing(&mut app, &ctx).to_vec(), passes, "{folder}: a browsed photo is tested by its own folder, not refused as out of view");
            // and what the grid shows for the same query in that folder is the same
            exec(&mut app, "library.filter", json!({"folder": folder, "rating": 3}));
            assert_eq!(app.session.visible_cloned(), passes, "{folder}: the grid");
        }
    }

    /// The second window's Compare follows the selection until the main window pins a pair itself: showing it writes
    /// nothing into the main window's `compare`.
    #[test]
    fn the_second_windows_compare_does_not_pin_the_main_windows_pair() {
        let mut app = app();
        let ctx = egui::Context::default();
        let all = app.session.visible_cloned();
        let (a, b, c) = (all[0], all[1], all[2]);
        app.ui.second_mode = SecondMode::Compare;
        app.ui.compare = None;
        exec(&mut app, "library.select", json!({"ids": [a.0, b.0], "active": a.0}));
        assert_eq!(shown(&mut app, &ctx, 0.0).photos, vec![a, b]);
        assert_eq!(app.ui.compare, None, "drawing the second window leaves the main window's pair alone");
        exec(&mut app, "library.select", json!({"ids": [a.0, c.0], "active": c.0}));
        assert_eq!(shown(&mut app, &ctx, 0.0).photos, vec![c, a], "and it follows the selection");
        // a pair the main window did pin is shown, and stays as it was
        app.ui.compare = Some((b.0, c.0));
        assert_eq!(shown(&mut app, &ctx, 0.0).photos, vec![b, c]);
        assert_eq!(app.ui.compare, Some((b.0, c.0)));
    }

    /// A render that stayed on the GPU holds a 1 x 1 stand-in texture and carries its real size apart: it is
    /// fitted by that size, so a 2:1 picture is drawn 2:1, not square.
    #[test]
    fn a_gpu_render_is_fitted_by_its_real_size() {
        let ctx = egui::Context::default();
        let stand_in = ctx.load_texture("stand-in", egui::ColorImage::filled([1, 1], Color32::BLACK), egui::TextureOptions::LINEAR);
        let tex = crate::render::Tex {
            key: 0,
            photo: PhotoId(1),
            tex: stand_in,
            size: [400, 200],
            histogram: None,
            ms: 0.0,
            quick: None,
            pixels: None,
            warnings: Vec::new(),
            native: Some(egui::TextureId::User(7)),
            placement: None,
        };
        let area = Rect::from_min_size(pos2(10.0, 20.0), vec2(300.0, 300.0));
        let r = tex_rect(area, &tex);
        assert!((r.width() / r.height() - 2.0).abs() < 1e-4, "{r:?}");
        assert!((r.width() - 300.0).abs() < 1e-3 && (r.center() - area.center()).length() < 1e-3);
    }
}
