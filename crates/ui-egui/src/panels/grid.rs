//! Photo Grid (justified rows) and Square Grid. Virtualized: only visible cells request thumbnails.

/// A photo's exposure as a cell shows it: shutter · aperture · ISO · focal length, the parts the
/// file has (`None`: none of them).
pub(crate) fn exposure_line(m: &lcc_catalog::Meta) -> Option<String> {
    let parts: Vec<String> = [
        // whole seconds read "8 s"; the camera notation (1/250, 1.3″) already carries its unit
        (!m.shutter.is_empty())
            .then(|| if m.shutter.contains('/') || m.shutter.ends_with(['s', '″']) { m.shutter.clone() } else { format!("{} s", m.shutter) }),
        m.aperture.map(|a| format!("f/{a:.1}").replace(".0", "")),
        m.iso.map(|i| format!("ISO {i}")),
        m.focal_mm.map(|f| format!("{f:.0} mm")),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

#[cfg(test)]
#[path = "grid_header_tests.rs"]
mod header_tests;

use crate::json_ext::JsonExt as _;
use crate::popup_typeahead::PopupItems;
use crate::widgets::FollowFocus as _;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use egui::{Align2, Color32, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use lcc_catalog::{Catalog, ColorLabel, DateRun, Flag, GroupBy, PhotoId, SortKey, StackId};
use serde_json::json;

use crate::LccApp;
use crate::icons::{Icon, paint};
use crate::render::Slot;
use crate::state::ViewMode;
use crate::theme::Tokens;
use crate::widgets::register;

/// How many grid thumbnail textures stay in memory once they scroll away (the ones on screen always do): a
/// phone's grid is three cells wide, so a screen holds about thirty, and each is up to 512 × 340 px of
/// RGBA (0.7 MB): 600 of them were 400 MB of a phone's memory.
fn kept_thumbs() -> usize {
    lcc_engine::memory::limits().kept_thumbs
}

/// Thumbnail render size (pixels, long edge) for a cell of `pts` points at `ppp` pixels to the point: the
/// smallest of 256, 384 and 512 px that covers the cell's pixels, on a desktop. A phone stretches a thumbnail
/// up to [`PHONE_STRETCH`] times and never asks below 384 px ([`phone_thumb_px`]).
pub(crate) fn thumb_px(pts: f32, ppp: f32) -> usize {
    if cfg!(target_os = "android") { phone_thumb_px(pts, ppp) } else { cell_bucket(pts * ppp) }
}

/// The smallest grid bucket (256, 384 or 512 px) that covers `px` pixels; 512 for anything larger.
fn cell_bucket(px: f32) -> usize {
    let px = if px.is_finite() { px.max(0.0).ceil() as usize } else { 0 };
    if px <= 256 {
        256
    } else if px <= 384 {
        384
    } else {
        512
    }
}

/// How far a phone's grid stretches a thumbnail over its cell. At a phone's 400-500 dpi a picture 1.5x its
/// pixels in a cell an inch or two wide reads as sharp; the 512 px thumbnail it saves is twice the pixels, the
/// texture memory and the render.
const PHONE_STRETCH: f32 = 1.5;

/// A phone's grid bucket for a cell of `pts` points: the smallest that covers the cell's pixels shrunk by
/// [`PHONE_STRETCH`], never less than 384 px. One size for every zoom up to a cell of 576 px (two columns of a
/// 1080 px screen are 520 px each, three are 350), so a pinch does not render the grid again, and a 384 px
/// thumbnail stored by an earlier zoom is what each of them asks for; only a cell larger than that (a tablet's,
/// a single column) asks for 512 px.
fn phone_thumb_px(pts: f32, ppp: f32) -> usize {
    cell_bucket(pts * ppp / PHONE_STRETCH).max(384)
}

/// Counters of the grid's work, cumulative over frames (benchmarks and tests: an unchanged frame
/// must not rebuild the view, its layout or its indexes, and visits only the cells near the screen).
#[derive(Clone, Debug, Default)]
pub struct GridStats {
    /// Frames the grid was drawn.
    pub frames: u64,
    /// Cells looked at (tested against the viewport or drawn).
    pub cells_visited: u64,
    /// Layouts computed.
    pub layout_builds: u64,
    /// Per-view data (date runs, row index) built.
    pub view_builds: u64,
    /// Photos whose date and shape were read from the catalog (every photo of a list read whole;
    /// only the photos an edit touched of one followed: [`GridCache`]).
    pub photos_read: u64,
    /// Stack indexes built.
    pub stack_index_builds: u64,
    /// Wall-clock time of the last [`show`].
    pub last_show: web_time::Duration,
}

pub fn show(app: &mut LccApp, ui: &mut egui::Ui) {
    let t0 = web_time::Instant::now();
    // the filmstrip runs under the Grid too, as in Lightroom Classic (the fork's)
    let full = ui.max_rect();
    let film_h = app.ui.film_height();
    if crate::module::edge_visible(app, crate::module::Edge::Bottom) && !app.ui.fullscreen && full.height() > film_h * 2.0 {
        let grid = Rect::from_min_max(full.min, pos2(full.right(), full.bottom() - film_h));
        ui.scope_builder(egui::UiBuilder::new().max_rect(grid), |ui| show_inner(app, ui));
        super::detail::filmstrip(app, ui, Rect::from_min_max(pos2(full.left(), grid.bottom()), full.max));
    } else {
        show_inner(app, ui);
    }
    app.caches.grid_stats.frames += 1;
    app.caches.grid_stats.last_show = t0.elapsed();
}

/// Photo → (stack, position in the stack).
type StackIndex = HashMap<PhotoId, (StackId, usize)>;

/// What the date runs depend on: the visible list's generation, the date the grid groups by
/// (`None`: no headers) and the grouping.
type RunsKey = (u64, Option<SortKey>, GroupBy);

/// The runs, the width, thumbnail size and footer (as bits), square, and the held photo of [`layout_held`].
pub(crate) type LayoutKey = (RunsKey, u32, u32, u32, bool, Option<(usize, u32, u32)>);

/// The most photos an edit may touch for the grid to read only those again (each costs a lookup
/// and a date parse; past this, reading the whole list is as quick).
const MAX_FOLLOWED: usize = 4096;

/// What the grid derives from the visible photos, kept across frames. Everything is keyed by the
/// session's visible-list generation ([`lcc_engine::Session::visible_shared`]), which
/// changes whenever the list is recomputed (any catalog change: crops, orientation, dates, stacks;
/// or another source, filter or sort) — so an unchanged frame neither copies nor hashes the ids.
#[derive(Default)]
pub struct GridCache {
    runs: Option<(RunsKey, Arc<Vec<DateRun>>)>,
    /// Layout by (runs key, width, thumbnail size, square, held photo).
    pub(crate) layout: Option<(LayoutKey, Arc<GridLayout>)>,
    /// Stack index by generation.
    stacks: Option<(u64, Arc<StackIndex>)>,
    /// Collections (plain albums) holding each photo, by generation (the collection badge).
    albums: Option<(u64, Arc<HashMap<PhotoId, usize>>)>,
    /// A published collection's sections (new / modified / published), by generation.
    publish: Option<(u64, Option<Arc<Vec<DateRun>>>)>,
    /// What was read of each photo of the list last shown.
    read: Option<ListRead>,
    /// The inputs of the layout the grid drew last, for a thumbnail-size key press ([`next_thumb_size`]).
    pub(crate) step: Option<GridStep>,
}

/// What the grid laid out last frame, apart from the thumbnail size: the width the photos fill, the strip
/// under each cell and the date runs.
#[derive(Clone)]
pub(crate) struct GridStep {
    pub(crate) avail_w: f32,
    pub(crate) footer: f32,
    pub(crate) runs: Arc<Vec<DateRun>>,
    /// Whether the frame was Square Grid, which has no cut-off to keep for the Photo Grid.
    pub(crate) square: bool,
    /// The Photo Grid's cut-off size ([`photo_cut`]); the largest size in Square Grid.
    pub(crate) cut: f32,
}

/// Header keys of a published collection's sections, in the order the engine sorts them.
const PUBLISH_SECTIONS: [&str; 4] = ["publish:new", "publish:modified", "publish:published", "publish:remove"];

/// The header of a published collection's section, as Lightroom Classic names them.
fn publish_section_label(key: &str) -> Option<&'static str> {
    Some(match key {
        "publish:new" => "New Photos to Publish",
        "publish:modified" => "Modified Photos to Re-Publish",
        "publish:published" => "Published Photos",
        "publish:remove" => "Deleted Photos to Remove",
        _ => return None,
    })
}

/// A published collection's photos as runs of one section each (`ids` in the engine's order:
/// new, modified, published, to remove); photos in no section are left out.
pub fn publish_runs(sections: &HashMap<PhotoId, u8>, ids: &[PhotoId]) -> Vec<DateRun> {
    let mut runs: Vec<DateRun> = Vec::new();
    for (i, id) in ids.iter().enumerate() {
        let Some(key) = sections.get(id).and_then(|r| PUBLISH_SECTIONS.get(usize::from(*r))) else { continue };
        match runs.last_mut() {
            Some(last) if last.key == *key && last.start + last.count == i => last.count += 1,
            _ => runs.push(DateRun { key: (*key).to_string(), label: String::new(), start: i, count: 1 }),
        }
    }
    runs
}

/// What the grid read of each photo of a list, position by position: its own date group (a
/// stack's members take their first photo's when the runs are made) and its cell's shape. A new
/// list that differs from this one by the photos an edit touched (an import's batch, a capture
/// time, a crop) is read again only for those: at 180,000 photos, reading every photo again took
/// most of a 100 ms frame for each batch an import added.
struct ListRead {
    ids: Arc<[PhotoId]>,
    /// The catalog revision it was read at.
    revision: u64,
    /// The date and grouping of the groups (`None`: the list has no date runs, no group is read).
    dates: Option<(SortKey, GroupBy)>,
    /// Each photo's group, an index into `names`.
    groups: Vec<u32>,
    names: Vec<String>,
    named: HashMap<String, u32>,
    /// Each photo's shape; `None` for the square grid, whose cells are all alike.
    shapes: Option<Vec<f32>>,
}

impl ListRead {
    fn new(ids: Arc<[PhotoId]>, revision: u64, dates: Option<(SortKey, GroupBy)>, shaped: bool) -> ListRead {
        let n = ids.len();
        let groups = Vec::with_capacity(if dates.is_some() { n } else { 0 });
        ListRead { ids, revision, dates, groups, names: Vec::new(), named: HashMap::new(), shapes: shaped.then(|| Vec::with_capacity(n)) }
    }

    /// Read photo `id` from the catalog and put it next.
    fn read(&mut self, cat: &Catalog, id: PhotoId) {
        if let Some((key, by)) = self.dates {
            let name = cat.date_group(id, key, by);
            let next = u32::try_from(self.names.len()).unwrap_or(u32::MAX);
            let g = match self.named.get(&name) {
                Some(g) => *g,
                None => {
                    self.named.insert(name.clone(), next);
                    self.names.push(name);
                    next
                }
            };
            self.groups.push(g);
        }
        if let Some(shapes) = self.shapes.as_mut() {
            shapes.push(shape_of(cat, id));
        }
    }

    /// Read every photo of `ids`.
    fn whole(stats: &mut GridStats, cat: &Catalog, ids: &Arc<[PhotoId]>, dates: Option<(SortKey, GroupBy)>, shaped: bool) -> ListRead {
        let mut r = ListRead::new(ids.clone(), cat.revision, dates, shaped);
        if r.dates.is_some() || shaped {
            for id in ids.iter() {
                r.read(cat, *id);
            }
            stats.photos_read += ids.len() as u64;
        }
        r
    }

    /// `ids` from what was read of the list before it: the photos the catalog says changed since
    /// are read again, the others are taken over. `None` when the list is not this one with
    /// those photos changed, added or removed (another view, order or grouping; an edit to more
    /// than photos of its own, such as a stack): read it whole then.
    fn follow(self, stats: &mut GridStats, cat: &Catalog, ids: &Arc<[PhotoId]>, dates: Option<(SortKey, GroupBy)>, shaped: bool) -> Option<ListRead> {
        if self.dates != dates || self.shapes.is_some() != shaped {
            // (a switch between the photo grid and the square grid reads every photo once, on
            // purpose: the other mode's data was never read, so there is nothing to follow)
            return None;
        }
        let touched: HashSet<PhotoId> = cat.touched_since(self.revision)?.into_iter().collect();
        if touched.len() > MAX_FOLLOWED {
            return None;
        }
        let mut r = ListRead::new(ids.clone(), cat.revision, dates, shaped);
        // (the groups' names go on, unpruned: pruning would renumber every photo's group; they are
        // only reset by a whole read, and grow by a short string per day or month an edit puts a
        // photo in that no photo was in before)
        r.names = self.names;
        r.named = self.named;
        let mut was = 0;
        let mut fresh = 0u64;
        for id in ids.iter() {
            if touched.contains(id) {
                r.read(cat, *id);
                fresh += 1;
                continue;
            }
            // (the photos touched are read again wherever they are now)
            while self.ids.get(was).is_some_and(|w| touched.contains(w)) {
                was += 1;
            }
            // an untouched photo is where it was, among the others: else this is another list
            if self.ids.get(was) != Some(id) {
                return None;
            }
            if dates.is_some() {
                r.groups.push(*self.groups.get(was)?);
            }
            if let (Some(to), Some(from)) = (r.shapes.as_mut(), self.shapes.as_ref()) {
                to.push(*from.get(was)?);
            }
            was += 1;
        }
        // no untouched photo left the list
        if self.ids.get(was..).is_some_and(|rest| rest.iter().any(|w| !touched.contains(w))) {
            return None;
        }
        stats.photos_read += fresh;
        Some(r)
    }
}

impl GridCache {
    /// The grid as last laid out, for the tests (None until the grid has been drawn).
    #[cfg(test)]
    pub(crate) fn laid_out(&self) -> Option<&GridLayout> {
        self.layout.as_ref().map(|(_, lay)| lay.as_ref())
    }

    /// The date runs of `ids`, reading what has to be read of them (`square`: the cells' shapes
    /// are not wanted).
    fn runs(&mut self, stats: &mut GridStats, cat: &Catalog, ids: &Arc<[PhotoId]>, key: RunsKey, square: bool) -> Arc<Vec<DateRun>> {
        let shaped = !square;
        match &self.runs {
            Some((k, r)) if *k == key && self.read.as_ref().is_some_and(|read| read.shapes.is_some() == shaped) => r.clone(),
            _ => {
                stats.view_builds += 1;
                let dates = key.1.map(|sort| (sort, key.2)).filter(|(sort, by)| lcc_catalog::dates::groups_by_date(*sort, *by));
                let read = match self.read.take() {
                    // (the same list, read at this revision)
                    Some(r) if Arc::ptr_eq(&r.ids, ids) && r.revision == cat.revision && r.dates == dates && r.shapes.is_some() == shaped => r,
                    Some(r) => r.follow(stats, cat, ids, dates, shaped).unwrap_or_else(|| ListRead::whole(stats, cat, ids, dates, shaped)),
                    None => ListRead::whole(stats, cat, ids, dates, shaped),
                };
                let r = Arc::new(match dates {
                    Some(_) if !ids.is_empty() => {
                        let stacks = self.stacks(stats, cat, key.0);
                        let group = |i: usize, _: PhotoId| read.groups.get(i).and_then(|g| read.names.get(*g as usize)).map_or("", String::as_str);
                        lcc_catalog::dates::date_runs_of(ids, &stacks, group)
                    }
                    _ => Vec::new(),
                });
                self.read = Some(read);
                self.runs = Some((key, r.clone()));
                r
            }
        }
    }

    #[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
    fn publish(&mut self, session: &lcc_engine::Session, ids: &[PhotoId], generation: u64) -> Option<Arc<Vec<DateRun>>> {
        match &self.publish {
            Some((g, r)) if *g == generation => r.clone(),
            _ => {
                #[cfg(not(target_arch = "wasm32"))]
                let r = sections_album(session).and_then(|a| lcc_engine::cmd::publish::sections(session, a)).map(|m| Arc::new(publish_runs(&m, ids)));
                #[cfg(target_arch = "wasm32")]
                let r = None;
                self.publish = Some((generation, r.clone()));
                r
            }
        }
    }

    /// The shape of each cell of the list last shown (width / height), in list order; empty for
    /// the square grid.
    pub(crate) fn shapes(&self) -> &[f32] {
        self.read.as_ref().and_then(|r| r.shapes.as_deref()).unwrap_or(&[])
    }

    /// The date runs and the cell shapes the grid shows now (tests compare them with a grid made
    /// afresh).
    #[cfg(test)]
    pub(crate) fn runs_and_shapes(&self) -> Option<(Arc<Vec<DateRun>>, Vec<f32>)> {
        Some((self.runs.as_ref()?.1.clone(), self.shapes().to_vec()))
    }

    fn stacks(&mut self, stats: &mut GridStats, cat: &Catalog, generation: u64) -> Arc<StackIndex> {
        match &self.stacks {
            Some((g, s)) if *g == generation => s.clone(),
            _ => {
                stats.stack_index_builds += 1;
                let s = Arc::new(cat.stack_index());
                self.stacks = Some((generation, s.clone()));
                s
            }
        }
    }

    fn albums(&mut self, cat: &Catalog, generation: u64) -> Arc<HashMap<PhotoId, usize>> {
        match &self.albums {
            Some((g, m)) if *g == generation => m.clone(),
            _ => {
                let mut m: HashMap<PhotoId, usize> = HashMap::new();
                for al in cat.albums().filter(|a| !a.is_smart() && !a.folder) {
                    for p in &al.photos {
                        *m.entry(*p).or_default() += 1;
                    }
                }
                let m = Arc::new(m);
                self.albums = Some((generation, m.clone()));
                m
            }
        }
    }
}

/// Width / height of a photo's cell: its cropped, oriented shape.
pub(crate) fn shape_of(cat: &Catalog, id: PhotoId) -> f32 {
    let p = cat.photo(id);
    let (w, h) = p.map(|p| (p.width.max(1) as f32, p.height.max(1) as f32)).unwrap_or((3.0, 2.0));
    let swap = p.is_some_and(|p| p.develop.orientation.swaps_axes());
    let crop = p.map(|p| p.develop.crop.geometry.rect).unwrap_or(lcc_geom::Rect::UNIT);
    let (w, h) = if swap { (h, w) } else { (w, h) };
    (w * crop.width() as f32) / (h * crop.height() as f32).max(1e-3)
}

/// The rows (of a layout's `rows`, top to bottom) that meet the y range `top..=bottom`, found by
/// binary search.
pub fn rows_between(rows: &[GridRow], top: f32, bottom: f32) -> &[GridRow] {
    let first = rows.partition_point(|r| r.bottom < top);
    let rest = rows.get(first..).unwrap_or(&[]);
    let n = rest.partition_point(|r| r.top <= bottom);
    rest.get(..n).unwrap_or(&[])
}

/// The photo the grid keeps in place on screen while its layout reflows: the active photo when
/// it is on screen, otherwise the one in the middle of the view. Picked again only when the user
/// scrolls or the active photo changes, never by a reflow, so a run of small resizes does not
/// drift from photo to photo.
#[derive(Clone, Debug, PartialEq)]
pub struct GridAnchor {
    /// Which layout it was last seen in (changes when the layout is rebuilt).
    pub lay: (usize, usize, u32),
    pub photo: PhotoId,
    /// Its index in the photo list last seen (a hint; looked up again when it no longer matches).
    pub idx: usize,
    /// The photo's top minus the view's top, in points.
    pub dy: f32,
    pub seen_top: f32,
    pub active: Option<PhotoId>,
}

impl GridAnchor {
    fn index_in(&self, ids: &[PhotoId]) -> Option<usize> {
        if ids.get(self.idx) == Some(&self.photo) { Some(self.idx) } else { ids.iter().position(|p| *p == self.photo) }
    }

    /// The scroll offset that keeps the anchor where it was, when the layout changed since.
    pub fn reflow_offset(&self, lay_id: (usize, usize, u32), ids: &[PhotoId], lay: &GridLayout) -> Option<f32> {
        // a grid scrolled to the very top stays there (new photos arriving above show)
        if self.lay == lay_id || self.seen_top <= 0.5 {
            return None;
        }
        let cell = lay.cells.get(self.index_in(ids)?)?;
        let y = cell.top() - self.dy;
        y.is_finite().then_some(y.max(0.0))
    }

    /// The anchor after this frame (`viewport`: the grid's visible part, in layout coordinates).
    pub fn follow(
        last: Option<GridAnchor>,
        lay_id: (usize, usize, u32),
        ids: &[PhotoId],
        lay: &GridLayout,
        viewport: Rect,
        active: Option<PhotoId>,
    ) -> Option<GridAnchor> {
        let top = viewport.top();
        if let Some(a) = last {
            let reflowed = a.lay != lay_id;
            let user_moved = !reflowed && (a.seen_top != top || a.active != active);
            if !user_moved && let Some(idx) = a.index_in(ids) {
                return Some(GridAnchor { lay: lay_id, idx, seen_top: top, ..a });
            }
        }
        let on_screen = |i: usize| lay.cells.get(i).is_some_and(|c| c.intersects(viewport));
        let idx = active.and_then(|p| ids.iter().position(|x| *x == p)).filter(|i| on_screen(*i)).or_else(|| {
            let mid = viewport.center().y;
            let row = rows_between(&lay.rows, mid, mid).first().or_else(|| rows_between(&lay.rows, top, viewport.bottom()).first())?;
            Some(row.start + (row.end.saturating_sub(row.start)) / 2)
        })?;
        let (photo, cell) = (*ids.get(idx)?, lay.cells.get(idx)?);
        Some(GridAnchor { lay: lay_id, photo, idx, dy: cell.top() - top, seen_top: top, active })
    }
}

/// The smallest thumbnail size the grid draws: the desktop's minimum, or the phone's Modern layout's
/// ([`crate::modern::phone`]), which a pinch reaches ([`crate::state::THUMB_SIZE_MIN_PHONE`]).
pub(crate) fn thumb_min(app: &LccApp) -> f32 {
    thumb_min_for(crate::modern::on(app) && crate::modern::phone(app))
}

/// [`thumb_min`] for the phone's Modern layout (`phone`) or any other (a computer's, Modern or not).
fn thumb_min_for(phone: bool) -> f32 {
    if phone { crate::state::THUMB_SIZE_MIN_PHONE } else { crate::state::THUMB_SIZE_MIN }
}

/// The thumbnail size a pinch gives: `size` scaled by the pinch's `zoom` (more than 1 = fingers
/// apart = bigger), kept between `min` and `max`. A zoom that is not a number changes nothing.
pub(crate) fn pinch_size(size: f32, zoom: f32, min: f32, max: f32) -> f32 {
    let zoom = if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 };
    (size.min(max) * zoom).clamp(min, max.max(min))
}

/// The cell nearest to `p` (layout coordinates): the one it is in, or the closest to it.
pub(crate) fn pinch_pick(cells: &[Rect], p: egui::Pos2) -> Option<usize> {
    let dist = |c: &Rect| {
        let d = vec2((c.left() - p.x).max(0.0).max(p.x - c.right()), (c.top() - p.y).max(0.0).max(p.y - c.bottom()));
        d.length_sq()
    };
    cells.iter().enumerate().filter(|(_, c)| dist(c).is_finite()).min_by(|a, b| dist(a.1).total_cmp(&dist(b.1))).map(|(i, _)| i)
}

/// The scroll offset that puts the point a pinch holds back where it was on screen, in the layout
/// that follows the size change: `frac` down `cell` (the cell it was in) sits `view_dy` below the
/// view's top.
pub(crate) fn pinch_offset(cell: Rect, frac: f32, view_dy: f32) -> f32 {
    (cell.top() + frac * cell.height() - view_dy).max(0.0)
}

/// What a pinch holds in place: the photo under its centre, how far down that photo the centre is
/// (0 to 1), and how far below the view's top.
#[derive(Clone, Copy, Debug, PartialEq)]
struct PinchHold {
    photo: PhotoId,
    frac: f32,
    view_dy: f32,
}

/// Two fingers on the Modern layout's grid change the thumbnail size (fingers together: smaller,
/// more photos), keeping the photo under them where it is. Returns the photo being held while a
/// pinch that began over `rect` goes on.
fn pinch_grid(app: &mut LccApp, ui: &egui::Ui, rect: Rect, ids: &[PhotoId]) -> Option<PinchHold> {
    let key = egui::Id::new("grid-pinch");
    let touch = if crate::modern::on(app) { ui.input(|i| i.multi_touch()).filter(|t| rect.contains(t.start_pos)) } else { None };
    let Some(touch) = touch else {
        ui.data_mut(|d| d.remove::<PinchHold>(key));
        return None;
    };
    let held: Option<PinchHold> = ui.data(|d| d.get_temp(key));
    let hold = held.or_else(|| {
        // the layout and the view as last drawn
        let (_, lay) = app.caches.grid.layout.as_ref()?;
        let top = app.grid_scroll?;
        let p = pos2(touch.center_pos.x - rect.left(), touch.center_pos.y - rect.top() + top);
        let i = pinch_pick(&lay.cells, p)?;
        let cell = lay.cells.get(i)?;
        let frac = if cell.height() > 0.0 { ((p.y - cell.top()) / cell.height()).clamp(0.0, 1.0) } else { 0.5 };
        Some(PinchHold { photo: *ids.get(i)?, frac, view_dy: p.y - top })
    });
    if let Some(h) = hold {
        ui.data_mut(|d| d.insert_temp(key, h));
    }
    let size = pinch_size(app.ui.thumb_size, touch.zoom_delta, thumb_min(app), thumb_max(app));
    if size != app.ui.thumb_size {
        app.ui.thumb_size = size;
    }
    hold
}

fn show_inner(app: &mut LccApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let (generation, ids) = app.session.visible_shared();
    // header: source title + count
    let sel_n = app.session.selection.ids.len();
    let chips = lcc_engine::filter_chips(&app.session.filter, &app.session.catalog);
    let total = app.session.source_total();
    let counted = super::chips::count_text(ids.len(), total, !chips.is_empty());
    let cnt = if sel_n > 0 { crate::i18n::tr_format!("{sel_n} selected · {counted}", counted = counted, sel_n = sel_n) } else { counted };
    match app.session.browse.clone().filter(|_| app.session.source == lcc_engine::LibrarySource::Folder) {
        Some(_) if crate::import_tab::showing(app) => {}
        Some(b) => {
            folder_header(app, ui, &b, &cnt);
        }
        None => {
            let (hr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
            ui.painter().rect_filled(hr, 0.0, t.canvas);
            let full = crate::i18n::source_title(&app.session);
            // a count wider than all but the title's ellipsis (a narrow centre pane) is cut, as a Local folder's is,
            // and reads in full on hover
            let mut bw_taken = 0.0f32;
            let mut count_w =
                ui.painter().layout_no_wrap(cnt.clone(), t.font(12.5), t.text_dim).size().x.ceil().min((hr.width() - 96.0).max(0.0).floor());
            // Recently Deleted: an Empty button left of the count (it asks first)
            if app.session.source == lcc_engine::LibrarySource::RecentlyDeleted && !ids.is_empty() {
                let label = crate::i18n::tr("Empty Recently Deleted");
                let bw = ui.painter().layout_no_wrap(label.to_string(), t.semibold(11.5), t.text).size().x + 18.0;
                let br = egui::Rect::from_center_size(pos2(hr.right() - 30.0 - count_w - bw / 2.0, hr.center().y), vec2(bw, 24.0));
                let mut bar = ui.new_child(egui::UiBuilder::new().max_rect(br));
                if crate::widgets::text_button(&mut bar, "emptyRecentlyDeleted", "Empty Recently Deleted", false).clicked() {
                    let _ = crate::menubar::run_item(app, "library.emptyRecentlyDeleted", serde_json::json!({}));
                }
                count_w += bw + 10.0;
                bw_taken = bw + 10.0;
            }
            // a published collection: its service after the title, and Publish left of the count, as Lightroom Classic's
            // bar above a published collection's grid
            #[allow(unused_mut)]
            let mut service: Option<String> = None;
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(on) = lcc_engine::cmd::publish::on_screen(&app.session) {
                let label = crate::i18n::tr("Publish");
                let bw = ui.painter().layout_no_wrap(label.to_string(), t.semibold(11.5), t.text).size().x + 18.0;
                let br = egui::Rect::from_center_size(pos2(hr.right() - 30.0 - count_w - bw / 2.0, hr.center().y), vec2(bw, 24.0));
                let enabled = crate::panels::publish::now_enabled(app);
                let mut bar = ui.new_child(egui::UiBuilder::new().max_rect(br));
                if bar.add_enabled_ui(enabled, |ui| crate::widgets::text_button(ui, "gridPublish", "Publish", false)).inner.clicked() {
                    let _ = app.run("publish.now", serde_json::json!({}));
                }
                count_w += bw + 10.0;
                bw_taken = bw + 10.0;
                service = Some(on.service_name);
            }
            let service_w = service.as_ref().map_or(0.0, |n| ui.painter().layout_no_wrap(n.clone(), t.font(12.5), t.text_dim).size().x + 12.0);
            // the title gives way to the count: a long album or folder name is trimmed, in full on hover
            let room = (hr.width() - 20.0 - count_w - 36.0 - service_w - if crate::modern::on(app) { 20.0 } else { 0.0 }).max(0.0);
            let font = t.semibold(17.0);
            let title = crate::widgets::elide_head(&full, room, |s| ui.painter().layout_no_wrap(s.to_string(), font.clone(), t.text).size().x);
            let title_rect = ui.painter().text(pos2(hr.left() + 20.0, hr.center().y), Align2::LEFT_CENTER, &title, font, t.text);
            if let Some(name) = &service {
                let r = ui.painter().text(pos2(title_rect.right() + 12.0, hr.center().y), Align2::LEFT_CENTER, name, t.font(12.5), t.text_dim);
                crate::widgets::register(ui.ctx(), "grid:service", r);
            }
            let count_x = hr.right() - 20.0;
            let count_box = Rect::from_min_max(pos2(count_x - (count_w - bw_taken).max(0.0), hr.top()), pos2(count_x, hr.bottom()));
            let label =
                egui::Label::new(egui::RichText::new(cnt.as_str()).font(t.font(12.5)).color(t.text_dim)).truncate().show_tooltip_when_elided(false);
            let count = ui
                .scope_builder(egui::UiBuilder::new().max_rect(count_box).layout(egui::Layout::right_to_left(egui::Align::Center)), |ui| {
                    ui.add(label)
                })
                .inner;
            let count_rect = count.rect;
            count.on_hover_text(cnt.as_str());
            crate::widgets::register(ui.ctx(), "grid:title", title_rect);
            // Modern has no source panel: its title opens the list of sources and collections
            if crate::modern::on(app) {
                crate::modern_sources::title(app, ui, title_rect, hr);
            }
            crate::widgets::register(ui.ctx(), "grid:count", count_rect);
            if title != full {
                ui.interact(title_rect, ui.id().with("grid-title"), Sense::hover()).on_hover_text(full);
            }
        }
    }
    // On This Day: its day controls, in every layout
    crate::memories_bar::show(app, ui);
    super::chips::show(app, ui, &chips);
    crate::libtools::end_stroke(app, ui);
    crate::libtools::painter_bar(app, ui);
    if app.ui.filter_bar {
        super::filterbar::show(app, ui);
    }
    app.canvas_rect = Some(ui.max_rect());
    if ids.is_empty() {
        if !chips.is_empty() {
            let body = match total {
                Some(n) if n > 0 => {
                    crate::i18n::tr_format!("{n} photos in {} are hidden by the filters above", crate::i18n::source_title(&app.session), n = n)
                }
                _ => "Remove a filter above, or choose Clear all".to_string(),
            };
            super::empty_message(ui, ui.max_rect(), "No photos match the active filters", &body);
        } else if app.session.filter != Default::default() {
            super::empty_message(
                ui,
                ui.max_rect(),
                "No matching photos",
                "A filter is hiding this view's photos: change it, or clear it (View → Clear Filters)",
            );
        } else if app.session.source == lcc_engine::LibrarySource::Folder {
            super::empty_message(ui, ui.max_rect(), "No photos in this folder", "Turn on Include subfolders, or pick another folder under Favorites");
        } else if super::empty_library::shown(&app.session) {
            super::empty_library::show(app, ui, ui.max_rect());
        } else {
            super::empty_message(ui, ui.max_rect(), "No photos", "Import photos with File → Import Photos… (Cmd+Shift+I), or drop them here");
        }
        return;
    }
    let ppp = ui.ctx().pixels_per_point();
    let square = app.ui.view == ViewMode::SquareGrid;
    // the desktop's minimum applies off the phone layout (a size from the phone, or a settings file)
    app.ui.thumb_size = app.ui.thumb_size.max(thumb_min(app));
    let pinch = pinch_grid(app, ui, ui.available_rect_before_wrap(), &ids);
    let avail_w = ui.available_width() - 8.0;
    // Ctrl + wheel, the slider and the keys: the size changes here or has just changed
    let resized = super::grid_zoom::before_layout(app, ui, ui.available_rect_before_wrap(), &ids, avail_w);
    let target = app.ui.thumb_size.min(thumb_max(app));
    // (the view puts the most recent year first there, whatever the sort)
    let memories = app.session.source == lcc_engine::LibrarySource::Memories;
    let by = if memories { lcc_catalog::GroupBy::Year } else { resolve_group(app.session.sort.group, target) };
    let group_key = group_key(&app.session);
    let runs_key = (generation, group_key, by);
    // Compact: the culling marks sit in a strip under each picture, which grows every cell
    let footer = if app.compact() { super::grid_look::foot_height(crate::look::style_ctx(ui.ctx()), target) } else { 0.0 };
    let stats = &mut app.caches.grid_stats;
    // (read even for a published collection: the cell shapes the layout uses come with the runs)
    let date_runs = app.caches.grid.runs(stats, &app.session.catalog, &ids, runs_key, square);
    let runs = app.caches.grid.publish(&app.session, &ids, generation).unwrap_or(date_runs);
    let cut = if square {
        crate::state::THUMB_SIZE_MAX
    } else {
        photo_cut(app.caches.grid.step.as_ref(), app.caches.grid.shapes(), avail_w, footer, &runs)
    };
    app.caches.grid.step = Some(GridStep { avail_w, footer, runs: runs.clone(), square, cut });
    // the layout only changes with the photos (and their shapes), the grouping, the width and
    // the thumbnail size
    let held = super::grid_zoom::anchor(app, &ids, avail_w, app.ui.thumb_size, !runs.is_empty());
    let bits = held.map(|(i, px, fx)| (i, px.to_bits(), fx.to_bits()));
    let lay_key = (runs_key, avail_w.to_bits(), target.to_bits(), footer.to_bits(), square, bits);
    let stats = &mut app.caches.grid_stats;
    let lay = match &app.caches.grid.layout {
        Some((k, l)) if *k == lay_key => l.clone(),
        _ => {
            stats.layout_builds += 1;
            let ones;
            let shapes = if square {
                ones = vec![1.0; ids.len()];
                &ones[..]
            } else {
                app.caches.grid.shapes()
            };
            let spans: Vec<(usize, usize)> = runs.iter().map(|r| (r.start, r.count)).collect();
            let l = Arc::new(layout_held(shapes, &spans, avail_w, target, square, footer, held));
            app.caches.grid.layout = Some((lay_key, l.clone()));
            l
        }
    };
    let stacks = app.caches.grid.stacks(stats, &app.session.catalog, generation);
    let albums = if app.ui.lib.cell_badges { Some(app.caches.grid.albums(&app.session.catalog, generation)) } else { None };
    let total_h = lay.height + 12.0;
    let laid =
        super::grid_zoom::Laid { lay: &lay, ids: &ids, runs: Arc::as_ptr(&runs) as usize, avail_w, area: ui.available_rect_before_wrap(), total_h };
    let held_to = super::grid_zoom::after_layout(app, ui, resized, laid);
    let active = app.session.selection.active;
    // bring the active photo into view when it changes (keyboard, click, command) or the grid
    // comes back on screen; otherwise the scroll position is the user's
    let scroll_to: Option<Rect> = if follow_active(ui.ctx(), egui::Id::new("grid-follow-active"), active, app.session.source) {
        active.and_then(|a| ids.iter().position(|x| *x == a)).and_then(|i| lay.cells.get(i).copied())
    } else {
        None
    };
    let mut visible_ids = HashSet::new();
    let mut visited = 0u64;
    // a wheel notch scrolls a third of the grid's height
    let scroll_rect = ui.available_rect_before_wrap();
    register(ui.ctx(), "gridArea", scroll_rect);
    crate::widgets::register(ui.ctx(), "grid:scroll", scroll_rect);
    let wheel = wheel_step(ui, egui::Id::new("grid-wheel"), scroll_rect, scroll_rect.height(), false, app.ui.settings.wheel_scroll_speed);
    // (one notch is `step` points of wheel, positive = up; Scroll By Row counts notches, not points)
    let by_row = app.ui.settings.scroll_by_row;
    let step = (scroll_rect.height() * crate::theme::WHEEL_STRIP_SHARE * app.ui.settings.wheel_scroll_speed.clamp(0.25, 3.0)).max(1.0);
    // keep a photo where it is on screen when the layout reflows (a side panel or the window
    // resized, the thumbnail size or the filter changed): the pixel offset alone would land elsewhere
    let anchor_id = egui::Id::new("grid-anchor");
    let lay_id = (Arc::as_ptr(&lay) as usize, ids.len(), lay.height.to_bits());
    // (a size change that holds its own photo has this one picked anew)
    let last: Option<GridAnchor> = ui.ctx().data(|d| d.get_temp(anchor_id)).filter(|_| held_to.is_none());
    // a bar that can be seen and grabbed, its handle always drawn: it says where the view is in the shoot.
    // The Modern layout instead has a finger-sized fast-scroll handle over the edge
    // (`modern_library::scroll_handle`): its thin bar would only be in the way there.
    let modern = crate::modern::on(app);
    if !modern {
        visible_scroll_bar(ui);
    }
    // the fast-scroll handle's drag, taken as the view's absolute offset
    let handle_to: Option<f32> = ui.ctx().data_mut(|d| d.remove_temp(egui::Id::new("modern-grid-scroll-to")));
    let mut area_ui = egui::ScrollArea::vertical().id_salt("grid-scroll").auto_shrink([false, false]).scroll_bar_visibility(if modern {
        egui::scroll_area::ScrollBarVisibility::AlwaysHidden
    } else {
        // (drawn solid whenever the shoot is taller than the view, and not at all when it fits)
        egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded
    });
    let mut viewport_seen = Rect::NOTHING;
    // a click on the grid's empty space (below the last row, or beside a photo) clears the selection
    let mut empty_click = false;
    // a pinch keeps the photo under the fingers where they are, whatever the size does to the rows
    let pinch_to = pinch.and_then(|h| {
        let i = ids.iter().position(|p| *p == h.photo)?;
        Some(pinch_offset(*lay.cells.get(i)?, h.frac, h.view_dy))
    });
    // a finger's scroll goes in before the rows are laid out (see `crate::modern_input::scroll_ahead`).
    // The area's id as egui makes it from its `id_salt` (an `IdSalt` of the name, not the name: an id
    // made from the bare name found no state, and every move was drawn a frame late)
    let grid_area_id = ui.make_persistent_id(egui::IdSalt::new("grid-scroll"));
    // (a finger's only: a mouse wheel or a trackpad scrolls the area as on Classic)
    let finger_scroll = modern && app.ui.modern.finger_scroll();
    if scroll_to.is_none()
        && let Some(y) =
            held_to.or(handle_to).or(pinch_to).or_else(|| last.as_ref().and_then(|a| a.reflow_offset(lay_id, &ids, &lay))).or_else(|| {
                finger_scroll.then(|| crate::modern_input::scroll_ahead(ui.ctx(), ui.layer_id(), grid_area_id, scroll_rect, total_h)).flatten()
            })
    {
        area_ui = area_ui.vertical_scroll_offset(y);
    }
    let scrolled = area_ui.show_viewport_following(ui, |ui, viewport| {
        viewport_seen = viewport;
        let next = GridAnchor::follow(last, lay_id, &ids, &lay, viewport, active);
        ui.ctx().data_mut(|d| match next {
            Some(a) => {
                d.insert_temp(anchor_id, a);
            }
            None => {
                d.remove::<GridAnchor>(anchor_id);
            }
        });
        if wheel != egui::Vec2::ZERO {
            // Scroll By Row: the notches become whole rows, ending on a row's top
            let wheel = match (by_row, crate::view_state::row_scroll(&lay.rows, viewport.top(), -wheel.y / step)) {
                (true, Some(to)) => egui::vec2(0.0, viewport.top() - to),
                _ => wheel,
            };
            ui.scroll_with_delta_animation(wheel, egui::style::ScrollAnimation::none());
        }
        // the content's background comes before the cells and headers, which sit above it, so only a
        // click on empty space reaches it
        let (area, area_resp) = ui.allocate_exact_size(vec2(ui.available_width(), total_h), Sense::click());
        app.popup_shield.photo(&area_resp);
        // named for screen readers (and the accessibility test): it is the grid itself
        area_resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Other, true, crate::i18n::tr("Grid")));
        empty_click = area_resp.clicked();
        let origin = area.min;
        app.grid_scroll = Some(viewport.top());
        if let Some(r) = scroll_to {
            ui.scroll_to_rect(r.translate(origin.to_vec2()), None);
        }
        // only the rows on screen and a screen above and below it (their thumbnails are prefetched)
        let prefetch = viewport.expand2(vec2(0.0, viewport.height()));
        let mut draw: Vec<usize> = rows_between(&lay.rows, prefetch.top(), prefetch.bottom()).iter().flat_map(|r| r.start..r.end).collect();
        // and those still gliding from elsewhere
        let (from, to) = (draw.first().copied().unwrap_or(0), draw.last().copied().unwrap_or(0));
        draw.extend(app.grid_zoom.gliding().into_iter().filter(|i| *i < from || *i > to));
        for i in draw {
            let (Some(&id), Some(&place)) = (ids.get(i), lay.cells.get(i)) else { continue };
            visited += 1;
            let rect = app.grid_zoom.place(i, place, viewport.top());
            if !rect.intersects(prefetch) {
                continue;
            }
            visible_ids.insert(id);
            let r = rect.translate(origin.to_vec2());
            let onscreen = rect.intersects(viewport);
            // the thumbnail is asked for at the size the cell ends at
            app.thumb_scale = place.width() / rect.width().max(1.0);
            cell(app, ui, id, r, square, onscreen, ppp, i);
            app.thumb_scale = 1.0;
            if onscreen {
                super::cells::extras(app, ui, id, r, square, i, albums.as_deref());
            }
            if let Some((sid, pos)) = stacks.get(&id) {
                stack_badge(app, ui, id, *sid, *pos, r, square);
            }
        }
        // date headers (top to bottom); the current group's header sticks to the top while its
        // photos scroll by
        let first = lay.headers.partition_point(|h| h.bottom() < viewport.top());
        for (g, hr) in lay.headers.iter().enumerate().skip(first) {
            if hr.top() > viewport.bottom() {
                break;
            }
            if let Some(run) = runs.get(g) {
                let hr = app.grid_zoom.heading(g, *hr, viewport.top());
                group_header(app, ui, run, &ids, hr.translate(origin.to_vec2()), false);
            }
        }
        let sticky = lay.headers.partition_point(|h| h.top() <= viewport.top()).checked_sub(1);
        if let Some(g) = sticky
            && let Some(head) = lay.headers.get(g)
            && head.top() < viewport.top()
            && let Some(run) = runs.get(g)
        {
            // pushed up by the next header as it arrives
            let next_top = lay.headers.get(g + 1).map(|h| h.top()).unwrap_or(f32::INFINITY);
            let y = viewport.top().min(next_top - HEADER_H);
            let hr = Rect::from_min_size(pos2(0.0, y), vec2(area.width(), HEADER_H)).translate(origin.to_vec2());
            group_header(app, ui, run, &ids, hr, true);
        }
    });
    // (where the bar is: the viewport is narrower by the bar's width while there is one)
    register(ui.ctx(), "gridViewport", scrolled.inner_rect);
    if empty_click {
        // no photo selected and no active photo (Cmd+D clears the active photo too)
        let _ = app.run("library.select", json!({"ids": [], "mode": "replace"}));
    }
    // where the view is in the shoot: "1,234 / 2,233" by the scroll bar while it is dragged or the view scrolls.
    // The phone's fast-scroll handle carries a small date label instead (below).
    if date_label(modern, crate::modern::phone(app)) {
        // (without date groups, the day the first photo at the top of the view was taken)
        let top = viewport_seen.top();
        let date = match scroll_date_key(&runs, &lay.rows, top) {
            Some(key) => crate::i18n::date_pill(key),
            None => lay
                .rows
                .get(lay.rows.partition_point(|r| r.bottom < top))
                .and_then(|r| ids.get(r.start))
                .and_then(|id| app.session.catalog.photo(*id))
                .and_then(|p| p.captured.as_deref().and_then(|c| c.get(..10)).and_then(crate::i18n::date_pill)),
        };
        ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("modern-grid-scroll-date"), date.unwrap_or_default()));
    } else {
        scroll_position_label(app, ui, scroll_rect, viewport_seen, total_h, &ids, &lay);
    }
    // the Modern layout's fast-scroll handle: where the view is, how far it may go, how tall the shoot is
    if viewport_seen.is_positive() {
        ui.ctx().data_mut(|d| {
            d.insert_temp(egui::Id::new("modern-grid-scroll"), (viewport_seen.top(), (total_h - viewport_seen.height()).max(0.0), total_h))
        });
    }
    app.caches.grid_stats.cells_visited += visited;
    app.renderer.evict_thumbs(&visible_ids, kept_thumbs());
    let _ = (Color32::BLACK, StrokeKind::Inside, Stroke::NONE);
}

/// Should a scrolling photo strip (`key`: the grid, the filmstrip) bring the active photo into
/// view on this pass? Yes when the active photo changed since the strip was last drawn, or when
/// the strip was not drawn on the previous pass (view switch, panel shown again). Otherwise the
/// scroll position is the user's: time passing, finished renders, edits to the photo or a released
/// scroll bar never move it (issue #11).
pub(crate) fn follow_active(ctx: &egui::Context, key: egui::Id, active: Option<PhotoId>, source: lcc_engine::LibrarySource) -> bool {
    let pass = ctx.cumulative_pass_nr();
    let last: Option<(Option<PhotoId>, lcc_engine::LibrarySource, u64)> = ctx.data(|d| d.get_temp(key));
    ctx.data_mut(|d| d.insert_temp(key, (active, source, pass)));
    match last {
        Some((was, where_, drawn)) => follow_changed(was, where_, drawn, active, source, pass),
        None => true,
    }
}

/// Scroll when the active photo changes, the strip was not drawn last pass, or the same photo
/// sits in a different library source (another album) (#1142).
pub(crate) fn follow_changed(
    was: Option<PhotoId>,
    where_was: lcc_engine::LibrarySource,
    drawn: u64,
    active: Option<PhotoId>,
    source: lcc_engine::LibrarySource,
    pass: u64,
) -> bool {
    was != active || where_was != source || drawn + 1 < pass
}

/// How far a mouse wheel scrolls a photo strip this frame (`key`: the grid, the filmstrip; `area`: its
/// rect on screen; `span`: its visible height, or width when `sideways`), for `Ui::scroll_with_delta_animation`
/// inside its `ScrollArea`. A notch scrolls [`crate::theme::WHEEL_STRIP_SHARE`] (a third) of `span`, as in
/// Lightroom (about two rows of a six-row grid), instead of the [`crate::theme::WHEEL_LINE_POINTS`] a side
/// panel scrolls. Not whole rows: the photos land somewhere else after each notch, so the move shows. It
/// jumps at once instead of gliding, so the photos stay sharp while scrolling; egui's glide of the notch is
/// swallowed until it ends. Trackpads report points and scroll as before. A vertical wheel scrolls a
/// `sideways` strip. `speed` scales the step (the Wheel scroll speed preference; clamped, 1 when not finite).
pub(crate) fn wheel_step(ui: &egui::Ui, key: egui::Id, area: Rect, span: f32, sideways: bool, speed: f32) -> egui::Vec2 {
    if !ui.rect_contains_pointer(area) || !span.is_finite() {
        ui.data_mut(|d| d.remove_temp::<bool>(key));
        return egui::Vec2::ZERO;
    }
    let (notches, gliding) = ui.input(|i| {
        let notches = i.events.iter().fold(egui::Vec2::ZERO, |sum, e| match e {
            egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta, modifiers, .. }
                if *modifiers == egui::Modifiers::NONE && delta.is_finite() =>
            {
                sum + *delta
            }
            _ => sum,
        });
        (notches, i.smooth_scroll_delta != egui::Vec2::ZERO)
    });
    if notches != egui::Vec2::ZERO {
        ui.data_mut(|d| d.insert_temp(key, true));
    } else if !gliding {
        ui.data_mut(|d| d.remove_temp::<bool>(key));
    }
    if !ui.data(|d| d.get_temp::<bool>(key)).unwrap_or(false) {
        return egui::Vec2::ZERO;
    }
    ui.ctx().input_mut(|i| i.smooth_scroll_delta = egui::Vec2::ZERO);
    let speed = if speed.is_finite() { speed.clamp(0.25, 3.0) } else { 1.0 };
    let step = span * crate::theme::WHEEL_STRIP_SHARE * speed;
    if sideways { egui::vec2((notches.x + notches.y) * step, 0.0) } else { egui::vec2(0.0, notches.y * step) }
}

/// Height of a date header row (points).
pub const HEADER_H: f32 = 40.0;

/// Cell rectangles (one per photo, in order), date-header rectangles (one per group, top to
/// bottom), the rows of cells (top to bottom, for finding the visible ones by binary search) and
/// the total height of the grid content.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GridLayout {
    pub cells: Vec<Rect>,
    pub headers: Vec<Rect>,
    pub rows: Vec<GridRow>,
    pub height: f32,
}

/// The cell straight above (`down` false) or below cell `i`: in the adjacent row, the one whose
/// centre is nearest horizontally (justified rows don't line up in columns). None in the first /
/// last row or for an index outside the layout.
pub fn vertical_neighbor(lay: &GridLayout, i: usize, down: bool) -> Option<usize> {
    let row = lay.rows.iter().position(|r| (r.start..r.end).contains(&i))?;
    let next = if down { row.checked_add(1)? } else { row.checked_sub(1)? };
    let target = lay.rows.get(next)?;
    let x = lay.cells.get(i)?.center().x;
    (target.start..target.end).filter_map(|k| Some((k, (lay.cells.get(k)?.center().x - x).abs()))).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(k, _)| k)
}

/// Up / Down in the grids: how many photos `library.up` / `library.down` move to reach the cell
/// above / below the active one in the grid as last laid out; None when the grid isn't laid out
/// for the current photos (the filmstrip then steps one photo).
pub fn row_distance(app: &mut LccApp, down: bool) -> Option<u64> {
    if !matches!(app.ui.view, ViewMode::PhotoGrid | ViewMode::SquareGrid) {
        return None;
    }
    laid_out_distance(app, down)
}

/// [`row_distance`] for the grid as last laid out, whichever view is up now: the row width a key in a one-photo view
/// uses when the primary window's grid is the one that applies. None when no grid is laid out for the current photos.
pub fn laid_out_distance(app: &mut LccApp, down: bool) -> Option<u64> {
    let active = app.session.selection.active?;
    let (generation, _) = app.session.visible_shared();
    let i = app.session.visible_position(active)?;
    let (key, lay) = app.caches.grid.layout.as_ref()?;
    if key.0.0 != generation {
        return None;
    }
    // at the top / bottom row there's no cell to go to: stay put rather than step sideways
    let j = vertical_neighbor(lay, i, down).unwrap_or(i);
    Some(j.abs_diff(i) as u64)
}

/// One row of cells: `cells[start..end]`, between `top` and `bottom`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridRow {
    pub top: f32,
    pub bottom: f32,
    pub start: usize,
    pub end: usize,
}

/// The grouping actually shown: `Auto` is days with large thumbnails, months with medium ones and
/// years when zoomed far out.
pub fn resolve_group(by: GroupBy, thumb_size: f32) -> GroupBy {
    match by {
        GroupBy::Auto if thumb_size >= 150.0 => GroupBy::Day,
        GroupBy::Auto if thumb_size >= 110.0 => GroupBy::Month,
        GroupBy::Auto => GroupBy::Year,
        other => other,
    }
}

/// Lay out the grid: `aspects` (width / height per photo; ignored for the square grid) in
/// `groups` (`(start, count)` runs; empty = one group without a header), `avail_w` wide, rows
/// about `target` high (square cells about `target` wide). Every group starts on a new row
/// below its header. Justified rows fill the width exactly except a group's last row, which keeps
/// the target height.
pub fn layout(aspects: &[f32], groups: &[(usize, usize)], avail_w: f32, target: f32, square: bool) -> GridLayout {
    layout_with_footer(aspects, groups, avail_w, target, square, 0.0)
}

/// The largest thumbnail size the grid takes: the slider's top, and the keys' limit. In Photo Grid that is the
/// cut-off ([`photo_cut`]), from the last drawn frame; Square Grid and the rest go to the slider's 480 px.
pub(crate) fn thumb_max(app: &LccApp) -> f32 {
    match app.caches.grid.step.as_ref() {
        Some(step) if app.ui.view == crate::state::ViewMode::PhotoGrid => step.cut,
        _ => crate::state::THUMB_SIZE_MAX,
    }
}

/// The Photo Grid's cut-off: the smallest size from which its rows stay as they are up to the largest size, apart from
/// the last row of each group, which grows alone with the size. Above it only those rows would grow, so the keys and
/// the slider stop there. Cached from the last frame while width, strip and photos are unchanged (each layout is a
/// pass over every photo).
fn photo_cut(prev: Option<&GridStep>, shapes: &[f32], avail_w: f32, footer: f32, runs: &Arc<Vec<DateRun>>) -> f32 {
    if let Some(p) = prev
        && !p.square
        && p.avail_w == avail_w
        && p.footer == footer
        && Arc::ptr_eq(&p.runs, runs)
    {
        return p.cut;
    }
    let spans: Vec<(usize, usize)> = runs.iter().map(|r| (r.start, r.count)).collect();
    let full = |size: f32| row_geoms(&layout_with_footer(shapes, &spans, avail_w, size, false, footer), &spans);
    let top = full(crate::state::THUMB_SIZE_MAX);
    // Rows that end a group grow alone and are left out of the comparison. When every row is one
    // (a photo per group, say a library with one photo per day) nothing constrains the size: the
    // search below would then "hold" everywhere and hand back the smallest size, collapsing the
    // slider and, with `Auto` grouping, the granularity with it.
    if top.iter().all(|row| row.2 == 0) {
        return crate::state::THUMB_SIZE_MAX;
    }
    let room = (crate::state::THUMB_SIZE_MAX - crate::state::THUMB_SIZE_MIN).floor() as u32;
    crate::state::THUMB_SIZE_MAX - last_true(room, |k| full(crate::state::THUMB_SIZE_MAX - k as f32) == top) as f32
}

/// The largest `k` in `0..=n` for which `holds(k)` is true, given that it holds at 0 and, once false, stays false:
/// a bisection, so the Photo Grid's size searches take about log2(n) layouts, not n.
/// Greedy row packing doesn't strictly guarantee that a layout which changed never changes back; if it did, the search
/// could land past the nearest change, never on a size that is no change (the tests compare it with a 1 px scan).
fn last_true(n: u32, holds: impl Fn(u32) -> bool) -> u32 {
    let (mut lo, mut hi) = (0, n);
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if holds(mid) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}

/// The thumbnail size one grid key press moves to. `up` makes the grid bigger. Square Grid: the next size that
/// gives one column fewer (up) or one more (down), so every press changes the column count by one. Photo Grid: the
/// next size at which a full row changes, its photos or its height (the last row grows alone, and doesn't count).
/// `None` at a limit: 90 or 480 px, or one column.
pub(crate) fn next_thumb_size(app: &LccApp, up: bool) -> Option<f32> {
    let step = app.caches.grid.step.as_ref()?;
    let current = app.ui.thumb_size;
    let min = thumb_min(app);
    let max = thumb_max(app);
    let current = current.min(max);
    if app.ui.view == crate::state::ViewMode::SquareGrid {
        // the square layout's gap between cells is 1 px; the half pixels keep each size on its own column count
        const GAP: f32 = 1.0;
        let w = step.avail_w + GAP;
        let cols = (w / (current + GAP)).floor().max(1.0);
        let size = if up {
            if cols <= 1.0 {
                return None;
            }
            w / cols - GAP + 0.5
        } else {
            w / (cols + 1.0) - GAP - 0.5
        };
        return (min..=max).contains(&size).then_some(size);
    }
    photo_step(|size| rows_at(app, size), current, min, max, up)
}

/// The next size from `current`, 1 px at a time up (or down) to `max` (`min`), at which `rows` differs from the
/// layout at `current` (see [`row_geoms`]); `None` when it never does.
pub(crate) fn photo_step(rows: impl Fn(f32) -> Option<Vec<RowGeom>>, current: f32, min: f32, max: f32, up: bool) -> Option<f32> {
    let here = rows(current)?;
    let sign = if up { 1.0 } else { -1.0 };
    let room = (if up { max - current } else { current - min }).floor() as u32;
    // the layout stays as it is for a run of sizes; the first one past the run is the step
    let same = |k: u32| rows(current + sign * k as f32).is_some_and(|r| here == r);
    let k = last_true(room, same) + 1;
    (k <= room).then_some(current + sign * k as f32)
}

/// One row of the Photo Grid's layout: its photos (start, end) and its height (as bits, so equal rows compare
/// equal); see [`row_geoms`].
pub(crate) type RowGeom = (usize, usize, u32);

/// The rows the Photo Grid lays out at `size`, from the layout inputs of the last drawn frame (`None` before the
/// grid has drawn). For the thumbnail-size key steps and their tests.
pub(crate) fn rows_at(app: &LccApp, size: f32) -> Option<Vec<RowGeom>> {
    let step = app.caches.grid.step.as_ref()?;
    let spans: Vec<(usize, usize)> = step.runs.iter().map(|r| (r.start, r.count)).collect();
    let layout = layout_with_footer(app.caches.grid.shapes(), &spans, step.avail_w, size, false, step.footer);
    Some(row_geoms(&layout, &spans))
}

/// The rows of a Photo Grid layout as what the eye sees of them: the photos in each and its height. Where a row sits
/// is left out, since a growing row above moves every row below it. The last row of a group is the one that grows
/// with the size when it is not full, so its height is left out too (its photos still count).
pub(crate) fn row_geoms(layout: &GridLayout, groups: &[(usize, usize)]) -> Vec<RowGeom> {
    // no groups means one group of every photo
    let mut ends: std::collections::HashSet<usize> =
        groups.iter().map(|&(start, count)| start.saturating_add(count).min(layout.cells.len())).collect();
    if groups.is_empty() {
        ends.extend(layout.rows.last().map(|r| r.end));
    }
    layout
        .rows
        .iter()
        .map(|r| {
            let height = if ends.contains(&r.end) { 0 } else { (r.bottom - r.top).to_bits() };
            (r.start, r.end, height)
        })
        .collect()
}

/// [`layout`] with a `footer` strip (points) under every cell's picture: the ratings, flags and
/// labels the Compact layout shows under the thumbnails rather than over them. The pictures keep
/// their sizes; each cell grows by the footer.
pub fn layout_with_footer(aspects: &[f32], groups: &[(usize, usize)], avail_w: f32, target: f32, square: bool, footer: f32) -> GridLayout {
    layout_held(aspects, groups, avail_w, target, square, footer, None)
}

/// One justified row from `start`: where it ends and how high it is.
fn row_from(aspects: &[f32], start: usize, end: usize, avail_w: f32, gap: f32, target: f32) -> (usize, f32) {
    let mut sum = 0.0;
    let mut j = start;
    while j < end {
        sum += aspects.get(j).copied().unwrap_or(1.0).max(0.05);
        let h = (avail_w - gap * (j - start) as f32) / sum;
        j += 1;
        if h <= target {
            break;
        }
    }
    let row_h = (avail_w - gap * (j - start - 1) as f32) / sum;
    let h = if j < end || row_h <= target { row_h } else { target };
    (j, h)
}

/// The rows of a group, as (start, end, height). With `held` (index, x, fraction) in the group, a row starts so
/// that the held photo lands near x: rows after it are packed forwards as usual, rows before it backwards from it,
/// which leaves the uneven row at the start of the group.
fn group_rows(
    aspects: &[f32],
    start: usize,
    end: usize,
    avail_w: f32,
    gap: f32,
    target: f32,
    held: Option<(usize, f32, f32)>,
) -> Vec<(usize, usize, f32)> {
    let aspect = |k: usize| aspects.get(k).copied().unwrap_or(1.0).max(0.05);
    let mut break_at = start;
    if let Some((h, px, fx)) = held.filter(|(h, ..)| (start..end).contains(h)) {
        let mut best = f32::INFINITY;
        for s in (start.max(h.saturating_sub(200))..=h).rev() {
            let (j, height) = row_from(aspects, s, end, avail_w, gap, target);
            if j <= h {
                break;
            }
            let x = 4.0 + (s..h).map(|k| aspect(k) * height + gap).sum::<f32>();
            let off = (x + fx * aspect(h) * height - px).abs();
            if off < best {
                (best, break_at) = (off, s);
            }
        }
    }
    let mut rows = Vec::new();
    let mut i = start;
    // the usual rows lead up to the break if they happen to end on it
    while i < break_at {
        let (j, h) = row_from(aspects, i, end, avail_w, gap, target);
        rows.push((i, j, h));
        i = j;
    }
    if i != break_at {
        rows.clear();
        let mut e = break_at;
        while e > start {
            let mut sum = 0.0;
            let mut s = e;
            let mut full = false;
            while s > start && !full {
                s -= 1;
                sum += aspect(s);
                full = (avail_w - gap * (e - s - 1) as f32) / sum <= target;
            }
            let row_h = (avail_w - gap * (e - s - 1) as f32) / sum;
            rows.push((s, e, if full { row_h } else { target }));
            e = s;
        }
        rows.reverse();
        i = break_at;
    }
    while i < end {
        let (j, h) = row_from(aspects, i, end, avail_w, gap, target);
        rows.push((i, j, h));
        i = j;
    }
    rows
}

/// [`layout_with_footer`], holding the photo at `held` (index, layout x, fraction across it) in place sideways.
pub(crate) fn layout_held(
    aspects: &[f32],
    groups: &[(usize, usize)],
    avail_w: f32,
    target: f32,
    square: bool,
    footer: f32,
    held: Option<(usize, f32, f32)>,
) -> GridLayout {
    let footer = if footer.is_finite() { footer.max(0.0) } else { 0.0 };
    let n = aspects.len();
    let whole = [(0, n)];
    let (groups, headed) = if groups.is_empty() { (&whole[..], false) } else { (groups, true) };
    // square cells with a foot (the new look) stand 4 apart, so the greys of neighbours read as separate cells
    let gap = if square { if footer > 0.0 { 4.0 } else { 1.0 } } else { 6.0 };
    let mut out = GridLayout { cells: vec![Rect::NOTHING; n], headers: Vec::with_capacity(groups.len()), rows: Vec::new(), height: 0.0 };
    let mut y = 4.0f32;
    for &(start, count) in groups {
        let end = (start + count).min(n);
        if headed {
            out.headers.push(Rect::from_min_size(pos2(0.0, y), vec2(avail_w + 8.0, HEADER_H)));
            y += HEADER_H;
        }
        if start >= end {
            continue;
        }
        if square {
            let cols = ((avail_w + gap) / (target + gap)).floor().max(1.0);
            let cw = (avail_w - gap * (cols - 1.0)) / cols;
            // the held photo keeps its column: the group's first row starts that many cells in
            let per_row = (cols as usize).max(1);
            let skip = match held {
                Some((h, px, _)) if (start..end).contains(&h) => {
                    let want = ((px - 4.0) / (cw + gap)).floor().clamp(0.0, cols - 1.0) as usize;
                    (want + per_row - (h - start) % per_row) % per_row
                }
                _ => 0,
            };
            for i in start..end {
                let k = (i - start + skip) as f32;
                let (c, r) = (k % cols, (k / cols).floor());
                if let Some(cell) = out.cells.get_mut(i) {
                    *cell = Rect::from_min_size(pos2(4.0 + c * (cw + gap), y + r * (cw + footer + gap)), vec2(cw, cw + footer));
                }
            }
            let (mut row_start, mut r) = (start, 0);
            while row_start < end {
                let row_end = (row_start + if r == 0 { per_row - skip } else { per_row }).min(end);
                let top = y + r as f32 * (cw + footer + gap);
                out.rows.push(GridRow { top, bottom: top + cw + footer, start: row_start, end: row_end });
                row_start = row_end;
                r += 1;
            }
            let rows = ((end - start + skip) as f32 / cols).ceil();
            y += rows * (cw + footer + gap);
        } else {
            for (i, j, h) in group_rows(aspects, start, end, avail_w, gap, target, held) {
                let mut x = 4.0;
                for k in i..j {
                    let w = aspects.get(k).copied().unwrap_or(1.0).max(0.05) * h;
                    if let Some(cell) = out.cells.get_mut(k) {
                        *cell = Rect::from_min_size(pos2(x, y), vec2(w, h + footer));
                    }
                    x += w + gap;
                }
                out.rows.push(GridRow { top: y, bottom: y + h + footer, start: i, end: j });
                y += h + footer + gap;
            }
        }
        if headed {
            y += 8.0;
        }
    }
    out.height = y;
    out
}

/// The ring round a selected photo, drawn outside `photo`. The active one is 3 pt in
/// [`Tokens::ring_active`] with a 1 pt line in [`Tokens::ring_inner`] over its inner edge, against
/// the photo (so the ring reads on a white photo and on a black one). The others are a single 1.5 pt line in
/// [`Tokens::ring_selected`]; the two are told apart by weight, not by lightness alone.
pub(crate) fn selection_ring(p: &egui::Painter, t: &Tokens, photo: Rect, state: lcc_engine::SelectionState) {
    use lcc_engine::SelectionState;
    match state {
        SelectionState::Active => {
            // both on the same rect, so no seam opens between them at a fractional scale
            p.rect_stroke(photo, 0.0, Stroke::new(3.0, t.ring_active), StrokeKind::Outside);
            p.rect_stroke(photo, 0.0, Stroke::new(1.0, t.ring_inner), StrokeKind::Outside);
        }
        SelectionState::Selected => {
            p.rect_stroke(photo, 0.0, Stroke::new(1.5, t.ring_selected), StrokeKind::Outside);
        }
        SelectionState::NotSelected => {}
    }
}

/// A date header: "Wednesday, 30 September 2026 · 12 photos". Clicking it selects the group
/// (Cmd/Shift: adds to the selection).
fn group_header(app: &mut LccApp, ui: &mut egui::Ui, run: &DateRun, ids: &[PhotoId], r: Rect, pinned: bool) {
    let t = Tokens::get(ui.ctx());
    let resp = ui.interact(r, egui::Id::new(("group-header", run.start, pinned)), Sense::click());
    app.popup_shield.photo(&resp);
    crate::widgets::announce(&resp, if run.key.is_empty() { crate::i18n::tr("Unknown date").to_string() } else { run.key.clone() });
    if !pinned {
        register(ui.ctx(), format!("group:{}", if run.key.is_empty() { "unknown" } else { &run.key }), r);
    }
    let p = ui.painter();
    if pinned {
        p.rect_filled(r, 0.0, t.canvas);
        p.hline(r.x_range(), r.bottom(), Stroke::new(1.0, t.divider));
    }
    let label = match publish_section_label(&run.key) {
        Some(l) => crate::i18n::tr(l).to_string(),
        None => crate::i18n::date_group_label(&run.key, false),
    };
    let g = p.layout_no_wrap(label, t.semibold(15.0), if resp.hovered() { t.text } else { t.text_label });
    let x = r.left() + 8.0;
    let gw = g.size().x;
    p.galley(pos2(x, r.center().y - g.size().y / 2.0), g, t.text);
    let n = run.count;
    p.text(
        pos2(x + gw + 10.0, r.center().y),
        Align2::LEFT_CENTER,
        crate::i18n::tr_format!("· {n} photo{}", if n == 1 { "" } else { "s" }, n = n),
        t.font(12.5),
        t.text_dim,
    );
    if resp.clicked() {
        let group: Vec<u64> = ids.get(run.start..(run.start + run.count).min(ids.len())).unwrap_or_default().iter().map(|p| p.0).collect();
        let m = ui.input(|i| i.modifiers);
        let mode = if m.command || m.shift { "add" } else { "replace" };
        let _ = app.run("library.select", json!({"ids": group, "mode": mode}));
    }
}

/// Request a grid/filmstrip thumbnail at `priority`. A raw's thumbnail is always the app's own render of it, never
/// its embedded camera preview ([`lcc_engine::media::Session::embedded_thumb_is_final`]): a cached render shows at
/// once, and otherwise the cell fills when the render arrives. For a raw without a reduced decode that means reading
/// the whole file.
pub fn request_thumb(app: &mut LccApp, id: PhotoId, size: usize, priority: u32) {
    // A slider drag changes the photos it edits every frame (the active one, the others of a
    // multi-photo edit, and those Auto Sync carries along). Under the loupe their thumbnails follow
    // once the drag ends, so their renders (a raw decode the first time) don't compete with the
    // loupe's drafts. In a grid the thumbnails are what the user watches: they follow live, one
    // render at a time per photo (the newest settings when the last one is in).
    // Auto Sync: the other selected photos keep the picture they have while the edits go on; one render each follows
    // once they pause (a pause of SYNC_SETTLE_SECS, or the release of the slider)
    if synced_hold(app, id) && app.renderer.thumb(id).is_some() {
        return;
    }
    if drag_edits(app.session.interaction.as_ref(), id) {
        let loupe = matches!(app.ui.view, ViewMode::Detail | ViewMode::Compare | ViewMode::Reference);
        if drag_waits(loupe, app.renderer.thumb(id).is_some(), app.renderer.is_pending(Slot::Thumb(id))) {
            return;
        }
    }
    // painting on the loupe: the other photos a stroke reached (Auto Sync) keep the thumbnail they have until the
    // strokes pause, so their renders don't take the workers from the photo on screen (ported from OneSlips,
    // NOTES-1028 note 29); one without any thumbnail still gets one
    if app.paint_hold && app.session.active() != Some(id) && app.renderer.thumb(id).is_some() {
        return;
    }
    // never less than the photo has or is getting: a smaller ask (the filmstrip beside a larger view) moving the
    // job up would otherwise swap it for a smaller one, and the larger view swap it back
    retry_found_original(app, id);
    let size = app.session.catalog.photo(id).and_then(|p| app.renderer.thumb_bucket_kept(p)).map_or(size, |kept| kept.max(size));
    let bucket = lcc_engine::media::thumb_bucket(size);
    if let Some(photo) = app.session.catalog.photo(id)
        && (app.renderer.thumb_current(photo, bucket, priority) || app.renderer.thumb_covers(photo, bucket))
    {
        return;
    }
    // The camera's embedded preview is this photo's thumbnail (unedited raw): once its quick render
    // has arrived there is nothing left to ask for. Without this the grid would rebuild the render
    // job — and its cache key — on every frame, which is what the embedded-thumbnail record settles.
    if let Some(photo) = app.session.catalog.photo(id)
        && (app.renderer.thumb_quick_is_final(photo, bucket, priority) || app.renderer.thumb_quick_pending(photo, bucket, priority))
    {
        return;
    }
    // (Auto Sync asks once for each selected photo, also off screen: nothing would ask again, so its render neither
    // answers that nothing is stored nor waits for a zoom)
    let once = priority == SYNC_THUMB_PRIORITY;
    let zooming = !once && app.grid_zoom.zooming();
    if zooming && app.grid_zoom.deferred.contains(&(id, bucket)) {
        return;
    }
    let Some(mut job) = app.session.thumb_job(id, size) else { return };
    #[cfg(test)]
    {
        app.renderer.thumb_jobs_built += 1;
    }
    // A computer makes a thumbnail from a picture it already has stored (not for an unedited raw whose camera JPEG
    // is the thumbnail). The render looks for one, off this thread, and does not wait behind raw decodes.
    let embedded = app.session.catalog.photo(id).is_some_and(|p| app.session.embedded_thumb_is_final(p));
    if !embedded {
        app.session.use_stored_sources(&mut job);
    }
    if !once && job.may_use_stored() && !app.renderer.needs_original(id, job.key) {
        if let Some(photo) = app.session.catalog.photo(id) {
            app.renderer.remember_thumb(photo, bucket, job.key, false);
        }
        app.renderer.request(Slot::Thumb(id), job.stored_only(), priority);
        return;
    }
    if zooming && (!embedded || app.renderer.quick_unavailable(id, job.key)) {
        // the original would have to be read: that waits for the zoom to rest. What the cell shows stays; one with
        // nothing gets a stand-in that reads no raw, if there is one
        app.grid_zoom.deferred.insert((id, bucket));
        if app.renderer.thumb(id).is_none()
            && !app.renderer.quick_unavailable(id, job.key)
            && let Some(mut quick) = app.session.quick_thumb_job(&job)
        {
            quick.small = None;
            app.renderer.request_quick(Slot::ThumbQuick(id), quick, stand_in_priority(priority));
        }
        return;
    }
    // An edited raw's camera JPEG is only a stand-in: for a cell with no picture at all. One that
    // shows a picture already (the look before this edit) keeps it until the real render arrives.
    let shows_stand_in = app.renderer.textures.contains_key(&Slot::ThumbQuick(id))
        && app.session.catalog.photo(id).is_some_and(|p| !app.session.embedded_thumb_is_final(p));
    // (a stand-in that came back empty is not asked for again: the real render is the first picture; a synced photo
    // off screen needs no stand-in, its render is asked for at once)
    let quick = if app.renderer.has_current(Slot::Thumb(id))
        || shows_stand_in
        || priority == SYNC_THUMB_PRIORITY
        || app.renderer.quick_unavailable(id, job.key)
    {
        None
    } else {
        app.session.quick_thumb_job(&job)
    };
    // A cached render is a stand-in for whatever comes next; an embedded camera preview of an
    // unedited raw is the picture itself, so no sensor decode is scheduled behind it.
    let embedded_is_final =
        quick.is_some() && app.session.catalog.photo(id).is_some_and(|p| skips_the_real_render(app.session.embedded_thumb_is_final(p), true));
    if let Some(photo) = app.session.catalog.photo(id) {
        if embedded_is_final {
            app.renderer.remember_embedded_thumb(photo, bucket, job.key);
        } else {
            app.renderer.remember_thumb(photo, bucket, job.key, quick.is_some());
        }
    }
    match quick {
        Some(q) => {
            // (a stand-in from the thumbnail cache is the thumbnail itself: it leaves a tiny copy as a render does)
            app.renderer.tiny.asked(id, job.key, Arc::as_ptr(&job.settings) as usize);
            app.renderer.request_quick(Slot::ThumbQuick(id), q, stand_in_priority(priority));
            // (the real thumbnail behind the stand-in is background work: not while a cell on
            // screen waits for its first picture)
            if !embedded_is_final && !app.renderer.is_pending(Slot::ThumbQuick(id)) && !app.pictures_busy(app.renderer.frame()) {
                app.renderer.request(Slot::Thumb(id), job, BACKGROUND_THUMB_PRIORITY);
            }
        }
        // (the render behind a stand-in on screen is background work, as above)
        None if shows_stand_in => {
            if !app.pictures_busy(app.renderer.frame()) {
                app.renderer.request(Slot::Thumb(id), job, BACKGROUND_THUMB_PRIORITY);
            }
        }
        None => app.renderer.request(Slot::Thumb(id), job, priority),
    }
}

/// A cell that shows photo `id`'s kept thumbnail ([`lcc_engine::media::QuickSource::Kept`]) or a failure asks
/// whether its original is there (a cached answer, checked off the UI thread), and asks for its thumbnail again
/// once the original is back: a drive mounted while the app runs ([`crate::render::Renderer::retry_found_original`]).
/// Other cells ask nothing.
fn retry_found_original(app: &mut LccApp, id: PhotoId) {
    let kept = app.renderer.thumb(id).is_some_and(|t| t.quick == Some(lcc_engine::media::QuickSource::Kept));
    if !kept && app.renderer.thumb_failure(id).is_none() {
        return;
    }
    // a file of it came from another device since (peer sync): the failure was from before it
    if !kept {
        app.renderer.retry_arrived(id, app.session.media.arrival(id));
        if app.renderer.thumb_failure(id).is_none() {
            return;
        }
    }
    let Some(lcc_catalog::Source::File { path }) = app.session.catalog.photo(id).map(|p| &p.source) else { return };
    let availability = &app.session.media.availability;
    match availability.exists(path) {
        Some(false) => app.renderer.note_missing_original(id),
        Some(true) => app.renderer.retry_found_original(id, kept, availability.gone_generation()),
        None => {}
    }
}

/// A grid or filmstrip cell of `photo` with no thumbnail yet (scrolled here from far away) gets the tiny copy of the photo's look as
/// its first picture, in this frame ([`crate::tiny_tier`]); the thumbnail that follows replaces it.
pub(crate) fn show_tiny_first(app: &mut LccApp, ctx: &egui::Context, photo: &lcc_catalog::Photo) {
    if app.renderer.thumb(photo.id).is_none() {
        let tag = Arc::as_ptr(&photo.develop) as usize;
        app.renderer.tiny.show(ctx, photo.id, tag);
    }
}

/// A grid or filmstrip cell of photo `id` is on screen: while its first picture is on its way,
/// every background job waits ([`LccApp::pictures_missing`]; not for a cell whose picture failed).
pub(crate) fn note_cell(app: &mut LccApp, id: PhotoId) {
    let has = app.renderer.thumb_or_tiny(id).is_some();
    app.thumb_first.note(app.renderer.frame(), id, has, crate::now_ms());
    // (a tiny copy is a picture: only a cell with nothing at all holds background work back)
    if !has && (app.renderer.is_pending(Slot::ThumbQuick(id)) || app.renderer.is_pending(Slot::Thumb(id))) {
        app.pictures_missing(app.renderer.frame());
    }
}

/// The stand-in (embedded JPEG or cached thumbnail) of a cell on screen: the cheapest picture for
/// the whole view comes before anything bigger but the loupe's own stand-in (110), so before every
/// render ("lowest and fastest resolution first, then the next cheap one, then anything bigger").
pub const STAND_IN_ON_SCREEN: u32 = 97;

/// The priority of a cell's stand-in when the cell asks at `priority` (10: on screen).
pub(crate) fn stand_in_priority(priority: u32) -> u32 {
    if (10..STAND_IN_ON_SCREEN).contains(&priority) { STAND_IN_ON_SCREEN } else { priority.saturating_add(1) }
}

/// Thickness (points) of the grid's and the filmstrip's scroll bars.
pub const SCROLL_BAR_W: f32 = 7.5;

/// A scroll bar that can be seen and grabbed: solid, [`SCROLL_BAR_W`] wide, its handle drawn in the
/// theme's text colour (egui's default floats thin over the photos and fades out).
pub(crate) fn visible_scroll_bar(ui: &mut egui::Ui) {
    if crate::look::dense(ui).is_some() {
        // the new look: every scroll bar is the filmstrip's
        crate::look::scroll_bars(ui);
        return;
    }
    let s = &mut ui.style_mut().spacing.scroll;
    *s = egui::style::ScrollStyle::solid();
    s.bar_width = SCROLL_BAR_W;
    s.handle_min_length = 32.0;
    s.bar_inner_margin = 2.0;
    s.foreground_color = true;
    s.dormant_background_opacity = 0.25;
    s.active_background_opacity = 0.35;
    s.interact_background_opacity = 0.45;
    s.dormant_handle_opacity = 0.55;
    s.active_handle_opacity = 0.8;
    s.interact_handle_opacity = 1.0;
}

/// A count with its thousands grouped ("2,233"; a no-break space outside English).
pub(crate) fn group_digits(n: usize) -> String {
    let sep = if crate::i18n::language() == crate::i18n::Locale::En { ',' } else { '\u{a0}' };
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(sep);
        }
        out.push(c);
    }
    out
}

/// Where the view is in the shoot is told by a small date label beside the fast-scroll handle: the
/// phone's Modern layout (`modern`, `phone`). Any other grid, a computer's Modern one included, keeps
/// the "1,234 / 2,233" label by the bar.
fn date_label(modern: bool, phone: bool) -> bool {
    modern && phone
}

/// The date group (its key: `2018-03-12`, `2018-03`, `2018`, empty for no date) of the photos at
/// the top of a view scrolled to `top` (layout coordinates): the group of the first row that
/// reaches into the view (or the next one below, when only a header does). `None` for no groups or no rows.
pub(crate) fn scroll_date_key<'a>(runs: &'a [DateRun], rows: &[GridRow], top: f32) -> Option<&'a str> {
    let row = rows.get(rows.partition_point(|r| r.bottom < top)).or(rows.last())?;
    let g = runs.partition_point(|r| r.start <= row.start).checked_sub(1)?;
    runs.get(g).map(|r| r.key.as_str())
}

/// While the grid scrolls (or its bar is dragged): a label by the bar saying where the view is in
/// the shoot ("1,234 / 2,233" and the capture time of the photos there), in the theme's colours.
fn scroll_position_label(app: &LccApp, ui: &mut egui::Ui, area: Rect, viewport: Rect, total_h: f32, ids: &[PhotoId], lay: &GridLayout) {
    if !viewport.is_positive() || total_h <= viewport.height() {
        return;
    }
    let t = Tokens::get(ui.ctx());
    let moving_id = egui::Id::new("grid-scroll-moving");
    let now = ui.input(|i| i.time);
    let last_top: Option<(f32, f64)> = ui.data(|d| d.get_temp(moving_id));
    let moved = last_top.is_none_or(|(y, _)| (y - viewport.top()).abs() > 0.5);
    let since = if moved { now } else { last_top.map_or(now, |(_, at)| at) };
    ui.data_mut(|d| d.insert_temp(moving_id, (viewport.top(), since)));
    let dragging = ui.input(|i| i.pointer.primary_down())
        && ui.input(|i| i.pointer.press_origin()).is_some_and(|p| p.x > area.right() - 16.0 && area.contains(p));
    if last_top.is_none() || (now - since > 0.9 && !dragging) {
        return;
    }
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    let Some(row) = rows_between(&lay.rows, viewport.center().y, viewport.bottom()).first() else { return };
    let Some(id) = ids.get(row.start) else { return };
    let mut text = format!("{} / {}", group_digits(row.start.saturating_add(1)), group_digits(ids.len()));
    if let Some(date) = app.session.catalog.photo(*id).and_then(|p| p.captured.clone()) {
        text.push_str(" · ");
        text.push_str(&crate::i18n::display_time(&date));
    }
    let frac = (viewport.top() / (total_h - viewport.height()).max(1.0)).clamp(0.0, 1.0);
    let y = area.top() + 18.0 + frac * (area.height() - 36.0).max(0.0);
    let g = ui.painter().layout_no_wrap(text, t.semibold(12.0), t.text);
    let r = Rect::from_min_size(pos2(area.right() - 22.0 - g.size().x - 16.0, y - (g.size().y + 8.0) / 2.0), g.size() + vec2(16.0, 8.0));
    let p = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("grid-scroll-label")));
    p.rect(r, 6.0, t.chrome, Stroke::new(1.0, t.divider), StrokeKind::Inside);
    p.galley(r.min + vec2(8.0, 4.0), g, t.text);
    register(ui.ctx(), "grid:scrollPosition", r);
}

/// The `library.select` mode of a click on a photo cell, as in Lightroom Classic: Shift = range, ⌘/Ctrl = toggle; a
/// plain click on the picture of a selected photo makes it the active one and keeps the selection, a plain click on
/// the frame around the picture selects that photo alone.
pub(crate) fn click_mode(m: egui::Modifiers, on_picture: bool) -> &'static str {
    if m.shift {
        "range"
    } else if m.command {
        "toggle"
    } else if on_picture {
        "click"
    } else {
        "replace"
    }
}

/// Whether the running interaction (a slider drag, a turning dial) edits photo `id`: the active
/// photo, the others of a multi-photo edit, or one Auto Sync moves along with it.
pub(crate) fn drag_edits(interaction: Option<&lcc_engine::Interaction>, id: PhotoId) -> bool {
    interaction.is_some_and(|i| i.photo == id || i.others.iter().chain(&i.along).any(|(x, _)| *x == id))
}

/// How long (s) the edits Auto Sync carries to the other selected photos must pause (outside a slider drag, which
/// holds until it ends) before their thumbnails render with the final settings.
pub const SYNC_SETTLE_SECS: f64 = 0.4;

/// Whether photo `id` is one Auto Sync is changing right now, for the photo on screen: another selected photo
/// while a synced edit goes on ([`crate::LccApp::sync_hold`]). Its picture keeps what it shows until the edits pause.
pub(crate) fn synced_hold(app: &LccApp, id: PhotoId) -> bool {
    // (an edit the frame has not seen yet holds too: a command that runs after the frame's own check would otherwise
    // let this frame's cells ask for the photo's thumbnail at once)
    // (the first edit of a burst holds nothing: see [`crate::LccApp::sync_last_edit`])
    (app.sync_hold || (app.session.synced_edits != app.sync_edits_seen && app.last_time - app.sync_last_edit < SYNC_SETTLE_SECS))
        && app.session.auto_sync
        && app.session.active() != Some(id)
        && app.session.selection.contains(id)
}

/// During a slider drag, whether a photo it edits skips asking for a new thumbnail this frame:
/// under the loupe (`loupe`) while it has one, anywhere while one is being rendered (`pending`);
/// in a grid it follows the drag.
pub(crate) fn drag_waits(loupe: bool, has_thumb: bool, pending: bool) -> bool {
    (loupe && has_thumb) || pending
}

/// Whether a photo's grid thumbnail is already the picture it should show, so the render of the raw
/// behind it is skipped. `embedded_is_final` is the engine's answer
/// ([`lcc_engine::media::Session::embedded_thumb_is_final`]: the photo is an unedited raw
/// whose camera JPEG the viewer is showing) and `from_embedded` says the stand-in actually came from
/// the embedded preview rather than a cached render of the file.
///
/// Skipping matters where the file is expensive to read: decoding a 56 MB Fuji RAF to draw a 512 px
/// thumbnail — which the 4 416 × 2 944 embedded JPEG already covers — cost 45 s a photo over a
/// 1.2 MB/s share, and the queue it built delayed the render the user was waiting for.
pub(crate) fn skips_the_real_render(embedded_is_final: bool, from_embedded: bool) -> bool {
    embedded_is_final && from_embedded
}

/// Rendered thumbnails replacing embedded previews: after everything on screen.
pub const BACKGROUND_THUMB_PRIORITY: u32 = 3;

/// The priority of the thumbnails of the selected photos Auto Sync changed, once its edits settle: after the cells on
/// screen (10), before the rows drawn ahead (5) and every other background job.
pub const SYNC_THUMB_PRIORITY: u32 = 8;
/// How many of the synced photos' thumbnails are asked for in one frame (a selection of hundreds is not built in one).
pub const SYNC_THUMBS_PER_FRAME: usize = 24;

#[allow(clippy::too_many_arguments)]
/// Quiet loading cue on a thumbnail placeholder (an unreadable one shows "!" instead): three small static dots in
/// the icon color (3:1 on every theme's placeholder; nothing for Reduce motion to stop). Omitted on tiles too small:
/// `tile` (placeholder cell) under 32 pt either way, or `rect` (placeholder) without room for the dots. Registered
/// as `{prefix}{id}` (grid `badge:loading:{id}`, filmstrip `film:badge:loading:{id}`).
pub(crate) fn paint_loading_cue(p: &egui::Painter, t: &Tokens, tile: Rect, rect: Rect, prefix: &str, id: u64) {
    const RADIUS: f32 = 1.75;
    const GAP: f32 = 7.0;
    const CUE_W: f32 = 2.0 * (GAP + RADIUS);
    const CUE_H: f32 = 2.0 * RADIUS;
    if tile.width().min(tile.height()) < 32.0 || rect.width() < CUE_W || rect.height() < CUE_H {
        return;
    }
    let middle = rect.center();
    for dx in [-GAP, 0.0, GAP] {
        p.circle_filled(middle + vec2(dx, 0.0), RADIUS, t.icon);
    }
    register(p.ctx(), format!("{prefix}{id}"), Rect::from_center_size(middle, vec2(CUE_W, CUE_H)));
}

fn cell(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId, r: Rect, square: bool, onscreen: bool, ppp: f32, index: usize) {
    let Some(photo) = app.session.catalog.photo(id).cloned() else { return };
    let resp = ui.interact(r, egui::Id::new(("cell", id.0)), Sense::click_and_drag());
    if resp.hovered() {
        // the Secondary Display's Live loupe follows the pointer
        app.ui.hovered_photo = Some(id.0);
    }
    register(ui.ctx(), format!("thumb:{}", id.0), r);
    let state = app.session.selection.state_of(id);
    let selected = state != lcc_engine::SelectionState::NotSelected;
    // screen readers: the file, then rating / flag / label
    let mut spoken = photo.file_name.clone();
    if photo.rating > 0 {
        spoken.push_str(&crate::i18n::tr_format!(", {} star{}", photo.rating, if photo.rating == 1 { "" } else { "s" }));
    }
    match photo.flag {
        lcc_catalog::Flag::Pick => spoken.push_str(crate::i18n::tr(", picked")),
        lcc_catalog::Flag::Reject => spoken.push_str(crate::i18n::tr(", rejected")),
        lcc_catalog::Flag::None => {}
    }
    if let Some(l) = photo.label {
        spoken.push_str(&crate::i18n::tr_format!(", {} label", crate::i18n::color_label(&app.session.catalog, l)));
    }
    spoken.push_str(&crate::video_ui::spoken_suffix(&photo));
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, selected, &spoken));
    let under = app.compact();
    let img_rect = if under {
        super::grid_look::cell_look(app, ui, &photo, &resp, CellGeo { r, square, onscreen, ppp, index }, state)
    } else {
        cell_classic(app, ui, &photo, &resp, CellGeo { r, square, onscreen, ppp, index }, state)
    };
    // interaction
    // painting: a click or a drag sprays the painter's value instead of selecting
    if crate::libtools::paint_cell(app, ui, &resp, id) {
        return;
    }
    app.popup_shield.photo(&resp);
    if resp.clicked() {
        let m = ui.input(|i| i.modifiers);
        // on the picture: this photo becomes the active one and a selection stays; on the frame: this photo alone
        let on_picture = resp.interact_pointer_pos().is_none_or(|at| img_rect.contains(at));
        let _ = app.run("library.select", json!({"ids": [id.0], "mode": click_mode(m, on_picture || app.session.selection.active == Some(id))}));
    }
    if resp.double_clicked() {
        open_photo(app, id);
    }
    // drag the selection (this photo joins it, or replaces it when it wasn't selected)
    if resp.drag_started() {
        if !app.session.selection.contains(id) {
            let _ = app.run("library.select", json!({"ids": [id.0]}));
        }
        app.ui.dragging_photos = Some(app.session.selection.ids.iter().map(|p| p.0).collect());
    } else if let Some(dragged) = app.ui.dragging_photos.clone() {
        reorder_drop(app, ui, id, r, &dragged);
    }
    crate::widgets::context_menu(&resp, |ui| context_menu(app, ui, id));
}

/// The Import tab: what each frame was shot at, in a strip over the photo's top edge (the cull of a
/// card reads shutter, aperture, ISO and focal length at a glance).
pub(crate) fn import_strip(app: &LccApp, ui: &egui::Ui, photo: &lcc_catalog::Photo, img_rect: Rect, square: bool) {
    let t = Tokens::get(ui.ctx());
    let p = ui.painter();
    let id = photo.id;
    if crate::import_tab::showing(app)
        && !(square && app.ui.show_filenames && app.ui.grid_info == "exposure")
        && let Some(line) = exposure_line(&photo.meta)
    {
        let strip = Rect::from_min_max(img_rect.left_top(), pos2(img_rect.right(), (img_rect.top() + 17.0).min(img_rect.bottom())));
        if strip.width() >= 60.0 {
            p.rect_filled(strip, 0.0, Color32::from_black_alpha(140));
            let g = crate::widgets::one_line(p, &line, t.font(10.5), Color32::from_gray(225), strip.width() - 10.0);
            p.galley(pos2(strip.left() + 5.0, strip.center().y - g.size().y / 2.0), g, Color32::from_gray(225));
            register(ui.ctx(), format!("cellInfo:{}", id.0), strip);
        }
    }
}

/// What sits on a cell's picture, drawn the same in every layout.
#[derive(Clone, Copy)]
pub(crate) struct Overlays {
    /// Draw the virtual copy's tag on the picture (the new look puts it in the cell's header).
    pub copy_tag: bool,
    /// Points from the picture's bottom edge to the "Preview" pill's bottom.
    pub lift: f32,
}

/// The virtual-copy tag and the "Preview" pill on a cell's picture.
pub(crate) fn photo_overlays(ui: &egui::Ui, photo: &lcc_catalog::Photo, img_rect: Rect, square: bool, o: Overlays) {
    let t = Tokens::get(ui.ctx());
    let p = ui.painter();
    let id = photo.id;
    if let Some(name) = photo.virtual_copy_name().filter(|_| o.copy_tag) {
        // virtual copy: a folded-corner tag at the top right
        let g = p.layout_no_wrap(name.to_string(), t.semibold(10.5), Color32::WHITE);
        let tr = if square { img_rect.right_top() + vec2(-6.0, 6.0) } else { img_rect.right_top() + vec2(-5.0, 5.0) };
        let br = Rect::from_min_max(pos2(tr.x - g.size().x - 26.0, tr.y), pos2(tr.x, tr.y + 20.0));
        p.rect_filled(br, 10.0, Color32::from_black_alpha(165));
        let c = pos2(br.left() + 13.0, br.center().y);
        let s = 5.0;
        p.add(egui::Shape::convex_polygon(
            vec![c + vec2(-s, -s), c + vec2(s * 0.3, -s), c + vec2(s, -s * 0.3), c + vec2(s, s), c + vec2(-s, s)],
            Color32::TRANSPARENT,
            Stroke::new(1.2, Color32::WHITE),
        ));
        p.line_segment([c + vec2(s * 0.3, -s), c + vec2(s * 0.3, -s * 0.3)], Stroke::new(1.2, Color32::WHITE));
        p.line_segment([c + vec2(s * 0.3, -s * 0.3), c + vec2(s, -s * 0.3)], Stroke::new(1.2, Color32::WHITE));
        p.galley(pos2(br.left() + 22.0, br.center().y - g.size().y / 2.0), g, Color32::WHITE);
    }
    if let Some(why) = &photo.preview_only {
        // a raw shown from its embedded JPEG: a small amber "Preview" pill at the image's bottom
        // left, above the badge bar (always shown: it changes what editing does)
        let g = p.layout_no_wrap(crate::i18n::tr("Preview").into(), t.semibold(9.5), Color32::WHITE);
        let at = pos2(img_rect.left() + 6.0, img_rect.bottom() - o.lift - 16.0);
        let br = Rect::from_min_size(at, vec2(g.size().x + 24.0, 16.0));
        p.rect_filled(br, 8.0, Color32::from_black_alpha(170));
        paint(p, Rect::from_center_size(pos2(br.left() + 9.0, br.center().y), vec2(12.0, 12.0)), Icon::Info, t.caution);
        p.galley(pos2(br.left() + 17.0, br.center().y - g.size().y / 2.0), g, Color32::WHITE);
        register(ui.ctx(), format!("badge:previewOnly:{}", id.0), br);
        ui.interact(br, egui::Id::new(("preview-only-badge", id.0)), Sense::hover())
            .on_hover_text(crate::i18n::tr_format!("Preview only: {}", crate::widgets::preview_only_explanation(why)));
    }
}

/// Where a cell is and how it is drawn.
#[derive(Clone, Copy)]
pub(crate) struct CellGeo {
    pub r: Rect,
    pub square: bool,
    pub onscreen: bool,
    pub ppp: f32,
    pub index: usize,
}

/// Classic's cell: marks over the picture's bottom edge. Returns the picture's rectangle.
fn cell_classic(
    app: &mut LccApp,
    ui: &mut egui::Ui,
    photo: &lcc_catalog::Photo,
    resp: &egui::Response,
    geo: CellGeo,
    state: lcc_engine::SelectionState,
) -> Rect {
    let CellGeo { r, square, onscreen, ppp, index } = geo;
    let id = photo.id;
    let t = Tokens::get(ui.ctx());
    let selected = state != lcc_engine::SelectionState::NotSelected;
    let p = ui.painter();
    let img_rect = if square {
        let base = if selected { t.cell_selected } else { t.cell };
        p.rect_filled(r, 0.0, crate::theme::label_background(base, photo.label, selected));
        super::cells::image_rect(app, r)
    } else {
        r
    };
    // thumbnail
    let size = thumb_px(img_rect.width().max(img_rect.height()) * app.thumb_scale, ppp);
    app.sync_thumb_px = size;
    // (a cell off screen, in the rows drawn ahead, waits while Auto Sync changes its photo: it renders when it scrolls
    // into view, or once the edits pause)
    if onscreen || !synced_hold(app, id) {
        request_thumb(app, id, size, if onscreen { 10 } else { 5 });
    }
    show_tiny_first(app, ui.ctx(), photo);
    if onscreen {
        note_cell(app, id);
    }
    if let Some(tex) = app.renderer.thumb_or_tiny(id) {
        let [tw, th] = tex.size;
        // Preserve the decoded preview's ratio when it differs from the catalog dimensions.
        let fit = super::detail::fit_texture_rect(img_rect, [tw, th]);
        p.image(tex.id(), fit, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        selection_ring(p, &t, fit, state);
    } else {
        let ph = img_rect.shrink(if square { 20.0 } else { 0.0 });
        p.rect_filled(ph, 0.0, t.skeleton);
        // not drawn yet (or unreadable): the selection is still visible
        selection_ring(p, &t, ph, state);
        if app.renderer.thumb_failure(id).is_some() {
            // unreadable / missing file
            p.text(ph.center(), Align2::CENTER_CENTER, "!", t.semibold(18.0), t.text);
        } else {
            paint_loading_cue(p, &t, img_rect, ph, "badge:loading:", id.0);
        }
    }
    crate::video_ui::grid_badge(ui, img_rect, photo);
    // the original is missing: a badge saying so, and where the photo was last seen
    crate::auto_locate::badge(app, ui, id, img_rect);
    // labels and badges
    if square && app.ui.lib.cell_style == crate::libtools::CellStyle::Expanded {
        super::cells::expanded_header(app, ui, photo, r, index);
    } else if square && app.ui.show_filenames {
        let m = &photo.meta;
        let name = match app.ui.grid_info.as_str() {
            "exposure" => exposure_line(m).unwrap_or_default(),
            "date" => photo.captured.as_deref().map(crate::i18n::display_time).unwrap_or_else(|| crate::i18n::tr("No date").into()),
            _ => photo.file_name.rsplit_once('.').map(|(n, _)| n.to_string()).unwrap_or(photo.file_name.clone()),
        };
        p.text(pos2(r.left() + 8.0, r.top() + 12.0), Align2::LEFT_CENTER, name, t.font(10.5), t.text_dim);
        let fmt = photo.format.clone();
        let g = p.layout_no_wrap(fmt, t.semibold(9.0), t.text_label);
        let br = Rect::from_min_size(pos2(r.right() - g.size().x - 14.0, r.top() + 5.0), g.size() + vec2(8.0, 3.0));
        p.rect_filled(br, 2.0, Color32::from_gray(26));
        p.galley(br.min + vec2(4.0, 1.5), g, t.text_label);
    }
    import_strip(app, ui, photo, img_rect, square);
    let expanded = square && app.ui.lib.cell_style == crate::libtools::CellStyle::Expanded;
    let show_badges = expanded
        || match app.ui.settings.grid_badges {
            crate::state::GridBadges::Auto => resp.hovered() || selected || photo.rating > 0 || photo.flag != Flag::None || photo.label.is_some(),
            crate::state::GridBadges::Always => true,
            crate::state::GridBadges::Never => false,
        };
    let badge_bar = Rect::from_min_max(pos2(img_rect.left(), img_rect.bottom() - 24.0), img_rect.right_bottom());
    if !square && photo.label.is_some() {
        // Justified photos fill the whole cell, so the label shows as a translucent tinted footer
        // over the photo's bottom edge (opaque, it would hide 24 px of every labelled photo).
        p.rect_filled(badge_bar, 0.0, crate::theme::label_background(t.cell, photo.label, selected).gamma_multiply(0.7));
    }
    if show_badges {
        let bar = badge_bar;
        if (resp.hovered() || selected) && (square || photo.label.is_none()) {
            p.rect_filled(bar, 0.0, Color32::from_black_alpha(120));
        }
        let mut x = bar.left() + 6.0;
        x += crate::rating::paint_rating(p, pos2(x, bar.center().y), photo.rating, crate::rating::RatingSize::Medium, t.star) + 4.0;
        match photo.flag {
            Flag::Pick => paint(p, Rect::from_min_size(pos2(x, bar.center().y - 7.0), vec2(14.0, 14.0)), Icon::FlagPickFilled, t.pick),
            Flag::Reject => paint(p, Rect::from_min_size(pos2(x, bar.center().y - 7.0), vec2(14.0, 14.0)), Icon::FlagReject, t.reject),
            Flag::None => {}
        }
        let mut right = bar.right();
        if photo.is_edited() {
            paint(p, Rect::from_min_size(pos2(right - 20.0, bar.center().y - 7.0), vec2(14.0, 14.0)), Icon::Sliders, t.text_label);
            right -= 20.0;
        }
        if let Some(l) = photo.label {
            p.circle(pos2(right - 12.0, bar.center().y), 5.0, label_color(l), Stroke::new(1.0, Color32::from_black_alpha(120)));
        }
    }
    photo_overlays(ui, photo, img_rect, square, Overlays { copy_tag: true, lift: 30.0 });
    // the device-sync pill: bottom right, above the badge bar, with the other badges
    #[cfg(not(target_arch = "wasm32"))]
    if show_badges && let Some(pill) = app.session.sync_pill(id) {
        let size = super::sync_pill::size(ui, &pill);
        let at = pos2(img_rect.right() - 6.0 - size.x, img_rect.bottom() - 30.0 - size.y);
        if img_rect.contains_rect(egui::Rect::from_min_size(at, size)) {
            super::sync_pill::paint(ui, at, &pill, &format!("badge:sync:{}", id.0));
        }
    }
    if photo.flag == Flag::Reject {
        p.rect_filled(img_rect, 0.0, Color32::from_black_alpha(110));
    }
    img_rect
}

/// Height (points) of the strip under each thumbnail that holds its rating, flag and label in the
/// Compact layout.
pub const BADGE_STRIP: f32 = 16.0;

/// Inset (points) of a picked or rejected cell's glow from the cell's sides and bottom edge, so a
/// run of marked cells reads as separate cells rather than one border between rows.
pub const FLAG_GLOW_INSET: f32 = 3.0;

/// A Compact thumbnail cell's background (grid and filmstrip): one set of levels, as in
/// Lightroom: unselected (a pick a touch lighter, a reject darker) < hovered < selected < the
/// active photo, each step plainly visible in every theme, so a selection of picks still reads as
/// selected. `base` is the unselected cell's colour. The levels step towards the theme's text
/// colour, so a light theme darkens where a dark one brightens.
pub fn cell_fill(t: &Tokens, state: lcc_engine::SelectionState, flag: Flag, hovered: bool, base: Color32) -> Color32 {
    use lcc_engine::SelectionState;
    let selected = t.cell.lerp_to_gamma(t.text, 0.24);
    match state {
        SelectionState::Active => t.cell.lerp_to_gamma(t.text, 0.38),
        SelectionState::Selected => selected,
        SelectionState::NotSelected if hovered => base.lerp_to_gamma(selected, 0.4),
        SelectionState::NotSelected => flag_tint(base, flag),
    }
}

/// A cell's background with its flag in it: a pick slightly lighter, a reject darker, both well
/// short of the selection's level ([`cell_fill`]).
pub fn flag_tint(base: Color32, flag: Flag) -> Color32 {
    match flag {
        Flag::Pick => base.lerp_to_gamma(Color32::WHITE, 0.05),
        Flag::Reject => base.lerp_to_gamma(Color32::BLACK, 0.35),
        Flag::None => base,
    }
}

/// Where a flag's glow sits in `cell`: inset from its sides and bottom edge, rising about a third
/// of the cell (12–56 points). `None` for a cell too small to hold one.
pub fn flag_glow_rect(cell: Rect) -> Option<Rect> {
    let inner = cell.shrink2(vec2(FLAG_GLOW_INSET, 0.0));
    let bottom = cell.bottom() - FLAG_GLOW_INSET;
    let h = (cell.height() * 0.33).clamp(12.0, 56.0).min(bottom - cell.top());
    (inner.width() > 0.0 && h > 0.0).then(|| Rect::from_min_max(pos2(inner.left(), bottom - h), pos2(inner.right(), bottom)))
}

/// The flag's mark in a Compact `cell`: a glow rising from just inside the bottom edge and fading
/// out upwards, white for a pick and red for a reject, none for an unflagged photo. Drawn before
/// the thumbnail, so it sits behind it, soft enough that the white pick flag over it stays
/// readable.
pub fn flag_glow(p: &egui::Painter, t: &Tokens, cell: Rect, flag: Flag) {
    let (colour, alpha) = match flag {
        Flag::Pick => (Color32::WHITE, 0.42),
        Flag::Reject => (t.reject, 0.6),
        Flag::None => return,
    };
    let Some(g) = flag_glow_rect(cell) else { return };
    let mut mesh = egui::Mesh::default();
    // a fade in two steps (bright at the edge, quickly softer, then gone), so it reads as a glow
    // from the bottom rather than a band
    let mid_y = g.bottom() - g.height() * 0.35;
    let rows = [(g.top(), Color32::TRANSPARENT), (mid_y, colour.gamma_multiply(alpha * 0.35)), (g.bottom(), colour.gamma_multiply(alpha))];
    for (y, c) in rows {
        mesh.colored_vertex(pos2(g.left(), y), c);
        mesh.colored_vertex(pos2(g.right(), y), c);
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 3, 2);
    mesh.add_triangle(2, 3, 4);
    mesh.add_triangle(3, 5, 4);
    p.add(egui::Shape::mesh(mesh));
}

/// The flag a Compact cell's strip shows (OneSlips LR-FLAGS cff75fcf5): one flag shape, solid for a pick, solid with a
/// bold cross for a reject, so the two differ in shape as well as colour; none for an unflagged photo.
pub fn flag_mark_icon(flag: Flag) -> Option<Icon> {
    match flag {
        Flag::Pick => Some(Icon::FlagMarkPick),
        Flag::Reject => Some(Icon::FlagMarkReject),
        Flag::None => None,
    }
}

/// The colour of a reject's mark in the Compact strip: the theme's reject red, lightened so it
/// stands out from the red glow ([`flag_glow`]) the strip sits in.
pub fn reject_mark_colour(t: &Tokens) -> Color32 {
    t.reject.lerp_to_gamma(Color32::WHITE, 0.55)
}

/// `icon` in `colour` with a one-point dark outline round it, so it reads on a background of a
/// similar hue.
fn paint_outlined(p: &egui::Painter, rect: Rect, icon: Icon, colour: Color32) {
    let outline = Color32::from_black_alpha(210);
    for (dx, dy) in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0), (-0.7, -0.7), (0.7, -0.7), (-0.7, 0.7), (0.7, 0.7)] {
        paint(p, rect.translate(vec2(dx, dy)), icon, outline);
    }
    paint(p, rect, icon, colour);
}

/// A photo's culling marks along `bar` (the strip under a Compact thumbnail): its flag and stars
/// from the left, its colour label and edited mark from the right, sized to the bar's height so
/// they read at a glance. `on_photo`: drawn over the picture (white marks) rather than on the panel.
pub fn paint_badges(p: &egui::Painter, t: &Tokens, bar: Rect, photo: &lcc_catalog::Photo, on_photo: bool, reference: bool, gps: bool) {
    let h = bar.height().clamp(10.0, 40.0);
    let y = bar.center().y;
    let star = (h * 0.62).round().max(8.0);
    let flag = (h * 0.8).round().max(10.0);
    // the pick flag is white over a picture whatever the theme (the theme's colour is for panels)
    let pick = if on_photo { Color32::WHITE } else { t.pick };
    let mut x = bar.left() + 2.0;
    if let Some(icon) = flag_mark_icon(photo.flag) {
        let at = Rect::from_min_size(pos2(x, y - flag / 2.0), vec2(flag, flag));
        if photo.flag == Flag::Reject {
            // the reject's strip glows red (`flag_glow`), so its red mark sat red on red: a lighter red
            // with a dark outline reads on it (and over a picture)
            paint_outlined(p, at, icon, reject_mark_colour(t));
        } else {
            paint(p, at, icon, pick);
        }
    }
    if photo.flag != Flag::None {
        x += flag + 4.0;
    }
    let room = (bar.right() - x - h * 1.6).max(0.0);
    // every star where they fit; else one star and the number
    if photo.rating > 0 && f32::from(photo.rating) * (star + 1.0) <= room {
        for i in 0..photo.rating {
            paint(p, Rect::from_min_size(pos2(x + f32::from(i) * (star + 1.0), y - star / 2.0), vec2(star, star)), Icon::StarFilled, t.star);
        }
    } else if photo.rating > 0 {
        paint(p, Rect::from_min_size(pos2(x, y - star / 2.0), vec2(star, star)), Icon::StarFilled, t.star);
        p.text(pos2(x + star + 2.0, y), Align2::LEFT_CENTER, photo.rating.to_string(), t.semibold(h * 0.46), t.star);
    }
    let mut right = bar.right() - 2.0;
    if let Some(l) = photo.label {
        let rad = (h * 0.22).max(4.0);
        p.circle(pos2(right - rad, y), rad, label_color(l), Stroke::new(1.0, Color32::from_black_alpha(120)));
        right -= rad * 2.0 + 5.0;
    }
    if photo.is_edited() {
        let s = (h * 0.5).round();
        let colour = if on_photo { Color32::from_gray(220) } else { t.text_label };
        paint(p, Rect::from_min_size(pos2(right - s, y - s / 2.0), vec2(s, s)), Icon::Sliders, colour);
        right -= s + 4.0;
    }
    if photo.exported.is_some() {
        let s = (h * 0.5).round();
        let colour = if on_photo { Color32::from_gray(220) } else { t.text_label };
        paint(p, Rect::from_min_size(pos2(right - s, y - s / 2.0), vec2(s, s)), Icon::Share, colour);
        right -= s + 4.0;
    }
    // a Vignetting Calibration reference in use
    if reference {
        let s = (h * 0.5).round();
        let colour = if on_photo { Color32::from_gray(220) } else { t.text_label };
        paint(p, Rect::from_min_size(pos2(right - s, y - s / 2.0), vec2(s, s)), Icon::Radial, colour);
        right -= s + 4.0;
    }
    // the photo has a GPS position (the filmstrip's marks; grid cells show it with their badges on the photo)
    if gps {
        let s = (h * 0.55).round();
        let colour = if on_photo { Color32::from_gray(220) } else { t.text_label };
        paint(p, Rect::from_min_size(pos2(right - s, y - s / 2.0), vec2(s, s)), Icon::MapPin, colour);
    }
}

/// A double-click on a grid photo: select it and show it in the loupe, or in Develop when the
/// user chose that in Preferences → Interface (issue #144).
pub fn open_photo(app: &mut LccApp, id: PhotoId) {
    let _ = app.run("library.select", json!({"ids": [id.0]}));
    let cmd = if app.ui.settings.double_click_develop { "module.develop" } else { "view.detail" };
    let _ = app.run(cmd, json!({}));
}

/// What the library shows whose photos can be put in Custom Order: a regular album, or a folder
/// of the Folders panel shown on its own (see [`lcc_engine::CustomOrderSource`]).
pub fn custom_order_source(app: &LccApp) -> Option<lcc_engine::CustomOrderSource> {
    app.session.custom_order_source()
}

/// Photos dragged over a thumbnail of a regular album, or of a folder shown on its own: a line on
/// the side they would land (before this photo, or after it), and on release they move there in
/// Custom Order (switching the sort to it, as Lightroom Classic does).
pub(crate) fn reorder_drop(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId, r: Rect, dragged: &[u64]) {
    let Some(source) = custom_order_source(app).filter(|_| !dragged.contains(&id.0)) else { return };
    let (pos, released) = ui.input(|i| (i.pointer.latest_pos(), i.pointer.any_released()));
    let Some(pos) = pos.filter(|p| r.contains(*p) && ui.clip_rect().contains(*p)) else { return };
    let t = Tokens::get(ui.ctx());
    let left = pos.x < r.center().x;
    let x = if left { r.left() + 1.5 } else { r.right() - 1.5 };
    let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("reorder-drop"))).with_clip_rect(ui.clip_rect());
    painter.line_segment([egui::pos2(x, r.top()), egui::pos2(x, r.bottom())], Stroke::new(3.0, t.accent));
    if !released {
        return;
    }
    let before = if left {
        Some(id)
    } else {
        let vis = app.session.visible_cloned();
        vis.iter().position(|v| *v == id).and_then(|i| vis.get(i + 1).copied())
    };
    app.ui.dragging_photos = None;
    // an album's photos are moved with album.orderPhotos, a folder's own with folder.orderPhotos
    let (cmd, params) = match &source {
        lcc_engine::CustomOrderSource::Album(a) => ("album.orderPhotos", json!({"album": a.0, "ids": dragged, "before": before.map(|b| b.0)})),
        lcc_engine::CustomOrderSource::Folder(path) => ("folder.orderPhotos", json!({"folder": path, "ids": dragged, "before": before.map(|b| b.0)})),
    };
    if let Err(e) = app.run(cmd, params) {
        app.toast_error(ui.ctx(), e);
    }
}

/// The header of a Local folder view: the path as a breadcrumb (each part opens that folder),
/// Include subfolders.
fn folder_header(app: &mut LccApp, ui: &mut egui::Ui, b: &lcc_engine::Browse, cnt: &str) -> Rect {
    let t = Tokens::get(ui.ctx());
    // The path/count and actions need independent rows. The frame reserves the actual height,
    // including any wrapped actions, so the grid below never paints under the header.
    let header = egui::Frame::NONE.fill(t.canvas).inner_margin(egui::Margin::symmetric(16, 6)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let count_w =
                ui.painter().layout_no_wrap(cnt.to_owned(), t.font(12.5), t.text_dim).size().x.ceil().min((ui.available_width() * 0.45).floor());
            let path_w = (ui.available_width() - count_w - 8.0).max(0.0).floor();
            ui.allocate_ui_with_layout(vec2(path_w, 24.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                folder_breadcrumbs(app, ui, &b.path);
            });
            let count = ui.add_sized(vec2(count_w, 24.0), egui::Label::new(egui::RichText::new(cnt).size(12.5).color(t.text_dim)).truncate());
            register(ui.ctx(), "grid:count", count.rect);
            count.on_hover_text(cnt);
        });
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
            let mut sub = b.subfolders;
            let c = ui.checkbox(&mut sub, crate::i18n::tr("Include subfolders"));
            register(ui.ctx(), "check:includeSubfolders", c.rect);
            if c.changed() {
                let _ = app.run("library.browse", json!({"path": b.path, "subfolders": sub}));
            }
        });
    });
    register(ui.ctx(), "grid:folderHeader", header.response.rect);
    header.response.rect
}

/// The folders a breadcrumb shows for `path`: each name with the path that opens it, spelled as
/// in `path` (its separators, a leading `/` or a UNC `\\server\share`; issue #538). A bare drive
/// (`C:`) gets its separator back: on its own it means the current folder on that drive.
pub(crate) fn crumbs(path: &str) -> Vec<(&str, String)> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, c) in path.char_indices().chain(std::iter::once((path.len(), '/'))) {
        if c != '/' && c != '\\' {
            continue;
        }
        if let Some(part) = path.get(start..i).filter(|p| !p.is_empty()) {
            let mut to = path.get(..i).unwrap_or(path).to_string();
            if out.is_empty() && part.ends_with(':') && to == part {
                to.push(if path.contains('\\') { '\\' } else { '/' });
            }
            out.push((part, to));
        }
        start = i + c.len_utf8();
    }
    out
}

fn folder_breadcrumbs(app: &mut LccApp, ui: &mut egui::Ui, path: &str) {
    let t = Tokens::get(ui.ctx());
    ui.spacing_mut().item_spacing.x = 4.0;
    let crumbs = crumbs(path);
    let parts: Vec<&str> = crumbs.iter().map(|(name, _)| *name).collect();
    // With all sidebars open even four ellipses and their separators can exceed the row.
    // Prefer the current folder, showing more ancestors as space permits.
    let visible = ((ui.available_width() / 80.0) as usize).clamp(1, 4);
    let skip = parts.len().saturating_sub(visible);
    let separator = |ui: &mut egui::Ui| {
        let (r, _) = ui.allocate_exact_size(vec2(16.0, 24.0), Sense::hover());
        paint(ui.painter(), Rect::from_center_size(r.center(), vec2(16.0, 16.0)), Icon::ChevronRight, t.text_dim);
    };
    if skip > 0 {
        // the folders "…" stands for: a click lists them, each one opens
        let dots = ui.add(egui::Label::new(egui::RichText::new("…").size(13.0).color(t.text_dim)).sense(Sense::click()));
        register(ui.ctx(), "crumb:more", dots.rect);
        if dots.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let dots = dots.on_hover_text(path);
        egui::Popup::menu(&dots).show(|ui| {
            for (i, (name, to)) in crumbs.iter().enumerate().take(skip) {
                let item = ui.button(*name);
                register(ui.ctx(), format!("crumb:{i}"), item.rect);
                if item.on_hover_text(to).clicked() {
                    let _ = app.run("library.browse", json!({"path": to}));
                    ui.close();
                }
            }
        });
        separator(ui);
    }
    let separator_w = 16.0 + 2.0 * ui.spacing().item_spacing.x;
    for (i, part) in parts.iter().enumerate().skip(skip) {
        let remaining = parts.len() - i;
        let last = remaining == 1;
        // Share the bounded row among the remaining crumbs, leaving room for every separator.
        let width = ((ui.available_width() - separator_w * (remaining - 1) as f32) / remaining as f32).max(0.0).floor();
        let text = egui::RichText::new(*part).size(13.0).color(if last { t.text } else { t.text_label });
        let r = ui.add_sized(vec2(width, 24.0), egui::Label::new(if last { text.strong() } else { text }).truncate().sense(Sense::click()));
        register(ui.ctx(), format!("crumb:{i}"), r.rect);
        if !last {
            if r.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if r.clicked()
                && let Some((_, to)) = crumbs.get(i)
            {
                let _ = app.run("library.browse", json!({"path": to}));
            }
            separator(ui);
        }
        r.on_hover_text(path);
    }
}

/// While photos are dragged: a badge at the pointer; the drag ends when the button is up
/// (drop targets act on the release frame, before this runs).
/// What the label following dragged photos says this frame instead of how many there are: where a
/// drop would put them (set by the drop target under the pointer, read by [`drag_feedback`]).
pub fn drag_hint(ctx: &egui::Context, text: String) {
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| d.insert_temp(egui::Id::new("drag-photos-hint"), (frame, text)));
}

pub fn drag_feedback(app: &mut LccApp, ctx: &egui::Context) {
    let Some(ids) = &app.ui.dragging_photos else { return };
    let (released, down, pos) = ctx.input(|i| (i.pointer.any_released(), i.pointer.any_down(), i.pointer.latest_pos()));
    if released || !down {
        app.ui.dragging_photos = None;
        return;
    }
    let Some(pos) = pos else { return };
    let t = Tokens::get(ctx);
    let n = ids.len();
    ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
    // a drop target under the pointer says where they would go (only this frame's)
    let frame = ctx.cumulative_frame_nr();
    let hint = ctx.data(|d| d.get_temp::<(u64, String)>(egui::Id::new("drag-photos-hint"))).filter(|(f, _)| *f == frame).map(|(_, text)| text);
    let text = hint.unwrap_or_else(|| crate::i18n::tr_format!("{n} photo{}", if n == 1 { "" } else { "s" }, n = n));
    egui::Area::new(egui::Id::new("drag-photos")).order(egui::Order::Tooltip).interactable(false).fixed_pos(pos + vec2(14.0, 10.0)).show(ctx, |ui| {
        egui::Frame::NONE.fill(t.accent).corner_radius(10.0).inner_margin(egui::Margin::symmetric(9, 3)).show(ui, |ui| {
            let label = ui.add(egui::Label::new(egui::RichText::new(text).color(Color32::WHITE).font(t.semibold(12.0))).extend());
            crate::widgets::register(ui.ctx(), "dragPhotos", label.rect);
        });
    });
}

pub use super::filterbar::label_color;

/// Albums hold library photos (issue #684): true when `ids` are photos and all of them are
/// browsed (Local) ones, which album views never show.
pub fn local_only(app: &LccApp, ids: &[PhotoId]) -> bool {
    !ids.is_empty() && ids.iter().all(|id| app.session.catalog.photo(*id).is_some_and(|p| p.local))
}

/// Why an album action is off for Local photos.
pub fn albums_hint() -> String {
    crate::i18n::tr("Albums hold catalog photos: import these first").to_string()
}

/// Tell the user when an album command skipped Local photos of the selection (`skipped` in its
/// result).
pub fn toast_skipped(app: &mut LccApp, ctx: &egui::Context, r: &serde_json::Value) {
    if let Some(n) = r.get("skipped").and_then(serde_json::Value::as_u64).filter(|n| *n > 0) {
        app.toast(
            ctx,
            crate::i18n::tr_format!(
                "{n} Local photo{} skipped: collections hold catalog photos (import them first)",
                if n == 1 { "" } else { "s" },
                n = n
            ),
        );
    }
}

/// The photo menu's "Set Color Label" items; checks the right-clicked photo's label (selected: the active one's,
/// which the selection's label follows).
pub fn label_menu(app: &mut LccApp, ui: &mut egui::Ui, t: MenuTargets) {
    let shown = if t.explicit { Some(t.clicked) } else { app.session.active() };
    let current = shown.and_then(|id| app.session.catalog.photo(id)).and_then(|p| p.label);
    if let Some(l) = label_items(app, ui, current, "photoLabel") {
        mark(app, t, "photo.label", json!({"label": label_param(l)}));
        ui.close();
    }
}

/// The spaces ahead of a colour label's name, where its dot is drawn.
const LABEL_ROOM: &str = "\u{2003}\u{2002}";

/// The colour label items of a menu (coloured dot + the label's name, then None and Edit Label
/// Names…), `current` checked; each colour is widget `<widget>:<colour>` (`<widget>:none`) for
/// the control channel. Returns the choice (`Some(None)`: None).
pub fn label_items(app: &mut LccApp, ui: &mut egui::Ui, current: Option<ColorLabel>, widget: &str) -> Option<Option<ColorLabel>> {
    let mut chosen = None;
    for l in ColorLabel::ALL {
        let name = crate::i18n::color_label(&app.session.catalog, l);
        // (one row like every other item, so its highlight covers the whole row; the dot is drawn in
        // the room the leading spaces leave)
        let resp = ui.pick_label(current == Some(l), format!("{LABEL_ROOM}{name}"));
        // (the dot is centred in the width of the leading spaces, whatever the font makes of them)
        let room = ui.painter().layout_no_wrap(LABEL_ROOM.to_string(), egui::TextStyle::Button.resolve(ui.style()), Color32::WHITE).size().x;
        let dot = pos2(resp.rect.left() + ui.spacing().button_padding.x + room / 2.0, resp.rect.center().y);
        ui.painter().circle_filled(dot, 5.0, label_color(l));
        register(ui.ctx(), format!("{widget}:{}", label_param(Some(l))), resp.rect);
        if resp.clicked() {
            chosen = Some(Some(l));
        }
    }
    let none = ui.pick_label(current.is_none(), crate::i18n::tr("None"));
    register(ui.ctx(), format!("{widget}:none"), none.rect);
    if none.clicked() {
        chosen = Some(None);
    }
    ui.separator();
    if ui.button(crate::i18n::tr("Edit Label Names…")).clicked() {
        let _ = app.run("dialog.labelNames", json!({}));
    }
    chosen
}

/// A label as the `label` parameter of `photo.label` / `folder.label` names it.
pub fn label_param(l: Option<ColorLabel>) -> String {
    l.map_or_else(|| "none".to_string(), |l| format!("{l:?}").to_lowercase())
}

/// Stack badge at the cell's top-left: the photo count on a collapsed stack's top, `i/n` on the
/// members of an expanded stack. Clicking or double-clicking it expands/collapses the stack.
pub fn stack_badge(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId, sid: lcc_catalog::StackId, pos: usize, r: Rect, square: bool) {
    let t = Tokens::get(ui.ctx());
    let Some(st) = app.session.catalog.stack(sid) else { return };
    let n = st.photos.len();
    let collapsed = st.collapsed;
    let text = if collapsed { n.to_string() } else { format!("{}/{n}", pos + 1) };
    // the new look: a badge in the cell's header, left of the type
    if app.compact()
        && let Some((right, y)) = super::grid_look::head_left(ui.ctx(), id.0)
    {
        let d = crate::look::Draw::of(ui);
        let step = d.s.grid.step;
        let w = d.badge_w(&text) + d.s.grid.mark + step;
        let hit = Rect::from_min_size(pos2(right - step - w, y - d.s.grid.badge_h / 2.0), vec2(w, d.s.grid.badge_h));
        let resp = ui.interact(hit, egui::Id::new(("stack-badge", id.0)), Sense::click()).on_hover_text(if collapsed {
            "Stack: click to expand (S)"
        } else {
            "Stack: click to collapse (S)"
        });
        crate::widgets::announce(&resp, crate::i18n::tr(if collapsed { "Expand Stack" } else { "Collapse Stack" }));
        register(ui.ctx(), format!("stack:{}", id.0), hit);
        super::grid_look::stack_chip(&d, hit.right(), y, &text, pos == 0 && !collapsed, resp.hovered());
        // a double-click (Lightroom's way) toggles once: its second click would undo the first
        if resp.clicked() && !resp.double_clicked() {
            toggle_stack(app, ui.ctx(), id);
        }
        return;
    }
    let p = ui.painter();
    let g = p.layout_no_wrap(text, t.semibold(11.0), Color32::WHITE);
    let origin = if square { r.min + vec2(10.0, 26.0) } else { r.min + vec2(5.0, 5.0) };
    let br = Rect::from_min_size(origin, vec2(g.size().x + 30.0, 20.0));
    let resp = ui.interact(br, egui::Id::new(("stack-badge", id.0)), Sense::click()).on_hover_text(if collapsed {
        "Stack: click to expand (S)"
    } else {
        "Stack: click to collapse (S)"
    });
    crate::widgets::announce(&resp, crate::i18n::tr(if collapsed { "Expand Stack" } else { "Collapse Stack" }));
    register(ui.ctx(), format!("stack:{}", id.0), br);
    let fill = if resp.hovered() { Color32::from_black_alpha(220) } else { Color32::from_black_alpha(165) };
    p.rect_filled(br, 10.0, fill);
    if pos == 0 && !collapsed {
        p.rect_stroke(br, 10.0, Stroke::new(1.0, t.accent), StrokeKind::Inside);
    }
    paint(p, Rect::from_min_size(br.min + vec2(6.0, 3.0), vec2(14.0, 14.0)), Icon::Stack, Color32::WHITE);
    p.galley(pos2(br.min.x + 24.0, br.center().y - g.size().y / 2.0), g, Color32::WHITE);
    // a double-click (Lightroom's way) toggles once: its second click would undo the first
    if resp.clicked() && !resp.double_clicked() {
        toggle_stack(app, ui.ctx(), id);
    }
}

/// A click on a stack badge (grid or filmstrip): expand / collapse that photo's stack, selected or
/// not. The selection stays as it is (Compare keeps its pair).
pub fn toggle_stack(app: &mut LccApp, ctx: &egui::Context, id: PhotoId) {
    if let Err(e) = app.run("stack.toggle", json!({"ids": [id.0]})) {
        app.toast_error(ctx, e);
    }
}

/// Targets of the photo menu (Grid, Filmstrip, Loupe, Compare, Survey). A right-click leaves selection and active
/// photo unchanged: on a selected photo the menu acts on the selection (as the Photo menu); on any other, on that
/// photo alone (flag/rating/label: on all its photos if its stack is collapsed, as for a selected collapsed stack).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MenuTargets {
    /// Right-clicked photo.
    pub clicked: PhotoId,
    /// The menu names the clicked photo, not the selection (it isn't selected).
    pub explicit: bool,
    /// A mark on the selection takes all of it, though the main window's Compare or Survey would narrow it to the
    /// active photo (the Secondary Display's grid).
    pub whole_selection: bool,
}

impl MenuTargets {
    pub fn of(s: &lcc_engine::Session, clicked: PhotoId) -> Self {
        Self { clicked, explicit: !s.selected().contains(&clicked), whole_selection: false }
    }

    /// Photos the menu acts on.
    pub fn photos(&self, s: &lcc_engine::Session) -> Vec<PhotoId> {
        if self.explicit { vec![self.clicked] } else { s.selected() }
    }

    /// Photos a flag/rating/label marks (a collapsed stack stands for its photos); Photo Merge counts them.
    pub fn marked(&self, s: &lcc_engine::Session) -> Vec<PhotoId> {
        if !self.explicit {
            return s.selected_with_stacks();
        }
        s.catalog.stack_of(self.clicked).filter(|st| st.collapsed).map_or_else(|| vec![self.clicked], |st| st.photos.clone())
    }

    /// `params` with `key` = `ids` when the menu doesn't act on the selection; else as given (command takes the
    /// selection).
    fn name(&self, mut p: serde_json::Value, key: &str, ids: serde_json::Value) -> serde_json::Value {
        if self.explicit
            && let Some(o) = p.as_object_mut()
        {
            o.insert(key.into(), ids);
        }
        p
    }

    /// `params` with the clicked photo as `ids` (multi-photo commands).
    pub fn ids(&self, p: serde_json::Value) -> serde_json::Value {
        self.name(p, "ids", json!([self.clicked.0]))
    }

    /// `params` with the clicked photo as `id`, selected or not: single-photo commands, which otherwise take the active
    /// one (the menu may be open on another selected photo).
    pub fn id(&self, mut p: serde_json::Value) -> serde_json::Value {
        if let Some(o) = p.as_object_mut() {
            o.insert("id".into(), json!(self.clicked.0));
        }
        p
    }

    /// `params` with [`Self::marked`] as `ids`.
    pub fn marks(&self, s: &lcc_engine::Session, p: serde_json::Value) -> serde_json::Value {
        let ids: Vec<u64> = self.marked(s).iter().map(|i| i.0).collect();
        self.name(p, "ids", json!(ids))
    }

    /// Call before an item whose dialog/confirmation reads the selection on close: selects the clicked photo if
    /// unselected (as a left-click), so the dialog targets it. Only choosing such an item changes the selection.
    pub fn select_for_dialog(&self, app: &mut LccApp) {
        if self.explicit {
            let _ = app.run("library.select", json!({"ids": [self.clicked.0]}));
        }
    }
}

/// Flag/rating/label from the photo menu: on the selection as the Photo menu runs it (culling views: the active
/// photo, then auto-advance); on an unselected photo, on it (its collapsed stack), active photo unchanged.
fn mark(app: &mut LccApp, t: MenuTargets, cmd: &str, params: serde_json::Value) {
    if t.explicit {
        let p = t.marks(&app.session, params);
        let _ = app.run(cmd, p);
    } else if t.whole_selection {
        // as `run_item` does, without its narrowing
        let was = app.session.active();
        if app.run(cmd, params).is_ok() && app.auto_advance_on() {
            super::compare::advance(app, was);
        }
    } else {
        let _ = crate::menubar::run_item(app, cmd, params);
    }
}

/// The collection whose publish sections (new, modified, published) the grid shows: a collection shown alone, never
/// the first of several sources shown together (the view is theirs together). (Publishing is native-only.)
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn sections_album(session: &lcc_engine::Session) -> Option<lcc_catalog::AlbumId> {
    lcc_engine::source_rules::collection_shown_alone(session)
}

/// What the grid's date headers group by: none in Recently Deleted, the import date in Recently Added shown alone (not
/// among several sources), the capture date in On This Day, else the sort's key.
fn group_key(session: &lcc_engine::Session) -> Option<SortKey> {
    match session.source {
        lcc_engine::LibrarySource::RecentlyDeleted => None,
        lcc_engine::LibrarySource::RecentlyAdded if session.union().is_none() => Some(SortKey::ImportDate),
        lcc_engine::LibrarySource::Memories => Some(SortKey::CaptureDate),
        _ => Some(session.sort.key),
    }
}

/// One row of the photo menu: its name, and the key the keymap gives `cmd` in a column of its own.
fn row(app: &LccApp, ui: &mut egui::Ui, label: &str, cmd: &str, enabled: bool) -> egui::Response {
    let mut b = egui::Button::new(crate::i18n::tr(label));
    if let Some(sc) = crate::shortcuts::shortcut_of(&app.ui.settings.keymap, cmd) {
        b = b.shortcut_text(crate::menubar::shortcut_text(sc, ui.ctx().os() == egui::os::OperatingSystem::Mac));
    }
    ui.add_enabled(enabled, b)
}

/// [`row`] as widget `contextMenu:<name>` (control channel).
fn item_key(app: &LccApp, ui: &mut egui::Ui, name: &str, label: &str, cmd: &str, enabled: bool) -> egui::Response {
    let r = row(app, ui, label, cmd, enabled);
    register(ui.ctx(), format!("contextMenu:{name}"), r.rect);
    r
}

/// Menu item as widget `contextMenu:<name>` (control channel).
fn item(ui: &mut egui::Ui, name: &str, label: impl Into<egui::WidgetText>, enabled: bool) -> egui::Response {
    let r = ui.add_enabled(enabled, egui::Button::new(label));
    register(ui.ctx(), format!("contextMenu:{name}"), r.rect);
    r
}

/// Photo-menu submenu as widget `contextMenu:<name>`.
fn submenu(ui: &mut egui::Ui, name: &str, label: impl Into<egui::WidgetText>, add: impl FnOnce(&mut egui::Ui)) {
    let r = crate::widgets::menu_button(ui, label, add);
    register(ui.ctx(), format!("contextMenu:{name}"), r.response.rect);
}

/// Photo menu for photo `id` (right-click on a thumbnail, loupe, Compare/Survey tile); targets: [`MenuTargets`].
/// Command items pass the clicked photo as `ids`/`id` when unselected; dialog items reading the selection select it
/// first ([`MenuTargets::select_for_dialog`]); Open in Detail opens it.
pub fn context_menu(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId) {
    let t = MenuTargets::of(&app.session, id);
    menu_for(app, ui, t);
}

/// [`context_menu`] for a grid that is on screen beside the main window's view ([`MenuTargets::whole_selection`]).
pub(crate) fn beside_menu(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId) {
    let t = MenuTargets { whole_selection: true, ..MenuTargets::of(&app.session, id) };
    menu_for(app, ui, t);
}

fn menu_for(app: &mut LccApp, ui: &mut egui::Ui, t: MenuTargets) {
    let id = t.clicked;
    crate::menubar::menu_look(ui);
    // Open in Detail: as a double-click, the photo becomes active (a selection holding it stays)
    if item_key(app, ui, "openInDetail", "Open in Detail", "view.detail", true).clicked() {
        if t.explicit {
            let _ = app.run("library.select", json!({"ids": [id.0]}));
        } else if app.session.active() != Some(id) {
            let ids: Vec<u64> = app.session.selection.ids.iter().map(|p| p.0).collect();
            let _ = app.run("library.select", json!({"ids": ids, "active": id.0}));
        }
        let _ = app.run("view.detail", json!({}));
    }
    // the original moved or its drive is gone: point the photo at the file again
    // (a cached answer, checked off the UI thread)
    let missing = matches!(&app.session.catalog.photo(id).map(|p| p.source.clone()), Some(lcc_catalog::Source::File { path }) if app.session.media.availability.is_offline(path));
    if missing
        && row(app, ui, "Auto Locate This Photo", "photo.autoLocate", true).clicked()
        && let Err(e) = app.run("photo.autoLocate", json!({"id": id.0}))
    {
        app.toast_error(ui.ctx(), e);
    }
    if missing && row(app, ui, "Locate Missing File…", "photo.locate", true).clicked() {
        t.select_for_dialog(app);
        let _ = app.run("photo.locate", json!({}));
    }
    if missing && row(app, ui, "Find Missing Photos…", "file.findMissing", true).clicked() {
        let _ = app.run("file.findMissing", json!({}));
    }
    // a photo that doesn't work: the frames around it in its folder, imported or not
    let alt = ui.button(crate::i18n::tr("Show Alternatives"));
    register(ui.ctx(), "menu:showAlternatives", alt.rect);
    if alt.clicked()
        && let Err(e) = app.run("photo.showAlternatives", json!({"id": id.0}))
    {
        app.toast_error(ui.ctx(), e);
    }
    // Photo ▸ Edit In: a copy with this photo's edits, opened in PhotoCraft or another editor
    // (desktop only: the web can't start programs). Each asks first or hands over the active photo: select the
    // right-clicked photo first.
    let edit_in = app.services.open_with.is_some();
    ui.add_enabled_ui(edit_in, |ui| {
        submenu(ui, "editIn", crate::i18n::tr("Edit In"), |ui| {
            for (name, cmd, label) in [
                ("editInPhotoCraft", "photo.editInPhotoCraft", "Edit in PhotoCraft"),
                ("editInExternal", "photo.editInExternal", "Edit in Other Editor"),
                ("editInDefault", "photo.editInDefault", "Edit in Default Editor"),
            ] {
                if item_key(app, ui, name, label, cmd, true).clicked() {
                    t.select_for_dialog(app);
                    let _ = app.run(cmd, json!({}));
                }
            }
            // the raw itself, unrendered: for a raw developer set as the other editor
            let raw = crate::menus::opens_original(app, Some(id));
            if item(ui, "openOriginalInExternal", crate::i18n::tr("Open Original in Other Editor (RAW, no copy)"), raw).clicked() {
                t.select_for_dialog(app);
                let _ = app.run("photo.openOriginalInExternal", json!({}));
            }
        });
    });
    ui.separator();
    submenu(ui, "setFlag", crate::i18n::tr("Set Flag"), |ui| {
        for (l, f) in [("Pick", "pick"), ("Reject", "reject"), ("Unflagged", "none")] {
            if item(ui, &format!("flag:{f}"), crate::i18n::tr(l), true).clicked() {
                mark(app, t, "photo.flag", json!({"flag": f}));
            }
        }
    });
    submenu(ui, "setRating", crate::i18n::tr("Set Rating"), |ui| {
        for r in 0..=5 {
            if item(ui, &format!("rating:{r}"), if r == 0 { crate::i18n::tr("No Stars").to_string() } else { "★".repeat(r) }, true).clicked() {
                mark(app, t, "photo.rate", json!({"rating": r}));
            }
        }
    });
    submenu(ui, "setLabel", crate::i18n::tr("Set Color Label"), |ui| label_menu(app, ui, t));
    submenu(ui, "assistedCulling", crate::i18n::tr("Assisted Culling"), |ui| {
        for (name, label, badge) in [
            ("badge:select", "Mark as Select", "select"),
            ("badge:reject", "Mark as Reject", "reject"),
            ("badge:clear", "Clear Badge", "clear"),
            ("badge:auto", "Restore Automatic Badge", "auto"),
        ] {
            if item(ui, name, crate::i18n::tr(label), true).clicked() {
                let _ = app.run("cull.setBadge", t.ids(json!({"badge": badge})));
                ui.close();
            }
        }
        ui.separator();
        // dialog and burst stacker work on the selection
        if item(ui, "cullDialog", crate::i18n::tr("Assisted Culling…"), true).clicked() {
            t.select_for_dialog(app);
            let _ = app.run("dialog.cull", json!({}));
            ui.close();
        }
        if item(ui, "stackBursts", crate::i18n::tr("Stack Similar Bursts"), true).clicked() {
            t.select_for_dialog(app);
            let _ = app.run("cull.stackBursts", json!({}));
            ui.close();
        }
    });
    // keyword shortcut (Set Keyword Shortcut…), applied to the menu's photos
    let keywords = app.session.keyword_shortcut.clone();
    if !keywords.is_empty() {
        let names = keywords.iter().map(|k| k.replace('|', " › ")).collect::<Vec<_>>().join(", ");
        let add = ui.button(crate::i18n::tr_format!("Add Keyword “{keywords}”", keywords = names));
        register(ui.ctx(), "button:contextAddKeywordShortcut", add.rect);
        if add.clicked() {
            let _ = app.run("photo.setMeta", t.ids(json!({"addKeywords": keywords})));
            ui.close();
        }
    }
    ui.separator();
    quick_collection_item(app, ui, t);
    if local_only(app, &t.photos(&app.session)) {
        // albums hold library photos (issue #684): nothing here to add until they are imported
        let add = ui.add_enabled(false, egui::Button::new(crate::i18n::tr("Add to Collection"))).on_disabled_hover_text(albums_hint());
        register(ui.ctx(), "button:contextAddToAlbum", add.rect);
    } else {
        let add = crate::widgets::menu_button(ui, crate::i18n::tr("Add to Collection"), |ui| {
            let albums: Vec<_> = app.session.catalog.albums().filter(|a| !a.folder && !a.is_smart()).map(|a| (a.id.0, a.name.clone())).collect();
            let any = !albums.is_empty();
            for (aid, name) in albums {
                let b = ui.button(name);
                register(ui.ctx(), format!("button:contextAlbum:{aid}"), b.rect);
                if b.clicked() {
                    match app.run("album.addPhotos", t.ids(json!({"id": aid}))) {
                        Ok(r) => toast_skipped(app, ui.ctx(), &r),
                        Err(e) => app.toast_error(ui.ctx(), e),
                    }
                }
            }
            if any {
                ui.separator();
            }
            // as in the Photo menu: a new album holding the selection, also when there is none yet
            // to pick (issue #676: the submenu came up empty)
            let new = ui.button(crate::i18n::tr("New Collection…"));
            register(ui.ctx(), "button:contextNewAlbum", new.rect);
            if new.clicked() {
                t.select_for_dialog(app);
                let _ = app.run("dialog.newAlbum", json!({}));
            }
            // several sources shown, a collection among them: Remove from Collection as the rule says (source_rules:
            // from each collection when all of them are, else disabled with the reason); no cover, since which
            // collection is meant can't be told
            if crate::menubar::union_has_collection(app) {
                use lcc_engine::source_rules::{Decision, SourceAction, decide};
                let decision = decide(&app.session, SourceAction::RemoveFromCollection);
                let why = match &decision {
                    Decision::Collections(_) => None,
                    Decision::Refused(why) => Some(why.clone()),
                    Decision::Photos | Decision::Nothing => Some(lcc_engine::source_rules::NO_ALBUM.to_string()),
                };
                let r = item(ui, "removeFromAlbum", crate::i18n::tr("Remove from Collection"), why.is_none());
                let r = match why.as_deref() {
                    Some(why) => r.on_disabled_hover_text(why),
                    None => r,
                };
                if r.clicked() {
                    let collections = match &decision {
                        Decision::Collections(albums) => albums.len(),
                        _ => 0,
                    };
                    match app.run("album.removePhotos", t.ids(json!({}))) {
                        // the same word as the Delete key's
                        Ok(r) => crate::menus::toast_removed(
                            app,
                            ui.ctx(),
                            r.field("removed").as_u64().unwrap_or(0),
                            r.field("album").as_str(),
                            collections,
                        ),
                        Err(e) => app.toast_error(ui.ctx(), e),
                    }
                }
            }
            // in a (non-smart) album: remove the menu's photos, or make this photo the cover
            if let lcc_engine::LibrarySource::Album(aid) = app.session.source
                && app.session.union().is_none()
                && app.session.catalog.album(aid).is_some_and(|a| !a.folder && !a.is_smart())
            {
                if item(ui, "removeFromAlbum", crate::i18n::tr("Remove from Collection"), true).clicked() {
                    let _ = app.run("album.removePhotos", t.ids(json!({"id": aid.0})));
                }
                if row(app, ui, "Set as Collection Cover", "album.setCover", true).clicked() {
                    let _ = app.run("album.setCover", json!({"id": aid.0, "photo": id.0}));
                }
            }
        });
        register(ui.ctx(), "button:contextAddToAlbum", add.response.rect);
    }
    // in a published collection, as in Lightroom: the menu's published photos go out again with the next publish
    // (publishing is native-only)
    #[cfg(not(target_arch = "wasm32"))]
    if let lcc_engine::LibrarySource::Album(aid) = app.session.source
        && app.session.union().is_none()
        && lcc_engine::cmd::publish::is_published_collection(&app.session, aid)
    {
        let published = lcc_engine::cmd::publish::any_published(&app.session, aid, &t.photos(&app.session));
        if item(ui, "markToRepublish", crate::i18n::tr("Mark to Republish"), published).clicked() {
            let _ = app.run("publish.markToRepublish", t.ids(json!({"collection": aid.0})));
        }
    }
    submenu(ui, "copyAndVersion", crate::i18n::tr("Virtual Copy & Version"), |ui| {
        // (the new copy becomes the selection, as in the Photo menu)
        if item(ui, "virtualCopy", crate::i18n::tr("Create Virtual Copy"), true).clicked() {
            let _ = app.run("photo.virtualCopy", t.ids(json!({})));
        }
        if item(ui, "createVersion", crate::i18n::tr("Create Version"), true).clicked() {
            let _ = app.run("version.create", t.id(json!({})));
        }
    });
    submenu(ui, "stack", crate::i18n::tr("Stack"), |ui| {
        let stacked = app.session.catalog.stack_of(id).is_some();
        // grouping needs several photos: only the selection has them
        let several = !t.explicit && app.session.selection.ids.len() > 1;
        for (name, label, cmd, on, one) in [
            ("stackGroup", "Group into Stack", "stack.group", several, false),
            ("stackUngroup", "Ungroup Stack", "stack.ungroup", stacked, false),
            ("stackRemove", "Remove from Stack", "stack.remove", stacked, false),
            ("stackSetTop", "Set as Top of Stack", "stack.setTop", stacked, true),
            ("stackMoveUp", "Move Up in Stack", "stack.moveUp", stacked, true),
            ("stackMoveDown", "Move Down in Stack", "stack.moveDown", stacked, true),
            ("stackSplit", "Split Stack", "stack.split", stacked, true),
            ("stackToggle", "Expand/Collapse Stack", "stack.toggle", stacked, false),
        ] {
            if item(ui, name, crate::i18n::tr(label), on).clicked() {
                let p = if one { t.id(json!({})) } else { t.ids(json!({})) };
                let _ = app.run(cmd, p);
            }
        }
        ui.separator();
        if row(app, ui, "Auto-Stack by Capture Time…", "dialog.autoStack", true).clicked() {
            t.select_for_dialog(app);
            let _ = app.run("dialog.autoStack", json!({}));
        }
    });
    ui.separator();
    if item(ui, "copySettings", crate::i18n::tr("Copy Edit Settings"), true).clicked() {
        let _ = app.run("develop.copy", t.id(json!({})));
    }
    if item(ui, "pasteSettings", crate::i18n::tr("Paste Edit Settings"), app.session.clipboard.is_some()).clicked() {
        let _ = app.run("develop.paste", t.ids(json!({})));
    }
    submenu(ui, "developSettings", crate::i18n::tr("Develop Settings"), |ui| {
        if ui.add_enabled(app.session.clipboard.is_some(), egui::Button::new(crate::i18n::tr("Paste Selected Settings…"))).clicked() {
            t.select_for_dialog(app);
            let _ = app.run("dialog.pasteSettings", json!({}));
        }
        if item(ui, "resetEdits", crate::i18n::tr("Reset Edits"), true).clicked() {
            let _ = app.run("develop.reset", t.ids(json!({})));
        }
        let live = super::compare::live(app, id);
        let set_reference = ui
            .add_enabled(live, egui::Button::new(crate::i18n::tr("Set as Reference Photo")))
            .on_disabled_hover_text(crate::i18n::tr("Restore the photo to use it as the reference"));
        if set_reference.clicked()
            && let Err(e) = app.run("photo.setReference", json!({"id": id.0}))
        {
            app.toast_error(ui.ctx(), e);
        }
    });
    submenu(ui, "photoMerge", crate::i18n::tr("Photo Merge"), |ui| {
        // (merge dialogs read the selection: select the right-clicked photo first; alone, with its collapsed stack's
        // photos, it can suffice)
        let n = t.marked(&app.session).len();
        for (cmd, label) in [
            ("dialog.mergeHdr", "HDR…"),
            ("dialog.mergePanorama", "Panorama…"),
            ("dialog.mergeHdrPanorama", "HDR Panorama…"),
            ("dialog.mergeFocusStack", "Focus Stack…"),
            (crate::menus::PIXEL_SHIFT_ID, crate::menus::PIXEL_SHIFT_LABEL),
            (crate::menus::PIXEL_SHIFT_PLAIN_ID, crate::menus::PIXEL_SHIFT_PLAIN_LABEL),
        ] {
            if item(ui, cmd, crate::i18n::tr(label), n >= 2).clicked() {
                t.select_for_dialog(app);
                let _ = app.run(cmd, json!({}));
            }
        }
        ui.separator();
        // (merged photo's sources: asks first about the active photo, so select the right-clicked one first)
        let can_delete_sources = crate::menus::merge_sources_present(app, Some(id));
        if item(ui, "deleteMergeSources", crate::i18n::tr(crate::menus::DELETE_SOURCES_LABEL), can_delete_sources).clicked() {
            t.select_for_dialog(app);
            let _ = app.run(crate::menus::DELETE_SOURCES_ID, json!({}));
        }
    });
    ui.separator();
    submenu(ui, "rotate", crate::i18n::tr("Rotate"), |ui| {
        if item(ui, "rotateLeft", crate::i18n::tr("Rotate Left"), true).clicked() {
            let _ = app.run("photo.rotateLeft", t.ids(json!({})));
        }
        if item(ui, "rotateRight", crate::i18n::tr("Rotate Right"), true).clicked() {
            let _ = app.run("photo.rotateRight", t.ids(json!({})));
        }
    });
    submenu(ui, "file", crate::i18n::tr("File"), |ui| {
        if item(ui, "rename", crate::i18n::tr("Rename…"), true).clicked() {
            t.select_for_dialog(app);
            let _ = app.run("dialog.rename", json!({}));
        }
        let can_pick = app.services.pick_folder.is_some() || app.services.picker.is_some();
        if can_pick && ui.button(crate::i18n::tr("Move to Folder…")).clicked() {
            // folder dialog via the shared picker (off the UI thread where available); photo.moveToFolder then runs
            // on close with the photos named here)
            let p = t.ids(json!({}));
            let req = crate::pick::PickRequest::folder(crate::i18n::tr("Move to Folder…"));
            let picked =
                crate::pick::ask(app, "photo.moveToFolder", &p, "folder", req, |s| s.pick_folder.as_mut().and_then(|f| f()).map(|x| vec![x]));
            if let crate::pick::Picked::Now(v) = picked
                && let Some(into) = v.into_iter().next()
            {
                let mut p = p;
                if let Some(o) = p.as_object_mut() {
                    o.insert("folder".into(), json!(into));
                }
                match app.run("photo.moveToFolder", p) {
                    Ok(r) if r.field("moved").as_u64().unwrap_or(0) == 0 => app.toast(ui.ctx(), crate::i18n::tr_format!("Moved {} photo(s)", 0)),
                    Ok(_) => {}
                    Err(e) => app.toast_error(ui.ctx(), e),
                }
            }
        }
        if item(ui, "reload", crate::i18n::tr("Reload from Disk"), true).clicked() {
            // the files are read in the background (activity row `reload`)
            if let Err(e) = app.run("photo.reload", t.ids(json!({}))) {
                app.toast_error(ui.ctx(), e);
            }
        }
        let reveal = crate::menus::can_reveal(app, &t.photos(&app.session));
        if item(ui, "showInFinder", crate::i18n::tr(crate::menus::reveal_label()), reveal).clicked() {
            let _ = app.run("app.showInFinder", t.ids(json!({})));
        }
        // the photo's folder in the sidebar's Folders section, as Lightroom's Go to Folder in Library
        // (the photo right-clicked, which a multi-selection may leave other than the active one)
        if ui.add_enabled(crate::menus::show_in_folders_enabled(app, Some(id)), egui::Button::new(crate::i18n::tr("Show in Folders"))).clicked() {
            let _ = app.run("app.showInFolders", json!({"id": id.0}));
        }
    });
    if row(app, ui, "Find Similar Photos", "library.findSimilar", true).clicked() {
        match app.run("library.findSimilar", json!({"id": id.0})) {
            Ok(r) => crate::cull_scan::similar_summary(app, ui.ctx(), &r),
            Err(e) => app.toast_error(ui.ctx(), e),
        }
    }
    ui.separator();
    if item(ui, "export", crate::i18n::tr("Export…"), true).clicked() {
        t.select_for_dialog(app);
        let _ = app.run("file.export", json!({}));
    }
    crate::widgets::menu_button(ui, crate::i18n::tr("Export with Preset"), |ui| {
        for (p, _) in app.session.all_export_presets() {
            if ui.button(&p.name).clicked() {
                match app.run("app.export", t.ids(json!({"preset": p.name, "background": true}))) {
                    Ok(r) if r.get("background").is_some() => {}
                    Ok(r) => {
                        let n = r.field("files").as_array().map_or(0, Vec::len);
                        app.toast(ui.ctx(), crate::i18n::tr_format!("Exported {n} photo{}", if n == 1 { "" } else { "s" }, n = n));
                    }
                    Err(e) => app.toast_error(ui.ctx(), e),
                }
            }
        }
    });
    ui.separator();
    // Recently Deleted items for the menu's photos; Delete / Delete Permanently ask first about the selection, so
    // select the right-clicked photo first
    let deleted = t.photos(&app.session).iter().any(|p| app.session.catalog.photo(*p).is_some_and(|p| p.deleted));
    if deleted {
        if item(ui, "restore", crate::i18n::tr("Restore"), true).clicked() {
            let _ = app.run("photo.restore", t.ids(json!({})));
        }
        if item(ui, "deletePermanently", crate::i18n::tr("Delete Permanently"), true).clicked() {
            t.select_for_dialog(app);
            let _ = crate::menubar::run_item(app, "photo.deletePermanently", json!({}));
        }
    } else {
        let delete = ui.button(crate::i18n::tr("Delete Photo"));
        register(ui.ctx(), "button:contextDeletePhoto", delete.rect);
        if delete.clicked() {
            t.select_for_dialog(app);
            let _ = crate::menubar::run_item(app, "photo.delete", json!({}));
        }
    }
}

/// Add to / Remove from Quick Collection (B), as Lightroom Classic's photo menu: the target album when set,
/// labelled by whether the menu's photos are all in it already.
fn quick_collection_item(app: &mut LccApp, ui: &mut egui::Ui, t: MenuTargets) {
    let s = &app.session;
    let target = s.target_album.filter(|a| s.catalog.album(*a).is_some_and(|al| !al.is_smart() && !al.folder));
    let quick = target.is_none();
    let album = target.or_else(|| s.catalog.quick_collection()).and_then(|a| s.catalog.album(a));
    let sel = t.photos(s);
    let all_in = !sel.is_empty() && album.is_some_and(|al| sel.iter().all(|t| al.photos.contains(t)));
    let text = match (all_in, quick) {
        (false, true) => "Add to Quick Collection",
        (true, true) => "Remove from Quick Collection",
        (false, false) => "Add to Target Collection",
        (true, false) => "Remove from Target Collection",
    };
    let mac = ui.ctx().os() == egui::os::OperatingSystem::Mac;
    let mut b = egui::Button::new(crate::i18n::tr(text));
    if let Some(sc) = crate::shortcuts::shortcut_of(&app.ui.settings.keymap, "album.toggleTarget") {
        b = b.shortcut_text(crate::menubar::shortcut_text(sc, mac));
    }
    let on = if t.explicit { !local_only(app, &[t.clicked]) } else { crate::menus::ui_enabled(app, "album.toggleTarget") };
    let r = ui.add_enabled(on, b);
    register(ui.ctx(), "button:contextQuickCollection", r.rect);
    if r.clicked() {
        match app.run("album.toggleTarget", t.ids(json!({}))) {
            Ok(r) => toast_skipped(app, ui.ctx(), &r),
            Err(e) => app.toast_error(ui.ctx(), e),
        }
    }
}

#[cfg(test)]
mod tests {
    /// A cell draws from a render of its own size (the nearest of 256, 384 and 512 px above what it
    /// covers on the screen), never from the 1024 px a thumbnail used to be sent at: a phone's cell
    /// (about 128 points at 2.8 pixels to the point) is a 384 px picture.
    #[test]
    #[cfg(not(target_os = "android"))]
    fn a_cell_asks_for_a_picture_of_about_its_own_size() {
        assert_eq!(super::thumb_px(128.0, 2.8125), 384);
        assert_eq!(super::thumb_px(90.0, 2.8125), 256);
        assert_eq!(super::thumb_px(190.0, 2.8125), 512, "two columns");
        assert_eq!(super::thumb_px(2000.0, 3.0), 512, "never more than 512");
        assert!(super::thumb_px(128.0, 2.8125) <= 512);
    }

    /// A phone's cell asks for 384 px at the zooms a phone's grid shows: the Photo Grid's default (two 4:3
    /// photos a row: 185 points, 520 px at 2.81 pixels to the point, which asked for 512 px and rendered every
    /// thumbnail again from the smart preview while a 384 px one was stored), three columns, and the smallest
    /// cells; only a cell more than 1.5x 384 px (a single column, a tablet's) asks for 512 px.
    #[test]
    fn a_phone_cell_asks_for_384_px_unless_it_is_much_larger() {
        let ppp = 2.8125;
        assert_eq!(super::cell_bucket(185.0 * ppp), 512, "the desktop rule: the default phone cell's pixels are over 384");
        assert_eq!(super::phone_thumb_px(185.0, ppp), 384, "two 4:3 photos a row");
        assert_eq!(super::phone_thumb_px(128.0, ppp), 384, "three columns");
        assert_eq!(super::phone_thumb_px(45.0, ppp), 384, "the smallest cells: one size for every zoom");
        assert_eq!(super::phone_thumb_px(204.0, ppp), 384, "576 px: 1.5x 384");
        assert_eq!(super::phone_thumb_px(376.0, ppp), 512, "a single column of a 1080 px screen");
        assert_eq!(super::phone_thumb_px(2000.0, 3.0), 512, "never more than 512");
        assert_eq!(super::phone_thumb_px(f32::NAN, ppp), 384);
    }

    #[test]
    fn the_exposure_line_names_the_parts_a_file_has() {
        let mut m = lcc_catalog::Meta { shutter: "1/250".into(), aperture: Some(2.8), iso: Some(400), focal_mm: Some(85.0), ..Default::default() };
        assert_eq!(super::exposure_line(&m).as_deref(), Some("1/250 · f/2.8 · ISO 400 · 85 mm"));
        m.shutter = "8".into();
        m.aperture = Some(4.0);
        m.iso = None;
        assert_eq!(super::exposure_line(&m).as_deref(), Some("8 s · f/4 · 85 mm"));
        assert_eq!(super::exposure_line(&lcc_catalog::Meta::default()), None);
    }

    use super::*;

    /// A grid's thumbnail follows a slider drag (one render at a time); under the loupe it waits
    /// for the drag to end.
    #[test]
    fn counts_group_their_thousands() {
        assert_eq!(group_digits(0), "0");
        assert_eq!(group_digits(999), "999");
        assert_eq!(group_digits(1234), "1,234");
        assert_eq!(group_digits(2_233_000), "2,233,000");
    }

    /// Every photo a drag edits follows it the same way, not only the active one: the others of a
    /// multi-photo edit and the photos Auto Sync carries along wait under the loupe and follow live
    /// in a grid, one render at a time.
    #[test]
    fn every_photo_a_drag_edits_follows_it() {
        let d = std::sync::Arc::new(lcc_develop::DevelopSettings::default());
        let i = lcc_engine::Interaction {
            serial: 1,
            label: "Exposure".into(),
            photo: PhotoId(1),
            original: d.clone(),
            crop_edited: false,
            others: vec![(PhotoId(2), d.clone())],
            along: vec![(PhotoId(3), d)],
        };
        for id in [1, 2, 3] {
            assert!(drag_edits(Some(&i), PhotoId(id)), "photo {id} is edited by the drag");
        }
        assert!(!drag_edits(Some(&i), PhotoId(4)), "a photo the drag doesn't edit");
        assert!(!drag_edits(None, PhotoId(1)), "no drag");
    }

    #[test]
    fn grid_thumbnails_follow_a_drag() {
        assert!(!drag_waits(false, true, false), "a grid asks for the new picture");
        assert!(drag_waits(false, true, true), "one render at a time");
        assert!(drag_waits(true, true, false), "under the loupe it waits");
        assert!(!drag_waits(true, false, false), "a photo without a thumbnail gets one");
    }

    #[test]
    fn a_photo_keeps_its_place_through_a_run_of_small_resizes() {
        let ids: Vec<PhotoId> = (1..=600).map(PhotoId).collect();
        let aspects: Vec<f32> = (0..600).map(|i| [1.5, 0.67, 1.0, 1.78][i % 4]).collect();
        let view_h = 800.0;
        let mut w = 900.0;
        let lay = layout(&aspects, &[(0, 600)], w, 160.0, false);
        let active = ids.get(250).copied();
        let top0 = lay.cells.get(250).unwrap().top() - 300.0;
        let mut anchor = GridAnchor::follow(None, (0, 600, 0), &ids, &lay, Rect::from_min_size(pos2(0.0, top0), vec2(w, view_h)), active);
        let start_dy = anchor.as_ref().unwrap().dy;
        for step in 1..=20 {
            w *= 1.05;
            let lay = layout(&aspects, &[(0, 600)], w, 160.0, false);
            let id = (step, 600, 0);
            let top = anchor.as_ref().unwrap().reflow_offset(id, &ids, &lay).unwrap();
            let view = Rect::from_min_size(pos2(0.0, top), vec2(w, view_h));
            anchor = GridAnchor::follow(anchor, id, &ids, &lay, view, active);
            let a = anchor.as_ref().unwrap();
            assert_eq!(a.photo, PhotoId(251), "step {step}: the selected photo stays the anchor");
            let on_screen = lay.cells.get(250).unwrap().top() - top;
            assert!((on_screen - start_dy).abs() < 0.5, "step {step}: moved from {start_dy} to {on_screen}");
        }
    }

    #[test]
    fn a_filter_keeps_the_anchor_photo_in_place_and_survives_it_leaving() {
        let ids: Vec<PhotoId> = (1..=400).map(PhotoId).collect();
        let lay = layout(&[1.5; 400], &[(0, 400)], 1000.0, 160.0, false);
        let view = Rect::from_min_size(pos2(0.0, lay.cells.get(200).unwrap().top() - 100.0), vec2(1000.0, 600.0));
        let a = GridAnchor::follow(None, (0, 400, 0), &ids, &lay, view, None).unwrap();
        // every other photo filtered out
        let kept: Vec<PhotoId> = ids.iter().copied().filter(|p| p.0 % 2 == a.photo.0 % 2).collect();
        let lay2 = layout(&vec![1.5; kept.len()], &[(0, kept.len())], 1000.0, 160.0, false);
        let y = a.reflow_offset((1, kept.len(), 0), &kept, &lay2).unwrap();
        let i = kept.iter().position(|p| *p == a.photo).unwrap();
        assert!((lay2.cells.get(i).unwrap().top() - y - a.dy).abs() < 0.5);
        // anchor filtered out: no jump, and a new one is picked
        let none: Vec<PhotoId> = ids.iter().copied().filter(|p| *p != a.photo).collect();
        assert!(a.reflow_offset((2, none.len(), 0), &none, &lay).is_none());
        assert!(GridAnchor::follow(Some(a), (2, none.len(), 0), &none, &lay, view, None).is_some());
        assert!(GridAnchor::follow(None, (3, 0, 0), &[], &layout(&[], &[], 1000.0, 160.0, false), view, None).is_none());
    }

    /// Among several sources shown, the grid neither groups by Recently Added's import date nor shows the first
    /// collection's publish sections: the view is the sources' together.
    #[test]
    fn several_sources_shown_take_neither_the_import_date_grouping_nor_the_first_collections_sections() {
        let mut s = lcc_engine::Session::new();
        let a = s.execute("album.create", &serde_json::json!({"name": "A"})).unwrap()["id"].as_u64().unwrap();
        s.execute("library.source", &serde_json::json!({"kind": "recentlyAdded"})).unwrap();
        assert_eq!(group_key(&s), Some(SortKey::ImportDate), "Recently Added alone groups by import date");
        s.execute("library.source", &serde_json::json!({"sources": [{"kind": "recentlyAdded"}, {"kind": "album", "id": a}]})).unwrap();
        assert_eq!(group_key(&s), Some(s.sort.key), "with a collection: the sort's key");
        s.execute("library.source", &serde_json::json!({"kind": "album", "id": a})).unwrap();
        assert_eq!(sections_album(&s), Some(lcc_catalog::AlbumId(a)), "a collection alone");
        s.execute("library.source", &serde_json::json!({"sources": [{"kind": "album", "id": a}, {"kind": "picks"}]})).unwrap();
        assert_eq!(sections_album(&s), None, "the first of several");
    }

    #[test]
    fn the_same_photo_in_another_source_scrolls_into_view() {
        let id = PhotoId(3);
        let all = lcc_engine::LibrarySource::All;
        let album = lcc_engine::LibrarySource::Album(lcc_catalog::AlbumId(9));
        assert!(!follow_changed(Some(id), all, 4, Some(id), all, 5));
        assert!(follow_changed(Some(id), all, 4, Some(id), album, 5));
    }

    #[test]
    fn ungrouped_justified_rows_fill_the_width() {
        let aspects = [1.5f32, 1.5, 0.66, 1.0, 1.5, 1.5, 1.5];
        let l = layout(&aspects, &[], 600.0, 150.0, false);
        assert!(l.headers.is_empty());
        assert_eq!(l.cells.len(), aspects.len());
        // full rows end at the right edge; rows are at most the target height
        let first_row: Vec<&Rect> = l.cells.iter().filter(|c| (c.top() - l.cells[0].top()).abs() < 0.01).collect();
        assert!(first_row.len() >= 2);
        assert!((first_row.last().unwrap().right() - 604.0).abs() < 0.5, "{first_row:?}");
        assert!(first_row.iter().all(|c| c.height() <= 150.0 + 0.01));
        let last = l.cells.last().unwrap();
        assert!(last.right() <= 604.0 + 0.5);
        assert!((l.height - (last.bottom() + 6.0)).abs() < 0.01);
    }

    #[test]
    fn a_pinch_scales_the_size_within_the_layouts_range() {
        // fingers apart: bigger; together: smaller
        assert!((pinch_size(200.0, 1.1, 45.0, 480.0) - 220.0).abs() < 1e-3);
        assert!((pinch_size(200.0, 0.5, 45.0, 480.0) - 100.0).abs() < 1e-3);
        // the phone's range reaches 45 points (about eight columns on 390 points); the desktop's stops at 90
        assert_eq!(pinch_size(60.0, 0.2, crate::state::THUMB_SIZE_MIN_PHONE, 480.0), 45.0);
        assert_eq!(pinch_size(100.0, 0.2, crate::state::THUMB_SIZE_MIN, 480.0), 90.0);
        // and the top: the Photo Grid's cut-off
        assert_eq!(pinch_size(300.0, 3.0, 45.0, 320.0), 320.0);
        // a size above the cut-off comes down to it first
        assert!(pinch_size(480.0, 0.9, 45.0, 320.0) < 320.0);
        // nonsense changes nothing
        for z in [f32::NAN, f32::INFINITY, 0.0, -1.0] {
            assert_eq!(pinch_size(200.0, z, 45.0, 480.0), 200.0, "{z}");
        }
    }

    #[test]
    fn a_pinch_keeps_the_photo_under_the_fingers_where_it_was_on_screen() {
        let ids: Vec<PhotoId> = (0..400).map(PhotoId).collect();
        let spans = [(0, 400)];
        let width = 390.0;
        let before = layout(&vec![1.0; 400], &spans, width, 130.0, true);
        // fingers on a point a quarter down a cell in the middle of the view, scrolled 900 down
        let top = 900.0;
        let centre = pos2(200.0, 250.0);
        let p = pos2(centre.x, centre.y + top);
        let i = pinch_pick(&before.cells, p).expect("a cell");
        let cell = before.cells[i];
        assert!(cell.contains(p), "the point is in the cell it picks");
        let frac = (p.y - cell.top()) / cell.height();
        let view_dy = p.y - top;
        for size in [45.0, 70.0, 90.0, 130.0, 200.0, 330.0] {
            let after = layout(&vec![1.0; 400], &spans, width, size, true);
            let to = pinch_offset(after.cells[i], frac, view_dy);
            let c = after.cells[i];
            let on_screen = c.top() + frac * c.height() - to;
            assert!((on_screen - centre.y).abs() < 0.01 || to == 0.0, "{size}: the held point stays {on_screen} vs {}", centre.y);
        }
        // eight columns at the phone's minimum
        let small = layout(&vec![1.0; 400], &spans, width, crate::state::THUMB_SIZE_MIN_PHONE, true);
        let per_row = small.rows.first().map_or(0, |r| r.end - r.start);
        assert!(per_row >= 8, "{per_row} columns at the phone minimum");
        // nearest cell outside any cell
        assert_eq!(pinch_pick(&before.cells, pos2(-50.0, -50.0)), Some(0));
        assert_eq!(pinch_pick(&[], pos2(0.0, 0.0)), None);
        assert_eq!(ids.len(), 400);
    }

    #[test]
    fn auto_grouping_stays_sensible_at_the_phones_small_sizes() {
        for size in [45.0, 60.0, 89.0, 100.0] {
            assert_eq!(resolve_group(GroupBy::Auto, size), GroupBy::Year, "{size}");
        }
        assert_eq!(resolve_group(GroupBy::Auto, 120.0), GroupBy::Month);
        assert_eq!(resolve_group(GroupBy::Auto, 220.0), GroupBy::Day);
        assert_eq!(resolve_group(GroupBy::Day, 45.0), GroupBy::Day, "a chosen grouping is kept");
    }

    /// A computer's grid, the Modern layout's included, keeps the desktop's smallest thumbnail size
    /// (what the size keys and menus step down to) and the "1,234 / 2,233" position label; only the
    /// phone's Modern layout reaches 45 points and shows the date label by its fast-scroll handle.
    #[test]
    fn only_the_phones_grid_has_the_small_minimum_and_the_date_label() {
        assert_eq!(thumb_min_for(false), crate::state::THUMB_SIZE_MIN);
        assert_eq!(thumb_min_for(true), crate::state::THUMB_SIZE_MIN_PHONE);
        assert!(!date_label(true, false), "a computer's Modern grid: the position label");
        assert!(!date_label(false, false) && !date_label(false, true), "Classic: the position label");
        assert!(date_label(true, true), "the phone's: the date label");
    }

    #[test]
    fn the_scroll_label_names_the_group_at_the_top_of_the_view() {
        let run = |key: &str, start, count| DateRun { key: key.into(), label: String::new(), start, count };
        let runs = vec![run("2018-03-12", 0, 30), run("2018-03-02", 30, 12), run("", 42, 6)];
        let spans: Vec<(usize, usize)> = runs.iter().map(|r| (r.start, r.count)).collect();
        let lay = layout(&[1.0; 48], &spans, 390.0, 130.0, true);
        let at = |top: f32| scroll_date_key(&runs, &lay.rows, top);
        assert_eq!(at(0.0), Some("2018-03-12"));
        assert_eq!(at(lay.rows[lay.rows.len() - 1].top), Some(""), "photos without a date");
        let second = lay.rows.iter().find(|r| r.start == 30).expect("the second group's first row");
        assert_eq!(at(second.top), Some("2018-03-02"));
        let before = lay.rows.iter().find(|r| r.end == 30).expect("the first group's last row");
        assert_eq!(at(before.bottom - 1.0), Some("2018-03-12"), "still in the first group's last row");
        assert_eq!(at(before.bottom + 1.0), Some("2018-03-02"), "the second group's header reaches the view: its photos are next");
        // past the end: the last group; no rows or groups: nothing
        assert_eq!(at(1.0e6), Some(""));
        assert_eq!(scroll_date_key(&runs, &[], 0.0), None);
        assert_eq!(scroll_date_key(&[], &lay.rows, 0.0), None);
        assert_eq!(crate::i18n::date_pill("2018-03-12").map(|s| s.is_empty()), Some(false));
    }

    #[test]
    fn groups_start_new_rows_below_their_headers() {
        let aspects = [1.5f32; 7];
        let l = layout(&aspects, &[(0, 2), (2, 5)], 1000.0, 200.0, false);
        assert_eq!(l.headers.len(), 2);
        assert_eq!(l.headers[0].top(), 4.0);
        assert_eq!(l.headers[0].height(), HEADER_H);
        // group 1: two photos in a short row below its header (not stretched)
        assert_eq!(l.cells[0].top(), l.headers[0].bottom());
        assert!((l.cells[0].height() - 200.0).abs() < 0.01);
        assert_eq!(l.cells[1].top(), l.cells[0].top());
        // group 2 starts on a new row below its own header, after group 1's photos
        assert!(l.headers[1].top() >= l.cells[1].bottom());
        assert_eq!(l.cells[2].top(), l.headers[1].bottom());
        assert!((l.cells[2].left() - 4.0).abs() < 0.01, "a group's first photo starts the row");
        for c in &l.cells[2..] {
            assert!(c.top() >= l.headers[1].bottom());
        }
        // every photo has a cell; nothing overlaps
        for (i, a) in l.cells.iter().enumerate() {
            assert!(a.width() > 0.0);
            for b in &l.cells[i + 1..] {
                assert!(!a.shrink(0.5).intersects(b.shrink(0.5)), "{a:?} {b:?}");
            }
            for h in &l.headers {
                assert!(!a.shrink(0.5).intersects(*h));
            }
        }
    }

    /// The row index covers every cell once, in order and top to bottom, so the visible cells
    /// are found by binary search.
    #[test]
    fn rows_index_every_cell_top_to_bottom() {
        let aspects: Vec<f32> = (0..500).map(|i| [1.5f32, 0.66, 1.0, 1.78][i % 4]).collect();
        let groups = [(0, 7), (7, 200), (207, 1), (208, 292)];
        for square in [false, true] {
            let l = layout(&aspects, &groups, 900.0, 140.0, square);
            let mut next = 0;
            for (k, row) in l.rows.iter().enumerate() {
                assert_eq!(row.start, next, "rows are contiguous");
                assert!(row.end > row.start);
                for c in &l.cells[row.start..row.end] {
                    assert!((c.top() - row.top).abs() < 0.01 && (c.bottom() - row.bottom).abs() < 0.01, "{c:?} {row:?}");
                }
                if let Some(prev) = k.checked_sub(1).map(|p| l.rows[p]) {
                    assert!(row.top > prev.bottom, "{prev:?} {row:?}");
                }
                next = row.end;
            }
            assert_eq!(next, aspects.len());
            // the binary search finds exactly the cells a linear scan does
            for (top, bottom) in [(0.0, 300.0), (1234.0, 2100.0), (l.height - 50.0, l.height + 900.0), (-500.0, -1.0)] {
                let band = Rect::from_min_max(pos2(0.0, top), pos2(2000.0, bottom));
                let want: Vec<usize> = (0..aspects.len()).filter(|i| l.cells[*i].intersects(band)).collect();
                let got: Vec<usize> = rows_between(&l.rows, top, bottom).iter().flat_map(|r| r.start..r.end).collect();
                assert_eq!(got, want, "square {square} {top}..{bottom}");
            }
        }
    }

    #[test]
    fn square_grid_groups_and_auto_levels() {
        let l = layout(&[1.0; 5], &[(0, 3), (3, 2)], 400.0, 100.0, true);
        // 4 columns: group 1 fills 3 cells of a row, group 2 starts a new row
        assert_eq!(l.cells[0].top(), l.cells[2].top());
        assert_eq!(l.cells[3].left(), 4.0);
        assert!(l.cells[3].top() > l.cells[0].bottom() + HEADER_H - 1.0);
        assert!((l.cells[0].width() - l.cells[0].height()).abs() < 0.01);
        assert_eq!(resolve_group(GroupBy::Auto, 220.0), GroupBy::Day);
        assert_eq!(resolve_group(GroupBy::Auto, 120.0), GroupBy::Month);
        assert_eq!(resolve_group(GroupBy::Auto, 90.0), GroupBy::Year);
        assert_eq!(resolve_group(GroupBy::None, 220.0), GroupBy::None);
        assert_eq!(resolve_group(GroupBy::Year, 400.0), GroupBy::Year);
    }

    /// With one photo per group every row ends its group, so nothing constrains the thumbnail size:
    /// the cut-off stays at the top instead of collapsing to the smallest size (which, with `Auto`
    /// grouping, would also drop the granularity to months or years).
    #[test]
    fn a_grid_of_one_photo_per_group_has_no_cut_off() {
        let runs = Arc::new(vec![
            DateRun { key: "2026-03-01".into(), label: String::new(), start: 0, count: 1 },
            DateRun { key: "2026-03-09".into(), label: String::new(), start: 1, count: 1 },
            DateRun { key: "2026-03-17".into(), label: String::new(), start: 2, count: 1 },
        ]);
        let cut = photo_cut(None, &[1.5, 1.5, 1.5], 1000.0, 0.0, &runs);
        assert_eq!(cut, crate::state::THUMB_SIZE_MAX);
        // a group with more than one row still constrains the size
        let shared = Arc::new(vec![DateRun { key: "2026-03".into(), label: String::new(), start: 0, count: 3 }]);
        let cut = photo_cut(None, &[1.5, 1.5, 1.5], 1000.0, 0.0, &shared);
        assert!(cut < crate::state::THUMB_SIZE_MAX, "{cut}");
    }

    /// The Compact strip under the thumbnails adds the same height to every cell and keeps the
    /// pictures' widths: the marks sit under the picture, never over it.
    #[test]
    fn a_footer_grows_each_cell_under_its_picture() {
        let aspects = [1.5, 0.66, 1.0, 1.5, 1.5];
        for square in [false, true] {
            let plain = layout(&aspects, &[], 600.0, 150.0, square);
            let under = layout_with_footer(&aspects, &[], 600.0, 150.0, square, BADGE_STRIP);
            for (a, b) in plain.cells.iter().zip(&under.cells) {
                // (square cells with a foot stand 4 apart instead of 1, so their columns are a touch narrower)
                assert!(square || (b.width() - a.width()).abs() < 1e-3);
                assert!(!square || (b.width() - a.width()).abs() < 3.0);
                if square {
                    // the picture stays square and the foot is added under it
                    assert!((b.height() - b.width() - BADGE_STRIP).abs() < 1e-3);
                } else {
                    assert!((b.height() - a.height() - BADGE_STRIP).abs() < 1e-3);
                }
            }
            for w in under.rows.windows(2) {
                assert!(w[1].top >= w[0].bottom, "rows don't overlap");
            }
            assert_eq!(layout_with_footer(&aspects, &[], 600.0, 150.0, square, f32::NAN).cells, plain.cells);
        }
    }

    /// In every theme the Compact cell levels are unselected < pick < selected < active (a
    /// selection of picks still reads as selected), each step plainly visible.
    #[test]
    fn cell_levels_keep_picks_below_the_selection_in_every_theme() {
        use crate::theme::{ThemeKind, Tokens};
        use lcc_engine::SelectionState as S;
        for kind in ThemeKind::ALL {
            let t = Tokens::for_kind(kind);
            // distance from the unselected cell, whichever way the theme brightens
            let d = |c: Color32| (i32::from(c.r()) - i32::from(t.cell.r())).abs();
            let pick = d(cell_fill(&t, S::NotSelected, Flag::Pick, false, t.cell));
            let selected = d(cell_fill(&t, S::Selected, Flag::Pick, false, t.cell));
            let active = d(cell_fill(&t, S::Active, Flag::None, false, t.cell));
            assert!(pick < 16, "{kind:?}: a pick is only a touch lighter ({pick})");
            assert!(selected >= pick + 20, "{kind:?}: selected ({selected}) is well above a pick ({pick})");
            assert!(active >= selected + 16, "{kind:?}: active ({active}) is above selected ({selected})");
        }
    }

    /// A rejected photo's foot is black and its flag mark white, at least 3:1 against the foot.
    #[test]
    fn a_rejected_photos_mark_reads_on_its_black_foot() {
        use serde_json::json;
        let t = std::time::Duration::from_secs(20);
        let app = crate::LccApp::new(lcc_engine::Session::with_demo(), crate::Services { png: None, ..Default::default() });
        let mut h = crate::headless::Headless::new(app, [1400.0, 900.0], 1.0);
        h.settle(std::time::Duration::from_secs(120));
        for (method, params) in
            [("engine.execute", json!({"command": "view.compactLayout", "params": {"on": true}})), ("ui.set", json!({"view": "photoGrid"}))]
        {
            let r = h.request(method, params, t);
            assert_eq!(r["ok"], true, "{method}: {r}");
        }
        h.settle(std::time::Duration::from_secs(120));
        h.step();
        // a photo in the grid's top row that isn't the active one (its strip in plain view)
        let active = h.app.session.active().map(|p| p.0);
        let (id, _) = h
            .app
            .widgets
            .iter()
            .filter_map(|(w, r)| w.strip_prefix("cellmarks:").and_then(|n| n.parse::<u64>().ok()).map(|n| (n, *r)))
            .filter(|(n, _)| Some(*n) != active)
            .min_by(|a, b| (a.1.top(), a.1.left()).partial_cmp(&(b.1.top(), b.1.left())).unwrap_or(std::cmp::Ordering::Equal))
            .expect("a photo's strip");
        let r = h.request("engine.execute", json!({"command": "photo.flag", "params": {"flag": "reject", "ids": [id]}}), t);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(std::time::Duration::from_secs(120));
        h.step();
        let marks = h.app.widgets.iter().find(|(w, _)| *w == format!("cellmarks:{id}")).map(|(_, r)| *r).expect("the rejected photo's strip");
        let image = h.paint();
        let w = image.size[0];
        let px = |x: f32, y: f32| image.pixels[y.round() as usize * w + x.round() as usize];
        // relative luminance (WCAG)
        let lum = |c: Color32| {
            let lin = |v: u8| {
                let v = f32::from(v) / 255.0;
                if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
        };
        // the new look: a reject stands on a black foot, its mark white (flag style A)
        let (x0, y) = (marks.left(), marks.center().y);
        let foot = lum(px(x0 - 3.0, y));
        let mut bright = 0.0f32;
        for yy in (y - 6.0).round() as i32..(y + 6.0).round() as i32 {
            for xx in x0.round() as i32..(x0 + 12.0).round() as i32 {
                bright = bright.max(lum(px(xx as f32, yy as f32)));
            }
        }
        let contrast = (bright + 0.05) / (foot + 0.05);
        assert!(foot < 0.02, "the foot of a rejected photo is black ({foot:.3})");
        assert!(contrast >= 3.0, "the reject mark stands out from its foot ({contrast:.2}:1)");
    }

    /// A cell too small for a glow gets none; any other gets one inside it.
    #[test]
    fn the_flag_glow_stays_inside_its_cell() {
        let cell = Rect::from_min_size(pos2(10.0, 10.0), vec2(120.0, 90.0));
        let g = flag_glow_rect(cell).expect("a glow");
        assert!(cell.contains_rect(g));
        assert!(g.bottom() < cell.bottom() && g.left() > cell.left() && g.right() < cell.right());
        assert!(flag_glow_rect(Rect::from_min_size(pos2(0.0, 0.0), vec2(4.0, 2.0))).is_none());
    }

    /// The Compact strip's flags are one shape (OneSlips LR-FLAGS): a pick is a solid flag, a reject the same solid
    /// flag with a bold cross below its banner, so they differ in shape, not only in colour; both are bold enough to
    /// read at a glance (the reject no longer a thin struck-through outline).
    #[test]
    fn compact_pick_and_reject_marks_differ_in_shape() {
        // lit pixels of the mark drawn white at 40 pt: whole icon, and lower-right quarter (under the banner)
        let ink = |icon: Icon| {
            let mut view = crate::headless::HeadlessView::new();
            let raw = crate::headless::HeadlessView::raw_input(vec2(40.0, 40.0), 1.0, 0.0, vec![]);
            view.run(raw, |ui| {
                ui.painter().rect_filled(ui.max_rect(), 0.0, Color32::BLACK);
                paint(ui.painter(), Rect::from_min_size(pos2(0.0, 0.0), vec2(40.0, 40.0)), icon, Color32::WHITE);
            });
            let image = view.paint(&Default::default());
            let w = image.size[0];
            let lit = |p: &Color32| p.r() > 100;
            let all = image.pixels.iter().filter(|p| lit(p)).count();
            let corner = image.pixels.iter().enumerate().filter(|(i, p)| i % w >= w / 2 && i / w >= image.size[1] * 6 / 10 && lit(p)).count();
            // the middle of the banner (grid point 9, 6.4 of 20, at 2 pixels a point)
            let middle = image.pixels.get(13 * w + 18).is_some_and(lit);
            (all, corner, middle)
        };
        let pick = flag_mark_icon(Flag::Pick).expect("a pick has a mark");
        let reject = flag_mark_icon(Flag::Reject).expect("a reject has a mark");
        assert!(flag_mark_icon(Flag::None).is_none(), "an unflagged photo has no mark in the strip");
        let (pick_all, pick_corner, pick_middle) = ink(pick);
        let (reject_all, reject_corner, reject_middle) = ink(reject);
        assert!(pick_corner < 5, "nothing under the pick's banner ({pick_corner})");
        assert!(reject_corner > 30, "the reject's cross sits under its banner ({reject_corner})");
        // the banner is solid in both, where an outline is hollow
        let (outline, _, outline_middle) = ink(Icon::FlagMarkNone);
        assert!(pick_middle && reject_middle && !outline_middle, "solid banners, a hollow outline");
        assert!(pick_all > outline, "the pick's banner is filled ({pick_all} vs outline {outline})");
        assert!(reject_all > pick_all, "the reject adds its cross to the solid flag");
    }
}
