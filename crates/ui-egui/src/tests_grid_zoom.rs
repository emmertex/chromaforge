//! Thumbnail size changes in the library grids ([`crate::panels::grid_zoom`]): Ctrl + wheel, the slider and the
//! keys, the photo they hold and the glide.

use std::collections::HashMap;
use std::time::Duration;

use egui::{Modifiers, Pos2, Rect, pos2, vec2};
use lcc_catalog::{GroupBy, Op, Photo, PhotoId, Source};
use serde_json::json;

use crate::headless::Headless;
use crate::panels::grid::thumb_max;
use crate::panels::grid_zoom::Steps;
use crate::state::ViewMode;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(60);
const GRIDS: [ViewMode; 2] = [ViewMode::PhotoGrid, ViewMode::SquareGrid];

/// 600 photos in mixed shapes, in days of 1 to 40 photos (newest first in the grid).
fn session(group: GroupBy) -> lcc_engine::Session {
    let mut s = lcc_engine::Session::new();
    let shapes = [(600, 400), (400, 600), (500, 500), (900, 300), (600, 400), (730, 400)];
    let (mut day, mut left) = (0u64, 0u64);
    for i in 0..600u64 {
        if left == 0 {
            day += 1;
            left = 1 + (day * 17) % 40;
        }
        left -= 1;
        let (w, h) = shapes[(i * 7 % shapes.len() as u64) as usize];
        let name = format!("IMG_{i:04}.jpg");
        let mut p = Photo::new(PhotoId(i + 1), Source::File { path: format!("/grid-zoom/{name}") }, &name, "JPEG", w, h, "2026-01-01T00:00:00");
        p.captured = Some(format!("{:04}-{:02}-{:02}T12:00:{:02}", 2030 - day / 300, 12 - (day / 28) % 12, 28 - day % 28, i % 60));
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    s.sort.group = group;
    s
}

fn grid(view: ViewMode, group: GroupBy) -> Headless {
    let mut app = LccApp::new(session(group), Services { png: None, ..Default::default() });
    app.ui.settings.gpu = false;
    app.ui.view = view;
    app.ui.thumb_size = 200.0;
    let mut h = Headless::new(app, [1500.0, 950.0], 1.0);
    h.settle(T);
    // the active photo is well away from the pointer's
    let id = h.app.session.visible()[300];
    h.app.session.selection.active = Some(id);
    h.app.session.selection.ids = vec![id];
    run(&mut h, 30);
    h
}

fn run(h: &mut Headless, frames: usize) {
    for _ in 0..frames {
        h.step();
    }
}

fn widget(h: &Headless, id: &str) -> Rect {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("no widget {id}"))
}

/// The thumbnails on screen, by photo.
fn thumbs(h: &Headless) -> HashMap<u64, Rect> {
    let view = widget(h, "gridViewport");
    h.app.widgets.iter().filter_map(|(w, r)| Some((w.strip_prefix("thumb:")?.parse().ok()?, *r))).filter(|(_, r)| view.intersects(*r)).collect()
}

fn under(h: &Headless, p: Pos2) -> u64 {
    thumbs(h).into_iter().find(|(_, r)| r.contains(p)).map(|x| x.0).expect("a photo under the pointer")
}

/// How many photos of `a` are not where they were.
fn moved(a: &HashMap<u64, Rect>, b: &HashMap<u64, Rect>) -> usize {
    a.iter().filter(|(id, r)| b.get(id).is_none_or(|x| (x.min - r.min).length() > 1.0)).count()
}

/// How far `p` is from the photo, sideways and in height.
fn away(h: &Headless, id: u64, p: Pos2) -> (f32, f32) {
    let r = thumbs(h)[&id];
    ((r.left() - p.x).max(p.x - r.right()).max(0.0), (r.top() - p.y).max(p.y - r.bottom()).max(0.0))
}

/// A point in the grid with a photo under it, and the pointer put there.
fn point(h: &mut Headless) -> Pos2 {
    let view = widget(h, "gridViewport");
    let want = view.min + vec2(view.width() * 0.63, view.height() * 0.52);
    let at = thumbs(h).values().map(|r| r.center()).min_by(|a, b| a.distance(want).total_cmp(&b.distance(want))).expect("photos");
    h.events.push(egui::Event::PointerMoved(at));
    run(h, 3);
    at
}

fn turn(h: &mut Headless, notches: f32, ctrl: bool) {
    let m = if ctrl { Modifiers { ctrl: true, command: true, ..Default::default() } } else { Modifiers::NONE };
    h.events.push(egui::Event::ModifiersChanged(m));
    h.events.push(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Line,
        delta: vec2(0.0, notches),
        phase: egui::TouchPhase::Move,
        modifiers: m,
    });
    h.step();
    h.events.push(egui::Event::ModifiersChanged(Modifiers::NONE));
}

/// Turn with Ctrl and let the glide finish.
fn zoom(h: &mut Headless, notches: f32) {
    turn(h, notches, true);
    run(h, 20);
}

fn button(h: &mut Headless, p: Pos2, pressed: bool) {
    h.events.push(egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
}

fn click(h: &mut Headless, p: Pos2) {
    button(h, p, true);
    h.step();
    button(h, p, false);
    run(h, 3);
}

/// Every step of the grid's ladder, ascending.
fn steps(h: &Headless) -> Vec<f32> {
    let s = Steps::of(&h.app).expect("steps");
    let mut v: Vec<f32> = (0..=1000).map(|i| s.at(i as f32 / 1000.0)).collect();
    v.dedup();
    v
}

#[test]
fn one_notch_is_one_step_and_nothing_moves_past_a_limit() {
    for view in GRIDS {
        let mut h = grid(view, GroupBy::Day);
        assert_eq!(h.app.ui.thumb_size, 200.0, "{view:?}: a size between two steps stays at start");
        point(&mut h);
        let ladder = steps(&h);
        let columns = |h: &Headless| {
            let mut x: Vec<i32> = thumbs(h).values().map(|r| r.left().round() as i32).collect();
            x.sort();
            x.dedup();
            x.len()
        };
        let before = columns(&h);
        zoom(&mut h, 1.0);
        let first = h.app.ui.thumb_size;
        let next = ladder.iter().position(|s| *s == first).expect("on a step");
        assert!(first > 200.0, "{view:?}: {first}");
        match view {
            // one column fewer (a step with as many columns as now would change nothing)
            ViewMode::SquareGrid => assert_eq!(columns(&h), before - 1, "{view:?}: {first}"),
            _ => assert!(ladder[..next].iter().all(|s| *s <= 200.0), "{view:?}: {first} is the next step up"),
        }
        zoom(&mut h, 1.0);
        assert_eq!(h.app.ui.thumb_size, ladder[next + 1], "{view:?}");
        // two notches in one frame are two steps
        zoom(&mut h, -2.0);
        assert_eq!(h.app.ui.thumb_size, ladder[next - 1], "{view:?}");
        for (dir, end) in [(1.0, *ladder.last().unwrap()), (-1.0, ladder[0])] {
            zoom(&mut h, 40.0 * dir);
            assert_eq!(h.app.ui.thumb_size, end, "{view:?}");
            run(&mut h, 30);
            let (before, top) = (thumbs(&h), h.app.grid_scroll);
            zoom(&mut h, dir);
            assert_eq!((h.app.ui.thumb_size, h.app.grid_scroll), (end, top), "{view:?}: past the limit");
            assert_eq!(moved(&before, &thumbs(&h)), 0, "{view:?}: past the limit");
        }
    }
}

#[test]
fn up_and_down_returns_to_the_same_arrangement() {
    for group in [GroupBy::None, GroupBy::Day] {
        let mut h = grid(ViewMode::PhotoGrid, group);
        point(&mut h);
        zoom(&mut h, 1.0);
        let (size, first) = (h.app.ui.thumb_size, thumbs(&h));
        for _ in 0..3 {
            turn(&mut h, 1.0, true);
            run(&mut h, 2);
        }
        for _ in 0..3 {
            turn(&mut h, -1.0, true);
            run(&mut h, 2);
        }
        run(&mut h, 20);
        assert_eq!(h.app.ui.thumb_size, size);
        assert_eq!(moved(&first, &thumbs(&h)), 0, "{group:?}");
    }
}

#[test]
fn the_photo_under_the_pointer_stays_there() {
    for (view, group) in [(ViewMode::PhotoGrid, GroupBy::Day), (ViewMode::PhotoGrid, GroupBy::None), (ViewMode::SquareGrid, GroupBy::None)] {
        let mut h = grid(view, group);
        let at = point(&mut h);
        let photo = under(&h, at);
        for notch in [1.0, 1.0, 1.0, -1.0, -1.0, -1.0, -1.0] {
            zoom(&mut h, notch);
            assert_eq!(away(&h, photo, at), (0.0, 0.0), "{view:?} {group:?} at {}", h.app.ui.thumb_size);
        }
    }
}

/// The leftmost column of each group's first photo, from a Square Grid with headings.
fn groups_start_at_the_left(h: &mut Headless) -> bool {
    let (order, shown) = (h.app.session.visible().to_vec(), thumbs(h));
    let left = shown.values().map(|r| r.left()).fold(f32::INFINITY, f32::min);
    let day = |i: usize| h.app.session.catalog.photo(order[i]).and_then(|p| p.captured.as_deref().map(|c| c[..10].to_string()));
    (0..order.len()).filter(|i| *i == 0 || day(*i) != day(*i - 1)).filter_map(|i| shown.get(&order[i].0)).all(|r| (r.left() - left).abs() < 1.0)
}

#[test]
fn a_square_grid_with_headings_has_no_blank_cells_and_keeps_the_height() {
    let mut h = grid(ViewMode::SquareGrid, GroupBy::Day);
    let at = point(&mut h);
    let photo = under(&h, at);
    for notch in [1.0, 1.0, -1.0, -1.0, -1.0, -1.0] {
        zoom(&mut h, notch);
        assert_eq!(away(&h, photo, at).1, 0.0, "at {}", h.app.ui.thumb_size);
        assert!(groups_start_at_the_left(&mut h), "blank cells at {}", h.app.ui.thumb_size);
    }
}

#[test]
fn switching_grouping_or_grid_leaves_no_gaps() {
    let mut h = grid(ViewMode::SquareGrid, GroupBy::None);
    let at = point(&mut h);
    zoom(&mut h, 1.0);
    zoom(&mut h, 1.0);
    let photo = under(&h, at);
    h.app.session.sort.group = GroupBy::Day;
    run(&mut h, 30);
    assert!(groups_start_at_the_left(&mut h), "grouping on");
    h.app.session.sort.group = GroupBy::None;
    run(&mut h, 30);
    assert_eq!(h.app.caches.grid.layout.as_ref().unwrap().0.5, None, "grouping off again: the usual arrangement");
    zoom(&mut h, -1.0);
    assert!(thumbs(&h).contains_key(&photo));
    h.app.ui.view = ViewMode::PhotoGrid;
    run(&mut h, 30);
    h.app.ui.view = ViewMode::SquareGrid;
    run(&mut h, 30);
    assert_eq!(h.app.caches.grid.layout.as_ref().unwrap().0.5, None, "after the other grid");
}

#[test]
fn the_held_arrangement_keeps_order_and_selection_and_stays_until_laid_out_anew() {
    let mut h = grid(ViewMode::PhotoGrid, GroupBy::Day);
    let order = h.app.session.visible().to_vec();
    let selection = (h.app.session.selection.ids.clone(), h.app.session.selection.active);
    let at = point(&mut h);
    zoom(&mut h, 1.0);
    assert_eq!(h.app.session.visible().to_vec(), order);
    assert_eq!((h.app.session.selection.ids.clone(), h.app.session.selection.active), selection);
    // reading order is the list's order
    let shown = thumbs(&h);
    let mut seen: Vec<(i32, i32, usize)> =
        shown.iter().map(|(id, r)| (r.top() as i32, r.left() as i32, order.iter().position(|p| p.0 == *id).unwrap())).collect();
    seen.sort();
    assert!(seen.windows(2).all(|w| w[0].2 < w[1].2));
    // no rearranging on a click, a rating, or a scroll there and back
    run(&mut h, 120);
    let kept = thumbs(&h);
    let photo = under(&h, at);
    click(&mut h, at);
    assert_eq!(h.app.session.selection.active, Some(PhotoId(photo)));
    h.app.run("photo.rate", json!({"rating": 3})).unwrap();
    run(&mut h, 10);
    assert_eq!(moved(&kept, &thumbs(&h)), 0, "after a click and a rating");
    let top = h.app.grid_scroll;
    turn(&mut h, -1.0, false);
    run(&mut h, 30);
    assert_ne!(h.app.grid_scroll, top, "the wheel without Ctrl scrolls");
    turn(&mut h, 1.0, false);
    run(&mut h, 30);
    assert_eq!(h.app.ui.thumb_size, steps(&h).into_iter().find(|s| *s > 200.0).unwrap(), "without Ctrl the size stays");
    assert_eq!(moved(&kept, &thumbs(&h)), 0, "after scrolling");
}

#[test]
fn a_click_during_the_glide_selects_the_photo_seen() {
    for frames in [1, 3, 6] {
        let mut h = grid(ViewMode::PhotoGrid, GroupBy::Day);
        let at = point(&mut h);
        turn(&mut h, 2.0, true);
        run(&mut h, frames);
        let spot = at + vec2(-260.0, 40.0);
        h.events.push(egui::Event::PointerMoved(spot));
        h.step();
        let seen = under(&h, spot);
        click(&mut h, spot);
        assert_eq!(h.app.session.selection.active, Some(PhotoId(seen)), "{frames} frames in");
    }
}

#[test]
fn photos_glide_unless_motion_is_reduced() {
    for reduce in [false, true] {
        let mut h = grid(ViewMode::PhotoGrid, GroupBy::Day);
        h.app.ui.settings.reduce_motion = reduce;
        point(&mut h);
        turn(&mut h, 2.0, true);
        h.step();
        let early = thumbs(&h);
        run(&mut h, 30);
        assert_eq!(moved(&early, &thumbs(&h)) == 0, reduce, "reduced motion: {reduce}");
    }
}

#[test]
fn the_size_keys_hold_the_active_photo_and_keep_their_steps() {
    for (view, group) in [(ViewMode::PhotoGrid, GroupBy::Day), (ViewMode::SquareGrid, GroupBy::None)] {
        let mut h = grid(view, group);
        let active = h.app.session.selection.active.unwrap().0;
        let centre = thumbs(&h)[&active].center();
        let mut changed = 0;
        for up in [true, true, true, true, true, true, true, true, false, false, false, false] {
            let Some(want) = crate::panels::grid::next_thumb_size(&h.app, up) else { continue };
            let before = thumbs(&h);
            h.app.run(if up { "view.thumbSizeUp" } else { "view.thumbSizeDown" }, json!({})).unwrap_or_else(|e| panic!("{e}"));
            run(&mut h, 2);
            let early = thumbs(&h);
            run(&mut h, 25);
            assert_eq!(h.app.ui.thumb_size, want, "{view:?}: the keys' own step");
            assert_eq!(away(&h, active, centre), (0.0, 0.0), "{view:?} at {want}");
            // (a Photo Grid key step may change only rows off screen)
            if moved(&before, &thumbs(&h)) > 0 {
                changed += 1;
                assert!(moved(&early, &thumbs(&h)) > 0, "{view:?} at {want}: it glided");
            }
        }
        assert!(changed > 0, "{view:?}");
    }
}

/// Press the slider at `share` of its track and let go.
fn slide(h: &mut Headless, shares: &[f32]) -> Vec<f32> {
    let r = widget(h, "slider:thumbSize");
    let at = |share: f32| pos2(r.left() + share * r.width(), r.center().y);
    h.events.push(egui::Event::PointerMoved(at(shares[0])));
    run(h, 2);
    button(h, at(shares[0]), true);
    run(h, 2);
    let mut sizes = vec![h.app.ui.thumb_size];
    for s in &shares[1..] {
        h.events.push(egui::Event::PointerMoved(at(*s)));
        run(h, 15);
        sizes.push(h.app.ui.thumb_size);
    }
    button(h, at(shares[shares.len() - 1]), false);
    run(h, 25);
    sizes
}

#[test]
fn the_slider_uses_the_wheel_steps_from_the_press_on_in_both_layouts() {
    for compact in [false, true] {
        for view in GRIDS {
            let mut h = grid(view, GroupBy::Day);
            h.app.ui.settings.compact_layout = compact;
            run(&mut h, 30);
            let ladder = steps(&h);
            let active = h.app.session.selection.active.unwrap().0;
            let height = thumbs(&h)[&active].center().y;
            // (pressed, not yet moved: already there)
            let sizes = slide(&mut h, &[0.55, 0.999, 0.0]);
            assert!(ladder.contains(&sizes[0]) && sizes[0] != 200.0, "compact {compact} {view:?}: no lurch, {sizes:?}");
            assert_eq!(sizes[1], thumb_max(&h.app), "compact {compact} {view:?}: the slider's maximum");
            assert_eq!(sizes[2], ladder[0], "compact {compact} {view:?}");
            let r = thumbs(&h)[&active];
            assert!(r.top() <= height && height <= r.bottom(), "compact {compact} {view:?}: the active photo's height");
            // the wheel too
            point(&mut h);
            zoom(&mut h, 1.0);
            assert_eq!(h.app.ui.thumb_size, ladder[1], "compact {compact} {view:?}");
        }
    }
}

struct Folder(std::path::PathBuf);
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn the_import_tabs_grid_steps_and_holds_too() {
    let dir = Folder(std::env::temp_dir().join(format!("lc-ui-grid-zoom-{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    for i in 0..80u8 {
        let (w, h) = if i % 3 == 0 { (24, 32) } else { (32, 24) };
        image::RgbImage::from_pixel(w, h, image::Rgb([i * 3, 90, 160])).save(dir.0.join(format!("IMG_{i:03}.png"))).unwrap();
    }
    let mut app = LccApp::new(lcc_engine::Session::new(), Services { png: None, ..Default::default() });
    app.ui.settings.gpu = false;
    app.ui.settings.import_as_tab = true;
    app.ui.view = ViewMode::PhotoGrid;
    app.ui.thumb_size = 160.0;
    let mut h = Headless::new(app, [1500.0, 950.0], 1.0);
    h.step();
    h.app.run("library.browse", json!({"path": dir.0.to_string_lossy()})).unwrap_or_else(|e| panic!("{e}"));
    h.settle(T);
    run(&mut h, 30);
    assert!(crate::import_tab::showing(&h.app));
    let at = point(&mut h);
    let photo = under(&h, at);
    let next = steps(&h).into_iter().find(|s| *s > 160.0).unwrap();
    zoom(&mut h, 1.0);
    assert_eq!(h.app.ui.thumb_size, next);
    assert_eq!(away(&h, photo, at).1, 0.0);
}
