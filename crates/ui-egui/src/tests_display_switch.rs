//! A change of the monitor profile leaves no view blank: every picture stays until its replacement is there, and none
//! stays in the old colours.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use lcc_codecs::{NamedSpace, icc::write_named};
use lcc_engine::display::Display;
use lcc_engine::media::{RenderJob, RenderResult};
use lcc_engine::pipeline::PixelWindow;

use crate::headless::Headless;
use crate::render::{PANE_AFTER, RenderOffload, Slot};
use crate::state::{BeforeAfter, ViewMode};
use crate::{LccApp, Services};

const SETTLE: Duration = Duration::from_secs(120);

/// Renders wait while `hold` is set, and fail while `fail` is.
#[derive(Clone, Default)]
struct Switches {
    hold: Rc<Cell<bool>>,
    fail: Rc<Cell<bool>>,
    /// The slot of every render started.
    started: Rc<RefCell<Vec<Slot>>>,
}

struct Gate {
    switches: Switches,
    jobs: Vec<(Slot, RenderJob)>,
}

impl RenderOffload for Gate {
    fn try_start(&mut self, slot: Slot, job: RenderJob) -> Option<RenderJob> {
        if self.switches.hold.get() {
            return Some(job);
        }
        self.switches.started.borrow_mut().push(slot);
        self.jobs.push((slot, job));
        None
    }

    fn finished(&mut self) -> Vec<(Slot, RenderResult, f64)> {
        let fail = self.switches.fail.get();
        self.jobs
            .drain(..)
            .map(|(slot, job)| {
                let mut r = job.run();
                if fail {
                    r.rendered = Err("no decoder for this raw".into());
                }
                (slot, r, 0.0)
            })
            .collect()
    }
}

fn profile(space: NamedSpace) -> Option<Arc<Display>> {
    Display::from_bytes("test", &write_named(space)).ok().map(Arc::new)
}

fn demo(view: ViewMode) -> (Headless, Switches) {
    let mut app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app.ui.view = view;
    app.renderer.keep_pixels = true;
    let switches = Switches::default();
    app.renderer.set_offload(Box::new(Gate { switches: switches.clone(), jobs: Vec::new() }));
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    assert!(h.settle(SETTLE));
    (h, switches)
}

type Pictures = HashMap<Slot, Arc<egui::ColorImage>>;

fn pictures(h: &Headless) -> Pictures {
    h.app.renderer.textures.iter().filter_map(|(slot, t)| Some((*slot, t.pixels.clone()?))).collect()
}

fn thumbs(h: &Headless) -> Vec<Slot> {
    h.app.renderer.textures.keys().copied().filter(|s| matches!(s, Slot::Thumb(_))).collect()
}

fn current(h: &Headless, slot: Slot) -> bool {
    h.app.renderer.has_current(slot)
}

fn switch(h: &mut Headless) {
    h.app.renderer.set_display(profile(NamedSpace::ProPhoto));
}

#[test]
fn old_pictures_stay_until_the_new_ones_arrive() {
    let (mut h, switches) = demo(ViewMode::Detail);
    let before = pictures(&h);
    assert!(before.contains_key(&Slot::Main) && !thumbs(&h).is_empty(), "the loupe and the filmstrip");
    switches.hold.set(true);
    switch(&mut h);
    for _ in 0..30 {
        h.step();
        for slot in before.keys() {
            assert!(h.app.renderer.textures.contains_key(slot), "{slot:?} went blank");
        }
        let main = h.app.renderer.textures.get(&Slot::Main).and_then(|t| t.pixels.clone());
        assert_eq!(main.as_ref(), before.get(&Slot::Main), "the old picture until the new one is there");
    }
    assert!(!current(&h, Slot::Main));
    switches.hold.set(false);
    assert!(h.step_until(SETTLE, |h| current(h, Slot::Main) && thumbs(h).iter().all(|&s| current(h, s))));
    let after = pictures(&h);
    assert_ne!(after.get(&Slot::Main), before.get(&Slot::Main));
    for slot in thumbs(&h) {
        assert_ne!(after.get(&slot), before.get(&slot), "{slot:?}");
    }
}

#[test]
fn pictures_off_screen_during_the_change_are_made_again_when_shown() {
    let (mut h, _) = demo(ViewMode::PhotoGrid);
    let before = pictures(&h);
    h.app.ui.view = ViewMode::Detail;
    h.app.ui.filmstrip = false;
    assert!(h.settle(SETTLE));
    switch(&mut h);
    assert_eq!(h.app.renderer.tiny.len(), 0, "no tiny copy from before is shown");
    assert!(h.settle(SETTLE));
    assert!(thumbs(&h).iter().any(|&s| !current(&h, s)), "a thumbnail nobody shows keeps its old picture");
    h.app.ui.view = ViewMode::PhotoGrid;
    assert!(h.step_until(SETTLE, |h| thumbs(h).iter().all(|&s| current(h, s))));
    assert!(h.settle(SETTLE));
    let after = pictures(&h);
    for slot in thumbs(&h) {
        assert_ne!(after.get(&slot), before.get(&slot), "{slot:?}");
    }
}

#[test]
fn a_cancelled_render_is_asked_for_again() {
    let (mut h, switches) = demo(ViewMode::Detail);
    switches.hold.set(true);
    switch(&mut h);
    h.step();
    h.app.renderer.drop_queued(Slot::Main);
    h.app.renderer.forget(Slot::Before);
    h.step();
    switches.hold.set(false);
    assert!(h.step_until(SETTLE, |h| current(h, Slot::Main)));
}

#[test]
fn a_failed_render_leaves_no_picture_in_the_old_colours() {
    let (mut h, switches) = demo(ViewMode::Detail);
    switches.fail.set(true);
    switch(&mut h);
    assert!(h.settle(SETTLE));
    assert!(current(&h, Slot::Main) || !h.app.renderer.textures.contains_key(&Slot::Main));
    for slot in thumbs(&h) {
        assert!(current(&h, slot), "{slot:?}: replaced by the cached picture, or gone");
    }
}

#[test]
fn before_after_and_compare_take_the_new_colours() {
    let (mut h, _) = demo(ViewMode::Detail);
    h.app.ui.before_after = BeforeAfter::SideBySide;
    assert!(h.settle(SETTLE));
    let before = pictures(&h);
    assert!(before.contains_key(&Slot::Before));
    switch(&mut h);
    assert!(h.step_until(SETTLE, |h| current(h, Slot::Main) && current(h, Slot::Before)));
    assert_ne!(pictures(&h).get(&Slot::Before), before.get(&Slot::Before));

    h.app.ui.before_after = BeforeAfter::Off;
    let ids: Vec<_> = h.app.session.visible_cloned().into_iter().take(2).collect();
    h.app.session.selection = lcc_engine::Selection { ids: ids.clone(), active: ids.first().copied() };
    h.app.ui.view = ViewMode::Compare;
    assert!(h.settle(SETTLE));
    let views = |h: &Headless| h.app.renderer.textures.keys().copied().filter(|s| matches!(s, Slot::Compare(_))).collect::<Vec<_>>();
    assert!(!views(&h).is_empty(), "Compare shows its own renders");
    let before = pictures(&h);
    h.app.renderer.set_display(None);
    assert!(h.step_until(SETTLE, |h| views(h).iter().all(|&s| current(h, s))));
    for slot in views(&h) {
        assert_ne!(pictures(&h).get(&slot), before.get(&slot), "{slot:?}");
    }
}

#[test]
fn zoomed_pictures_stay_and_end_in_the_new_colours() {
    let (mut h, _) = crate::tests_loupe_area::zoomed();
    let held = h.app.renderer.tiles.keys().count();
    let window = h.app.renderer.window_texture(PANE_AFTER).is_some();
    assert!(held > 0 || window, "a zoomed view holds a window or tiles");
    switch(&mut h);
    assert_eq!(h.app.renderer.tiles.keys().count(), held, "no tile is thrown away");
    assert_eq!(h.app.renderer.window_texture(PANE_AFTER).is_some(), window);
    assert!(h.settle(SETTLE));
    let stale = old_on_screen(&h);
    assert!(stale.is_empty(), "tiles on screen in the old colours: {stale:?}");
    let fresh_window = h.app.renderer.window_texture(PANE_AFTER).is_some_and(|(t, _)| !t.stale);
    assert!(fresh_window || h.app.renderer.tiles.keys().any(|k| !h.app.renderer.tiles.is_outdated(k)), "something new is shown");
}

#[test]
fn a_failed_zoomed_render_leaves_nothing_old_on_screen() {
    let (mut h, _) = crate::tests_loupe_area::zoomed();
    let switches = Switches::default();
    switches.fail.set(true);
    h.app.renderer.set_offload(Box::new(Gate { switches, jobs: Vec::new() }));
    switch(&mut h);
    assert!(h.settle(SETTLE));
    assert!(h.app.renderer.window_texture(PANE_AFTER).is_none_or(|(t, _)| !t.stale), "no old window");
    let stale = old_on_screen(&h);
    assert!(stale.is_empty(), "tiles on screen in the old colours: {stale:?}");
}

#[test]
fn the_second_window_takes_the_colours_of_a_profile_applied_where_there_was_none() {
    let (mut h, switches) = demo(ViewMode::PhotoGrid);
    h.app.ui.second_window = true;
    assert!(h.settle(SETTLE));
    replaced_once(&mut h, &switches, Slot::Second);
}

#[test]
fn a_playing_slideshow_takes_the_colours_of_a_profile_applied_where_there_was_none() {
    let (mut h, switches) = demo(ViewMode::PhotoGrid);
    let ids = h.app.session.visible_cloned();
    let first = Slot::Show(ids[0]);
    let mut s = lcc_classic_slideshow::Settings::default();
    s.playback.slide_secs = 600.0;
    crate::slideshow_show::play_ids(&mut h.app, ids, &s, 1, true).expect("plays");
    assert!(h.step_until(SETTLE, |h| h.app.renderer.textures.contains_key(&first) && !h.app.renderer.is_pending(first)));
    replaced_once(&mut h, &switches, first);
}

/// A profile applied where there was none, while `slot` is on screen: its picture stays until the one for the profile
/// replaces it, and that one is asked for once.
fn replaced_once(h: &mut Headless, switches: &Switches, slot: Slot) {
    assert_eq!(h.app.renderer.display_id(), None, "no profile yet");
    let shown = |h: &Headless| h.app.renderer.textures.get(&slot).and_then(|t| t.pixels.clone());
    let before = shown(h);
    assert!(before.is_some(), "a picture on screen");
    switches.hold.set(true);
    switch(h);
    for _ in 0..10 {
        h.step();
        assert_eq!(shown(h), before, "the old picture until the new one is there");
    }
    switches.started.borrow_mut().clear();
    switches.hold.set(false);
    assert!(h.step_until(SETTLE, |h| current(h, slot)), "{slot:?} keeps the old colours");
    assert_ne!(shown(h), before);
    for _ in 0..10 {
        h.step();
    }
    assert_eq!(switches.started.borrow().iter().filter(|&&s| s == slot).count(), 1, "asked for once, not every frame");
}

/// The places of the zoomed view on screen where a tile from before the change would be drawn.
fn old_on_screen(h: &Headless) -> Vec<PixelWindow> {
    let view = h.app.region_view.expect("zoomed");
    let fresh = h
        .app
        .renderer
        .window_texture(PANE_AFTER)
        .filter(|(t, g)| !t.stale && g.full == view.full)
        .and_then(|(_, g)| crate::region::accurate_part(g.full, g.window));
    h.app
        .renderer
        .tiles
        .keys()
        .filter(|k| k.full == view.full && k.look == view.settings && h.app.renderer.tiles.is_outdated(k))
        .filter_map(|k| crate::region::tile_rect(view.full, view.tile, k.tile))
        .filter(|r| r.x < view.window.x + view.window.w && view.window.x < r.x + r.w)
        .filter(|r| r.y < view.window.y + view.window.h && view.window.y < r.y + r.h)
        .filter(|&r| !fresh.is_some_and(|a| crate::region::holds(a, r)))
        .collect()
}
