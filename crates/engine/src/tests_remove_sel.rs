//! Remove's own selection: each tool adds and subtracts, it never shows up in the mask list or in mask sync, and what it
//! selects is what the fill strokes cover.

use serde_json::json;

use crate::Session;

fn spots(s: &Session) -> Vec<lcc_develop::Spot> {
    s.develop_of(s.active().unwrap()).unwrap().spots.clone()
}

fn masks(s: &Session) -> usize {
    s.develop_of(s.active().unwrap()).unwrap().masks.len()
}

fn covered(s: &Session, x: f64, y: f64) -> bool {
    let sel = spots(s)[0].selection.clone().unwrap();
    let n = lcc_develop::RemoveSelection::SIDE;
    sel.coverage()[((y * n as f64) as usize) * n + (x * n as f64) as usize]
}

#[test]
fn the_brush_adds_and_subtracts_and_undo_goes_one_step_at_a_time() {
    let mut s = Session::with_demo();
    let r = s.execute("spot.selection", &json!({"kind": "brush", "op": "add", "points": [[0.3, 0.3], [0.5, 0.3]], "size": 0.04})).unwrap();
    assert_eq!(r["parts"], 1);
    assert!(covered(&s, 0.4, 0.3));
    assert!(!spots(&s)[0].points.is_empty(), "the fill strokes follow the selection");
    s.execute("spot.selection", &json!({"kind": "brush", "op": "subtract", "points": [[0.4, 0.3]], "size": 0.02})).unwrap();
    assert!(!covered(&s, 0.4, 0.3), "subtracted");
    assert!(covered(&s, 0.32, 0.3), "the rest stays");
    s.execute("spot.selection.undo", &json!({})).unwrap();
    assert!(covered(&s, 0.4, 0.3), "one step back");
    s.execute("spot.selection.undo", &json!({})).unwrap();
    assert!(spots(&s)[0].points.is_empty());
}

#[test]
fn the_selection_is_never_a_mask_and_mask_edits_leave_it_alone() {
    let mut s = Session::with_demo();
    s.execute("spot.selection", &json!({"kind": "brush", "op": "add", "points": [[0.5, 0.5]], "size": 0.05})).unwrap();
    assert_eq!(masks(&s), 0, "no mask was made");
    let before = spots(&s)[0].selection.clone();
    s.execute("mask.add", &json!({"kind": "radial", "center": [0.5, 0.5]})).unwrap();
    s.execute("mask.delete", &json!({})).unwrap();
    assert_eq!(spots(&s)[0].selection, before);
    assert_eq!(masks(&s), 0);
}

#[test]
fn a_colour_key_and_the_ai_selections_add_and_subtract() {
    let mut s = Session::with_demo();
    // the colour key picks the area near the colour at a point; subtracting the same point takes it back out
    let r = s.execute("spot.selection", &json!({"kind": "colour", "op": "add", "at": [0.5, 0.5], "tolerance": 40})).unwrap();
    assert_eq!(r["parts"], 1);
    s.execute("spot.selection", &json!({"kind": "colour", "op": "subtract", "at": [0.5, 0.5], "tolerance": 40})).unwrap();
    assert!(!covered(&s, 0.5, 0.5));
    // Subject, Sky and Background run through Masking's engines into the spot's own selection (a build or a photo
    // without them answers with an error, never a mask)
    for kind in ["subject", "sky", "background", "clothing", "people"] {
        let _ = s.execute("spot.selection", &json!({"kind": kind, "op": "add"}));
        assert_eq!(masks(&s), 0, "{kind} left no mask behind");
    }
    assert!(s.execute("spot.selection", &json!({"kind": "object", "op": "add"})).is_err(), "Object needs a click or a box");
}

#[test]
fn the_engine_and_the_services_agree_on_the_instruction_mark() {
    assert_eq!(crate::genfill::EDIT_MARK, lcc_genfill::cloud::EDIT_MARK);
}
