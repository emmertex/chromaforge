//! People masks (`mask.add {kind: "people"}`): on MediaPipe's people and faces models when they
//! are installed (`<PREFIX>_MEDIAPIPE_ROOT`: the folder holding both), on the heuristic otherwise.

use lcc_develop::MaskShape;
use serde_json::json;

use crate::Session;

fn people_shape(s: &Session) -> MaskShape {
    let id = s.active().expect("demo photo");
    let d = s.develop_of(id).expect("develop");
    d.masks.last().expect("a mask").components[0].shape.clone()
}

#[test]
fn people_masks_without_the_models_use_the_heuristic() {
    let mut s = Session::with_demo();
    s.segmenter.models_root = Some(std::env::temp_dir().join("no-such-models-folder"));
    s.execute("mask.add", &json!({"kind": "people", "parts": ["Clothes", "face skin"], "person": 2})).unwrap();
    let MaskShape::People { person, parts, seg, .. } = people_shape(&s) else { panic!("not a People mask") };
    assert_eq!((person, parts.len(), seg.is_none()), (2, 2, true));
    // Recompute AI Masks has nothing to run and says nothing
    let id = s.active().unwrap();
    let done = s.compute_masks(id, true).unwrap();
    assert!(done.notes.is_empty(), "{:?}", done.notes);
}

#[test]
fn hostile_people_arguments_are_errors_not_panics() {
    let mut s = Session::with_demo();
    assert!(s.execute("mask.add", &json!({"kind": "people", "parts": ["Elbows"]})).is_err());
    assert!(s.execute("mask.add", &json!({"kind": "people", "who": 7})).is_err());
    assert!(s.execute("mask.add", &json!({"kind": "people", "parts": "Hair"})).is_ok(), "not a list: the entire person");
    s.execute("mask.add", &json!({"kind": "people", "person": u64::MAX, "parts": vec!["Hair"; 500]})).unwrap();
    let MaskShape::People { parts, .. } = people_shape(&s) else { panic!("not a People mask") };
    assert!(parts.len() <= lcc_develop::MAX_PEOPLE_PARTS);
}

/// With the real models, a People mask on a demo photo (landscapes: nobody there) runs without
/// an error and leaves the photo's look to the models' answer.
#[cfg(feature = "sam")]
#[test]
fn people_masks_run_on_the_real_models() {
    let Some(root) = lcc_brand::env_os("MEDIAPIPE_ROOT").map(std::path::PathBuf::from) else {
        lcc_testkit::skip!(Model, "set {} to the open models' folder", lcc_brand::env_var("MEDIAPIPE_ROOT"));
        return;
    };
    let mut s = Session::with_demo();
    s.segmenter.models_root = Some(root);
    assert!(s.segmenter.people_models().is_some(), "the people and faces models are in the folder");
    s.execute("mask.add", &json!({"kind": "people"})).unwrap();
    s.execute("mask.add", &json!({"kind": "people", "parts": ["Lips", "Teeth"]})).unwrap();
    let id = s.active().unwrap();
    s.compute_masks(id, true).unwrap();
}

fn masks_now(s: &Session) -> Vec<lcc_develop::Mask> {
    let id = s.active().expect("demo photo");
    s.develop_of(id).map(|d| d.masks.clone()).unwrap_or_default()
}

/// The people and parts picked make one mask (a component per person) or, with `separate`, a mask for each person
/// and part; either way one undo step, and the first new mask selected.
#[test]
fn people_picked_together_make_one_mask_or_one_each() {
    let mut s = Session::with_demo();
    s.segmenter.models_root = Some(std::env::temp_dir().join("no-such-models-folder"));
    let r = s.execute("mask.addPeople", &json!({"people": [1, 3, {"name": "Ann"}], "parts": ["Hair", "Lips"]})).unwrap();
    let masks = masks_now(&s);
    assert_eq!(masks.len(), 1, "one mask");
    let m = &masks[0];
    assert_eq!(r["masks"], json!([m.id]));
    assert_eq!(r["activeMask"], json!(m.id), "and it is selected");
    let who: Vec<_> = m
        .components
        .iter()
        .map(|c| match &c.shape {
            MaskShape::People { person, parts, who, .. } => (*person, parts.clone(), who.is_some()),
            other => panic!("not a People component: {other:?}"),
        })
        .collect();
    let both = vec!["Hair".to_string(), "Lips".to_string()];
    assert_eq!(who, vec![(1, both.clone(), false), (3, both.clone(), false), (0, both, true)]);
    assert!(m.components.iter().all(|c| c.op == lcc_develop::MaskOp::Add));

    let r = s.execute("mask.addPeople", &json!({"people": [1, 3], "parts": ["Hair", "Lips"], "separate": true})).unwrap();
    let masks = masks_now(&s);
    assert_eq!(masks.len(), 5, "four more: each person's hair and lips");
    let new: Vec<(u32, String)> = masks[1..]
        .iter()
        .map(|m| match &m.components[..] {
            [c] => match &c.shape {
                MaskShape::People { person, parts, .. } => (*person, parts.join("+")),
                other => panic!("not People: {other:?}"),
            },
            _ => panic!("one component each"),
        })
        .collect();
    assert_eq!(new, vec![(1, "Hair".into()), (1, "Lips".into()), (3, "Hair".into()), (3, "Lips".into())]);
    assert_eq!(r["activeMask"], json!(masks[1].id), "the first new one is selected");
    let ids: Vec<u32> = masks.iter().map(|m| m.id).collect();
    assert!(ids.windows(2).all(|w| w[0] != w[1]), "ids are distinct: {ids:?}");

    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(masks_now(&s).len(), 1, "one undo takes all four away");
}

/// Everyone, the Entire Person and nothing picked: one Everyone mask; separate with no parts is a mask per person.
#[test]
fn everyone_and_the_entire_person_need_no_list() {
    let mut s = Session::with_demo();
    s.segmenter.models_root = Some(std::env::temp_dir().join("no-such-models-folder"));
    s.execute("mask.addPeople", &json!({})).unwrap();
    s.execute("mask.addPeople", &json!({"people": [2, 0], "parts": ["Entire Person"], "separate": true})).unwrap();
    s.execute("mask.addPeople", &json!({"people": [2, 4, 2], "separate": true})).unwrap();
    let got: Vec<Vec<(u32, usize)>> = masks_now(&s)
        .iter()
        .map(|m| {
            m.components
                .iter()
                .map(|c| match &c.shape {
                    MaskShape::People { person, parts, .. } => (*person, parts.len()),
                    other => panic!("not People: {other:?}"),
                })
                .collect()
        })
        .collect();
    assert_eq!(got, vec![vec![(0, 0)], vec![(0, 0)], vec![(2, 0)], vec![(4, 0)]], "everyone covers a person picked with it; repeats count once");
}

#[test]
fn hostile_people_picks_are_errors_not_panics() {
    let mut s = Session::with_demo();
    s.segmenter.models_root = Some(std::env::temp_dir().join("no-such-models-folder"));
    for bad in [
        json!({"people": "everyone"}),
        json!({"people": [-1]}),
        json!({"people": [1.5]}),
        json!({"people": [u64::MAX]}),
        json!({"people": [[1]]}),
        json!({"people": [{"age": 3}]}),
        json!({"people": vec![1; 65]}),
        json!({"parts": "Hair"}),
        json!({"parts": ["Elbows"]}),
        json!({"people": [{"name": 7}]}),
    ] {
        assert!(s.execute("mask.addPeople", &bad).is_err(), "{bad}");
    }
    assert!(masks_now(&s).is_empty(), "nothing made by a refused call");
    // more masks than a photo holds is refused whole, not made in part
    let many: Vec<u32> = (1..=60).collect();
    s.execute("mask.addPeople", &json!({"people": many, "separate": true})).unwrap();
    assert!(s.execute("mask.addPeople", &json!({"people": many, "separate": true})).is_err());
    assert_eq!(masks_now(&s).len(), 60);
    // the parts list is capped as `mask.add`'s is
    s.execute("mask.addPeople", &json!({"parts": vec!["Hair"; 500]})).unwrap();
}
