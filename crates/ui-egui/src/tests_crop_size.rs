//! The exported size at the crop box: the number is the exported file's own, for every kind of crop and whatever the
//! export settings come from; it follows the crop live, and stays out of the way.

use std::path::Path;
use std::sync::Arc;

use egui::{Modifiers, Pos2, Rect, vec2};
use lcc_catalog::{MediaKind, Op, Photo, PhotoId, Source};
use lcc_engine::export::{ExportFormat, ExportOptions, encode_image, export_photo, output_size};
use lcc_raster::Rgba8;
use lcc_testkit::TempDir;
use serde_json::{Value, json};

use crate::crop_size::{RED, WIDGET};
use crate::headless::Headless;
use crate::tests_crop_draw::{MODES, Setup, T, boxed, exec, held, move_to, point, press, ratio, release, set};
use crate::{LccApp, Services};

/// The pictures are small, so that each export is quick.
const LONG: usize = 900;
const SHORT: usize = 600;

/// A grid of soft discs, its red and blue planes magnified by `red` and `blue` (lateral chromatic aberration).
fn discs(w: usize, h: usize, red: f64, blue: f64) -> Rgba8 {
    let (cx, cy, cell) = (w as f64 / 2.0, h as f64 / 2.0, 90.0);
    let at = move |x: f64, y: f64, by: f64| {
        let (x, y) = (cx + (x - cx) / (1.0 + by), cy + (y - cy) / (1.0 + by));
        let d = ((x / cell).fract() - 0.5).hypot((y / cell).fract() - 0.5) * cell - cell * 0.28;
        (255.0 * (0.25 + 0.6 * ((d / 1.8).clamp(-0.5, 0.5) + 0.5))) as u8
    };
    Rgba8::from_fn(w, h, |x, y| {
        let (x, y) = (x as f64 + 0.5, y as f64 + 0.5);
        [at(x, y, red), at(x, y, 0.0), at(x, y, blue), 255]
    })
}

/// The Crop tool on `picture`, imported from a folder of its own.
fn open(tag: &str, picture: &Rgba8, moves: &str) -> (TempDir, Headless) {
    let dir = TempDir::new(&format!("lc-crop-size-{tag}"));
    let file = Path::new(&*dir).join("picture.png");
    std::fs::write(&file, encode_image(picture, &ExportOptions { format: ExportFormat::Png, ..Default::default() }).unwrap()).unwrap();
    let mut app = LccApp::new(lcc_engine::Session::new().with_fs(), Services { png: None, ..Default::default() });
    app.ui.modern.enabled = false;
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    exec(&mut h, "library.import", json!({"paths": [file.to_string_lossy()]}));
    h.settle(T);
    let id = h.app.session.catalog.photos().next().expect("imported").id;
    exec(&mut h, "library.select", json!({"ids": [id.0], "active": id.0}));
    crop_tool(&mut h);
    exec(&mut h, "view.cropDragMoves", json!({"to": moves}));
    h.settle(T);
    (dir, h)
}

fn crop_tool(h: &mut Headless) {
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    if h.app.ui.right != crate::state::RightPanel::Crop {
        exec(h, "panel.crop", json!({}));
    }
    h.settle(T);
}

fn active(h: &Headless) -> PhotoId {
    h.app.session.active().expect("a photo")
}

fn rect(h: &Headless, id: &str) -> Option<Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
}

/// The label's text and whether it is red; `None` when it is not drawn.
fn label(h: &Headless) -> Option<(String, bool)> {
    let at = rect(h, WIDGET)?;
    h.view.shapes.iter().find_map(|s| match &s.shape {
        egui::Shape::Text(t) if t.pos.distance(at.min + vec2(6.0, 3.0)) < 0.5 => {
            Some((t.galley.job.text.clone(), t.galley.job.sections.iter().any(|s| s.format.color == RED)))
        }
        _ => None,
    })
}

fn says((w, h): (usize, usize), red: bool) -> Option<(String, bool)> {
    Some((format!("{w} × {h}"), red))
}

/// The photo's size as an export with `resize` settings has it now.
fn sized(h: &Headless, params: &Value) -> (usize, usize) {
    output_size(h.app.session.catalog.photo(active(h)).unwrap(), &ExportOptions::from_json(params))
}

/// The pixels of the PNG file an export under `params` writes.
fn file_size(h: &mut Headless, params: &Value) -> (usize, usize) {
    let id = active(h);
    let e = export_photo(&mut h.app.session, id, &ExportOptions::from_json(params), 1).unwrap();
    let bytes = e.contents().unwrap();
    let side = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    (side(16), side(20))
}

fn settings(params: Value) -> Value {
    let mut p = json!({"format": "png"});
    p.as_object_mut().unwrap().extend(params.as_object().unwrap().clone());
    p
}

fn develop(s: Value) -> (&'static str, Value) {
    ("develop.merge", json!({"settings": s}))
}

/// Whether the label says the size of the file really written, at full size, smaller, and for a crop too small with
/// Don't Enlarge on (in red) and off.
#[track_caller]
fn says_the_files_size(h: &mut Headless, what: &str) {
    let full = sized(h, &json!({"longEdge": 0}));
    let long = full.0.max(full.1);
    for (params, red) in [
        (json!({"longEdge": 0}), false),
        (json!({"longEdge": (long * 2 / 3).max(1)}), false),
        (json!({"longEdge": long + 150, "dontEnlarge": true}), true),
        (json!({"longEdge": long + 150, "dontEnlarge": false}), false),
    ] {
        let params = settings(params);
        h.app.session.last_export = Some(params.clone());
        h.step();
        let file = file_size(h, &params);
        assert_eq!(label(h), says(file, red), "{what}, {params}");
    }
}

#[test]
fn the_number_is_the_size_of_the_file_an_export_writes() {
    let cases: Vec<(&str, Setup)> = vec![
        ("whole photo", vec![]),
        ("crop", vec![set([0.113, 0.207, 0.731, 0.902])]),
        ("turned 90°", vec![set([0.1, 0.2, 0.7, 0.9]), ("photo.rotateRight", json!({}))]),
        ("straightened", vec![set([0.2, 0.2, 0.8, 0.8]), ("crop.straighten", json!({"angle": 7.3}))]),
        ("lens correction", vec![develop(json!({"optics": {"distortion": 70.0}}))]),
        ("lens correction the other way", vec![develop(json!({"optics": {"distortion": -70.0}}))]),
        ("constrain crop", vec![develop(json!({"geometry": {"vertical": 45.0, "constrain_crop": true}}))]),
        ("extended", vec![("crop.extend", json!({"on": true})), set([-0.2, 0.1, 0.8, 1.15])]),
        ("tiny", vec![set([0.5, 0.5, 0.5213, 0.5237])]),
    ];
    for (w, h) in [(LONG, SHORT), (SHORT, LONG)] {
        let (_dir, mut ui) = open(&format!("table-{w}"), &discs(w, h, 0.0, 0.0), "photo");
        let mut shrunk = 0;
        for (name, setup) in &cases {
            for (c, p) in setup {
                exec(&mut ui, c, p.clone());
            }
            ui.settle(T);
            let what = format!("{w} × {h}, {name}");
            says_the_files_size(&mut ui, &what);
            shrunk += usize::from(name.starts_with("lens") && sized(&ui, &json!({"longEdge": 0})).0 < w);
            for _ in setup {
                exec(&mut ui, "edit.undo", json!({}));
            }
            ui.settle(T);
            assert_eq!(sized(&ui, &json!({"longEdge": 0})), (w, h), "{what}: undone");
        }
        assert!(shrunk >= 1, "a lens correction takes some of the crop");
        // a virtual copy has a crop of its own
        exec(&mut ui, "photo.virtualCopy", json!({}));
        let copy = ui.app.session.catalog.photos().map(|p| p.id).max().unwrap();
        exec(&mut ui, "library.select", json!({"ids": [copy.0], "active": copy.0}));
        exec(&mut ui, "crop.set", json!({"rect": [0.5, 0.0, 1.0, 1.0]}));
        ui.settle(T);
        assert_eq!(sized(&ui, &json!({"longEdge": 0})), (w / 2, h));
        says_the_files_size(&mut ui, "virtual copy");
    }
}

/// A strip so thin that the file made small takes its true shape, not the one of its whole pixels.
#[test]
fn a_thin_strip_made_small_has_the_files_size() {
    let (_dir, mut h) = open("strip", &discs(1600, 400, 0.0, 0.0), "photo");
    exec(&mut h, "crop.set", json!({"rect": [0.0, 0.3, 1.0, 0.3 + 80.49 / 400.0]}));
    let params = settings(json!({"longEdge": 609}));
    h.app.session.last_export = Some(params.clone());
    h.settle(T);
    assert_eq!(sized(&h, &json!({"longEdge": 0})), (1600, 80));
    let file = file_size(&mut h, &params);
    assert_eq!(file, (596, 30));
    assert_ne!(file, sized(&h, &params), "the size from whole pixels is another");
    assert_eq!(label(&h), says(file, false));
}

/// A clip is exported as a movie, which Image Sizing does not apply to: its crop box has no label.
#[test]
fn a_video_clip_has_no_label() {
    let (dir, mut h) = open("clip", &discs(LONG, SHORT, 0.0, 0.0), "photo");
    assert!(label(&h).is_some());
    let s = &mut h.app.session;
    let id = s.catalog.alloc_photo_id();
    let path = Path::new(&*dir).join("missing.mp4").to_string_lossy().into_owned();
    let mut clip = Photo::new(id, Source::File { path }, "missing.mp4", "MP4", 3840, 2160, "now");
    clip.kind = MediaKind::Video;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(clip) }).unwrap();
    exec(&mut h, "library.select", json!({"ids": [id.0], "active": id.0}));
    crop_tool(&mut h);
    assert!(rect(&h, "cropHandle:0").is_some(), "the crop box is there");
    assert!(rect(&h, WIDGET).is_none());
}

/// "Rendering…" stands beside the label, or above it in a view too narrow for both, and always in the view.
#[test]
fn the_rendering_message_stays_in_a_narrow_view() {
    let ctx = egui::Context::default();
    for width in [150.0, 220.0, 290.0, 600.0] {
        let canvas = Rect::from_min_size(Pos2::ZERO, vec2(width, 500.0));
        let own = Rect::from_center_size(Pos2::new(width / 2.0, 478.0), vec2(90.0, 22.0));
        let mut pill = Rect::NOTHING;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            pill = crate::panels::detail::loupe_pill(ui, canvas, canvas, None, "loupe:rendering", "Rendering…", false, Some(own));
        });
        out.textures_delta.clear();
        assert!(canvas.contains_rect(pill) && !pill.intersects(own), "{width}: {pill:?} beside {own:?}");
    }
}

/// Remove CA pulls the render's crop in by what it finds in the pixels, which the size can't know; the file has the
/// size asked for all the same.
#[test]
fn removing_chromatic_aberration_leaves_the_files_size_as_shown() {
    let picture = discs(LONG, SHORT, 0.004, -0.003);
    let (_dir, mut h) = open("ca", &picture, "photo");
    exec(&mut h, "develop.merge", json!({"settings": {"optics": {"remove_ca": true}}}));
    h.settle(T);
    let linear = lcc_raster::Rgb32f::from_fn(LONG, SHORT, |x, y| {
        let p = picture.data[y * LONG + x];
        [0, 1, 2].map(|c| lcc_color::transfer::srgb_to_linear(f32::from(p[c]) / 255.0))
    });
    let d = h.app.session.develop_of(active(&h)).unwrap();
    let drawn = lcc_pipeline::frame_for(&linear, &Default::default(), &d, true).native_size();
    assert!(drawn.0 < LONG as f64 - 2.0, "the render's crop shrinks: {drawn:?}");
    says_the_files_size(&mut h, "Remove CA");
}

/// An original that is missing: its recorded size counts, with its lens correction.
#[test]
fn a_raw_with_a_lens_correction_whose_file_is_missing_has_its_size() {
    let (_dir, mut h) = open("raw", &discs(LONG, SHORT, 0.0, 0.0), "photo");
    let warp = lcc_develop::EmbeddedWarp { planes: [[1.0, 0.08, 0.0, 0.0, 0.0, 0.0]; 3], center: lcc_geom::Point::new(0.5, 0.5), radius: 0.6 };
    let s = &mut h.app.session;
    let id = s.catalog.alloc_photo_id();
    let mut p = Photo::new(id, Source::File { path: "/nowhere/a.nef".into() }, "a.nef", "NEF", 3000, 2000, "now");
    p.kind = MediaKind::Raw;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    exec(&mut h, "library.select", json!({"ids": [id.0], "active": id.0}));
    crop_tool(&mut h);
    h.app.session.last_export = Some(settings(json!({"longEdge": 0})));
    h.step();
    assert_eq!(label(&h), says((3000, 2000), false));
    let cropped = |h: &mut Headless| {
        let p = h.app.session.catalog.photo(id).unwrap().clone();
        crate::panels::metadata::common_cropped(&mut h.app.full_sizes, &[p]).expect("known at once")
    };
    assert_eq!(cropped(&mut h).as_deref(), Some("3000 × 2000"));
    // the file's lens data arrives later, as a reload brings it: neither number is left as it was
    exec(&mut h, "develop.merge", json!({"settings": {"optics": {"lens_profile": true}}}));
    for k in [0.08, -0.08] {
        let mut lens = lcc_develop::EmbeddedLens { warp: Some(warp), ..Default::default() };
        lens.warp.as_mut().unwrap().planes = [[1.0, k, 0.0, 0.0, 0.0, 0.0]; 3];
        h.app.session.catalog.apply(Op::SetEmbeddedLens { id, lens: Some(Box::new(lens)) }).unwrap();
        h.step();
        let now = sized(&h, &json!({"longEdge": 0}));
        assert_eq!(label(&h), says(now, false), "{k}");
        assert_eq!(cropped(&mut h), Some(format!("{} × {}", now.0, now.1)), "{k}");
        if k > 0.0 {
            assert_ne!(now, (3000, 2000));
        }
    }
}

/// The Export tab's settings count once it has been open; until then those it would open with, so opening it changes
/// nothing.
#[test]
fn the_settings_are_the_export_tabs_or_those_it_opens_with() {
    let (_dir, mut h) = open("source", &discs(LONG, SHORT, 0.0, 0.0), "photo");
    let whole = says((LONG, SHORT), false);
    let held_back = says((LONG, SHORT), true);
    h.app.ui.settings.export_popup.draft = Some(settings(json!({"longEdge": 300})));
    // [stored by the last export, in the normal layout, in the Compact one]
    for (last, normal, compact) in [
        // never exported: 2048 px, not enlarged
        (None, held_back.clone(), says((300, 200), false)),
        (Some(settings(json!({"longEdge": 450}))), says((450, 300), false), says((300, 200), false)),
        (Some(settings(json!({"longEdge": 0}))), whole.clone(), says((300, 200), false)),
        // a watermark was set up, no size chosen: the tab opens at 2048 px
        (Some(json!({"watermark": null})), held_back.clone(), says((300, 200), false)),
        // Image Sizing does not apply
        (Some(json!({"format": "original", "longEdge": 450})), whole.clone(), says((300, 200), false)),
        (Some(json!({"format": "dng", "longEdge": 450})), whole.clone(), says((300, 200), false)),
    ] {
        h.app.session.last_export = last.clone();
        for (layout, want) in [(false, &normal), (true, &compact)] {
            h.app.ui.settings.compact_layout = layout;
            crate::export_module::forget_form(&h.view.ctx);
            h.step();
            assert_eq!(&label(&h), want, "{last:?}, compact {layout}");
            // (the Export tab, or the popup the Compact layout opens in its place)
            exec(&mut h, "module.export", json!({}));
            h.settle(T);
            assert_eq!(h.app.ui.dialog.take().is_some(), layout);
            h.step();
            if !layout {
                exec(&mut h, "module.develop", json!({}));
            }
            crop_tool(&mut h);
            assert_eq!(&label(&h), want, "{last:?}, compact {layout}: after Export was open");
        }
    }
    // no draft in the Compact layout: the last export
    h.app.ui.settings.export_popup.draft = None;
    h.app.session.last_export = Some(settings(json!({"longEdge": 450})));
    crate::export_module::forget_form(&h.view.ctx);
    h.step();
    assert_eq!(label(&h), says((450, 300), false), "compact, no draft");
    h.app.ui.settings.compact_layout = false;
    // the tab, changed and not exported
    exec(&mut h, "module.export", json!({}));
    h.settle(T);
    crate::export_module::set_form_size(
        &h.view.ctx,
        Some(lcc_engine::export::Resize { dont_enlarge: false, ..lcc_engine::export::Resize::long_edge(1800) }),
    );
    exec(&mut h, "module.develop", json!({}));
    crop_tool(&mut h);
    assert_eq!(label(&h), says((1800, 1200), false), "the tab's own settings");
    h.app.session.last_export = Some(settings(json!({"longEdge": 300})));
    h.step();
    assert_eq!(label(&h), says((1800, 1200), false), "not the last export once the tab has been open");
    // the other layouts have no Export tab, and never use what it was left at
    h.app.ui.settings.compact_layout = true;
    h.step();
    assert_eq!(label(&h), says((300, 200), false), "the popup's settings in the Compact layout");
    h.app.ui.settings.compact_layout = false;
    // the Modern layout has no Export tab: its dialog opens with the last export
    h.app.ui.modern.enabled = true;
    assert_eq!(crate::export_module::sizing(&mut h.app, &h.view.ctx).map(|r| r.value), Some(300.0));
}

/// Every frame of a drag, and every other change of the crop, shows the size of the crop as it then is.
#[test]
fn it_follows_every_change_of_the_crop() {
    for mode in MODES {
        let (_dir, mut h) = open(&format!("live-{mode}"), &discs(LONG, SHORT, 0.0, 0.0), mode);
        let full = settings(json!({"longEdge": 0}));
        h.app.session.last_export = Some(full.clone());
        exec(&mut h, "crop.aspect", json!({"aspect": "free"}));
        exec(&mut h, "crop.set", json!({"rect": [0.3, 0.3, 0.7, 0.7]}));
        h.settle(T);
        let start = label(&h);
        assert_eq!(start, says((360, 240), false), "{mode}");
        #[track_caller]
        fn now(h: &mut Headless, full: &Value, what: &str) -> Option<(String, bool)> {
            h.step();
            let l = label(h);
            assert_eq!(l, says(sized(h, full), false), "{what}");
            l
        }
        // (the handle taken, how far, whether the size changes)
        for (name, handle, by, alt, changes) in [
            ("edge", Some(5), vec2(60.0, 0.0), false, true),
            ("corner", Some(2), vec2(50.0, 30.0), false, true),
            ("move", None, vec2(25.0, 15.0), false, false),
            ("draw", None, vec2(-90.0, 70.0), true, true),
        ] {
            let what = format!("{mode}, {name}");
            let b = boxed(&h);
            let from = handle.map_or(b.center() + vec2(7.0, 9.0), |i: usize| rect(&h, &format!("cropHandle:{i}")).unwrap().center());
            held(&mut h, if alt { Modifiers::ALT } else { Modifiers::NONE });
            press(&mut h, from);
            let mut seen = vec![];
            for k in 1..=3 {
                move_to(&mut h, from + by * ((k - 1) as f32 / 3.0), from + by * (k as f32 / 3.0));
                seen.push(now(&mut h, &full, &what));
            }
            assert_eq!(seen[0] != seen[2], changes, "{what}: {seen:?}");
            release(&mut h, from + by);
            held(&mut h, Modifiers::NONE);
            assert_eq!(now(&mut h, &full, &what), seen[2], "{what}: released");
            exec(&mut h, "edit.undo", json!({}));
            h.settle(T);
            assert_eq!(label(&h), start, "{what}: undone");
        }
        for (name, setup) in [("X", ("crop.rotateAspect", json!({}))), ("ratio", ratio("1x1"))] {
            exec(&mut h, setup.0, setup.1);
            h.settle(T);
            assert_ne!(now(&mut h, &full, name), start, "{mode}, {name}");
            exec(&mut h, "edit.undo", json!({}));
            h.settle(T);
            assert_eq!(label(&h), start, "{mode}, {name}: undone");
        }
        // turned by a corner: upright, its numbers the other way round
        exec(&mut h, "crop.aspect", json!({"aspect": "original"}));
        h.settle(T);
        let b = boxed(&h);
        press(&mut h, b.right_bottom());
        move_to(&mut h, b.right_bottom(), b.left_top() + vec2(b.height() * 1.4, b.width() * 1.6));
        now(&mut h, &full, "turned by a corner");
        let (w, ht) = sized(&h, &full);
        assert!(ht > w, "{mode}: {w} × {ht}");
        release(&mut h, b.left_top() + vec2(b.height() * 1.4, b.width() * 1.6));
    }
}

fn stands_clear(h: &Headless, what: &str) -> Rect {
    let r = rect(h, WIDGET).unwrap_or_else(|| panic!("{what}: no label"));
    assert!(h.app.canvas_rect.unwrap().contains_rect(r), "{what}: {r:?} leaves the view");
    for i in 0..8 {
        let handle = rect(h, &format!("cropHandle:{i}")).unwrap();
        assert!(!handle.intersects(r), "{what}: on handle {i}");
    }
    for other in ["canvas:navigator", "loupe:shotInfo"] {
        assert!(rect(h, other).is_none_or(|m| !m.intersects(r)), "{what}: on {other}");
    }
    r
}

#[test]
fn it_stands_at_the_box_and_takes_no_clicks() {
    for mode in MODES {
        let (_dir, mut h) = open(&format!("place-{mode}"), &discs(LONG, SHORT, 0.0, 0.0), mode);
        assert!(rect(&h, "loupe:shotInfo").is_some(), "the info line under the photo");
        let inside = stands_clear(&h, mode);
        assert!(boxed(&h).contains_rect(inside), "{mode}: inside a box that fills the photo");
        exec(&mut h, "crop.set", json!({"rect": [0.2, 0.2, 0.9, 0.8]}));
        for angle in [0.0, 12.0] {
            exec(&mut h, "crop.straighten", json!({"angle": angle}));
            h.settle(T);
            let (r, b) = (stands_clear(&h, mode), boxed(&h));
            assert!((r.center().x - b.center().x).abs() < 1.0 && r.top() > b.bottom(), "{mode}, {angle}°: {r:?} at {b:?}");
        }
        // zoomed in, in the middle and into a corner, with the overview map
        h.app.ui.navigator = true;
        for (percent, pan) in [(200.0, [0.5, 0.5]), (400.0, [0.9, 0.9]), (400.0, [0.1, 0.9])] {
            exec(&mut h, "view.navigate", json!({"zoom": {"percent": percent}, "pan": pan}));
            h.settle(T);
            assert!(rect(&h, "canvas:navigator").is_some(), "{mode}: the map shows");
            if rect(&h, WIDGET).is_some() {
                stands_clear(&h, &format!("{mode}, {percent} % at {pan:?}"));
            } else {
                assert!(!boxed(&h).intersects(h.app.canvas_rect.unwrap().shrink(40.0)), "{mode}, {percent} %: left out with room for it");
            }
        }
        exec(&mut h, "view.zoomFit", json!({}));
        h.settle(T);
        // a press on the label does what a press there does without it: outside the box it rotates
        let at = rect(&h, WIDGET).unwrap().center();
        press(&mut h, at);
        move_to(&mut h, at, at + vec2(40.0, 0.0));
        assert!(matches!(h.app.gesture, Some(crate::panels::detail::Gesture::CropRotate { .. })), "{mode}: {:?}", h.app.gesture);
        release(&mut h, at + vec2(40.0, 0.0));
    }
}

/// Rotating with the pointer by the label: it makes room for the angle until the release, and not by turns.
#[test]
fn it_makes_room_for_the_angle_until_the_release() {
    let (_dir, mut h) = open("angle", &discs(LONG, SHORT, 0.0, 0.0), "photo");
    exec(&mut h, "crop.set", json!({"rect": [0.3, 0.3, 0.7, 0.7]}));
    h.settle(T);
    let own = rect(&h, WIDGET).unwrap();
    // far from it at first: both show
    let far = Pos2::new(own.left() - 260.0, own.center().y);
    press(&mut h, far);
    point(&mut h, far + vec2(8.0, 0.0));
    point(&mut h, far + vec2(12.0, 0.0));
    assert!(rect(&h, WIDGET).is_some() && rect(&h, "cropAngleReadout").is_some(), "apart");
    let mut gone = false;
    for x in [200.0, 230.0, 260.0, 300.0, 100.0, 20.0] {
        point(&mut h, far + vec2(x, 0.0));
        h.step();
        let (l, a) = (rect(&h, WIDGET), rect(&h, "cropAngleReadout").expect("the angle stays"));
        assert!(l.is_none_or(|l| !l.intersects(a)), "{x}: {l:?} on {a:?}");
        assert!(!gone || l.is_none(), "{x}: back before the release");
        gone |= l.is_none();
    }
    assert!(gone, "the pointer passed by the label");
    release(&mut h, far + vec2(20.0, 0.0));
    h.step();
    assert!(rect(&h, WIDGET).is_some(), "back after the release");
}

/// It goes with the handles and the box: hidden while a slider that is not the crop's moves, with the Straighten tool,
/// and with the Crop tool closed.
#[test]
fn it_goes_with_the_handles() {
    let (_dir, mut h) = open("hidden", &discs(LONG, SHORT, 0.0, 0.0), "photo");
    assert!(label(&h).is_some());
    h.app.ui.dragging_control = Some("light.exposure".into());
    h.step();
    assert!(rect(&h, WIDGET).is_none(), "an exposure drag");
    h.app.ui.dragging_control = Some("crop.angle".into());
    h.step();
    assert!(rect(&h, WIDGET).is_some(), "the crop's own slider");
    h.app.ui.dragging_control = None;
    h.app.ui.tool = "straighten".into();
    h.step();
    assert!(rect(&h, WIDGET).is_none(), "the Straighten tool");
    h.app.ui.tool.clear();
    exec(&mut h, "panel.edit", json!({}));
    h.settle(T);
    assert!(rect(&h, WIDGET).is_none(), "the Crop tool closed");
}

/// The Cropped row of the metadata is the crop's real size, the right way round, and up to date after each change.
#[test]
fn the_cropped_row_is_the_crops_real_size() {
    for (w, ht) in [(LONG, SHORT), (SHORT, LONG)] {
        let (_dir, mut h) = open(&format!("meta-{w}"), &discs(w, ht, 0.0, 0.0), "photo");
        let row = |h: &mut Headless| {
            let p = h.app.session.catalog.photo(active(h)).unwrap().clone();
            assert_eq!(
                Some(Some(crate::panels::metadata::value(&p, "cropped"))),
                crate::panels::metadata::common_cropped(&mut h.app.full_sizes, std::slice::from_ref(&p))
            );
            crate::panels::metadata::value(&p, "cropped")
        };
        assert_eq!(row(&mut h), format!("{w} × {ht}"));
        exec(&mut h, "crop.set", json!({"rect": [0.0, 0.0, 0.5, 1.0]}));
        assert_eq!(row(&mut h), format!("{} × {ht}", w / 2));
        exec(&mut h, "photo.rotateRight", json!({}));
        assert_eq!(row(&mut h), format!("{ht} × {}", w / 2), "turned 90°");
        exec(&mut h, "develop.merge", json!({"settings": {"optics": {"distortion": 70.0}}}));
        let one = row(&mut h);
        exec(&mut h, "develop.merge", json!({"settings": {"optics": {"distortion": -70.0}}}));
        let other = row(&mut h);
        assert_ne!(one, other, "one of the two lens corrections takes some of the crop");
        // a size set for the export is not the crop's
        h.app.session.last_export = Some(settings(json!({"longEdge": 100})));
        assert_eq!(row(&mut h), other);
        exec(&mut h, "edit.undo", json!({}));
        assert_eq!(row(&mut h), one);
        exec(&mut h, "edit.undo", json!({}));
        exec(&mut h, "edit.undo", json!({}));
        assert_eq!(row(&mut h), format!("{} × {ht}", w / 2), "undone");
    }
    // a clip keeps its frame's share
    let mut clip = Photo::new(PhotoId(1), Source::File { path: "/nowhere/a.mp4".into() }, "a.mp4", "MP4", 1920, 1080, "now");
    clip.kind = MediaKind::Video;
    let mut d = (*clip.develop).clone();
    d.crop.geometry.rect = lcc_geom::Rect::new(0.0, 0.0, 0.5, 1.0);
    clip.develop = Arc::new(d);
    assert_eq!(crate::panels::metadata::value(&clip, "cropped"), "960 × 1080");
}

/// The Cropped row of a large selection takes several frames, each going on where the last one stopped; until the end it
/// has no number, and a change starts again from there.
#[test]
fn the_cropped_row_of_a_large_selection_takes_several_frames() {
    let photo = |id: u64, w: u32| {
        let p = Photo::new(PhotoId(id), Source::File { path: "a.jpg".into() }, "a.jpg", "JPEG", w, 200, "now");
        Arc::new(p)
    };
    let text = |p: &Photo| crate::panels::metadata::value(p, "cropped");
    let known = |size: &str| Some(Some(size.to_string()));
    let sizes = &mut crate::crop_size::FullSizes::default();
    // a frame has time for ten photos
    let frame = |sizes: &mut crate::crop_size::FullSizes, photos: &[Arc<Photo>]| {
        let left = std::cell::Cell::new(10);
        let size = |p: &Photo| {
            left.set(left.get() - 1);
            text(p)
        };
        let row = sizes.common(photos, || left.get() > 0, size);
        (row, 10 - left.get())
    };
    let mut photos: Vec<_> = (1..=35).map(|i| photo(i, 300)).collect();
    for _ in 0..3 {
        assert_eq!(frame(sizes, &photos), (None, 10));
    }
    assert_eq!(frame(sizes, &photos), (known("300 × 200"), 5));
    assert_eq!(frame(sizes, &photos), (known("300 × 200"), 0), "at rest");
    // an edit of one of them that leaves its size: only that one again
    let mut first = (*photos[0]).clone();
    first.develop = Arc::new((*first.develop).clone());
    photos[0] = Arc::new(first);
    assert_eq!(frame(sizes, &photos), (known("300 × 200"), 1));
    // another selection halfway
    let others: Vec<_> = (101..=125).map(|i| photo(i, 400)).collect();
    assert_eq!(frame(sizes, &others), (None, 10));
    assert_eq!(frame(sizes, &photos[..5]), (known("300 × 200"), 5), "a small one, in one frame");
    assert_eq!(frame(sizes, &others), (None, 10));
    // an edit halfway
    let mut edited = (*others[3]).clone();
    let mut d = (*edited.develop).clone();
    d.crop.geometry.rect = lcc_geom::Rect::new(0.0, 0.0, 0.5, 1.0);
    edited.develop = Arc::new(d);
    let edited = [&others[..3], &[Arc::new(edited)], &others[4..]].concat();
    assert_eq!(frame(sizes, &edited), (Some(None), 1), "mixed, said at once");
    assert_eq!(frame(sizes, &edited), (Some(None), 0));
    // mixed only further on
    photos[24] = photo(25, 500);
    assert_eq!((0..3).map(|_| frame(sizes, &photos).0).collect::<Vec<_>>(), [None, None, Some(None)]);
}
