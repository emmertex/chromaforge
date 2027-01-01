//! Zoom in Survey: clicks, drags, the wheel and the zoom commands, photo by photo and all together.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use egui::{Pos2, Rect, pos2, vec2};
use lcc_catalog::PhotoId;
use serde_json::json;

use crate::headless::Headless;
use crate::panels::survey_zoom::{FIT, View};
use crate::state::{ViewMode, Zoom};
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(120);

/// Four demo photos in Survey, the first active, and where each is drawn at Fit.
fn survey() -> (Headless, Vec<PhotoId>, Vec<Rect>) {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let ids: Vec<PhotoId> = h.app.session.visible_cloned().into_iter().take(4).collect();
    let raw: Vec<u64> = ids.iter().map(|p| p.0).collect();
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": raw, "active": raw[0]}}), T);
    h.request("engine.execute", json!({"command": "view.survey"}), T);
    h.settle(T);
    let rects = ids.iter().map(|id| h.app.widgets.iter().find(|(w, _)| *w == format!("cull:{}", id.0)).map(|(_, r)| *r).expect("tile")).collect();
    (h, ids, rects)
}

fn at(r: Rect, u: f32, v: f32) -> Pos2 {
    pos2(r.left() + r.width() * u, r.top() + r.height() * v)
}

fn click(h: &mut Headless, p: Pos2, shift: bool) {
    h.request("ui.click", json!({"x": p.x, "y": p.y, "shift": shift}), T);
    h.settle(T);
}

fn drag(h: &mut Headless, from: Pos2, to: Pos2, shift: bool) {
    h.request("ui.drag", json!({"x": from.x, "y": from.y, "toX": to.x, "toY": to.y, "steps": 8, "shift": shift}), T);
    h.settle(T);
}

fn wheel(h: &mut Headless, p: Pos2, delta: egui::Vec2, modifiers: egui::Modifiers) {
    h.request("ui.move", json!({"x": p.x, "y": p.y}), T);
    h.app.synthetic.push(egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta, phase: egui::TouchPhase::Move, modifiers });
    h.settle(T);
}

fn run(h: &mut Headless, command: &str) {
    let r = h.request("engine.execute", json!({"command": command}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    h.settle(T);
}

fn views(h: &Headless, ids: &[PhotoId]) -> Vec<View> {
    ids.iter().map(|id| h.app.survey_zoom.view(*id)).collect()
}

fn percent(v: View) -> f32 {
    match v.zoom {
        Zoom::Percent(p) => p,
        _ => panic!("not zoomed: {v:?}"),
    }
}

/// What Survey must never touch.
fn elsewhere(h: &Headless) -> (Vec<PhotoId>, Zoom, (f32, f32)) {
    let mut ids = h.app.session.selection.ids.clone();
    ids.sort();
    (ids, h.app.ui.zoom, h.app.ui.pan)
}

#[test]
fn a_click_activates_then_toggles_100_percent_and_a_double_click_is_two_clicks() {
    let (mut h, ids, r) = survey();
    let before = elsewhere(&h);

    click(&mut h, at(r[1], 0.5, 0.5), false);
    assert_eq!(h.app.session.selection.active, Some(ids[1]));
    assert_eq!(views(&h, &ids), [FIT; 4], "another photo only becomes active");

    click(&mut h, at(r[1], 0.25, 0.75), false);
    let v = h.app.survey_zoom.view(ids[1]);
    assert_eq!(v.zoom, Zoom::Percent(100.0));
    assert!((v.pan.0 - 0.25).abs() < 0.02 && (v.pan.1 - 0.75).abs() < 0.02, "at the clicked spot: {:?}", v.pan);
    assert_eq!([views(&h, &ids)[0], views(&h, &ids)[2]], [FIT, FIT]);

    // another photo, zoomed or not, only becomes active
    click(&mut h, at(r[2], 0.5, 0.5), false);
    click(&mut h, at(r[1], 0.5, 0.5), false);
    assert_eq!(h.app.survey_zoom.view(ids[1]), v, "activating a zoomed photo keeps its zoom");
    click(&mut h, at(r[1], 0.5, 0.5), false);
    assert_eq!(h.app.survey_zoom.view(ids[1]), FIT, "the active zoomed photo returns to Fit");

    // a double-click is two clicks: activate, then zoom; Survey stays
    let p = at(r[3], 0.5, 0.5);
    for _ in 0..2 {
        h.request("ui.click", json!({"x": p.x, "y": p.y}), T);
        h.step();
    }
    h.settle(T);
    assert_eq!(h.app.ui.view, ViewMode::Survey);
    assert_eq!(h.app.survey_zoom.view(ids[3]).zoom, Zoom::Percent(100.0));
    assert_eq!(elsewhere(&h), before);
}

#[test]
fn a_drag_pans_one_photo_and_is_never_a_click() {
    let (mut h, ids, r) = survey();
    let before = elsewhere(&h);
    drag(&mut h, at(r[0], 0.5, 0.5), at(r[0], 0.3, 0.3), false);
    assert_eq!(views(&h, &ids), [FIT; 4], "a drag at Fit does nothing");
    click(&mut h, at(r[0], 0.5, 0.5), false);
    let zoomed = h.app.survey_zoom.view(ids[0]);
    drag(&mut h, at(r[0], 0.6, 0.6), at(r[0], 0.4, 0.4), false);
    let v = h.app.survey_zoom.view(ids[0]);
    assert_eq!(v.zoom, Zoom::Percent(100.0));
    assert!(v.pan.0 > zoomed.pan.0 && v.pan.1 > zoomed.pan.1, "{:?} → {:?}", zoomed.pan, v.pan);
    // a drag shorter than a click's time but longer than its distance
    drag(&mut h, at(r[0], 0.5, 0.5), at(r[0], 0.5, 0.5) + vec2(10.0, 0.0), false);
    assert_eq!(h.app.survey_zoom.view(ids[0]).zoom, Zoom::Percent(100.0));
    assert_eq!(views(&h, &ids)[1..], [FIT; 3]);
    assert_eq!(elsewhere(&h), before);
}

#[test]
fn shift_click_and_shift_drag_move_all_photos_together() {
    let (mut h, ids, r) = survey();
    let before = elsewhere(&h);
    click(&mut h, at(r[2], 0.25, 0.25), true);
    assert_eq!(h.app.session.selection.active, Some(ids[2]), "a click still activates");
    let all = views(&h, &ids);
    assert!(all.iter().all(|v| *v == all[0] && v.zoom == Zoom::Percent(100.0)), "{all:?}");

    drag(&mut h, at(r[1], 0.6, 0.6), at(r[1], 0.4, 0.4), true);
    let moved = views(&h, &ids);
    assert!(moved.iter().all(|v| *v == moved[0]) && moved[0] != all[0], "{moved:?}");

    // a plain drag parts one from the others
    drag(&mut h, at(r[1], 0.4, 0.4), at(r[1], 0.6, 0.6), false);
    let parted = views(&h, &ids);
    assert_ne!(parted[1], moved[1]);
    assert_eq!([parted[0], parted[2], parted[3]], [moved[0], moved[2], moved[3]]);

    click(&mut h, at(r[1], 0.5, 0.5), true);
    assert_eq!(views(&h, &ids), [FIT; 4]);
    assert_eq!(elsewhere(&h), before);
}

#[test]
fn the_wheel_zooms_one_photo_and_with_shift_all_of_them_either_way_egui_turns_it() {
    let (mut h, ids, r) = survey();
    let before = elsewhere(&h);
    let none = egui::Modifiers::NONE;
    let shift = egui::Modifiers::SHIFT;
    wheel(&mut h, at(r[1], 0.3, 0.3), vec2(0.0, 3.0), none);
    let one = h.app.survey_zoom.view(ids[1]);
    assert!(percent(one) < 100.0 && one.pan.0 < 0.5 && one.pan.1 < 0.5, "gradual, at the pointer: {one:?}");
    assert_eq!([views(&h, &ids)[0], views(&h, &ids)[2], views(&h, &ids)[3]], [FIT; 3]);
    assert_eq!(h.app.session.selection.active, Some(ids[0]), "the wheel doesn't change the active photo");

    wheel(&mut h, at(r[1], 0.3, 0.3), vec2(0.0, 1.0), shift);
    let all = views(&h, &ids);
    assert!(all.iter().all(|v| *v == all[1]) && percent(all[1]) > percent(one), "{all:?}");
    // a mouse driver that turns Shift+wheel sideways itself
    wheel(&mut h, at(r[1], 0.3, 0.3), vec2(1.0, 0.0), shift);
    let more = views(&h, &ids);
    assert!(more.iter().all(|v| *v == more[1]) && percent(more[1]) > percent(all[1]), "{more:?}");

    wheel(&mut h, at(r[1], 0.3, 0.3), vec2(0.0, -40.0), shift);
    assert_eq!(views(&h, &ids), [FIT; 4]);
    assert_eq!(elsewhere(&h), before);
}

#[test]
fn pinch_zooms_one_and_with_shift_held_all() {
    let (mut h, ids, r) = survey();
    let p = at(r[0], 0.5, 0.5);
    h.request("ui.move", json!({"x": p.x, "y": p.y}), T);
    h.request("ui.zoom", json!({"factor": 3.0}), T);
    h.settle(T);
    percent(h.app.survey_zoom.view(ids[0]));
    assert_eq!(views(&h, &ids)[1..], [FIT; 3]);
    let m = egui::Modifiers::SHIFT;
    h.app.synthetic.push(egui::Event::Key { key: egui::Key::F13, physical_key: None, pressed: true, repeat: false, modifiers: m });
    h.app.synthetic.push(egui::Event::Zoom(1.5));
    h.settle(T);
    let all = views(&h, &ids);
    assert!(all.iter().all(|v| *v == all[0] && percent(*v) > 0.0), "{all:?}");
}

#[test]
fn zoom_commands_act_on_the_active_photo_only() {
    let (mut h, ids, _) = survey();
    let before = elsewhere(&h);
    for (command, want) in [("view.zoom100", Some(100.0)), ("view.zoomFit", None), ("view.zoomToggle", Some(100.0)), ("view.zoomToggle", None)] {
        run(&mut h, command);
        let v = h.app.survey_zoom.view(ids[0]);
        match want {
            Some(p) => assert_eq!(v.zoom, Zoom::Percent(p), "{command}"),
            None => assert_eq!(v, FIT, "{command}"),
        }
        assert_eq!(views(&h, &ids)[1..], [FIT; 3], "{command}");
    }
    run(&mut h, "view.zoomIn");
    let first = percent(h.app.survey_zoom.view(ids[0]));
    run(&mut h, "view.zoomIn");
    assert!(percent(h.app.survey_zoom.view(ids[0])) > first);
    for _ in 0..20 {
        run(&mut h, "view.zoomOut");
    }
    assert_eq!(h.app.survey_zoom.view(ids[0]), FIT);
    assert_eq!(elsewhere(&h), before);
    assert_eq!(h.app.ui.view, ViewMode::Survey);
}

#[test]
fn view_zoom_fit_all_fits_every_surveyed_photo_and_does_nothing_elsewhere() {
    let (mut h, ids, _) = survey();
    let before = elsewhere(&h);
    for id in &ids {
        h.app.survey_zoom.set(*id, View { zoom: Zoom::Percent(100.0), pan: (0.2, 0.8) });
    }
    h.settle(T);
    run(&mut h, "view.zoomFitAll");
    assert_eq!(views(&h, &ids), [FIT; 4]);
    assert_eq!(elsewhere(&h), before);

    h.app.ui.view = ViewMode::Detail;
    h.app.ui.zoom = Zoom::Percent(100.0);
    h.settle(T);
    run(&mut h, "view.zoomFitAll");
    assert_eq!(h.app.ui.zoom, Zoom::Percent(100.0), "the loupe's zoom stays");
}

#[test]
fn zoom_stays_with_the_group_and_is_forgotten_with_another() {
    let (mut h, ids, r) = survey();
    click(&mut h, at(r[0], 0.3, 0.3), false);
    let v = h.app.survey_zoom.view(ids[0]);
    let loupe = h.app.ui.zoom;
    h.app.ui.view = ViewMode::Detail;
    h.settle(T);
    assert_eq!(h.app.ui.zoom, loupe, "the loupe does not take Survey's zoom");
    run(&mut h, "view.survey");
    assert_eq!(h.app.survey_zoom.view(ids[0]), v);
    assert!(h.app.survey_zoom.sharp(ids[0]), "and it is sharp again");

    // one photo removed
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [ids[3].0], "mode": "toggle"}}), T);
    h.settle(T);
    assert_eq!(views(&h, &ids), [FIT; 4]);
}

#[test]
fn zoomed_photos_become_sharp_and_free_their_detail_at_fit() {
    let (mut h, ids, r) = survey();
    click(&mut h, at(r[2], 0.5, 0.5), true);
    for (i, id) in ids.iter().enumerate() {
        assert!(h.app.survey_zoom.sharp(*id), "photo {i}");
    }
    let panes: Vec<u8> = (0..4).map(|i| crate::render::PANE_COMPARE + i).collect();
    let detail = |h: &Headless, pane: u8| h.app.renderer.window_texture(pane).is_some() || h.app.renderer.tiles.bytes() > 0;
    assert!(panes.iter().all(|&p| detail(&h, p)));
    click(&mut h, at(r[2], 0.5, 0.5), true);
    assert_eq!(h.app.renderer.tiles.bytes(), 0);
    assert!(panes.iter().all(|&p| h.app.renderer.window_texture(p).is_none()));
}

#[test]
fn a_cropped_and_rotated_photo_zooms_to_its_own_pixels() {
    let (mut h, ids, _) = survey();
    h.request("engine.execute", json!({"command": "photo.rotateLeft", "params": {"ids": [ids[0].0]}}), T);
    h.request("engine.execute", json!({"command": "crop.set", "params": {"rect": [0.0, 0.0, 0.5, 1.0]}}), T);
    h.settle(T);
    run(&mut h, "view.zoom100");
    let p = h.app.session.catalog.photo(ids[0]).unwrap();
    let frame = lcc_pipeline::geometry::Frame::with_lens(p.width as usize, p.height as usize, &p.develop, true, lcc_engine::media::render_lens(p));
    let native = crate::panels::detail::output_px(&frame);
    let img = h.app.image_rect.unwrap();
    assert!((img.width() - native[0] as f32).abs() < 2.0, "{} {native:?}", img.width());
    assert!(h.app.survey_zoom.sharp(ids[0]));
}

fn widget(h: &Headless, id: &str) -> Option<Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
}

fn marked(h: &Headless, ids: &[PhotoId]) -> Vec<bool> {
    ids.iter().map(|id| widget(h, &format!("surveySoft:{}", id.0)).is_some()).collect()
}

#[test]
fn fit_all_shows_only_while_zoomed_and_moves_no_photo() {
    let (mut h, ids, r) = survey();
    assert!(widget(&h, "surveyFitAll").is_none());
    click(&mut h, at(r[0], 0.5, 0.5), false);
    assert!(widget(&h, "surveyFitAll").is_some());
    for (i, id) in ids.iter().enumerate().skip(1) {
        assert_eq!(widget(&h, &format!("cull:{}", id.0)), Some(r[i]), "photo {i} stays where it was");
    }
    click(&mut h, at(r[1], 0.5, 0.5), true);
    let p = widget(&h, "surveyFitAll").unwrap().center();
    let active = h.app.session.selection.active;
    click(&mut h, p, false);
    assert_eq!(views(&h, &ids), [FIT; 4]);
    assert_eq!(h.app.session.selection.active, active, "the button is not a click on a photo");
    assert!(widget(&h, "surveyFitAll").is_none());
    for (i, id) in ids.iter().enumerate() {
        assert_eq!(widget(&h, &format!("cull:{}", id.0)), Some(r[i]), "photo {i}");
    }
}

#[test]
fn a_zoomed_photo_is_marked_until_it_is_sharp() {
    let (mut h, ids, r) = survey();
    assert_eq!(marked(&h, &ids), [false; 4]);
    let p = at(r[0], 0.5, 0.5);
    h.request("ui.click", json!({"x": p.x, "y": p.y, "shift": true}), T);
    let zoomed_at_once = |h: &Headless| ids.iter().all(|id| h.app.survey_zoom.zoomed(*id));
    for _ in 0..20 {
        if zoomed_at_once(&h) {
            break;
        }
        h.step();
    }
    assert!(zoomed_at_once(&h));
    assert!(marked(&h, &ids).contains(&true), "not all four are rendered in the click's own frame");
    h.settle(T);
    assert_eq!(marked(&h, &ids), [false; 4]);
}

#[test]
fn the_remove_button_stays_in_its_cell_when_zoomed() {
    let (mut h, ids, r) = survey();
    click(&mut h, at(r[0], 0.5, 0.5), true);
    h.request("ui.move", json!({"x": r[0].center().x, "y": r[0].center().y}), T);
    h.settle(T);
    let x = widget(&h, &format!("surveyRemove:{}", ids[0].0)).expect("the × button");
    // (the cells meet half way between two neighbours' middles)
    let edge = (r[0].center().x + r[1].center().x) / 2.0;
    assert!(x.right() < edge && x.left() > r[0].left() && x.top() >= r[0].top() - 40.0, "{x:?} {:?} {edge}", r[0]);
    let p = x.center();
    click(&mut h, p, false);
    assert!(!h.app.session.selection.contains(ids[0]));
    assert_eq!(views(&h, &ids), [FIT; 4], "another group");
}

/// What an HDR display was handed: the last picture of each upload slot, and the slots freed since.
#[derive(Default)]
struct Shown {
    uploads: std::collections::HashMap<u8, (usize, usize, Vec<f32>)>,
    released: std::collections::HashSet<u8>,
    /// The display's colour range, on a monitor wider than sRGB.
    gamut: Option<lcc_pipeline::DisplaySpace>,
}

impl Shown {
    /// The zoomed panes' textures still held.
    fn zoomed(&self) -> usize {
        self.uploads.keys().filter(|s| **s >= crate::render::HDR_ZOOMED && !self.released.contains(s)).count()
    }
}

struct HdrDisplay(std::rc::Rc<std::cell::RefCell<Shown>>);
impl crate::HdrOutput for HdrDisplay {
    fn headroom(&mut self) -> Option<f32> {
        Some(4.0)
    }
    fn gamut(&mut self) -> Option<lcc_pipeline::DisplaySpace> {
        self.0.borrow().gamut
    }
    fn upload(&mut self, slot: u8, width: usize, height: usize, rgb: &[f32]) -> Result<egui::TextureId, String> {
        let mut shown = self.0.borrow_mut();
        shown.released.remove(&slot);
        shown.uploads.insert(slot, (width, height, rgb.to_vec()));
        Ok(egui::TextureId::User(1000 + u64::from(slot)))
    }
    fn release(&mut self, slot: u8) {
        self.0.borrow_mut().released.insert(slot);
    }
}

/// Four demo photos in Survey on an HDR display, those in `hdr` edited in HDR, the third active.
fn hdr_survey(hdr: &[usize]) -> (Headless, Vec<PhotoId>, std::rc::Rc<std::cell::RefCell<Shown>>) {
    let shown = std::rc::Rc::new(std::cell::RefCell::new(Shown::default()));
    let services = Services { png: None, hdr_output: Some(Box::new(HdrDisplay(shown.clone()))), ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let ids: Vec<PhotoId> = h.app.session.visible_cloned().into_iter().take(4).collect();
    let raw: Vec<u64> = ids.iter().map(|p| p.0).collect();
    for &i in hdr {
        h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [raw[i]]}}), T);
        let r = h.request("engine.execute", json!({"command": "develop.hdr", "params": {"enabled": true}}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": raw, "active": raw[2]}}), T);
    run(&mut h, "view.survey");
    assert!(crate::panels::detail::hdr_shown(&h.app));
    (h, ids, shown)
}

fn pane(i: usize) -> u8 {
    crate::render::PANE_COMPARE + u8::try_from(i).unwrap()
}

fn hdr_frame(h: &Headless, i: usize) -> Option<crate::render::HdrView> {
    h.app.renderer.hdr_view.get(&(crate::render::HDR_ZOOMED + pane(i))).copied()
}

/// Zoom (or move) every photo to `percent` about `pan`.
fn look_at(h: &mut Headless, ids: &[PhotoId], percent: f32, pan: (f32, f32)) {
    for id in ids {
        h.app.survey_zoom.set(*id, View { zoom: Zoom::Percent(percent), pan });
    }
}

/// Run frames until every photo is sharp, holding that no two render at once. Returns the order in
/// which they became sharp.
fn sharpen_in_turn(h: &mut Headless, ids: &[PhotoId]) -> Vec<usize> {
    let mut order = Vec::new();
    let started = std::time::Instant::now();
    while order.len() < ids.len() {
        h.step();
        let busy: Vec<usize> = (0..ids.len()).filter(|i| h.app.renderer.pane_pending(pane(*i))).collect();
        assert!(busy.len() <= 1, "rendering at once: {busy:?}");
        for (i, id) in ids.iter().enumerate() {
            if h.app.survey_zoom.sharp(*id) && !order.contains(&i) {
                order.push(i);
            }
        }
        assert!(started.elapsed() < T, "sharp so far: {order:?}");
        std::thread::sleep(Duration::from_millis(1));
    }
    h.settle(T);
    order
}

#[test]
fn hdr_and_normal_photos_sharpen_one_at_a_time_the_active_one_first() {
    let (mut h, ids, _) = hdr_survey(&[0, 1, 2]);
    look_at(&mut h, &ids, 100.0, (0.5, 0.5));
    assert_eq!(sharpen_in_turn(&mut h, &ids), [2, 0, 1, 3]);
    assert_eq!(marked(&h, &ids), [false; 4]);
    assert_eq!([0, 1, 2, 3].map(|i| hdr_frame(&h, i).is_some()), [true, true, true, false]);
}

#[test]
fn a_pan_keeps_each_window_until_its_turn() {
    let (mut h, ids, _) = hdr_survey(&[0, 1, 2, 3]);
    look_at(&mut h, &ids, 200.0, (0.3, 0.3));
    sharpen_in_turn(&mut h, &ids);
    let before = [0, 1, 2, 3].map(|i| hdr_frame(&h, i).expect("a window").window);

    // far enough to need new windows: the old ones stay where they belong, and are marked
    look_at(&mut h, &ids, 200.0, (0.7, 0.7));
    h.step();
    h.step();
    assert_eq!([0, 1, 3].map(|i| hdr_frame(&h, i).expect("kept").window), [before[0], before[1], before[3]]);
    assert!(marked(&h, &ids).contains(&true));
    // and moving on before they are done: only the last place is rendered for
    look_at(&mut h, &ids, 200.0, (0.3, 0.7));
    sharpen_in_turn(&mut h, &ids);
    assert_eq!(marked(&h, &ids), [false; 4]);
    assert!((0..4).all(|i| hdr_frame(&h, i).expect("a window").window != before[i]));
}

#[test]
fn an_edit_drops_the_hdr_window_that_no_longer_shows_the_photo() {
    let (mut h, ids, _) = hdr_survey(&[0, 1, 2, 3]);
    look_at(&mut h, &ids, 100.0, (0.5, 0.5));
    sharpen_in_turn(&mut h, &ids);
    let old = hdr_frame(&h, 1).expect("a window").key;
    let r = h.request("engine.execute", json!({"command": "develop.set", "params": {"ids": [ids[1].0], "values": {"light.exposure": 1.0}}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    assert!(h.app.survey_zoom.sharp(ids[1]));
    assert_ne!(hdr_frame(&h, 1).expect("a window").key, old);
}

#[test]
fn hdr_windows_are_freed_at_fit_on_removal_and_on_leaving() {
    let (mut h, ids, shown) = hdr_survey(&[0, 1, 2, 3]);
    look_at(&mut h, &ids, 200.0, (0.3, 0.3));
    sharpen_in_turn(&mut h, &ids);
    for pan in [(0.7, 0.3), (0.7, 0.7), (0.3, 0.7)] {
        look_at(&mut h, &ids, 200.0, pan);
        sharpen_in_turn(&mut h, &ids);
    }
    // one each, and the earlier ones of the active photo alone
    assert!(shown.borrow().zoomed() <= 4 + 4, "{}", shown.borrow().zoomed());

    crate::panels::survey_zoom::fit_all(&mut h.app);
    h.settle(T);
    h.step();
    assert_eq!(shown.borrow().zoomed(), 0, "at Fit");

    look_at(&mut h, &ids, 100.0, (0.5, 0.5));
    sharpen_in_turn(&mut h, &ids);
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [ids[0].0, ids[2].0, ids[3].0], "active": ids[2].0}}), T);
    h.settle(T);
    h.step();
    assert_eq!(shown.borrow().zoomed(), 0, "another group");

    let rest = [ids[0], ids[2], ids[3]];
    look_at(&mut h, &rest, 100.0, (0.5, 0.5));
    h.settle(T);
    assert!(shown.borrow().zoomed() > 0);
    h.app.ui.view = ViewMode::PhotoGrid;
    h.settle(T);
    h.step();
    assert_eq!(shown.borrow().zoomed(), 0, "Survey left");
}

/// On a wide monitor the HDR job is fitted to its range, with HDR Preview on or off: a pane waiting for its turn
/// keeps the window it has.
#[test]
fn a_wide_monitors_waiting_panes_keep_their_hdr_windows() {
    for preview in [true, false] {
        let (mut h, ids, shown) = hdr_survey(&[0, 1, 2, 3]);
        shown.borrow_mut().gamut = lcc_pipeline::DisplaySpace::of(lcc_pipeline::OutputSpace::DisplayP3, 3);
        h.app.ui.hdr_preview = preview;
        h.step();
        look_at(&mut h, &ids, 100.0, (0.5, 0.5));
        sharpen_in_turn(&mut h, &ids);
        for frame in 0..10 {
            h.step();
            let held = [0, 1, 2, 3].map(|i| hdr_frame(&h, i).is_some());
            assert_eq!(held, [true; 4], "HDR Preview {preview}, frame {frame}");
        }
    }
}

#[test]
fn a_surveys_hdr_photo_at_100_percent_has_the_loupes_pixels() {
    let (mut h, ids, shown) = hdr_survey(&[0, 1]);
    let pan = (0.3, 0.4);
    look_at(&mut h, &ids, 100.0, pan);
    sharpen_in_turn(&mut h, &ids);
    // the second photo: sharpened while not the active one
    let survey = hdr_frame(&h, 1).expect("a window");
    let survey_px = shown.borrow().uploads[&survey.slot].clone();

    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [ids[1].0]}}), T);
    h.app.ui.view = ViewMode::Detail;
    h.settle(T);
    h.request("engine.execute", json!({"command": "view.navigate", "params": {"zoom": {"percent": 100.0}, "pan": [pan.0, pan.1]}}), T);
    h.settle(T);
    let view = crate::render::HDR_ZOOMED + crate::render::PANE_AFTER;
    let loupe = *h.app.renderer.hdr_view.get(&view).expect("the loupe's HDR window");
    let loupe_px = shown.borrow().uploads[&loupe.slot].clone();

    let (a, b) = (survey.window.expect("a window"), loupe.window.expect("a window"));
    let (x0, x1) = (a.x.max(b.x), (a.x + a.w).min(b.x + b.w));
    let (y0, y1) = (a.y.max(b.y), (a.y + a.h).min(b.y + b.h));
    assert!(x1.saturating_sub(x0) * y1.saturating_sub(y0) > 20_000, "too little to compare: {a:?} {b:?}");
    let mut worst = 0.0f32;
    for y in y0..y1 {
        for x in x0..x1 {
            let i = ((y - a.y) * survey_px.0 + (x - a.x)) * 3;
            let j = ((y - b.y) * loupe_px.0 + (x - b.x)) * 3;
            for c in 0..3 {
                worst = worst.max((survey_px.2[i + c] - loupe_px.2[j + c]).abs());
            }
        }
    }
    assert!(worst <= 0.01, "{worst}");
}

/// The screen pixels of `area`, keyed by the photo pixel each shows, of a photo drawn 1:1 at `img`.
/// What a toast covers is left out: a background job's message ("Previews ready…") comes up when the
/// job ends, at any moment.
fn photo_pixels(h: &Headless, img: Rect, area: Rect) -> std::collections::HashMap<(i64, i64), egui::Color32> {
    let screen = h.paint();
    let area = area.intersect(img);
    // (and the pixel its edge is softened into)
    let toasts: Vec<Rect> = h.app.widgets.iter().filter(|(w, _)| w.starts_with("toast:")).map(|(_, r)| r.expand(1.0)).collect();
    let mut out = std::collections::HashMap::new();
    for y in area.top().ceil() as usize..area.bottom().floor() as usize {
        for x in area.left().ceil() as usize..area.right().floor() as usize {
            if toasts.iter().any(|t| t.contains(pos2(x as f32, y as f32))) {
                continue;
            }
            if let Some(p) = screen.pixels.get(y * screen.size[0] + x) {
                out.insert(((x as f32 - img.left()).round() as i64, (y as f32 - img.top()).round() as i64), *p);
            }
        }
    }
    out
}

#[test]
fn survey_at_100_percent_shows_the_loupes_pixels() {
    let (mut h, ids, _) = survey();
    let raw: Vec<u64> = ids.iter().map(|p| p.0).collect();
    let sharp = json!({"light.exposure": 0.4, "detail.sharpenAmount": 120, "detail.sharpenRadius": 1.5,
        "detail.nrLuminance": 40, "detail.nrColor": 40, "effects.clarity": 40, "effects.texture": 30});
    // one photo plainly edited, one also cropped, straightened and rotated
    for (i, id) in raw.iter().take(2).enumerate() {
        h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id]}}), T);
        let r = h.request("engine.execute", json!({"command": "develop.set", "params": {"values": sharp}}), T);
        assert_eq!(r["ok"], true, "{r}");
        if i == 1 {
            for (command, params) in [("photo.rotateRight", json!({})), ("crop.set", json!({"rect": [0.1, 0.15, 0.8, 0.9], "angle": 3.0}))] {
                let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
                assert_eq!(r["ok"], true, "{command}: {r}");
            }
        }
    }
    for i in 0..3 {
        let pan = (0.3, 0.4);
        h.request("engine.execute", json!({"command": "library.select", "params": {"ids": raw, "active": raw[i]}}), T);
        run(&mut h, "view.survey");
        h.app.survey_zoom.set(ids[i], View { zoom: Zoom::Percent(100.0), pan });
        h.settle(T);
        assert!(h.app.survey_zoom.sharp(ids[i]), "photo {i}");
        // the cell's picture area, clear of the ring around it
        let cell = widget(&h, &format!("cull:{}", raw[i])).unwrap();
        let img = h.app.image_rect.unwrap();
        let canvas = h.app.canvas_rect.unwrap().shrink(14.0);
        let (cw, ch) = (canvas.width() / 2.0, canvas.height() / 2.0);
        let cols = crate::panels::compare::survey_columns(4, canvas);
        assert_eq!(cols, 2);
        let tile = Rect::from_min_size(pos2(canvas.left() + (i % 2) as f32 * cw, canvas.top() + (i / 2) as f32 * ch), vec2(cw, ch)).shrink(40.0);
        let survey_px = photo_pixels(&h, img, tile);
        assert_eq!(cell, img);

        h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [raw[i]]}}), T);
        h.app.ui.view = ViewMode::Detail;
        h.settle(T);
        h.request("engine.execute", json!({"command": "view.navigate", "params": {"zoom": {"percent": 100.0}, "pan": [pan.0, pan.1]}}), T);
        h.settle(T);
        let img = h.app.image_rect.unwrap();
        // on a busy machine the loupe can go quiet before its full render is up, so it is given
        // time to reach Survey's pixels; a real difference still fails below
        let started = std::time::Instant::now();
        let (same, differ, worst) = loop {
            let loupe_px = photo_pixels(&h, img, h.app.canvas_rect.unwrap().shrink(60.0));
            let (mut same, mut differ, mut worst) = (0usize, 0usize, 0u8);
            for (at, a) in &survey_px {
                let Some(b) = loupe_px.get(at) else { continue };
                let d = (0..3).map(|c| a[c].abs_diff(b[c])).max().unwrap_or(0);
                if d == 0 {
                    same += 1;
                } else {
                    differ += 1;
                    worst = worst.max(d);
                }
            }
            if (worst <= 2 && differ * 100 <= same + differ) || started.elapsed() > T {
                break (same, differ, worst);
            }
            h.step_until(std::time::Duration::from_secs(1), |_| false);
        };
        assert!(same + differ > 20_000, "photo {i}: too little to compare ({})", same + differ);
        assert!(worst <= 2 && differ * 100 <= same + differ, "photo {i}: {differ} of {} differ, worst {worst}", same + differ);
    }
}

/// Four demo photos selected, `free` as the system's free memory; `room` for the caches, in originals' worth
/// (all four when `None`). The system reports no memory pressure. Neither that nor the cache size is taken
/// from the computer running the test.
fn selected(free: fn() -> Option<u64>, room: Option<usize>) -> (Headless, Vec<PhotoId>) {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let ids: Vec<PhotoId> = h.app.session.visible_cloned().into_iter().take(4).collect();
    let raw: Vec<u64> = ids.iter().map(|p| p.0).collect();
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": raw, "active": raw[0]}}), T);
    h.settle(T);
    h.app.survey_zoom.free_memory = Some(free);
    h.app.survey_zoom.under_pressure = Some(|| false);
    let p = h.app.session.catalog.photo(ids[0]).unwrap();
    let one = p.width as usize * p.height as usize * 12;
    // (originals get four fifths of the caches)
    h.app.session.media.set_budget(one * room.unwrap_or(4) * 5 / 4 + one / 2);
    (h, ids)
}

/// [`selected`], then into Survey.
fn fresh_survey(free: fn() -> Option<u64>, room: Option<usize>) -> (Headless, Vec<PhotoId>) {
    let (mut h, ids) = selected(free, room);
    run(&mut h, "view.survey");
    (h, ids)
}

fn originals_held(h: &Headless, ids: &[PhotoId]) -> Vec<bool> {
    ids.iter().map(|id| h.app.session.media.has_source(*id, lcc_engine::SourceLevel::Full)).collect()
}

fn plenty() -> Option<u64> {
    Some(u64::MAX)
}

#[test]
fn originals_are_decoded_ahead_once_survey_has_stood_still() {
    let (mut h, ids) = fresh_survey(plenty, None);
    assert!(h.step_until(T, |h| originals_held(h, &ids) == [true; 4]), "{:?}", originals_held(&h, &ids));
    // decoded once: a zoom takes what is there
    let held: Vec<_> = ids.iter().map(|id| h.app.session.media.get(*id, lcc_engine::SourceLevel::Full).unwrap()).collect();
    for id in &ids {
        h.app.survey_zoom.set(*id, View { zoom: Zoom::Percent(100.0), pan: (0.5, 0.5) });
    }
    h.settle(T);
    for (id, before) in ids.iter().zip(&held) {
        assert!(std::sync::Arc::ptr_eq(before, &h.app.session.media.get(*id, lcc_engine::SourceLevel::Full).unwrap()));
    }
}

#[test]
fn the_memory_limit_holds_how_many_are_decoded_ahead() {
    let (mut h, ids) = fresh_survey(plenty, Some(2));
    assert!(h.step_until(T, |h| originals_held(h, &ids) == [true, true, false, false]), "{:?}", originals_held(&h, &ids));
    for _ in 0..60 {
        h.step();
    }
    assert_eq!(originals_held(&h, &ids), [true, true, false, false]);
    // the rest are decoded when zoomed
    h.app.survey_zoom.set(ids[3], View { zoom: Zoom::Percent(100.0), pan: (0.5, 0.5) });
    h.settle(T);
    assert!(h.app.survey_zoom.sharp(ids[3]));
}

/// Survey stands long past the dwell: nothing is decoded ahead, and a zoom still gets sharp.
fn holds_back(mut h: Headless, ids: &[PhotoId]) {
    for _ in 0..90 {
        h.step();
    }
    h.settle(T);
    // (the loupe may have decoded the active photo before Survey was entered)
    assert_eq!(originals_held(&h, ids)[1..], [false; 3]);
    h.app.survey_zoom.set(ids[0], View { zoom: Zoom::Percent(100.0), pan: (0.5, 0.5) });
    h.settle(T);
    assert!(h.app.survey_zoom.sharp(ids[0]));
}

#[test]
fn nothing_is_decoded_ahead_when_memory_is_short_and_zooming_still_works() {
    let (h, ids) = fresh_survey(|| Some(1 << 30), None);
    holds_back(h, &ids);
}

#[test]
fn nothing_is_decoded_ahead_under_memory_pressure_and_zooming_still_works() {
    let (mut h, ids) = selected(plenty, None);
    h.app.survey_zoom.under_pressure = Some(|| true);
    run(&mut h, "view.survey");
    holds_back(h, &ids);
}

#[test]
fn leaving_survey_stops_the_decoding_ahead() {
    let (mut h, ids) = selected(plenty, None);
    // (not settled: the decoding ahead must still be going on)
    h.request("engine.execute", json!({"command": "view.survey"}), T);
    assert!(h.step_until(T, |h| h.app.renderer.loading_original()), "started");
    run(&mut h, "view.detail");
    assert!(!h.app.renderer.loading_original());
    for _ in 0..90 {
        h.step();
    }
    h.settle(T);
    // (the one being decoded may have arrived before the view changed, and the loupe decodes its own photo ahead:
    // nothing else is started)
    assert_eq!(originals_held(&h, &ids)[2..], [false, false], "{:?}", originals_held(&h, &ids));
}

/// Set whenever the app asks for a frame (a second or more ahead is housekeeping, not the next
/// step of a queue).
fn watch(h: &Headless) -> Arc<AtomicBool> {
    let asked = Arc::new(AtomicBool::new(false));
    let seen = asked.clone();
    h.view.ctx.set_request_repaint_callback(move |i| {
        if i.delay < Duration::from_secs(1) {
            seen.store(true, Ordering::SeqCst);
        }
    });
    asked
}

/// Draw frames only when the app asks for one (`asked`), as in a window nobody touches, until
/// `done`: a frame nobody asked for is what the queue must not wait for.
fn untouched(h: &mut Headless, asked: &AtomicBool, what: &str, done: impl Fn(&Headless) -> bool) {
    let t0 = std::time::Instant::now();
    while !done(h) {
        assert!(asked.swap(false, Ordering::SeqCst), "{what}: no frame asked for, the app sleeps");
        assert!(t0.elapsed() < T, "{what}: timed out");
        std::thread::sleep(Duration::from_millis(2));
        h.step();
    }
}

#[test]
fn survey_finishes_its_queue_without_input_and_then_goes_idle() {
    let (mut h, ids) = selected(plenty, None);
    let asked = watch(&h);
    h.request("engine.execute", json!({"command": "view.survey"}), T);
    untouched(&mut h, &asked, "loading ahead", |h| originals_held(h, &ids) == [true; 4]);
    for id in &ids {
        h.app.survey_zoom.set(*id, View { zoom: Zoom::Percent(100.0), pan: (0.5, 0.5) });
    }
    // the frame of the input that zoomed
    h.step();
    untouched(&mut h, &asked, "sharpening", |h| ids.iter().all(|id| h.app.survey_zoom.sharp(*id)));
    goes_quiet(&mut h, &asked, "sharpened");
}

/// Frames as the app asks for them until it asks for none: an app left alone must get there.
fn goes_quiet(h: &mut Headless, asked: &AtomicBool, what: &str) {
    let t0 = std::time::Instant::now();
    while asked.swap(false, Ordering::SeqCst) {
        assert!(t0.elapsed() < Duration::from_secs(60), "{what}: still asking for frames, pending {:?}", h.app.renderer.pending_slots());
        std::thread::sleep(Duration::from_millis(2));
        h.step();
    }
    assert!(h.app.renderer.pending_slots().is_empty(), "{what}: {:?}", h.app.renderer.pending_slots());
}

/// On a dense screen the filmstrip's thumbnails are bigger than the ones Survey stands in with: the
/// two must not replace each other's, frame after frame.
#[test]
fn survey_at_fit_goes_idle_beside_the_filmstrip() {
    let (mut h, ids) = selected(plenty, None);
    h.pixels_per_point = 2.0;
    h.settle(T);
    let asked = watch(&h);
    h.request("engine.execute", json!({"command": "view.survey"}), T);
    goes_quiet(&mut h, &asked, "at Fit");
    assert_eq!(originals_held(&h, &ids), [true; 4]);
}

/// The other HDR photos get no sharp detail: they are not waited for.
#[test]
fn survey_goes_idle_with_zoomed_hdr_photos() {
    struct Display;
    impl crate::HdrOutput for Display {
        fn headroom(&mut self) -> Option<f32> {
            Some(4.0)
        }
        fn upload(&mut self, slot: u8, _: usize, _: usize, _: &[f32]) -> Result<egui::TextureId, String> {
            Ok(egui::TextureId::User(1000 + u64::from(slot)))
        }
    }
    let services = Services { png: None, hdr_output: Some(Box::new(Display)), ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let ids: Vec<PhotoId> = h.app.session.visible_cloned().into_iter().take(3).collect();
    let raw: Vec<u64> = ids.iter().map(|p| p.0).collect();
    for id in &raw {
        h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id]}}), T);
        h.request("engine.execute", json!({"command": "develop.hdr", "params": {"enabled": true}}), T);
    }
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": raw, "active": raw[0]}}), T);
    run(&mut h, "view.survey");
    let asked = watch(&h);
    for id in &ids {
        h.app.survey_zoom.set(*id, View { zoom: Zoom::Percent(100.0), pan: (0.5, 0.5) });
    }
    h.step();
    goes_quiet(&mut h, &asked, "zoomed");
    assert!(h.app.survey_zoom.sharp(ids[0]), "the active one");
}

#[test]
fn survey_sharpens_hdr_photos_without_input_and_then_goes_idle() {
    let (mut h, ids, _) = hdr_survey(&[0, 1, 2, 3]);
    let asked = watch(&h);
    look_at(&mut h, &ids, 100.0, (0.5, 0.5));
    h.step();
    untouched(&mut h, &asked, "sharpening HDR", |h| ids.iter().all(|id| h.app.survey_zoom.sharp(*id)));
    assert!((0..ids.len()).all(|i| hdr_frame(&h, i).is_some()), "their HDR windows");
    goes_quiet(&mut h, &asked, "HDR sharpened");
}

#[test]
fn another_module_releases_what_survey_holds_and_coming_back_loads_it_again() {
    let (mut h, ids) = fresh_survey(plenty, None);
    for id in &ids {
        h.app.survey_zoom.set(*id, View { zoom: Zoom::Percent(100.0), pan: (0.5, 0.5) });
    }
    h.settle(T);
    let before = views(&h, &ids);
    let panes: Vec<u8> = (0..4).map(|i| crate::render::PANE_COMPARE + i).collect();
    for module in ["map", "book", "print", "slideshow", "web"] {
        assert_eq!(originals_held(&h, &ids), [true; 4], "{module}: held in Survey");
        h.request("engine.execute", json!({"command": "module.switch", "params": {"module": module}}), T);
        h.settle(T);
        assert_eq!(h.app.ui.view, ViewMode::Survey, "{module}: the view stays");
        assert!(originals_held(&h, &ids).iter().filter(|held| **held).count() <= 1, "{module}: {:?}", originals_held(&h, &ids));
        assert_eq!(h.app.renderer.tiles.bytes(), 0, "{module}");
        assert!(panes.iter().all(|&p| h.app.renderer.window_texture(p).is_none()), "{module}");

        h.request("engine.execute", json!({"command": "module.switch", "params": {"module": "library"}}), T);
        h.settle(T);
        assert_eq!(views(&h, &ids), before, "{module}: zoom and position are kept");
        assert!(h.step_until(T, |h| originals_held(h, &ids) == [true; 4] && ids.iter().all(|id| h.app.survey_zoom.sharp(*id))), "{module}");
    }
}

#[test]
fn another_module_cancels_the_decoding_ahead() {
    let (mut h, ids) = selected(plenty, None);
    // (not settled: the decoding ahead must still be going on)
    h.request("engine.execute", json!({"command": "view.survey"}), T);
    assert!(h.step_until(T, |h| h.app.renderer.loading_original()), "started");
    h.request("engine.execute", json!({"command": "module.switch", "params": {"module": "map"}}), T);
    for _ in 0..90 {
        h.step();
    }
    assert!(!h.app.renderer.loading_original());
    assert!(originals_held(&h, &ids).iter().filter(|held| **held).count() <= 1, "{:?}", originals_held(&h, &ids));
}

/// Photo ids are local to a catalog: another one's photos start at Fit.
#[test]
fn another_library_starts_at_fit() {
    let (mut h, ids, r) = survey();
    click(&mut h, at(r[0], 0.5, 0.5), false);
    assert!(h.app.survey_zoom.any_zoomed());
    let dir = lcc_testkit::TempDir::new("lc-ui-survey-library");
    h.app.run("app.openLibrary", json!({"path": dir.join("B").to_string_lossy(), "demo": true})).unwrap();
    assert!(!h.app.survey_zoom.any_zoomed());
    assert_eq!(views(&h, &ids), [FIT; 4]);
    h.app.session.close_library().unwrap();
}

#[test]
fn the_import_tab_releases_what_survey_holds() {
    let (mut h, ids) = fresh_survey(plenty, None);
    h.app.survey_zoom.set(ids[0], View { zoom: Zoom::Percent(100.0), pan: (0.5, 0.5) });
    assert!(h.step_until(T, |h| originals_held(h, &ids) == [true; 4]));
    h.settle(T);
    h.app.ui.settings.import_as_tab = true;
    run(&mut h, "view.importTab");
    assert!(originals_held(&h, &ids).iter().filter(|held| **held).count() <= 1, "{:?}", originals_held(&h, &ids));
    assert_eq!(h.app.renderer.tiles.bytes(), 0);
}

#[test]
fn another_module_releases_the_hdr_windows_and_coming_back_draws_them_again() {
    let (mut h, ids, shown) = hdr_survey(&[0, 1, 2, 3]);
    look_at(&mut h, &ids, 100.0, (0.5, 0.5));
    sharpen_in_turn(&mut h, &ids);
    assert!(shown.borrow().zoomed() > 0);
    h.request("engine.execute", json!({"command": "module.switch", "params": {"module": "map"}}), T);
    h.settle(T);
    h.step();
    assert_eq!(shown.borrow().zoomed(), 0, "another module");
    assert!((0..ids.len()).all(|i| hdr_frame(&h, i).is_none()));
    h.request("engine.execute", json!({"command": "module.switch", "params": {"module": "library"}}), T);
    sharpen_in_turn(&mut h, &ids);
    assert!((0..ids.len()).all(|i| hdr_frame(&h, i).is_some()), "and back");
}

/// Draw frames, calling `check` after each, until every photo is sharp with nothing rendering, and
/// for as long again.
fn every_frame(h: &mut Headless, ids: &[PhotoId], mut check: impl FnMut(&Headless, usize)) {
    let started = std::time::Instant::now();
    let (mut frame, mut done) = (0, 0);
    while done < 100 {
        h.step();
        check(h, frame);
        let busy = (0..ids.len()).any(|i| h.app.renderer.pane_pending(pane(i)));
        done = if !busy && ids.iter().all(|id| h.app.survey_zoom.sharp(*id)) { done + 1 } else { 0 };
        frame += 1;
        assert!(started.elapsed() < T, "sharp: {:?}", ids.iter().map(|id| h.app.survey_zoom.sharp(*id)).collect::<Vec<_>>());
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn keys(h: &Headless) -> [u64; 4] {
    [0, 1, 2, 3].map(|i| hdr_frame(h, i).expect("a window").key)
}

fn set_exposure(h: &mut Headless, ids: &[PhotoId], value: f32) {
    let ids: Vec<u64> = ids.iter().map(|p| p.0).collect();
    h.app.session.execute("develop.set", &json!({"ids": ids, "values": {"light.exposure": value}})).unwrap();
}

fn sharp_hdr_survey() -> (Headless, Vec<PhotoId>) {
    let (mut h, ids, _) = hdr_survey(&[0, 1, 2, 3]);
    look_at(&mut h, &ids, 100.0, (0.5, 0.5));
    sharpen_in_turn(&mut h, &ids);
    (h, ids)
}

/// The photo at 2 is the active one.
#[test]
fn an_edit_of_the_active_hdr_photo_never_loses_its_window() {
    let (mut h, ids) = sharp_hdr_survey();
    let old = keys(&h);
    set_exposure(&mut h, &ids[2..3], 1.0);
    every_frame(&mut h, &ids, |h, frame| assert!(hdr_frame(h, 2).is_some(), "no window in frame {frame}"));
    assert_ne!(keys(&h)[2], old[2]);
}

#[test]
fn a_held_slider_keeps_the_hdr_window_and_releasing_it_sharpens_every_photo() {
    let (mut h, ids) = sharp_hdr_survey();
    h.app.ui.settings.high_quality_adjustment_previews = false;
    let old = keys(&h);
    h.app.session.begin_interaction("Exposure").unwrap();
    set_exposure(&mut h, &ids[2..3], 0.5);
    let mut missing = Vec::new();
    for frame in 0..300 {
        h.step();
        if hdr_frame(&h, 2).is_none() {
            missing.push(frame);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(missing.is_empty(), "no window in {} of 300 frames", missing.len());
    let draft = keys(&h)[2];
    assert_ne!(draft, old[2]);
    let asked = watch(&h);
    h.app.session.end_interaction().unwrap();
    every_frame(&mut h, &ids, |h, frame| assert!(hdr_frame(h, 2).is_some(), "no window in frame {frame}"));
    assert_ne!(keys(&h)[2], draft, "full quality");
    goes_quiet(&mut h, &asked, "released");
}

/// An edit of all four: the active photo keeps a window throughout; another one is dropped at once,
/// and once its new window is there it stays.
fn an_edit_of_all(dragging: bool) {
    let (mut h, ids) = sharp_hdr_survey();
    h.app.ui.settings.high_quality_adjustment_previews = false;
    let old = keys(&h);
    if dragging {
        h.app.session.begin_interaction("Exposure").unwrap();
    }
    set_exposure(&mut h, &ids, 1.0);
    let mut back = [false; 4];
    every_frame(&mut h, &ids, |h, frame| {
        assert!(hdr_frame(h, 2).is_some(), "active: no window in frame {frame}");
        for i in [0, 1, 3] {
            let shown = hdr_frame(h, i);
            assert!(shown.is_none_or(|f| f.key != old[i]), "photo {i}: the old edit in frame {frame}");
            assert!(shown.is_some() || !back[i], "photo {i}: gone again in frame {frame}");
            back[i] |= shown.is_some();
        }
    });
    assert!((0..4).all(|i| keys(&h)[i] != old[i]));
    if dragging {
        let asked = watch(&h);
        h.app.session.end_interaction().unwrap();
        every_frame(&mut h, &ids, |h, frame| assert!(hdr_frame(h, 2).is_some(), "active: no window in frame {frame}"));
        goes_quiet(&mut h, &asked, "released");
    }
}

#[test]
fn an_edit_of_several_hdr_photos_shows_no_old_window_and_does_not_flicker() {
    an_edit_of_all(false);
}

#[test]
fn a_held_slider_on_several_hdr_photos_does_not_flicker() {
    an_edit_of_all(true);
}
