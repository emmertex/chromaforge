//! Rotate (and a sync that turns the photo) moves every store of coordinates of the oriented photo, not the
//! crop and masks alone; clips are not rotated.

use lcc_develop::{BrushStroke, DevelopSettings, GenFill, GenStroke, LensBlur, RedEye, Spot, SpotMode, Upright};
use lcc_geom::{Homography, Point};
use serde_json::json;

use crate::Session;

fn active_dev(s: &Session) -> DevelopSettings {
    (*s.develop_of(s.active().unwrap()).unwrap()).clone()
}

fn near(a: Point, b: Point) -> bool {
    (a.x - b.x).abs() < 1e-9 && (a.y - b.y).abs() < 1e-9
}

/// A quarter turn clockwise takes (x, y) of the unit square to (1 − y, x); counter-clockwise, to (y, 1 − x).
fn cw(p: Point) -> Point {
    Point::new(1.0 - p.y, p.x)
}

fn ccw(p: Point) -> Point {
    Point::new(p.y, 1.0 - p.x)
}

/// Every store a Rotate must follow, set to values a quarter turn does not leave alone.
fn stored() -> DevelopSettings {
    let mut d = DevelopSettings::default();
    d.crop.geometry.rect = lcc_geom::Rect::new(0.1, 0.2, 0.6, 0.9);
    d.crop.aspect = Some((300, 200));
    // (the flips are applied to the output after the orientation: a quarter turn swaps which one is set)
    d.crop.flip_h = true;
    let target = vec![Point::new(0.2, 0.3), Point::new(0.25, 0.4)];
    let mut spot =
        Spot { mode: SpotMode::Generate, points: target.clone(), size: 0.02, source_offset: Some(Point::new(0.1, -0.05)), ..Default::default() };
    spot.generated = Some(GenFill {
        id: "00000000000000a1".into(),
        variants: 1,
        stroke: spot.stroke_key(),
        made_for: Some(GenStroke { points: target, size: 0.02 }),
        scale: 1.0,
        ..Default::default()
    });
    d.spots = vec![spot];
    d.red_eye = vec![RedEye { center: Point::new(0.3, 0.6), rx: 0.03, ry: 0.015, ..Default::default() }];
    d.lens_blur = LensBlur {
        focus: Some(Point::new(0.7, 0.2)),
        focus_strokes: vec![BrushStroke { points: vec![Point::new(0.1, 0.8)], ..Default::default() }],
        ..Default::default()
    };
    d.geometry.upright = Upright::Full;
    d.geometry.upright_transform = Some(Homography([1.0, 0.05, 0.02, 0.03, 0.98, -0.01, 0.1, -0.07, 1.0]));
    d.geometry.guides = vec![(Point::new(0.1, 0.2), Point::new(0.15, 0.9))];
    d.geometry.vertical = 30.0;
    d
}

fn set(s: &mut Session, d: &DevelopSettings) {
    let id = s.active().unwrap();
    s.catalog.apply(lcc_catalog::Op::SetDevelop { id, settings: std::sync::Arc::new(d.clone()), label: "Set".into(), edited: None }).unwrap();
}

/// Each store of `now` against `before` turned by `map` (a quarter turn's hand-worked place map).
fn assert_turned(before: &DevelopSettings, now: &DevelopSettings, map: impl Fn(Point) -> Point, what: &str) {
    let r = before.crop.geometry.rect;
    let (a, b) = (map(Point::new(r.x0, r.y0)), map(Point::new(r.x1, r.y1)));
    let (got, want) = (now.crop.geometry.rect, lcc_geom::Rect::from_points(a, b));
    assert!(
        near(Point::new(got.x0, got.y0), Point::new(want.x0, want.y0)) && near(Point::new(got.x1, got.y1), Point::new(want.x1, want.y1)),
        "{what}: crop"
    );
    assert_eq!(now.crop.aspect, Some((200, 300)), "{what}: the locked aspect swaps with the sides");
    assert!(now.crop.flip_v && !now.crop.flip_h, "{what}: a horizontal flip becomes a vertical one with the quarter turn");
    assert!(near(now.spots[0].points[0], map(before.spots[0].points[0])), "{what}: spot");
    assert!(now.spots[0].shown_gen().is_some(), "{what}: the spot's fill still shows");
    assert!(near(now.red_eye[0].center, map(before.red_eye[0].center)), "{what}: red eye");
    assert!(near(now.lens_blur.focus.unwrap(), map(before.lens_blur.focus.unwrap())), "{what}: Lens Blur focus");
    assert!(near(now.lens_blur.focus_strokes[0].points[0], map(before.lens_blur.focus_strokes[0].points[0])), "{what}: Lens Blur strokes");
    assert!(near(now.geometry.guides[0].0, map(before.geometry.guides[0].0)), "{what}: guides");
    assert_ne!(now.geometry.upright_transform, before.geometry.upright_transform, "{what}: the stored Upright turned");
    // (the Vertical slider alone becomes the Horizontal one, with the sign the quarter turn gives)
    assert!(
        now.geometry.vertical == 0.0 && now.geometry.horizontal.abs() == 30.0,
        "{what}: Transform {} {}",
        now.geometry.vertical,
        now.geometry.horizontal
    );
}

/// Rotate Right and Left turn the spots, red eye, Lens Blur, guides, stored Upright and Transform with the photo, once
/// (the edit's own orientation change does not turn them a second time), and four turns either way bring them back.
#[test]
fn rotate_turns_every_store_of_the_oriented_photo_once_and_back() {
    let mut s = Session::with_demo();
    let before = stored();
    set(&mut s, &before);
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let right = active_dev(&s);
    assert_turned(&before, &right, cw, "right");
    // Rotate Right's keystone: Vertical becomes Horizontal with the sign the quarter turn gives (and the other way
    // for Left)
    assert!((right.geometry.horizontal + 30.0).abs() < 1e-9, "{}", right.geometry.horizontal);
    s.execute("photo.rotateLeft", &json!({})).unwrap();
    let back = active_dev(&s);
    assert!(near(back.spots[0].points[0], before.spots[0].points[0]) && near(back.red_eye[0].center, before.red_eye[0].center));
    assert!((back.geometry.vertical - 30.0).abs() < 1e-9 && back.geometry.horizontal.abs() < 1e-9);
    s.execute("photo.rotateLeft", &json!({})).unwrap();
    let left = active_dev(&s);
    assert_turned(&before, &left, ccw, "left");
    assert!((left.geometry.horizontal - 30.0).abs() < 1e-9, "{}", left.geometry.horizontal);
    // four turns each way
    for name in ["photo.rotateRight", "photo.rotateLeft"] {
        set(&mut s, &before);
        for _ in 0..4 {
            s.execute(name, &json!({})).unwrap();
        }
        let d = active_dev(&s);
        assert!(near(d.spots[0].points[0], before.spots[0].points[0]), "{name} four times");
        assert!(near(d.lens_blur.focus.unwrap(), before.lens_blur.focus.unwrap()), "{name} four times");
        assert!(near(d.red_eye[0].center, before.red_eye[0].center), "{name} four times");
        assert!(d.crop.flip_h && !d.crop.flip_v, "{name} four times: the flip is where it was");
        assert!((d.geometry.vertical - 30.0).abs() < 1e-9 && d.geometry.horizontal.abs() < 1e-9, "{name} four times");
        assert_eq!(d.orientation, before.orientation);
    }
}

/// A paste or sync of the Crop group (the photo's orientation changes, its other settings stay) turns the stores it kept;
/// the ones it brings in stay as they came.
#[test]
fn a_sync_that_turns_the_photo_turns_the_stores_it_kept_only() {
    let mut s = Session::with_demo();
    let before = stored();
    set(&mut s, &before);
    let id = s.active().unwrap();
    let mut synced = before.clone();
    synced.orientation = before.orientation.rotated(true);
    // the paste brings its own spots
    let brought = Spot { points: vec![Point::new(0.9, 0.9)], ..Default::default() };
    synced.spots = vec![brought.clone()];
    s.set_develop(id, synced, "Sync Settings").unwrap();
    let now = active_dev(&s);
    assert_eq!(now.spots, vec![brought], "the spots the sync brought are as they came");
    assert!(near(now.red_eye[0].center, cw(before.red_eye[0].center)), "a kept store follows");
    assert!(near(now.lens_blur.focus.unwrap(), cw(before.lens_blur.focus.unwrap())));
    assert!(near(now.geometry.guides[0].0, cw(before.geometry.guides[0].0)));
    assert!((now.geometry.horizontal + 30.0).abs() < 1e-9);
    // the crop comes with the sync's orientation, flips included: they are not turned again
    assert!(now.crop.flip_h && !now.crop.flip_v);
}

/// Auto Orient turns by 1, 2 or 3 quarter turns through the same function as Rotate Right: the flips swap with each
/// quarter turn and are back after two.
#[test]
fn quarter_turns_swap_the_flips_once_each() {
    let s = Session::with_demo();
    let id = s.active().unwrap();
    let before = stored();
    for (turns, swapped) in [(1u8, true), (2, false), (3, true), (4, false)] {
        let d = crate::cmd::library::turned(&s, id, &before, true, turns);
        let (h, v) = if swapped { (false, true) } else { (true, false) };
        assert_eq!((d.crop.flip_h, d.crop.flip_v), (h, v), "{turns} quarter turns");
    }
}

fn clip_in(s: &mut Session) -> lcc_catalog::PhotoId {
    let id = s.catalog.alloc_photo_id();
    let mut p = lcc_catalog::Photo::new(id, lcc_catalog::Source::File { path: "/v/c.mp4".into() }, "c.mp4", "mp4", 64, 48, "2026-10-12T00:00:00");
    p.kind = lcc_catalog::MediaKind::Video;
    p.video = Some(lcc_catalog::VideoMeta {
        duration: 2.0,
        fps_num: 25,
        fps_den: 1,
        width: 64,
        height: 48,
        codec: "h264".into(),
        has_audio: false,
        trim_in: 0.0,
        trim_out: None,
        poster_time: None,
    });
    s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id
}

/// Rotate turns a clip like a photo (issue #2107): its crop turns with it, and a mixed selection turns everything.
#[test]
fn a_clip_is_rotated() {
    let mut s = Session::with_demo();
    let photo = s.active().unwrap();
    let clip = clip_in(&mut s);
    let mut d = DevelopSettings::default();
    d.crop.geometry.rect = lcc_geom::Rect::new(0.1, 0.2, 0.6, 0.9);
    s.set_develop(clip, d.clone(), "Crop").unwrap();
    let out = s.execute("photo.rotateRight", &json!({"ids": [clip.0]})).unwrap();
    assert_eq!(out["changed"], 1);
    let now = s.develop_of(clip).unwrap();
    assert_eq!(now.orientation, lcc_geom::Orientation::Rotate90);
    assert_ne!(now.crop.geometry.rect, d.crop.geometry.rect, "the crop turns with the clip");
    s.execute("photo.rotateLeft", &json!({"ids": [clip.0]})).unwrap();
    let back = s.develop_of(clip).unwrap();
    assert_eq!(back.orientation, lcc_geom::Orientation::Normal);
    assert!(near_rect(back.crop.geometry.rect, d.crop.geometry.rect), "a turn back restores the crop: {:?}", back.crop.geometry.rect);
    // a mixed selection: both turn
    let out = s.execute("photo.rotateRight", &json!({"ids": [photo.0, clip.0]})).unwrap();
    assert_eq!(out["changed"], 2);
    assert!(out.get("skippedClips").is_none());
    assert_ne!(s.develop_of(photo).unwrap().orientation, lcc_geom::Orientation::Normal);
    assert_ne!(s.develop_of(clip).unwrap().orientation, lcc_geom::Orientation::Normal);
}

fn near_rect(a: lcc_geom::Rect, b: lcc_geom::Rect) -> bool {
    [a.x0 - b.x0, a.y0 - b.y0, a.x1 - b.x1, a.y1 - b.y1].iter().all(|d| d.abs() < 1e-9)
}

/// A paste or sync that carries another orientation onto a clip turns the clip, and its own Transform and Upright guides
/// turn with it, as on a photo.
#[test]
fn a_sync_that_turns_a_clip_turns_its_stores() {
    let mut s = Session::with_demo();
    let clip = clip_in(&mut s);
    let mut own = DevelopSettings::default();
    own.geometry.vertical = 30.0;
    own.geometry.guides = vec![(Point::new(0.1, 0.2), Point::new(0.15, 0.9))];
    s.set_develop(clip, own.clone(), "Transform").unwrap();
    let mut synced = own.clone();
    synced.orientation = own.orientation.rotated(true);
    s.set_develop(clip, synced, "Sync Settings").unwrap();
    let now = (*s.develop_of(clip).unwrap()).clone();
    assert_eq!(now.orientation, own.orientation.rotated(true), "the clip takes the orientation");
    assert!(!near(now.geometry.guides[0].0, own.geometry.guides[0].0), "the guides turn with it: {:?}", now.geometry.guides);
}
