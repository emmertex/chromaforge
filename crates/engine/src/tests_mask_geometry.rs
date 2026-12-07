//! Masks stay on the photo under Rotate and Transform (`Mask::on_photo`).

use lcc_develop::{Mask, MaskComponent, MaskOp, MaskShape};
use lcc_geom::Point;
use serde_json::json;

use crate::Session;

fn radial(p: Point) -> MaskComponent {
    MaskComponent {
        anchor: None,
        name: None,
        op: MaskOp::Add,
        invert: false,
        shape: MaskShape::Radial { center: p, rx: 0.1, ry: 0.1, angle: 0.0, feather: 50.0, invert: false },
    }
}

#[test]
fn rotate_turns_the_masks_with_the_photo_and_back() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    s.execute("mask.add", &json!({"kind": "radial", "center": [0.2, 0.3], "rx": 0.1, "ry": 0.1})).unwrap();
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let d = s.develop_of(id).unwrap();
    let MaskShape::Radial { center, .. } = d.masks[0].components[0].shape else { panic!("radial") };
    assert!((center.x - 0.7).abs() < 1e-9 && (center.y - 0.2).abs() < 1e-9, "turned with the photo: {center:?}");
    s.execute("photo.rotateLeft", &json!({})).unwrap();
    let MaskShape::Radial { center, .. } = s.develop_of(id).unwrap().masks[0].components[0].shape else { panic!("radial") };
    assert!((center.x - 0.2).abs() < 1e-9 && (center.y - 0.3).abs() < 1e-9, "{center:?}");
}

#[test]
fn an_old_mask_moves_onto_the_photo_at_its_next_edit_without_moving_on_screen() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.geometry.vertical = 40.0;
    d.masks.push(Mask { id: 1, components: vec![radial(Point::new(0.3, 0.4))], on_photo: false, ..Default::default() });
    s.catalog.apply(lcc_catalog::Op::SetDevelop { id, settings: std::sync::Arc::new(d), label: "old".into(), edited: None }).unwrap();
    // any edit: the old mask goes onto the photo, rendering where it did
    s.execute("mask.adjust", &json!({"id": 1, "values": {"exposure": 1.0}})).unwrap();
    let d = s.develop_of(id).unwrap();
    assert!(d.masks[0].on_photo);
    let MaskShape::Radial { center, .. } = d.masks[0].components[0].shape else { panic!("radial") };
    assert!((center.x - 0.3).hypot(center.y - 0.4) > 0.005, "its numbers are on the photo now: {center:?}");
    // a Transform change no longer moves its numbers (it stays on the content)
    s.execute("develop.set", &json!({"control": "geometry.vertical", "value": 0.0})).unwrap();
    let MaskShape::Radial { center: c2, .. } = s.develop_of(id).unwrap().masks[0].components[0].shape else { panic!("radial") };
    assert_eq!(center, c2);
    // a new mask is on the photo from the start
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    assert!(s.develop_of(id).unwrap().masks.iter().all(|m| m.on_photo));
}

/// Rotate attaches an old mask (drawn on the corrected frame) from the frame it was drawn on, then turns it with the
/// photo: under a perspective correction, where attaching is not a no-op, a mask that was attached late (after the
/// turn, or never) would sit where the correction puts it in the turned frame, not on its content. One turn through
/// the command, and one to three through the function Auto Orient uses.
#[test]
fn rotate_attaches_an_old_mask_from_the_frame_it_was_drawn_on_before_turning_it() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.geometry.vertical = 40.0;
    let drawn = Point::new(0.3, 0.4);
    d.masks.push(Mask { id: 1, components: vec![radial(drawn)], on_photo: false, ..Default::default() });
    s.catalog.apply(lcc_catalog::Op::SetDevelop { id, settings: std::sync::Arc::new(d.clone()), label: "old".into(), edited: None }).unwrap();
    // where the mask's numbers are once it is on the photo (the edit that attaches it turns nothing)
    let mut attached = d.clone();
    s.attach_masks(id, &d, &mut attached).expect("no automatic Upright is pending");
    let c0 = centre(&attached).0;
    assert!(attached.masks[0].on_photo && (c0.x - drawn.x).hypot(c0.y - drawn.y) > 0.005, "attaching moves its numbers: {c0:?}");
    let turn = |p: Point, quarters: u8| (0..quarters).fold(p, |p, _| Point::new(1.0 - p.y, p.x));
    for quarters in 1..=3u8 {
        let t = crate::cmd::library::turned(&s, id, &d, true, quarters);
        let c = centre(&t).0;
        let want = turn(c0, quarters);
        assert!(t.masks[0].on_photo, "{quarters} turns: attached");
        assert!((c.x - want.x).hypot(c.y - want.y) < 1e-9, "{quarters} turns: {c:?}, not the attached mask turned: {want:?}");
    }
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let now = active_dev(&s);
    let (c, want) = (centre(&now).0, turn(c0, 1));
    assert!(now.masks[0].on_photo && (c.x - want.x).hypot(c.y - want.y) < 1e-9, "Rotate Right: {c:?}, wanted {want:?}");
}

/// With an automatic Upright not analysed yet there is no frame to attach an old mask through
/// ([`crate::Session::attach_masks`] refuses): Rotate still goes ahead, and the mask turns in the corrected frame it is on.
#[test]
fn rotate_turns_an_old_mask_in_the_corrected_frame_while_an_upright_is_pending() {
    let s = Session::with_demo();
    let id = s.active().unwrap();
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.geometry.upright = lcc_develop::Upright::Auto;
    d.geometry.vertical = 25.0;
    d.masks.push(Mask { id: 1, components: vec![radial(Point::new(0.3, 0.4))], on_photo: false, ..Default::default() });
    assert!(s.attach_masks(id, &d, &mut d.clone()).is_err(), "an automatic Upright is pending");
    let t = crate::cmd::library::turned(&s, id, &d, true, 1);
    let c = centre(&t).0;
    assert!(!t.masks[0].on_photo, "still on the corrected frame");
    assert!((c.x - 0.6).hypot(c.y - 0.3) < 1e-9, "turned with the corrected frame: {c:?}");
}

fn active_dev(s: &Session) -> lcc_develop::DevelopSettings {
    (*s.develop_of(s.active().unwrap()).unwrap()).clone()
}

/// An old mask (on the corrected frame) with a radial at `p`.
fn radial_at(p: Point) -> Mask {
    Mask { id: 1, components: vec![radial(p)], ..Default::default() }
}

/// The centre and angle of the first mask's radial.
fn centre(d: &lcc_develop::DevelopSettings) -> (Point, f64) {
    match &d.masks[0].components[0].shape {
        MaskShape::Radial { center, angle, .. } => (*center, *angle),
        other => panic!("{other:?}"),
    }
}

fn frame_of(s: &Session, id: lcc_catalog::PhotoId, d: &lcc_develop::DevelopSettings) -> lcc_pipeline::geometry::Frame {
    let photo = s.catalog.photo(id).unwrap();
    lcc_pipeline::geometry::Frame::with_lens(photo.width as usize, photo.height as usize, d, false, None)
}

/// Old masks an edit brings in (paste, sync, a preset, a history step, a sidecar) go onto the
/// photo from the settings they came with, where they render now, not from the photo's settings
/// before the edit (review of upstream #3550).
#[test]
fn old_masks_an_edit_brings_in_go_onto_the_photo_from_the_settings_they_came_with() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let before = active_dev(&s);
    let p = Point::new(0.3, 0.4);
    let mut incoming = before.clone();
    incoming.geometry.vertical = 30.0;
    incoming.geometry.rotate = 5.0;
    let mut m = radial_at(p);
    m.on_photo = false;
    incoming.masks = vec![m];
    s.set_develop(id, incoming.clone(), "Paste Settings").unwrap();
    let now = active_dev(&s);
    assert!(now.masks[0].on_photo);
    let back = frame_of(&s, id, &incoming).for_mask(true).mask_to_norm(centre(&now).0);
    assert!((back.x - p.x).abs() < 1e-6 && (back.y - p.y).abs() < 1e-6, "renders where it did under its own settings: {back:?}");
}

/// An old mask the photo keeps, when an edit both brings in a mask and changes the geometry (a
/// preset), goes onto the photo from the photo's settings before the edit, where it rendered; the
/// mask brought in, from the settings it came with (review of upstream #3550).
#[test]
fn a_kept_old_mask_attaches_under_the_settings_before_an_edit_that_adds_one() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let mut d = active_dev(&s);
    d.geometry.vertical = 30.0;
    d.geometry.rotate = 5.0;
    let p = Point::new(0.3, 0.4);
    let mut kept = radial_at(p);
    kept.on_photo = false;
    d.masks = vec![kept];
    s.catalog.apply(lcc_catalog::Op::SetDevelop { id, settings: std::sync::Arc::new(d.clone()), label: "Old".into(), edited: None }).unwrap();
    let mut incoming = d.clone();
    incoming.geometry.vertical = -20.0;
    incoming.geometry.rotate = 0.0;
    let q = Point::new(0.6, 0.6);
    let mut added = radial_at(q);
    added.id = 2;
    added.on_photo = false;
    incoming.masks.push(added);
    s.set_develop(id, incoming.clone(), "Preset").unwrap();
    let now = active_dev(&s);
    assert!(now.masks.iter().all(|m| m.on_photo));
    let at = |m: &Mask| match &m.components[0].shape {
        MaskShape::Radial { center, .. } => *center,
        other => panic!("{other:?}"),
    };
    let back = frame_of(&s, id, &d).for_mask(true).mask_to_norm(at(&now.masks[0]));
    assert!((back.x - p.x).abs() < 1e-6 && (back.y - p.y).abs() < 1e-6, "the kept mask, from the frame it was drawn on: {back:?}");
    let back = frame_of(&s, id, &incoming).for_mask(true).mask_to_norm(at(&now.masks[1]));
    assert!((back.x - q.x).abs() < 1e-6 && (back.y - q.y).abs() < 1e-6, "the added mask, from its own: {back:?}");
}

/// A sync or paste of the Crop group without the Masks group turns the photo: its masks turn with
/// it, as Rotate does (review of upstream #3550).
#[test]
fn masks_turn_with_an_orientation_a_sync_brings() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let mut d = active_dev(&s);
    let p = Point::new(0.2, 0.3);
    d.masks = vec![radial_at(p)];
    s.set_develop(id, d.clone(), "Mask").unwrap();
    let mut synced = d.clone();
    synced.orientation = d.orientation.rotated(true);
    s.set_develop(id, synced, "Sync Settings").unwrap();
    let (c, _) = centre(&active_dev(&s));
    assert!((c.x - 0.7).abs() < 1e-9 && (c.y - 0.2).abs() < 1e-9, "{c:?}");
    // Rotate itself still turns them once
    s.execute("photo.rotateLeft", &json!({})).unwrap();
    let (c, _) = centre(&active_dev(&s));
    assert!((c.x - p.x).abs() < 1e-9 && (c.y - p.y).abs() < 1e-9, "{c:?}");
}

/// The change between two orientations is the turn Rotate makes, and none between equal ones.
#[test]
fn the_change_between_orientations_is_the_turn_made() {
    use lcc_geom::Orientation;
    for k in 0..8u8 {
        let o = Orientation::from_parts(k >= 4, k % 4);
        assert_eq!(crate::orientation_change(o, o), None);
        for cw in [true, false] {
            assert_eq!(crate::orientation_change(o, o.rotated(cw)), Some(Orientation::Normal.rotated(cw)), "{o:?} {cw}");
        }
    }
}

/// A click on an old Object mask that lands off the photo (the corrected frame's blank space) is
/// refused, not moved onto the photo's edge, and leaves the mask as it was (review of upstream #3550).
#[test]
fn a_click_off_the_photo_on_an_old_object_mask_is_refused() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let mut d = active_dev(&s);
    d.geometry.vertical = 30.0;
    d.geometry.rotate = 5.0;
    d.masks = vec![Mask {
        id: 1,
        on_photo: false,
        components: vec![MaskComponent {
            anchor: None,
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Object { hint: vec![Point::new(0.3, 0.4)], exclude: Vec::new(), seg: None, detail: Vec::new(), edge: 0.0 },
        }],
        ..Default::default()
    }];
    s.catalog.apply(lcc_catalog::Op::SetDevelop { id, settings: std::sync::Arc::new(d.clone()), label: "Old".into(), edited: None }).unwrap();
    s.active_mask = Some(1);
    let f = frame_of(&s, id, &d);
    let f = f.for_mask(true);
    let off = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0), (0.5, 0.0), (0.5, 1.0)]
        .map(|(x, y)| Point::new(x, y))
        .into_iter()
        .find(|p| {
            let n = f.norm_to_mask(*p);
            !(n.x.is_finite() && n.y.is_finite()) || n.x < -0.01 || n.x > 1.01 || n.y < -0.01 || n.y > 1.01
        })
        .expect("a corner of the transformed frame is off the photo");
    let e = s.execute("mask.objectPoint", &json!({"x": off.x, "y": off.y})).unwrap_err().to_string();
    assert!(e.contains("outside the photo"), "{e}");
    assert_eq!(active_dev(&s).masks, d.masks, "nothing changed");
}

/// An Object click on an old mask while an automatic Upright is pending: the click is in photo coordinates and the mask
/// cannot be put on the photo (no frame that carries the Upright), so it is refused with the reason and nothing is
/// stored (it used to store the photo-coordinate click on a mask still on the corrected frame, drawn displaced).
#[test]
fn a_click_on_an_old_object_mask_waits_for_a_pending_upright_analysis() {
    use lcc_develop::Upright;
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let mut d = active_dev(&s);
    d.geometry.upright = Upright::Auto;
    let shape = MaskShape::Object { hint: vec![Point::new(0.3, 0.4)], exclude: Vec::new(), seg: None, detail: Vec::new(), edge: 0.0 };
    d.masks = vec![Mask {
        id: 1,
        on_photo: false,
        components: vec![MaskComponent { anchor: None, name: None, op: MaskOp::Add, invert: false, shape }],
        ..Default::default()
    }];
    s.catalog.apply(lcc_catalog::Op::SetDevelop { id, settings: std::sync::Arc::new(d.clone()), label: "Old".into(), edited: None }).unwrap();
    s.active_mask = Some(1);
    let e = s.execute("mask.objectPoint", &json!({"x": 0.5, "y": 0.5})).unwrap_err().to_string();
    assert!(e.contains("Upright"), "{e}");
    assert_eq!(active_dev(&s).masks, d.masks, "nothing was stored on the mask, and it is still on the corrected frame");
    assert!(!active_dev(&s).masks[0].on_photo);
}

/// Old masks (on the corrected frame) are attached through a frame that carries the Upright the render uses: with an
/// automatic Upright mode and no stored analysis there is none to carry, so the mask stays where it was drawn (on the
/// corrected frame) until the analysis is stored, and is attached by the first edit after that.
#[test]
fn old_masks_wait_for_a_pending_upright_analysis_to_be_attached() {
    use lcc_develop::Upright;
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let apply = |s: &mut Session, d: &lcc_develop::DevelopSettings| {
        s.catalog.apply(lcc_catalog::Op::SetDevelop { id, settings: std::sync::Arc::new(d.clone()), label: "Set".into(), edited: None }).unwrap()
    };
    let mut d = active_dev(&s);
    d.geometry.upright = Upright::Auto;
    d.geometry.vertical = 25.0;
    let p = Point::new(0.3, 0.4);
    let mut old = radial_at(p);
    old.on_photo = false;
    d.masks = vec![old];
    apply(&mut s, &d);
    s.execute("mask.adjust", &json!({"id": 1, "values": {"exposure": 1.0}})).unwrap();
    let now = active_dev(&s);
    assert!(!now.masks[0].on_photo, "not attached through a frame without the Upright the render applies");
    assert_eq!(centre(&now).0, p, "and not moved");
    // once the analysis is stored, the next edit attaches it (a stored transform stands for the analysis)
    let mut stored = now.clone();
    stored.geometry.upright_transform = Some(lcc_geom::Homography([1.0, 0.02, 0.0, 0.0, 1.0, 0.0, 0.05, 0.0, 1.0]));
    apply(&mut s, &stored);
    s.execute("mask.adjust", &json!({"id": 1, "values": {"exposure": 0.5}})).unwrap();
    let after = active_dev(&s);
    assert!(after.masks[0].on_photo);
    assert!((centre(&after).0.x - p.x).hypot(centre(&after).0.y - p.y) > 0.001, "attached through the transform: its numbers moved");
}
