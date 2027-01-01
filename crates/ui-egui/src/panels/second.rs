use std::sync::Arc;

use egui::{Color32, Rect, Sense, pos2, vec2};
use lcc_catalog::PhotoId;
use serde_json::{Value, json};

use crate::LccApp;
use crate::module::SecondMode;
use crate::render::Slot;
use crate::widgets::register;

const SLIDE_SECONDS: f64 = 4.0;
/// Max photos the secondary grid draws ("Showing n of m" when more); Survey uses the main window's
/// [`super::compare::SURVEY_MAX`].
const MAX_TILES: usize = 200;
const BAR_H: f32 = 30.0;
const FILM_H: f32 = 84.0;

/// The photos the main window shows (its source and filters), shared not copied: Grid, the filmstrip and Slideshow
/// list these, whichever module is on screen.
fn passing(app: &mut LccApp) -> Arc<[PhotoId]> {
    app.session.visible_shared().1
}

/// First `max` of `ids` (all when fewer): what the grid draws.
fn first_of(ids: &[PhotoId], max: usize) -> &[PhotoId] {
    ids.get(..max).unwrap_or(ids)
}

/// Whether the filmstrip fits under a view `area_height` tall: only when the view stays over twice its height.
fn film_fits(area_height: f32) -> bool {
    area_height > FILM_H * 2.0
}

/// Filmstrip cells: `fits` photos wide over `len` with the active one at `at`; returns (window start, count). Active
/// near the middle, window kept inside the list; `None` starts at the first.
fn film_window(len: usize, at: Option<usize>, fits: usize) -> (usize, usize) {
    let start = at.unwrap_or(0).saturating_sub(fits / 2).min(len.saturating_sub(fits));
    (start, fits.min(len.saturating_sub(start)))
}

/// Grid tile columns: near-square block for the area's shape. Survey/Compare have their own
/// ([`super::compare::survey_columns`], two).
fn grid_columns(n: usize, area: Rect) -> usize {
    ((n as f32 * area.width() / area.height().max(1.0)).sqrt().ceil() as usize).clamp(1, n.max(1))
}

/// Tile columns for `mode`.
fn tile_columns(mode: SecondMode, n: usize, area: Rect) -> usize {
    match mode {
        SecondMode::Compare => 2,
        SecondMode::Survey => super::compare::survey_columns(n, area),
        _ => grid_columns(n, area),
    }
}

/// The grid the Secondary Display drew at its last frame, if it shows the Grid.
pub(crate) fn grid_shape(app: &LccApp) -> Option<GridShape> {
    app.second_host.grid.filter(|_| app.ui.second_window && app.ui.second_mode == SecondMode::Grid)
}

/// How many photos apart the cell above (`down` false) or below tile `i` is in a grid of `tiles` photos in rows of
/// `cols`, as the tiles are drawn: a full row up; a full row down, or only as far as the last tile when the last row
/// is short. 0 in the top / bottom row, and for a photo that is not among the tiles.
pub(crate) fn rows_apart(shape: GridShape, i: usize, down: bool) -> usize {
    let GridShape { cols, tiles } = shape;
    let (Some(last), Some(row)) = (tiles.checked_sub(1), i.checked_div(cols)) else {
        return 0;
    };
    if i > last {
        return 0;
    }
    if down {
        let last_row = last.checked_div(cols).unwrap_or(0);
        if row >= last_row { 0 } else { i.saturating_add(cols).min(last).saturating_sub(i) }
    } else if row == 0 {
        0
    } else {
        cols
    }
}

/// Runs a command from this window's controls; a refusal is shown, not dropped.
fn run(app: &mut LccApp, ctx: &egui::Context, command: &str, params: Value) {
    let r = app.run(command, params);
    app.report(ctx, r);
}

/// Secondary Display window state between frames (`UiState::second_display`).
#[derive(Debug)]
pub struct Host {
    /// What the open window was built with, kept fixed while open: egui moves/resizes a window whenever its builder
    /// differs from the last, so rebuilding from each frame's place would fight a drag. Rebuilt from the remembered
    /// place each time the window is shown (destroyed when hidden).
    builder: Option<egui::ViewportBuilder>,
    /// Has drawn a frame (built hidden, shown after, so it never flashes empty).
    painted: bool,
    /// Filled its display while still hidden: its next frame has the old size, so it is shown with the one after.
    resized: bool,
    /// Then asked to show.
    pub(crate) shown: bool,
    /// Had keyboard focus at its last frame.
    focused: bool,
    /// Reopened by a restore (launch, catalog switch), not the person: once shown, focus returns to the Primary.
    pub(crate) restored: bool,
    watch: crate::window_place::WindowWatch,
    /// Where another catalog left it; the open window moves there.
    pub(crate) move_to: Option<crate::window_place::WindowPlace>,
    /// Clock time until which its frame is not taken (just moved).
    hold_until: Option<f64>,
    /// Its frame is not taken for a moment (just out of full screen), from its next frame on.
    unseen: bool,
    unseen_until: Option<f64>,
    /// The grid drawn at its last frame: None while it shows anything but the Grid (the keys read it).
    grid: Option<GridShape>,
    /// A menu was open in this window when this frame began: a click then only closes it.
    menu_was_open: bool,
    /// As the main window's palette (macOS).
    pub(crate) palette: super::second_palette::State,
}

impl Host {
    /// There is a window, on screen or about to be, and on no way to another place.
    pub(super) fn placed(&self) -> bool {
        self.painted && self.move_to.is_none() && self.hold_until.is_none()
    }

    /// It was put in or out of full screen: where it is seen next is not where the person left it.
    pub(super) fn reframed(&mut self) {
        self.watch = second_watch();
        self.unseen = true;
        self.resized = !self.shown;
    }

    /// Asked each frame until the window is shown: whether this is the frame to show it with. Shown sooner, one
    /// that fills its display would come up small first.
    pub(crate) fn shows_now(&mut self) -> bool {
        if !std::mem::replace(&mut self.painted, true) || std::mem::take(&mut self.resized) {
            return false;
        }
        self.shown = true;
        true
    }
}

/// The Secondary Display's grid as drawn: `tiles` photos (the first of the main window's list) in rows of `cols`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GridShape {
    pub cols: usize,
    pub tiles: usize,
}

impl Default for Host {
    fn default() -> Self {
        Host {
            builder: None,
            painted: false,
            resized: false,
            shown: false,
            focused: false,
            restored: false,
            watch: second_watch(),
            move_to: None,
            hold_until: None,
            unseen: false,
            unseen_until: None,
            grid: None,
            menu_was_open: false,
            palette: Default::default(),
        }
    }
}

fn second_watch() -> crate::window_place::WindowWatch {
    crate::window_place::WindowWatch::default().at_least(crate::window_place::SECOND_MIN_SIZE)
}

/// Secondary Display is about to be reopened by a restore, not the person: refocuses the Primary once shown. No-op
/// when already open.
pub fn restoring(app: &mut LccApp) {
    if app.ui.second_window && app.second_host.builder.is_none() {
        app.second_host.restored = true;
    }
}

/// Whether the Secondary Display window has focus (app in front though the Primary is not).
pub fn focused(app: &LccApp) -> bool {
    app.ui.second_window && app.second_host.focused
}

/// Time a window sent to another catalog's place gets to arrive.
const MOVE_SETTLE_SECONDS: f64 = 1.0;

/// The window's title, in the interface's language.
pub(super) fn title() -> String {
    crate::i18n::tr("{app}: Secondary Display").to_string()
}

pub fn show(app: &mut LccApp, ctx: &egui::Context) {
    if !app.ui.second_window {
        // closed: next one is built from the remembered place
        app.second_host = Host::default();
        return;
    }
    let vid = egui::ViewportId::from_hash_of("app-secondary-display");
    let place = app.ui.second_display;
    // builder sizes/place are interface points (zoom-scaled); the remembered frame is in system units
    let zoom = Some(ctx.zoom_factor()).filter(|z| z.is_finite() && *z > 0.0).unwrap_or(1.0);
    let points = |v: [f32; 2]| [v[0] / zoom, v[1] / zoom];
    let builder = app.second_host.builder.get_or_insert_with(|| {
        let b = egui::ViewportBuilder::default()
            .with_inner_size(place.map_or([960.0, 640.0], |p| points(p.size)))
            .with_min_inner_size(points(crate::window_place::SECOND_MIN_SIZE))
            .with_visible(false);
        match place.and_then(|p| p.position) {
            Some(at) => b.with_position(points(at)),
            None => b,
        }
    });
    // only the title follows the interface while open (language's; a changed title moves nothing)
    builder.title = Some(title());
    let builder = builder.clone();
    ctx.show_viewport_immediate(vid, builder, |ctx, class| {
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(Color32::BLACK)).show(ctx, |ui| body(app, ui));
        if class != egui::ViewportClass::EmbeddedWindow {
            crate::focus_ring::paint(ctx);
            follow(app, ctx);
            // (the main window's own pass of this looks at its own menus only)
            crate::popup_guard::end(app, ctx);
            if ctx.input(|i| i.viewport().close_requested()) {
                app.ui.second_window = false;
            }
        }
    });
}

/// Open window, each frame: shown once drawn, moved where another catalog left it, else frame noted for remembering.
fn follow(app: &mut LccApp, ctx: &egui::Context) {
    let host = &mut app.second_host;
    host.focused = ctx.input(|i| i.viewport().focused) == Some(true);
    if !host.shown {
        // first frame is drawn hidden: shown with a later one; frame taken from then on
        if host.shows_now() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        }
        ctx.request_repaint();
        return;
    }
    if std::mem::take(&mut host.restored) && app.services.second_palette.is_none() {
        // shown in the frame before; takes focus as a new window does (a palette gives it back by itself)
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Focus);
    }
    let zoom = ctx.zoom_factor();
    let (now, seen) = ctx.input(|i| (i.time, crate::window_place::Seen::of(i.viewport(), i.content_rect(), zoom)));
    if let Some(place) = host.move_to.take() {
        for command in crate::window_place::moved_to(place, zoom) {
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
    if let Some(wait) = remember(app, &seen, now) {
        ctx.request_repaint_after(wait);
    }
}

/// The window's frame, as `seen`, is taken for the settings once it has rested: never the one that fills a display. Returns
/// when to look again.
fn remember(app: &mut LccApp, seen: &crate::window_place::Seen, now: f64) -> Option<std::time::Duration> {
    let host = &mut app.second_host;
    if host.palette.seen.filled {
        return None;
    }
    if std::mem::take(&mut host.unseen) {
        host.unseen_until = Some(now + MOVE_SETTLE_SECONDS);
    }
    if let Some(until) = host.unseen_until {
        if now < until {
            return Some(std::time::Duration::from_millis(100));
        }
        host.unseen_until = None;
    }
    let remembered = app.ui.second_display.and_then(|p| p.checked_at_least(crate::window_place::SECOND_MIN_SIZE));
    app.ui.second_display = host.watch.note(remembered, seen, now);
    host.watch.waits(now)
}

/// The mode switcher's entries: (command, label, mode).
const MODES: &[(&str, &str, SecondMode)] = &[
    ("second.grid", "Grid", SecondMode::Grid),
    ("second.loupe", "Normal", SecondMode::Loupe),
    ("second.live", lcc_brand::msgid("Live"), SecondMode::Live),
    ("second.locked", "Locked", SecondMode::Locked),
    ("second.compare", "Compare", SecondMode::Compare),
    ("second.survey", "Survey", SecondMode::Survey),
    ("second.slideshow", "Slideshow", SecondMode::Slideshow),
];

pub(crate) fn body(app: &mut LccApp, ui: &mut egui::Ui) {
    // this window's input skips the main window's click-away shield (`popup_guard::Shield`)
    if std::mem::take(&mut app.second_host.palette.close_menus) {
        egui::Popup::close_all(ui.ctx());
    }
    app.second_host.menu_was_open = egui::Popup::is_any_open(ui.ctx());
    let full = ui.available_rect_before_wrap();
    ui.allocate_rect(full, Sense::hover());
    let mut area = full;
    let bar = Rect::from_min_size(full.min, vec2(full.width(), BAR_H));
    area.min.y = bar.bottom();
    mode_bar(app, ui, bar);
    // filmstrip (not under the grid or the slideshow)
    let film_on = app.ui.second_filmstrip && !matches!(app.ui.second_mode, SecondMode::Grid | SecondMode::Slideshow);
    if film_on && film_fits(area.height()) {
        let film = Rect::from_min_max(pos2(full.left(), full.bottom() - FILM_H), full.max);
        area.max.y = film.top();
        filmstrip(app, ui, film);
    }
    register(ui.ctx(), "view:secondWindow", area);
    view(app, ui, area);
    app.second_host.palette.menu_open = egui::Popup::is_any_open(ui.ctx());
}

/// A click that works what is under it: not one that only closes a menu.
fn clicked(app: &LccApp, resp: &egui::Response) -> bool {
    resp.clicked() && !app.second_host.menu_was_open
}

/// The main window's photo menu, on a right-click of `resp`. `in_grid`: this window's grid, whose right-click leaves
/// the active photo alone; elsewhere the photo clicked becomes active where the main window's would.
fn photo_menu(app: &mut LccApp, resp: &egui::Response, id: PhotoId, in_grid: bool) {
    if !in_grid {
        super::compare::activate_on_right_click(app, resp, id);
    }
    crate::widgets::context_menu(resp, |ui| {
        if in_grid {
            super::grid::beside_menu(app, ui, id);
        } else {
            super::grid::context_menu(app, ui, id);
        }
    });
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
        if clicked(app, &resp) {
            // a click on the mode already shown keeps it (only the commands and keys close the window)
            run(app, ui.ctx(), cmd, json!({"toggle": false}));
        }
        x += w + 4.0;
        if *mode == SecondMode::Grid || *mode == SecondMode::Locked {
            x += 8.0;
        }
    }
    if !matches!(app.ui.second_mode, SecondMode::Grid | SecondMode::Slideshow) {
        let r = Rect::from_min_size(pos2(bar.right() - 90.0, bar.top() + 4.0), vec2(82.0, BAR_H - 8.0));
        let resp = ui.put(r, egui::Button::new(egui::RichText::new(crate::i18n::tr("Filmstrip")).size(12.0)).selected(app.ui.second_filmstrip));
        register(ui.ctx(), "secondFilmstripToggle", r);
        if clicked(app, &resp) {
            run(app, ui.ctx(), "second.filmstrip", json!({}));
        }
    }
}

fn filmstrip(app: &mut LccApp, ui: &mut egui::Ui, film: Rect) {
    ui.painter().rect_filled(film, 0.0, Color32::from_gray(20));
    let photos = passing(app);
    let side = film.height() - 12.0;
    let active = app.session.active();
    // keep the active photo in view: strip starts so it sits near the middle (searched in the whole list)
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
        let resp = ui.interact(cell, egui::Id::new(("second-film", id.0)), Sense::click());
        if clicked(app, &resp) {
            run(app, ui.ctx(), "library.select", json!({"ids": [id.0]}));
        }
        photo_menu(app, &resp, *id, false);
    }
}

/// Photos the window shows in its mode, and how many there were before a cap cut them
/// (Grid [`MAX_TILES`], Survey [`super::compare::SURVEY_MAX`]).
struct Shown {
    photos: Vec<PhotoId>,
    total: usize,
}

/// Photos shown, by the main window's rules: Compare's pair and Survey's photos are [`super::compare::compare_pair`] /
/// [`super::compare::survey_photos`]; a pinned or hovered photo shows only while [`super::compare::live`] (in catalog,
/// not Recently Deleted). `now` (s) picks the Slideshow photo.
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
            // a selection longer than the survey holds says so (main window counts the same way)
            let total = app.session.selection.ids.len().max(photos.len());
            Shown { photos, total }
        }
        SecondMode::Grid => {
            let all = passing(app);
            Shown { photos: first_of(&all, MAX_TILES).to_vec(), total: all.len() }
        }
        SecondMode::Slideshow => {
            let all = passing(app);
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(SLIDE_SECONDS / 4.0));
            let i = ((now / SLIDE_SECONDS) as usize) % all.len().max(1);
            one(all.get(i).copied())
        }
    }
}

/// [`super::compare::compare_pair`] as a question: the main window's pair if still alive, else the selection's pair,
/// without writing it into the main window's `compare` (its own pin: writing every frame would stop this window
/// following the selection and decide what the main Compare opens with).
fn pair_without_pinning(app: &mut LccApp) -> Option<(PhotoId, PhotoId)> {
    let pinned = app.ui.compare;
    let pair = super::compare::compare_pair(app);
    app.ui.compare = pinned;
    pair
}

fn view(app: &mut LccApp, ui: &mut egui::Ui, area: Rect) {
    app.second_host.grid = None;
    let now = ui.ctx().input(|i| i.time);
    let Shown { photos, total } = shown(app, ui.ctx(), now);
    let Some(first) = photos.first().copied() else {
        let msg = if app.ui.second_mode == SecondMode::Grid { lcc_brand::msgid("No photos match the filter") } else { "No photo selected" };
        ui.painter().text(area.center(), egui::Align2::CENTER_CENTER, crate::i18n::tr(msg), egui::FontId::proportional(14.0), Color32::GRAY);
        return;
    };
    if photos.len() == 1 && app.ui.second_mode != SecondMode::Grid {
        loupe(app, ui, area, first);
        // (none on a slide: the photo changes under the menu)
        if app.ui.second_mode != SecondMode::Slideshow {
            // the id holds the photo, so the menu goes when another one is shown
            let resp = ui.interact(area, egui::Id::new(("second-loupe", first.0)), Sense::click());
            photo_menu(app, &resp, first, false);
        }
        return;
    }
    // tiles: Compare two side by side, Survey as the main window tiles it, Grid near-square
    let n = photos.len();
    let cols = tile_columns(app.ui.second_mode, n, area);
    if app.ui.second_mode == SecondMode::Grid {
        app.second_host.grid = Some(GridShape { cols, tiles: n });
    }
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
        let resp = ui.interact(cell, egui::Id::new(("second-tile", id.0)), Sense::click());
        let in_grid = app.ui.second_mode == SecondMode::Grid;
        if in_grid {
            register(ui.ctx(), format!("secondTile:{}", id.0), cell);
            if clicked(app, &resp) {
                run(app, ui.ctx(), "library.select", json!({"ids": [id.0]}));
            }
        }
        photo_menu(app, &resp, id, in_grid);
    }
    // a capped list says how many are shown of how many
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

fn loupe(app: &mut LccApp, ui: &mut egui::Ui, area: Rect, id: PhotoId) {
    let ppp = ui.ctx().pixels_per_point();
    let side = super::detail::texture_side(ui.ctx()).clamp(64, 4096);
    let (w, h) = (((area.width() * ppp) as usize).clamp(64, side), ((area.height() * ppp) as usize).clamp(64, side));
    let hdr_key =
        app.session.render_job(id, w, h, false, true).and_then(|job| super::detail::request_hdr(app, crate::render::HDR_SECOND, job, true, 94));
    super::detail::upload_hdr_views(app);
    let hdr = super::detail::hdr_texture(app, crate::render::HDR_SECOND, id, hdr_key);
    if !(hdr.is_some() && super::detail::editing(app, id))
        && let Some(job) = app.session.loupe_job(id, w, h, true)
        && app.renderer.textures.get(&Slot::Second).is_none_or(|t| t.stale || t.key != job.key)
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

/// Whole texture as the UV rect `image` takes.
const FULL_UV: Rect = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));

/// Where a render fits in `area`: by the picture's own size (`size`), not its `tex`'s (a GPU-resident render holds a
/// 1 x 1 stand-in).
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

    fn exec(app: &mut LccApp, command: &str, p: Value) {
        app.session.execute(command, &p).unwrap_or_else(|e| panic!("{command} {p}: {e}"));
    }

    fn ids(n: usize) -> Vec<PhotoId> {
        (0..n as u64).map(PhotoId).collect()
    }

    /// The Secondary Display lists the main window's own photo list, not a copy of it.
    #[test]
    fn the_secondary_displays_list_is_the_main_windows_own() {
        let mut app = app();
        let own = app.session.visible_shared().1;
        assert!(Arc::ptr_eq(&passing(&mut app), &own), "the library's own list");
    }

    /// Grid draws the first `MAX_TILES`, all below that: one below the cap, at it, one over.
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

    /// Filmstrip window keeps the active photo near its middle and inside the list: at start, end, past the old 500
    /// cut, list shorter than the strip, or active not in list.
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

    /// Filmstrip shows only when the view stays over twice its height: off at that height, on just above.
    #[test]
    fn the_filmstrip_needs_more_than_twice_its_height() {
        let h = FILM_H * 2.0;
        assert!(!film_fits(h - 0.5) && !film_fits(h), "at and below");
        assert!(film_fits(h + 0.5), "above");
        assert!(!film_fits(0.0) && !film_fits(f32::NAN));
    }

    /// Tile columns: one photo one column; exact square in a square area its root; never more columns than photos;
    /// enough rows; Compare two; Survey the main window's rule.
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

    /// A pinned or hovered photo shows only while in the catalog and not Recently Deleted; Compare's pair is the main
    /// window's: a deleted photo never appears in the Secondary Display.
    #[test]
    fn a_deleted_photo_does_not_appear_on_the_secondary_display() {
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

    /// Survey is the main window's (cap, order) and says how many were left out; Grid says the same when capped.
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

    /// Slideshow picks by the clock and never indexes past the list (empty shows none).
    #[test]
    fn the_slideshow_cycles_the_filtered_photos_by_the_clock() {
        let mut app = app();
        let ctx = egui::Context::default();
        app.ui.second_mode = SecondMode::Slideshow;
        let all = app.session.visible_cloned();
        for (now, i) in [(0.0, 0usize), (SLIDE_SECONDS - 0.01, 0), (SLIDE_SECONDS, 1), (SLIDE_SECONDS * all.len() as f64, 0)] {
            assert_eq!(shown(&mut app, &ctx, now).photos, vec![all[i]], "t = {now}");
        }
        exec(&mut app, "library.filter", json!({"text": "no photo has this word"}));
        assert!(shown(&mut app, &ctx, 12.0).photos.is_empty(), "nothing passes the main window's filter: no slide");
    }

    /// The Secondary Display's Compare follows the selection until the main window pins a pair; showing it writes nothing
    /// into the main window's `compare`.
    #[test]
    fn the_secondary_displays_compare_does_not_pin_the_main_windows_pair() {
        let mut app = app();
        let ctx = egui::Context::default();
        let all = app.session.visible_cloned();
        let (a, b, c) = (all[0], all[1], all[2]);
        app.ui.second_mode = SecondMode::Compare;
        app.ui.compare = None;
        exec(&mut app, "library.select", json!({"ids": [a.0, b.0], "active": a.0}));
        assert_eq!(shown(&mut app, &ctx, 0.0).photos, vec![a, b]);
        assert_eq!(app.ui.compare, None, "drawing the Secondary Display leaves the main window's pair alone");
        exec(&mut app, "library.select", json!({"ids": [a.0, c.0], "active": c.0}));
        assert_eq!(shown(&mut app, &ctx, 0.0).photos, vec![c, a], "and it follows the selection");
        // a pinned pair is shown and stays as it was
        app.ui.compare = Some((b.0, c.0));
        assert_eq!(shown(&mut app, &ctx, 0.0).photos, vec![b, c]);
        assert_eq!(app.ui.compare, Some((b.0, c.0)));
    }

    #[test]
    fn the_frame_that_fills_a_display_is_never_remembered() {
        use crate::window_place::Seen;
        let mut app = app();
        let window = Seen { size: Some([700.0, 500.0]), screen: Some([1920.0, 1080.0]), position: Some([40.0, 60.0]), ..Default::default() };
        let filled = Seen { size: Some([1920.0, 1080.0]), position: Some([0.0, 0.0]), ..window };
        let rest = |app: &mut LccApp, seen: &Seen, from: f64| {
            for i in 0..40 {
                remember(app, seen, from + f64::from(i) * 0.1);
            }
            app.ui.second_display.map(|p| p.size)
        };
        assert_eq!(rest(&mut app, &window, 0.0), Some([700.0, 500.0]));
        app.second_host.palette.seen.filled = true;
        app.second_host.reframed();
        assert_eq!(rest(&mut app, &filled, 10.0), Some([700.0, 500.0]));
        // out of it, still seen at the old frame for a moment
        app.second_host.palette.seen.filled = false;
        app.second_host.reframed();
        for _ in 0..5 {
            remember(&mut app, &filled, 100.0);
        }
        remember(&mut app, &filled, 100.9);
        assert_eq!(app.ui.second_display.map(|p| p.size), Some([700.0, 500.0]));
        let moved = Seen { size: Some([800.0, 600.0]), ..window };
        assert_eq!(rest(&mut app, &moved, 101.1), Some([800.0, 600.0]), "a window again, it is followed again");
    }

    /// A GPU-resident render holds a 1 x 1 stand-in texture and carries its real size apart: fitted by that size, so
    /// a 2:1 picture draws 2:1, not square.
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
            stale: false,
        };
        let area = Rect::from_min_size(pos2(10.0, 20.0), vec2(300.0, 300.0));
        let r = tex_rect(area, &tex);
        assert!((r.width() / r.height() - 2.0).abs() < 1e-4, "{r:?}");
        assert!((r.width() - 300.0).abs() < 1e-3 && (r.center() - area.center()).length() < 1e-3);
    }
}
