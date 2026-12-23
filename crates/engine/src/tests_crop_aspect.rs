//! Issue #2253: a crop ratio keeps the orientation asked for. A named ratio ("2x3", "4x5",
//! "original") takes the crop's present orientation, landscape or portrait after X, as in
//! Lightroom; a custom `[w, h]` is used as given, so 2 × 3 is a portrait crop.

use serde_json::{Value, json};

use crate::Session;

/// The demo photo, landscape, with its crop's width and height in pixels.
fn crop_px(s: &Session) -> (f64, f64) {
    let p = s.catalog.photo(s.active().unwrap()).unwrap();
    let (w, h) = (p.width as f64, p.height as f64);
    let (w, h) = if p.develop.orientation.swaps_axes() { (h, w) } else { (w, h) };
    let r = p.develop.crop.geometry.rect_px(w, h);
    (r.width(), r.height())
}

fn landscape_photo() -> Session {
    let mut s = Session::with_demo();
    let id = s.catalog.photos().find(|p| p.width > p.height && !p.develop.orientation.swaps_axes()).map(|p| p.id).unwrap();
    s.selection = crate::Selection { ids: vec![id], active: Some(id) };
    s
}

fn aspect(s: &mut Session, p: Value) {
    s.execute("crop.aspect", &p).unwrap();
}

fn ratio(s: &Session) -> f64 {
    let (w, h) = crop_px(s);
    w / h
}

/// A named ratio follows the crop (and X keeps it portrait); a custom ratio is used as given. The window
/// reapplies the last ratio to an untouched photo with `orientation: "crop"`: on a landscape crop it lands
/// landscape, whatever photo it was chosen on. A bad `orientation` is refused on every path, the lock-as-is
/// ones ("current", an unlocked "toggle") included, and whether it is a wrong word or not a string at all;
/// nothing changes.
#[test]
fn ratios_keep_the_orientation_asked_for_and_a_bad_orientation_is_refused() {
    let mut s = landscape_photo();
    aspect(&mut s, json!({"aspect": "2x3"}));
    assert!((ratio(&s) - 1.5).abs() < 0.01, "landscape crop: {}", ratio(&s));
    s.execute("crop.rotateAspect", &json!({})).unwrap();
    assert!((ratio(&s) - 2.0 / 3.0).abs() < 0.01, "X turns it portrait: {}", ratio(&s));
    // another named ratio after X stays portrait (it used to turn back to the image's landscape)
    aspect(&mut s, json!({"aspect": "4x5"}));
    assert!((ratio(&s) - 0.8).abs() < 0.01, "still portrait: {}", ratio(&s));
    aspect(&mut s, json!({"aspect": "16x9"}));
    assert!((ratio(&s) - 9.0 / 16.0).abs() < 0.01, "{}", ratio(&s));

    // a custom ratio is used as given
    aspect(&mut s, json!({"aspect": [2, 3]}));
    assert!((ratio(&s) - 2.0 / 3.0).abs() < 0.01, "custom 2 × 3 is portrait: {}", ratio(&s));
    aspect(&mut s, json!({"aspect": [3, 2]}));
    assert!((ratio(&s) - 1.5).abs() < 0.01, "{}", ratio(&s));

    // `orientation` overrides (the crop is landscape now)
    aspect(&mut s, json!({"aspect": [2, 3], "orientation": "crop"}));
    assert!((ratio(&s) - 1.5).abs() < 0.01, "follows the crop: {}", ratio(&s));
    aspect(&mut s, json!({"aspect": "2x3", "orientation": "given"}));
    assert!((ratio(&s) - 2.0 / 3.0).abs() < 0.01, "as given: {}", ratio(&s));

    // a bad one is refused before anything is locked
    let before = s.develop_of(s.selection.active.unwrap()).unwrap().crop;
    for aspect in [json!("current"), json!("toggle"), json!("2x3"), json!([2, 3]), json!("free")] {
        for orientation in [json!("sideways"), json!(1), json!(true), json!(null)] {
            let e = s.execute("crop.aspect", &json!({"aspect": aspect, "orientation": orientation})).unwrap_err();
            assert!(e.to_string().contains("orientation"), "{aspect} {orientation}: {e}");
            assert_eq!(s.develop_of(s.selection.active.unwrap()).unwrap().crop, before, "{aspect} {orientation}: untouched");
        }
    }
    // the valid words still lock as is
    aspect(&mut s, json!({"aspect": "current", "orientation": "crop"}));
    assert!(s.develop_of(s.selection.active.unwrap()).unwrap().crop.aspect.is_some());
}

/// The photo's frame as cropped (after its orientation) and the crop as stored.
fn frame_and_crop(s: &Session) -> (f64, f64, lcc_develop::Crop) {
    let p = s.catalog.photo(s.active().unwrap()).unwrap();
    let (w, h) = (p.width as f64, p.height as f64);
    let (w, h) = if p.develop.orientation.swaps_axes() { (h, w) } else { (w, h) };
    (w, h, p.develop.crop)
}

/// The crop in pixels: centre x, centre y, width, height.
fn boxed(s: &Session) -> [f64; 4] {
    let (w, h, c) = frame_and_crop(s);
    let r = c.geometry.rect_px(w, h);
    let m = r.center();
    [m.x, m.y, r.width(), r.height()]
}

/// A crop given as fractions of the frame.
fn crop(s: &mut Session, rect: [f64; 4]) {
    s.execute("crop.set", &json!({"rect": rect})).unwrap();
}

fn x(s: &mut Session) {
    s.execute("crop.rotateAspect", &json!({})).unwrap();
}

#[track_caller]
fn near(got: [f64; 4], want: [f64; 4]) {
    assert!(got.iter().zip(want).all(|(a, b)| (a - b).abs() < 1.0), "got {got:?}, want {want:?}");
}

/// X swaps width and height about the same centre and a new ratio keeps the area: neither grows the
/// crop back to the largest one.
#[test]
fn x_and_a_new_ratio_keep_the_crops_size_and_centre() {
    let mut s = landscape_photo();
    let (w, h, _) = frame_and_crop(&s);
    crop(&mut s, [0.3, 0.3, 0.5, 0.6]);
    let before = boxed(&s);
    let [cx, cy, cw, ch] = before;
    x(&mut s);
    near(boxed(&s), [cx, cy, ch, cw]);
    x(&mut s);
    assert_eq!(boxed(&s), before, "X twice");
    s.execute("crop.aspect", &json!({"aspect": [1, 1]})).unwrap();
    let side = (cw * ch).sqrt();
    near(boxed(&s), [cx, cy, side, side]);
    assert!(boxed(&s)[2] < 0.5 * w.min(h), "still a small crop");
}

/// An uncropped photo still gets the largest crop that fits, also when it has been straightened.
#[test]
fn an_uncropped_photo_still_gets_the_largest_crop() {
    let mut s = landscape_photo();
    let (w, h, _) = frame_and_crop(&s);
    let full = boxed(&s);
    s.execute("crop.aspect", &json!({"aspect": [1, 1]})).unwrap();
    near(boxed(&s), [w / 2.0, h / 2.0, h, h]);
    s.execute("crop.aspect", &json!({"aspect": "original"})).unwrap();
    near(boxed(&s), full);
    x(&mut s);
    near(boxed(&s), [w / 2.0, h / 2.0, h * h / w, h]);
    x(&mut s);
    assert_eq!(boxed(&s), full);
    s.execute("crop.straighten", &json!({"angle": 5.0})).unwrap();
    s.execute("crop.aspect", &json!({"aspect": [1, 1]})).unwrap();
    let (w, h, c) = frame_and_crop(&s);
    assert!(c.geometry.is_largest(w, h) && c.geometry.is_within_image(w, h), "{c:?}");
}

/// Near an edge the crop is moved rather than shrunk; one the photo can't hold is shrunk, keeping
/// its shape. Either way a second X gives back the crop there was.
#[test]
fn a_crop_that_would_leave_the_photo_is_moved_then_shrunk_and_x_again_restores_it() {
    let mut s = landscape_photo();
    let (w, h, _) = frame_and_crop(&s);
    // a wide crop along the top edge: upright it has to come down
    crop(&mut s, [0.1, 0.0, 0.5, 0.2]);
    let [cx, _, cw, ch] = boxed(&s);
    let before = boxed(&s);
    x(&mut s);
    near(boxed(&s), [cx, cw / 2.0, ch, cw]);
    x(&mut s);
    assert_eq!(boxed(&s), before, "moved, and back");

    // one wider than the photo is high: upright it can't be that long
    crop(&mut s, [0.0, 0.3, 0.9, 0.6]);
    let before = boxed(&s);
    let [_, _, cw, ch] = before;
    assert!(cw > h);
    x(&mut s);
    let [mx, my, nw, nh] = boxed(&s);
    near([mx, my, nw, nh], [before[0], h / 2.0, ch * h / cw, h]);
    assert!(frame_and_crop(&s).2.geometry.is_within_image(w, h));
    x(&mut s);
    assert_eq!(boxed(&s), before, "shrunk, and back");
    x(&mut s);
    near(boxed(&s), [mx, my, nw, nh]);
}

/// A crop changed since the X is turned as it now is.
#[test]
fn x_after_a_change_turns_the_crop_as_it_is_now() {
    let mut s = landscape_photo();
    crop(&mut s, [0.0, 0.3, 0.9, 0.6]);
    x(&mut s);
    crop(&mut s, [0.4, 0.4, 0.6, 0.7]);
    let [cx, cy, cw, ch] = boxed(&s);
    x(&mut s);
    near(boxed(&s), [cx, cy, ch, cw]);
}

/// A straightened crop stays on the turned photo and keeps its size where it can.
#[test]
fn a_straightened_crop_keeps_its_size() {
    let mut s = landscape_photo();
    crop(&mut s, [0.55, 0.55, 0.8, 0.7]);
    s.execute("crop.straighten", &json!({"angle": 8.0})).unwrap();
    let before = boxed(&s);
    let [_, _, cw, ch] = before;
    x(&mut s);
    let (w, h, c) = frame_and_crop(&s);
    assert!(c.geometry.is_within_image(w, h), "{c:?}");
    assert!((boxed(&s)[2] - ch).abs() < 1.0 && (boxed(&s)[3] - cw).abs() < 1.0, "{:?} from {before:?}", boxed(&s));
    assert_eq!(c.geometry.angle, 8.0);
    x(&mut s);
    assert_eq!(boxed(&s), before);
}

/// Each X is one undo step, redo gives it again, and X after an undo still finds its way back.
#[test]
fn each_x_is_one_undo_step() {
    let mut s = landscape_photo();
    crop(&mut s, [0.0, 0.3, 0.9, 0.6]);
    let start = boxed(&s);
    x(&mut s);
    let turned = boxed(&s);
    x(&mut s);
    assert_eq!(boxed(&s), start);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(boxed(&s), turned);
    x(&mut s);
    assert_eq!(boxed(&s), start, "shrunk, undone, and still back");
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(boxed(&s), start);
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(boxed(&s), turned);
}

/// A crop set to extend past the photo keeps its reach.
#[test]
fn an_extended_crop_is_not_pushed_back_inside() {
    let mut s = landscape_photo();
    let id = s.active().unwrap();
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.crop.extend = true;
    s.set_develop(id, d, "Extend").unwrap();
    crop(&mut s, [-0.2, 0.2, 0.3, 0.6]);
    let [cx, cy, cw, ch] = boxed(&s);
    x(&mut s);
    near(boxed(&s), [cx, cy, ch, cw]);
}
