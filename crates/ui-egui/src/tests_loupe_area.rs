//! At 1:1 the loupe renders what is on screen and nothing else: one window after an edit, only the
//! tiles that came into view after a pan, and the same pixels a full-size render has there.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use lcc_catalog::{Op, Photo, PhotoId, Source};
use lcc_engine::media::{RenderJob, RenderResult};
use lcc_engine::pipeline::PixelWindow;
use serde_json::json;

use crate::headless::Headless;
use crate::region::{TILE, WINDOW_DRAFT_PIXELS, accurate_part, margin_for};
use crate::render::{PANE_AFTER, RenderOffload, Slot};
use crate::state::{ViewMode, Zoom};
use crate::{LccApp, Services};

const TIMEOUT: Duration = Duration::from_secs(120);
const NATIVE: [usize; 2] = [3200, 2400];
const CANVAS: [f32; 2] = [800.0, 600.0];

pub(crate) type Asked = Rc<RefCell<(Vec<(Slot, RenderJob)>, Vec<(Slot, RenderJob)>)>>;

struct Record(Asked);

impl RenderOffload for Record {
    fn try_start(&mut self, slot: Slot, job: RenderJob) -> Option<RenderJob> {
        let mut work = self.0.borrow_mut();
        work.0.push((slot, job.clone()));
        work.1.push((slot, job));
        None
    }

    fn finished(&mut self) -> Vec<(Slot, RenderResult, f64)> {
        let running = std::mem::take(&mut self.0.borrow_mut().1);
        running.into_iter().map(|(slot, job)| (slot, job.run(), 1.0)).collect()
    }
}

/// A 7.7 MP photo of fine detail, open at 1:1.
pub(crate) fn zoomed() -> (Headless, Asked) {
    zoomed_in(CANVAS)
}

/// [`zoomed`] in a window of `canvas` points.
fn zoomed_in(canvas: [f32; 2]) -> (Headless, Asked) {
    zoomed_with(canvas, None)
}

/// [`zoomed_in`], or with `display` as the monitor profile and colours far outside sRGB in the photo.
fn zoomed_with(canvas: [f32; 2], display: Option<Arc<lcc_engine::display::Display>>) -> (Headless, Asked) {
    let wide = display.is_some();
    let mut session = lcc_engine::Session::new();
    session.media.file_loader = Some(Arc::new(move |_, _, _| {
        let [w, h] = NATIVE;
        let mut image = lcc_raster::Rgb32f::new(w, h);
        for (i, pixel) in image.data.iter_mut().enumerate() {
            let (x, y) = (i % w, i / w);
            let stripe = if (x / 5 + y / 7) % 2 == 0 { 0.08 } else { 0.55 };
            let ramp = (x as f32 / w as f32) * 0.35 + (y as f32 / h as f32) * 0.1;
            *pixel = [stripe + ramp, stripe * 0.8 + ramp + (x % 11) as f32 * 0.006, stripe * 0.6 + ramp + (y % 13) as f32 * 0.005];
            if wide {
                *pixel = [0.02 + ramp * 0.1, stripe + ramp, 0.03 + (x % 11) as f32 * 0.002];
            }
        }
        Ok((image, Default::default()))
    }));
    let photo = Photo::new(
        PhotoId(1),
        Source::File { path: "loupe-area.jpg".into() },
        "loupe-area.jpg",
        "JPEG",
        NATIVE[0] as u32,
        NATIVE[1] as u32,
        "2026-12-11",
    );
    session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    session.selection = lcc_engine::Selection::single(PhotoId(1));
    let mut app = LccApp::new(session, Services { png: None, ..Default::default() });
    app.ui.view = ViewMode::Detail;
    app.ui.right = crate::state::RightPanel::None;
    app.ui.filmstrip = false;
    app.renderer.keep_pixels = true;
    let work = Asked::default();
    app.renderer.set_offload(Box::new(Record(work.clone())));
    let mut h = Headless::new(app, canvas, 1.0);
    assert!(h.settle(TIMEOUT));
    // (after the first frame, which applies the settings' profile: none)
    h.app.renderer.set_display(display);
    assert!(h.settle(TIMEOUT));
    h.app.ui.zoom = Zoom::Percent(100.0);
    assert!(h.settle(TIMEOUT));
    (h, work)
}

/// The renders of parts of the zoomed frame asked for since `from`.
fn parts(work: &Asked, from: usize) -> Vec<(Slot, PixelWindow)> {
    work.borrow()
        .0
        .iter()
        .skip(from)
        .filter(|(s, _)| matches!(s, Slot::Window(_) | Slot::Tile { .. }))
        .filter_map(|(s, j)| Some((*s, j.request.window?)))
        .collect()
}

fn asked(work: &Asked) -> usize {
    work.borrow().0.len()
}

fn pixels(w: PixelWindow) -> usize {
    w.w * w.h
}

/// The most one render of the view may hold: the canvas, a tile of rounding each side, and the
/// context around it.
fn view_bound() -> usize {
    let around = 2 * (margin_for(NATIVE[0]) + TILE);
    (CANVAS[0] as usize + around) * (CANVAS[1] as usize + around)
}

fn set(h: &mut Headless, control: &str, value: f64) {
    h.app.session.execute("develop.set", &json!({"control": control, "value": value})).unwrap();
}

#[test]
fn an_edit_at_one_to_one_renders_one_window_of_what_is_on_screen() {
    let (mut h, work) = zoomed();
    let first = parts(&work, 0);
    assert_eq!(first.len(), 1, "zooming in renders the view once: {first:?}");
    for (n, (control, value)) in [("light.exposure", 0.4), ("light.shadows", 30.0), ("light.highlights", -40.0)].into_iter().enumerate() {
        let from = asked(&work);
        set(&mut h, control, value);
        assert!(h.settle(TIMEOUT));
        let made = parts(&work, from);
        assert_eq!(made.len(), 1, "edit {n}: one render of the view, no tiles beside it: {made:?}");
        let (slot, window) = made[0];
        assert_eq!(slot, Slot::Window(PANE_AFTER));
        assert!(pixels(window) <= view_bound(), "edit {n}: {} px rendered for the view", pixels(window));
        assert!(pixels(window) < NATIVE[0] * NATIVE[1] / 2, "edit {n}: {} px of {} px", pixels(window), NATIVE[0] * NATIVE[1]);
    }
}

#[test]
fn a_pan_at_one_to_one_renders_only_what_came_into_view() {
    let (mut h, work) = zoomed();
    let held: Vec<_> = h.app.renderer.tiles.keys().copied().collect();
    let first = parts(&work, 0)[0].1;
    let start = h.app.ui.pan;

    // about a third of the canvas to the right
    let from = asked(&work);
    h.app.ui.pan = (start.0 + 280.0 / NATIVE[0] as f32, start.1);
    assert!(h.settle(TIMEOUT));
    let made = parts(&work, from);
    assert!(!made.is_empty(), "new columns came into view");
    for (slot, window) in &made {
        assert!(matches!(slot, Slot::Tile { .. }), "a pan renders strips of tiles, not the view again: {slot:?}");
        assert!(pixels(*window) < pixels(first), "{window:?} against the view's {first:?}");
        // nothing a render is kept for was there already
        let kept = accurate_part(held[0].full, *window).unwrap();
        for k in &held {
            let r = crate::region::tile_rect(k.full, TILE, k.tile).unwrap();
            let again = r.x < kept.x + kept.w && r.x + r.w > kept.x && r.y < kept.y + kept.h && r.y + r.h > kept.y;
            assert!(!again, "tile {:?} was rendered already", k.tile);
        }
    }

    // and back: all of it is still there
    let from = asked(&work);
    h.app.ui.pan = start;
    assert!(h.settle(TIMEOUT));
    assert_eq!(parts(&work, from), vec![], "going back renders nothing");
}

#[test]
fn an_undone_edit_at_one_to_one_needs_no_render() {
    let (mut h, work) = zoomed();
    set(&mut h, "light.exposure", 0.5);
    assert!(h.settle(TIMEOUT));
    let from = asked(&work);
    h.app.session.execute("edit.undo", &json!({})).unwrap();
    assert!(h.settle(TIMEOUT));
    assert_eq!(parts(&work, from), vec![], "the tiles of the earlier look are still there");
}

#[test]
fn a_drag_at_one_to_one_drafts_a_big_view_smaller_and_sharpens_when_held() {
    let (mut h, work) = zoomed_in([1600.0, 1200.0]);
    h.app.still_refine.never = true;
    h.app.session.begin_interaction("Exposure").unwrap();
    let from = asked(&work);
    set(&mut h, "light.exposure", 0.4);
    assert!(h.settle(TIMEOUT));
    let view = h.app.region_view.expect("a zoomed view");
    assert_eq!(view.full, (NATIVE[0], NATIVE[1]), "the view stays at 1:1");
    let drafts = parts(&work, from);
    assert!(!drafts.is_empty(), "the drag is drafted");
    for (slot, window) in &drafts {
        assert_eq!(*slot, Slot::Window(PANE_AFTER));
        assert!(pixels(*window) <= WINDOW_DRAFT_PIXELS, "{} px for a slider step", pixels(*window));
    }
    let (_, g) = h.app.renderer.window_texture(PANE_AFTER).expect("the draft arrived");
    assert!(!g.full_quality);
    assert_eq!(g.full, (NATIVE[0] / 2, NATIVE[1] / 2), "drafted at half size");

    // the slider held still: the view sharpens without being let go
    h.app.still_refine.never = false;
    let sharp = |h: &Headless| h.app.renderer.window_texture(PANE_AFTER).is_some_and(|(_, g)| g.full_quality && g.full == view.full);
    assert!(h.step_until(TIMEOUT, |h| sharp(h)), "held still, the view sharpens");
    assert!(h.settle(TIMEOUT));
    let from = asked(&work);
    h.app.session.end_interaction().unwrap();
    assert!(h.settle(TIMEOUT));
    assert_eq!(parts(&work, from), vec![], "letting go renders nothing again");
}

/// Renders that finish only when the test lets them through.
#[derive(Default)]
struct Gate {
    started: Vec<(Slot, RenderJob)>,
    open: Vec<(Slot, RenderJob)>,
}

struct Gated(Rc<RefCell<Gate>>);

impl RenderOffload for Gated {
    fn try_start(&mut self, slot: Slot, job: RenderJob) -> Option<RenderJob> {
        self.0.borrow_mut().started.push((slot, job));
        None
    }

    fn finished(&mut self) -> Vec<(Slot, RenderResult, f64)> {
        let open = std::mem::take(&mut self.0.borrow_mut().open);
        open.into_iter().map(|(slot, job)| (slot, job.run(), 1.0)).collect()
    }
}

#[test]
fn a_slow_render_is_shown_even_after_a_hundred_more_slider_steps() {
    let (mut h, _) = zoomed();
    let gate = Rc::new(RefCell::new(Gate::default()));
    h.app.renderer.set_offload(Box::new(Gated(gate.clone())));
    h.app.still_refine.never = true;
    h.app.session.begin_interaction("Exposure").unwrap();
    for tick in 1..=100 {
        set(&mut h, "light.exposure", f64::from(tick) * 0.01);
        h.step();
    }
    let first = gate.borrow().started.iter().find(|(s, _)| matches!(s, Slot::Window(_))).cloned().expect("the drag asked for a window");
    let key = first.1.key;
    gate.borrow_mut().open.push(first);
    h.step();
    assert_eq!(h.app.renderer.window_texture(PANE_AFTER).map(|(t, _)| t.key), Some(key), "the picture follows the drag");
}

/// Zoomed views were rendered in sRGB and then converted to the monitor profile, so a wide monitor showed nothing
/// beyond sRGB once zoomed in.
#[test]
fn a_zoomed_view_is_rendered_for_the_monitor_profile() {
    let icc = lcc_codecs::icc::write_named(lcc_codecs::NamedSpace::DisplayP3);
    let display = Arc::new(lcc_engine::display::Display::from_bytes("made up", &icc).unwrap());
    let (mut h, work) = zoomed_with(CANVAS, Some(display.clone()));
    // a pan, so that some tiles come from a strip rather than the window
    let start = h.app.ui.pan;
    h.app.ui.pan = (start.0 + 300.0 / NATIVE[0] as f32, start.1 + 200.0 / NATIVE[1] as f32);
    assert!(h.settle(TIMEOUT));
    let zoomed: Vec<_> = work
        .borrow()
        .0
        .iter()
        .filter(|(s, _)| matches!(s, Slot::Window(_) | Slot::Tile { .. }))
        .map(|(_, j)| j.request.display.map(|d| d.id))
        .collect();
    assert!(zoomed.len() >= 2 && zoomed.iter().all(|d| *d == Some(display.space.id)), "{zoomed:?}");

    let view = h.app.region_view.expect("a zoomed view");
    let mut job = || h.app.session.render_job(PhotoId(1), view.full.0, view.full.1, false, true).unwrap();
    let (wide, narrow) = (job().with_display(Some(display.clone())).run(), job().run());
    let (wide, mut narrow) = (wide.rendered.unwrap().image, narrow.rendered.unwrap().image);
    display.profile.from_srgb(&mut narrow).unwrap();
    let (mut worst, mut beyond, mut checked) = (0u8, 0u8, 0);
    for (key, tex) in h.app.renderer.tiles.iter().filter(|(k, _)| k.photo == view.photo && k.look == view.settings && k.full == view.full) {
        let r = crate::region::tile_rect(view.full, view.tile, key.tile).unwrap();
        let px = tex.pixels.as_ref().expect("kept pixels");
        for y in 0..r.h {
            for x in 0..r.w {
                let (a, i) = (px.pixels[y * r.w + x].to_array(), (r.y + y) * wide.width + r.x + x);
                for c in 0..3 {
                    worst = worst.max(a[c].abs_diff(wide.data[i][c]));
                    beyond = beyond.max(wide.data[i][c].abs_diff(narrow.data[i][c]));
                }
            }
        }
        checked += 1;
    }
    assert!(beyond > 20, "the photo needs colours sRGB can't hold: {beyond}");
    assert!(checked >= 12 && worst <= 2, "{checked} tiles, {worst} levels from the render for the monitor");
}

/// How far the tiles on screen are from the same pixels of a render of the whole photo at its own
/// size (levels of 255), and how many tiles were looked at.
fn tiles_against_full(h: &mut Headless) -> (u8, usize) {
    let view = h.app.region_view.expect("a zoomed view");
    let full = h.app.session.render_job(PhotoId(1), view.full.0, view.full.1, false, true).unwrap().run().rendered.unwrap().image;
    assert_eq!((full.width, full.height), view.full);
    let mut checked = 0;
    let mut worst = 0u8;
    for (key, tex) in h.app.renderer.tiles.iter().filter(|(k, _)| k.photo == view.photo && k.look == view.settings && k.full == view.full) {
        let r = crate::region::tile_rect(view.full, view.tile, key.tile).unwrap();
        let px = tex.pixels.as_ref().expect("kept pixels");
        assert_eq!(px.size, [r.w, r.h]);
        for y in 0..r.h {
            for x in 0..r.w {
                let a = px.pixels[y * r.w + x].to_array();
                let b = full.data[(r.y + y) * full.width + r.x + x];
                worst = worst.max((0..3).map(|c| a[c].abs_diff(b[c])).max().unwrap_or(0));
            }
        }
        checked += 1;
    }
    (worst, checked)
}

/// Every tile on screen holds the pixels a render of the whole photo at its own size has there,
/// with edits that read around each pixel or measure the whole photo.
#[test]
fn the_tiles_at_one_to_one_match_the_full_size_render() {
    let (mut h, _) = zoomed();
    let mut seen = Vec::new();
    let mut allowed = 2;
    for (name, command, params) in [
        ("tone", "develop.set", json!({"values": {"light.exposure": 0.3, "light.highlights": -45.0, "light.shadows": 40.0}})),
        ("clarity", "develop.set", json!({"values": {"effects.clarity": 20.0}})),
        ("texture", "develop.set", json!({"values": {"effects.texture": 15.0}})),
        ("dehaze", "develop.set", json!({"values": {"effects.dehaze": 12.0}})),
        ("detail", "develop.set", json!({"values": {"detail.sharpenAmount": 60.0, "detail.nrLuminance": 30.0, "detail.nrColor": 30.0}})),
        ("mask", "mask.add", json!({"kind": "radial", "center": [0.5, 0.5], "rx": 0.12, "ry": 0.12})),
        ("mask edit", "mask.adjust", json!({"values": {"exposure": 0.6, "clarity": 25.0}})),
        ("spot", "spot.add", json!({"mode": "heal", "points": [[0.52, 0.47]], "size": 0.02})),
    ] {
        h.app.session.execute(command, &params).unwrap_or_else(|e| panic!("{command}: {e}"));
        assert!(h.settle(TIMEOUT));
        // a pan, so that some tiles come from a strip rather than the window
        let start = h.app.ui.pan;
        h.app.ui.pan = (start.0 + 300.0 / NATIVE[0] as f32, start.1 + 200.0 / NATIVE[1] as f32);
        assert!(h.settle(TIMEOUT));
        let (worst, checked) = tiles_against_full(&mut h);
        assert!(checked >= 12, "after {name}: {checked} tiles checked");
        // Dehaze's veil reads further than the margin around a window (its airlight is the whole
        // frame's, but a window sees less of the veil): a few levels on this striped photo, as it
        // was with a tile rendered with the same margin.
        if name == "dehaze" {
            allowed = 6;
        }
        seen.push((name, worst, allowed));
        h.app.ui.pan = start;
        assert!(h.settle(TIMEOUT));
    }
    assert!(
        seen.iter().all(|&(_, worst, allowed)| worst <= allowed),
        "levels a tile differs from the full-size render by, after each edit: {seen:?}"
    );
}
