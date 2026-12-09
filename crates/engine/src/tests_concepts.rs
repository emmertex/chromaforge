//! Remembered objects (`concepts.*`): the store's commands, hostile input, and with SAM 2.1
//! installed (`<PREFIX>_SAM2_DIR` = its folder) teaching on one photo and finding on others.

use serde_json::json;

use crate::Session;

#[test]
fn concept_commands_and_masks_refuse_bad_input_and_a_concept_mask_is_a_recipe() {
    let mut s = Session::with_demo();
    assert_eq!(s.execute("concepts.list", &json!({})).unwrap()["concepts"], json!([]));
    assert!(s.execute("concepts.teach", &json!({})).is_err(), "no name");
    assert!(s.execute("concepts.teach", &json!({"name": "Dress"})).is_err(), "no mask");
    assert!(s.execute("concepts.teach", &json!({"name": "Dress", "mask": 4_000_000_000_u64})).is_err());
    assert!(s.execute("concepts.teach", &json!({"name": "x".repeat(500), "mask": 1})).is_err());
    assert!(s.execute("concepts.find", &json!({"name": "Nothing"})).is_err(), "unknown object");
    assert!(s.execute("concepts.find", &json!({"name": "Nothing", "op": "explode"})).is_err());
    assert!(s.execute("concepts.rename", &json!({"from": "a", "to": "b"})).is_err());
    assert_eq!(s.execute("concepts.forget", &json!({"name": "a"})).unwrap()["forgotten"], false);
    s.with_concepts(|st| st.teach("Dress", 1, json!(null))).unwrap().unwrap();
    s.execute("concepts.rename", &json!({"from": "dress", "to": "Wedding dress"})).unwrap();
    let l = s.execute("concepts.list", &json!({})).unwrap();
    assert_eq!(l["concepts"][0]["name"], "Wedding dress");
    // an example that isn't one is no example
    let e = s.execute("concepts.find", &json!({"name": "Wedding dress"})).unwrap_err().to_string();
    assert!(!e.is_empty());
    assert_eq!(s.execute("concepts.forget", &json!({"name": "WEDDING DRESS"})).unwrap()["forgotten"], true);

    // a concept mask is a recipe, and refuses bad names
    s.segmenter.models_root = Some(std::env::temp_dir().join("no-such-models-folder"));
    assert!(s.execute("mask.add", &json!({"kind": "concept"})).is_err(), "no name");
    assert!(s.execute("mask.add", &json!({"kind": "concept", "name": "x".repeat(500)})).is_err());
    assert!(s.execute("mask.add", &json!({"kind": "concept", "name": "Dress"})).is_err(), "no SAM 2.1, no such object");
    // a stored selection needs no model; its recipe drops it, so a preset finds it again
    let seg = lcc_develop::SegMask::from_logits(8, &[4.0; 64]);
    s.execute("mask.add", &json!({"kind": "concept", "name": " Dress ", "seg": seg})).unwrap();
    let d = s.develop_of(s.active().unwrap()).unwrap();
    let shape = &d.masks.last().unwrap().components[0].shape;
    assert!(matches!(shape, lcc_develop::MaskShape::Concept { name, seg: Some(_) } if name == "Dress"));
    assert!(matches!(shape.recipe(), lcc_develop::MaskShape::Concept { seg: None, .. }));
    assert!(shape.is_ai() && shape.stores_seg());
}

/// What a refused call said, `Err` or not.
fn refused(s: &mut Session, cmd: &str, p: serde_json::Value) -> String {
    match s.execute(cmd, &p) {
        Ok(v) => panic!("{cmd} {p} was accepted: {v}"),
        Err(e) => e.to_string(),
    }
}

/// A mistyped `id` or `mask` is an error, never the active photo or mask (the guard, not a later failure, says no).
#[test]
fn teach_and_find_refuse_a_mistyped_photo_or_mask_instead_of_using_the_active_one() {
    let mut s = Session::with_demo();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    let mask = s.active_mask.unwrap();
    let other = s.visible_cloned().iter().map(|p| p.0).find(|id| Some(*id) != s.active().map(|a| a.0)).unwrap();
    for cmd in ["concepts.teach", "concepts.find"] {
        for id in [json!("12"), json!(-1), json!(1.5), json!(true), json!([1])] {
            let e = refused(&mut s, cmd, json!({"name": "Dress", "id": id.clone(), "mask": mask}));
            assert!(e.contains("not a photo id"), "{cmd} id {id}: {e}");
        }
        for m in [json!("1"), json!(-1), json!(4_294_967_296_u64), json!(1.5), json!(false)] {
            let e = refused(&mut s, cmd, json!({"name": "Dress", "mask": m.clone()}));
            assert!(e.contains("`mask` must be a mask id"), "{cmd} mask {m}: {e}");
        }
        // the largest mask id there is passes the guard (what follows is another failure)
        let e = refused(&mut s, cmd, json!({"name": "Dress", "mask": u32::MAX}));
        assert!(!e.contains("must be a mask id"), "{cmd}: {e}");
        // a name that is not text
        for n in [json!(5), json!(["Dress"]), json!(true)] {
            let e = refused(&mut s, cmd, json!({"name": n.clone()}));
            assert!(e.contains("must be text"), "{cmd} name {n}: {e}");
        }
    }
    // find checks everything before it moves the selection: a bad op / mask / unknown photo leaves it alone
    let selected = s.selection.clone();
    refused(&mut s, "concepts.find", json!({"name": "Dress", "id": other, "op": "explode"}));
    refused(&mut s, "concepts.find", json!({"name": "Dress", "id": other, "mask": "x"}));
    let e = refused(&mut s, "concepts.find", json!({"name": "Dress", "id": 987_654_321_u64}));
    assert!(e.contains("no such photo"), "{e}");
    assert_eq!(s.selection, selected, "nothing moved");
}

/// Name and op guards, each by its own message: 120 characters pass, 121 do not (characters, not bytes); `op`
/// is one of three words and a non-string is not "add".
#[test]
fn the_name_limit_and_the_op_list_are_pinned() {
    let mut s = Session::with_demo();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    let mask = s.active_mask.unwrap();
    for cmd in ["concepts.teach", "concepts.find"] {
        let e = refused(&mut s, cmd, json!({"name": "é".repeat(121), "mask": mask}));
        assert!(e.contains("too long"), "{cmd}: {e}");
        let e = refused(&mut s, cmd, json!({"name": "é".repeat(120), "mask": mask}));
        assert!(!e.contains("too long") && !e.contains("missing"), "{cmd}: {e}");
        let e = refused(&mut s, cmd, json!({"name": "   "}));
        assert!(e.contains("missing"), "{cmd}: {e}");
    }
    let e = refused(&mut s, "concepts.rename", json!({"from": "a", "to": "x".repeat(121)}));
    assert!(e.contains("too long"), "{e}");
    s.with_concepts(|st| st.teach("Dress", 1, json!(null))).unwrap().unwrap();
    for op in [json!("explode"), json!(5), json!(true), json!(["add"]), json!("ADD")] {
        let e = refused(&mut s, "concepts.find", json!({"name": "Dress", "op": op.clone()}));
        assert!(e.contains("unknown op"), "op {op}: {e}");
    }
    for op in [json!("add"), json!("subtract"), json!("intersect"), json!(null)] {
        let e = refused(&mut s, "concepts.find", json!({"name": "Dress", "op": op.clone()}));
        assert!(!e.contains("unknown op"), "op {op}: {e}");
    }
}

/// A file that can't be read (damaged, or a newer version's) is an error on every path, never an empty list
/// or "no object called X", and it is never overwritten.
#[test]
fn an_unreadable_concepts_file_is_reported_and_left_alone() {
    for (file, said) in [(&b"{ nope"[..], "damaged"), (&br#"{"version": 9, "concepts": []}"#[..], "newer")] {
        let dir = lcc_testkit::TempDir::new("lc-engine-concepts-blocked");
        let mut s = Session::new();
        s.open_library(&dir, true).unwrap();
        s.library.as_mut().unwrap().write_file(crate::concepts_store::FILE, file).unwrap();
        let e = refused(&mut s, "concepts.list", json!({}));
        assert!(e.contains(said), "{said}: {e}");
        let e = refused(&mut s, "concepts.find", json!({"name": "Dress"}));
        assert!(!e.contains("no remembered object"), "the file is the problem, not the name: {e}");
        let e = refused(&mut s, "concepts.forget", json!({"name": "Dress"}));
        assert!(e.contains("isn't overwritten"), "{e}");
        assert_eq!(s.library.as_mut().unwrap().read_file(crate::concepts_store::FILE).unwrap().as_deref(), Some(file));
    }
}

#[cfg(feature = "sam")]
#[test]
fn a_taught_object_and_its_concept_recipe_are_found_again_with_sam2() {
    let Some(dir) = lcc_brand::env_os("SAM2_DIR").map(std::path::PathBuf::from) else {
        lcc_testkit::skip!(Model, "set {} to SAM 2.1's folder", lcc_brand::env_var("SAM2_DIR"));
        return;
    };
    let mut s = Session::with_demo();
    s.segmenter.models_root = dir.parent().map(std::path::PathBuf::from);
    s.segmenter.dir = s.segmenter.models_root.as_ref().map(|r| r.join("sam3"));
    s.execute("ai.models.setObjectModel", &json!({"model": "sam2"})).unwrap();
    // what is in the demo photo's middle, picked with a click
    s.execute("mask.add", &json!({"kind": "object", "points": [[0.5, 0.5]]})).unwrap();
    let r = s.execute("concepts.teach", &json!({"name": "Middle"})).unwrap();
    assert_eq!(r["examples"], 1, "{r}");
    // found or not on each photo, never a crash; where found, an Object selection named after it
    // grown from the clicks the object's look picked
    let ids: Vec<u64> = s.visible_cloned().iter().take(4).map(|p| p.0).collect();
    let mut found = 0;
    for id in ids {
        match s.execute("concepts.find", &json!({"name": "middle", "id": id})) {
            Ok(_) => {
                found += 1;
                let d = s.develop_of(s.active().unwrap()).unwrap();
                let m = d.masks.last().unwrap();
                assert_eq!(m.name, "Middle");
                assert!(matches!(&m.components[0].shape, lcc_develop::MaskShape::Object { seg: Some(_), hint, .. } if !hint.is_empty()));
            }
            Err(e) => assert!(e.to_string().contains("wasn't found"), "{e}"),
        }
    }
    assert!(found > 0, "the object is found on some of the demo photos");

    // A `concept` mask (the recipe) is found again on each photo by Recompute AI Masks.
    // found on some of the demo photos (not found elsewhere: an error, never a crash)
    let ids: Vec<u64> = s.visible_cloned().iter().take(4).map(|p| p.0).collect();
    let mut on = None;
    for id in ids {
        s.execute("library.select", &json!({"ids": [id]})).unwrap();
        match s.execute("mask.add", &json!({"kind": "concept", "name": "Middle"})) {
            Ok(_) => on = s.active(),
            Err(e) => assert!(e.to_string().contains("wasn't found"), "{e}"),
        }
        if on.is_some() {
            break;
        }
    }
    let Some(id) = on else { panic!("the object is found on some of the demo photos") };
    let d = s.develop_of(id).unwrap();
    assert!(matches!(&d.masks.last().unwrap().components[0].shape, lcc_develop::MaskShape::Concept { seg: Some(_), .. }));
    // dropped and found again by Recompute AI Masks
    let done = s.compute_masks(id, true).unwrap();
    assert!(done.notes.is_empty(), "{:?}", done.notes);
    let d = s.develop_of(id).unwrap();
    assert!(matches!(&d.masks.last().unwrap().components[0].shape, lcc_develop::MaskShape::Concept { seg: Some(_), .. }));
}
