//! The Library grid after a far jump (CULL-PREVIEW). A date far from the one on screen showed empty
//! cells with loading dots until each thumbnail came back from the cache, also with every preview
//! built (a user's report). The grid keeps a tiny copy of every thumbnail it has shown
//! ([`crate::tiny_tier`]): a cell scrolled to has its picture in the first frame, and sharpens from
//! there. Background work waits for cells with nothing at all, not for those showing a tiny copy.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use lcc_catalog::PhotoId;
use serde_json::json;

use crate::headless::{Headless, RenderGate};
use crate::state::ViewMode;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(60);
const N: u64 = 600;

/// A grid of [`N`] photos whose thumbnails render from a loader (no files).
fn library() -> Headless {
    let mut s = crate::tests_grid::library_of(N);
    s.media.file_loader = Some(Arc::new(|_, _, _| {
        let mut img = lcc_raster::Rgb32f::new(300, 200);
        img.data.fill([0.18, 0.18, 0.18]);
        Ok((img, Default::default()))
    }));
    let app = LccApp::new(s, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.session.execute("library.sort", &json!({"group": "auto"})).unwrap();
    h.app.ui.view = ViewMode::PhotoGrid;
    h.app.ui.thumb_size = 160.0;
    h.settle(T);
    h
}

/// A wheel turn of `dy` points, played in the next frame (as `ui.scroll` does, without stepping frames itself).
fn scroll(h: &mut Headless, dy: f32) {
    // (a wheel turn goes to the area under the pointer)
    h.app.synthetic.push(egui::Event::PointerMoved(egui::pos2(600.0, 400.0)));
    h.app.synthetic.push(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, dy),
        phase: egui::TouchPhase::Move,
        modifiers: egui::Modifiers::NONE,
    });
}

/// The cell of `id` is drawn (inside the grid or in the rows prepared around it).
fn drawn(h: &Headless, id: PhotoId) -> bool {
    h.app.widgets.iter().any(|(w, _)| *w == format!("thumb:{}", id.0))
}

/// Every thumbnail texture let go, as under memory pressure or a long scroll.
fn forget_thumbnails(h: &mut Headless) {
    h.app.renderer.evict_thumbs(&HashSet::new(), 0);
}

/// Jump to the end of the grid (the wheel, with no animation) and step frames until `id`'s cell is
/// drawn: the cells drawn in that frame and how many of them were empty, and whether `id` had its real
/// thumbnail then.
fn jump_to_end(h: &mut Headless, id: PhotoId) -> (usize, usize, bool) {
    h.app.thumb_first.reset();
    scroll(h, -1.0e6);
    for _ in 0..30 {
        h.step();
        if drawn(h, id) {
            let s = h.app.thumb_first.summary();
            return (s.seen, s.empty_now, h.app.renderer.thumb(id).is_some());
        }
    }
    panic!(
        "photo {id:?} never drawn: scrolled to {:?}, cells {:?}",
        h.app.grid_scroll,
        h.app.widgets.iter().filter(|(w, _)| w.starts_with("thumb:")).count()
    );
}

fn back_to_top(h: &mut Headless) {
    scroll(h, 1.0e6);
    h.settle(T);
    assert_eq!(h.app.grid_scroll, Some(0.0));
}

/// Given the grid showed the photos at its far end once, when it is sent back there with its
/// thumbnails let go (and the thumbnails not yet back), then the first frame already shows a picture
/// in every cell: the tiny copy, not an empty cell with loading dots.
#[test]
fn a_far_jump_shows_a_cached_tiny_preview_in_the_first_frame() {
    let mut h = library();
    let last = *h.app.session.visible().last().expect("photos");
    jump_to_end(&mut h, last);
    h.settle(T);
    back_to_top(&mut h);
    forget_thumbnails(&mut h);
    assert!(h.app.renderer.tiny.len() > 10, "the grid kept tiny copies of what it showed: {}", h.app.renderer.tiny.len());

    let (cells, empty, real) = jump_to_end(&mut h, last);
    assert!(cells > 5, "cells drawn: {cells}");
    assert!(!real, "the real thumbnail is not back yet: this frame is the tiny copy's");
    assert_eq!(empty, 0, "no empty cell among the {cells} drawn in the first frame");
    // and it sharpens: the real thumbnails arrive
    h.settle(T);
    assert!(h.app.renderer.thumb(last).is_some(), "the thumbnail follows");
    assert_eq!(h.app.thumb_first.summary().empty_now, 0);
}

/// The filmstrip's cells show their tiny copies too. With the grid at the far end and the strip still at the first
/// photos (so the strip gets nothing from the grid's cells), the thumbnails let go and none coming back (every render
/// is held), each frame has a picture in every cell on screen, in both filmstrips. A thumbnail that then fails shows
/// as a failure, not as the copy of an earlier one.
#[test]
fn the_filmstrips_show_tiny_copies_until_the_thumbnails_arrive() {
    for compact in [false, true] {
        let mut h = library();
        h.app.ui.settings.compact_layout = compact;
        h.settle(T);
        let last = *h.app.session.visible().last().expect("photos");
        jump_to_end(&mut h, last);
        h.settle(T);
        assert_eq!(h.app.compact(), compact);
        let strip =
            |h: &Headless| -> Vec<PhotoId> { h.app.widgets.iter().filter_map(|(w, _)| w.strip_prefix("film:")?.parse().ok().map(PhotoId)).collect() };
        let loading = |h: &Headless| h.app.widgets.iter().filter(|(w, _)| w.starts_with("film:badge:loading:")).count();
        assert_eq!(loading(&h), 0, "compact {compact}: every filmstrip cell has its thumbnail");

        let open = std::rc::Rc::new(std::cell::Cell::new(false));
        h.app.renderer.set_offload(Box::new(RenderGate::failing(open.clone(), |_| true)));
        forget_thumbnails(&mut h);
        h.app.thumb_first.reset();
        // (more than one frame: the grid lets go of what it doesn't show at the end of each)
        for frame in 1..=3 {
            h.step();
            let cells = strip(&h);
            assert!(cells.len() > 5, "compact {compact}, frame {frame}: the filmstrip is drawn: {cells:?}");
            assert!(!cells.iter().any(|id| drawn(&h, *id)), "compact {compact}, frame {frame}: the grid shows other photos than the filmstrip");
            assert_eq!(h.app.renderer.thumb_textures(), 0, "compact {compact}: no thumbnail is back");
            assert_eq!(loading(&h), 0, "compact {compact}, frame {frame}: filmstrip cells with nothing but the loading cue");
            assert_eq!(h.app.thumb_first.summary().empty_now, 0, "compact {compact}, frame {frame}: no cell on screen counts as empty");
        }

        let id = *strip(&h).first().expect("a filmstrip cell");
        let marks = |h: &Headless| h.painted_text().iter().filter(|t| *t == "!").count();
        let before = marks(&h);
        open.set(true);
        assert!(h.step_until(T, |h| h.app.renderer.thumb_failure(id).is_some()), "the render fails");
        h.step();
        if !compact {
            assert!(marks(&h) > before, "a filmstrip cell whose thumbnail failed says so");
        }
    }
}

/// A cell with nothing at all holds background work back; one showing a tiny copy has its first
/// picture and does not.
#[test]
fn background_work_waits_for_a_cell_with_nothing_not_for_one_with_a_tiny_copy() {
    let mut h = library();
    let last = *h.app.session.visible().last().expect("photos");
    // (cells never shown: nothing to show, their first picture on its way)
    let (_, empty, _) = jump_to_end(&mut h, last);
    assert!(empty > 0, "cells never shown have nothing yet");
    assert!(h.app.pictures_busy(h.app.renderer.frame()), "background work waits for them");
    h.settle(T);
    std::thread::sleep(Duration::from_millis(300)); // (the engine's hold on background work runs out)
    // (this app's own hold: the engine's flag is process-wide, and other tests' apps in this binary set it too)
    assert!(!h.app.pictures_busy(h.app.renderer.frame()), "every cell has its picture: background work goes on");

    // (the far end's cells show their tiny copies: nothing is missing)
    back_to_top(&mut h);
    forget_thumbnails(&mut h);
    std::thread::sleep(Duration::from_millis(300)); // (the engine's hold on background work runs out)
    let (_, empty, real) = jump_to_end(&mut h, last);
    assert!(!real && empty == 0, "tiny copies in every cell: {empty} empty, real thumbnail {real}");
    assert!(!h.app.pictures_busy(h.app.renderer.frame()), "every cell has a picture: background work goes on");
}

/// MEASURE (not a check): the grid's far jump on a library of [`N`] photos. Prints, for 5 round trips
/// (end of the grid, back to the top, thumbnails let go, end again), the time from the wheel turn to the
/// first frame with a picture in every cell drawn, the empty cells in the first frame drawn, and the
/// time to first pixels of the cells (`ui.thumbFirst`).
/// `cargo test -p lcc-ui-egui --lib measure_far_jump -- --ignored --nocapture`
#[test]
#[ignore = "measurement: prints timings"]
fn measure_far_jump() {
    let mut h = library();
    let last = *h.app.session.visible().last().expect("photos");
    jump_to_end(&mut h, last);
    h.settle(T);
    let mut rows = Vec::new();
    for _ in 0..5 {
        back_to_top(&mut h);
        forget_thumbnails(&mut h);
        h.app.thumb_first.reset();
        scroll(&mut h, -1.0e6);
        let t0 = std::time::Instant::now();
        let mut first_empty = None;
        let mut all_pictures_ms = None;
        let mut drawn_once = false;
        for _ in 0..400 {
            h.step();
            if !drawn(&h, last) {
                continue;
            }
            let s = h.app.thumb_first.summary();
            if !drawn_once {
                drawn_once = true;
                first_empty = Some((s.seen, s.empty_now));
            }
            if s.empty_now == 0 && all_pictures_ms.is_none() {
                all_pictures_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
            }
            if s.empty_now == 0 && h.app.renderer.thumb(last).is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let s = h.app.thumb_first.summary();
        rows.push((first_empty, all_pictures_ms, s.p50, s.p90, s.max, s.empty_cell_frames));
    }
    for r in &rows {
        eprintln!(
            "MEASURE far-jump: first frame cells/empty {:?}, every cell has a picture after {:.1} ms, first pixels p50 {:.1} p90 {:.1} max {:.1} ms, empty cell-frames {}",
            r.0,
            r.1.unwrap_or(-1.0),
            r.2,
            r.3,
            r.4,
            r.5
        );
    }
}
