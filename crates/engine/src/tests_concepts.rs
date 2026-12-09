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

/// A `concepts.json` store that can be told to fail its reads or its writes (a full disk, an unreadable file), and
/// whose other files are in memory.
#[derive(Clone, Default)]
struct FaultyFiles {
    files: lcc_catalog::MemStore,
    fail_write: std::sync::Arc<std::sync::atomic::AtomicBool>,
    fail_read: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl FaultyFiles {
    fn on(flag: &std::sync::atomic::AtomicBool) -> bool {
        flag.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl lcc_catalog::Store for FaultyFiles {
    fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        if name == crate::concepts_store::FILE && Self::on(&self.fail_read) {
            return Err(std::io::Error::other("input/output error"));
        }
        self.files.read(name)
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        if name == crate::concepts_store::FILE && Self::on(&self.fail_write) {
            return Err(std::io::Error::other("disk full"));
        }
        self.files.write_atomic(name, data)
    }
    fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.files.append(name, data)
    }
    fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
        self.files.truncate(name, len)
    }
    fn describe(&self) -> String {
        "faulty".into()
    }
}

/// A session over a library (with the demo photos) whose small files are a [`FaultyFiles`].
fn session_with_faulty_files() -> (Session, FaultyFiles) {
    let files = FaultyFiles::default();
    let mut s = Session::new();
    let stores = crate::library::LibraryStores {
        dir: "faulty".into(),
        catalog: Box::new(lcc_catalog::MemStore::new()),
        files: Box::new(files.clone()),
        on_disk: false,
    };
    s.open_library_in(stores, true).unwrap();
    (s, files)
}

fn file(s: &mut Session) -> Option<Vec<u8>> {
    s.library.as_mut().unwrap().read_file(crate::concepts_store::FILE).unwrap()
}

fn names(s: &mut Session) -> Vec<String> {
    s.concept_store_checked().unwrap().concepts.iter().map(|c| c.name.clone()).collect()
}

/// All or nothing for a failing FILE WRITE (not only a store too large to serialise): the change is neither kept in
/// memory nor reported as done, and the file is as it was.
#[test]
fn a_change_whose_file_write_fails_leaves_memory_and_file_as_they_were() {
    use std::sync::atomic::Ordering;
    let (mut s, files) = session_with_faulty_files();
    s.with_concepts(|st| st.teach("Dress", 1, json!(null))).unwrap().unwrap();
    let saved = file(&mut s);
    assert!(saved.is_some(), "the first change was written");
    files.fail_write.store(true, Ordering::SeqCst);
    for attempt in 0..2 {
        // teach (through the store), rename and forget, each with the disk full
        let e = s.with_concepts(|st| st.teach("Veil", 2, json!(null))).unwrap_err();
        assert!(e.contains("couldn't save") && e.contains("disk full"), "{e}");
        assert_eq!(names(&mut s), ["Dress"], "teach did not stay (attempt {attempt})");
        let e = refused(&mut s, "concepts.rename", json!({"from": "Dress", "to": "Gown"}));
        assert!(e.contains("disk full"), "{e}");
        assert_eq!(names(&mut s), ["Dress"], "rename did not stay");
        let e = refused(&mut s, "concepts.forget", json!({"name": "Dress"}));
        assert!(e.contains("disk full"), "{e}");
        assert_eq!(names(&mut s), ["Dress"], "forget did not stay");
        assert_eq!(file(&mut s), saved, "the file is untouched");
    }
    // the disk comes back: the same change goes through, and what is on disk is what is in memory
    files.fail_write.store(false, Ordering::SeqCst);
    s.execute("concepts.rename", &json!({"from": "Dress", "to": "Gown"})).unwrap();
    assert_eq!(names(&mut s), ["Gown"]);
    let on_disk = crate::concepts_store::ConceptStore::from_bytes(&file(&mut s).unwrap()).unwrap();
    assert_eq!(&on_disk, s.concept_store_checked().unwrap());
}

/// A call that changes nothing writes nothing: a full disk does not turn a forget of a name that isn't there, or a
/// refused rename, into a failure that is about something else.
#[test]
fn a_change_that_changes_nothing_does_not_write_the_file() {
    use std::sync::atomic::Ordering;
    let (mut s, files) = session_with_faulty_files();
    s.with_concepts(|st| st.teach("Dress", 1, json!(null))).unwrap().unwrap();
    s.with_concepts(|st| st.teach("Veil", 1, json!(null))).unwrap().unwrap();
    let saved = file(&mut s);
    files.fail_write.store(true, Ordering::SeqCst);
    assert_eq!(s.execute("concepts.forget", &json!({"name": "nope"})).unwrap()["forgotten"], false);
    let e = refused(&mut s, "concepts.rename", json!({"from": "Dress", "to": "veil"}));
    assert!(e.contains("exists already") && !e.contains("disk full"), "{e}");
    let e = refused(&mut s, "concepts.rename", json!({"from": "nope", "to": "x"}));
    assert!(e.contains("no object called") && !e.contains("disk full"), "{e}");
    // renaming to its own name in another case is a change (the case), so it is written, and fails here
    let e = refused(&mut s, "concepts.rename", json!({"from": "Dress", "to": "DRESS"}));
    assert!(e.contains("disk full"), "{e}");
    assert_eq!(file(&mut s), saved);
}

/// A concepts file that can't be READ (an I/O error, not a damaged file) is reported by every command, says why, and
/// is not written over.
#[test]
fn a_concepts_file_that_cannot_be_read_is_reported_and_not_written_over() {
    use std::sync::atomic::Ordering;
    let files = FaultyFiles::default();
    lcc_catalog::Store::write_atomic(&mut files.files.clone(), crate::concepts_store::FILE, br#"{"version":1,"concepts":[]}"#).unwrap();
    files.fail_read.store(true, Ordering::SeqCst);
    let mut s = Session::new();
    let stores = crate::library::LibraryStores {
        dir: "faulty".into(),
        catalog: Box::new(lcc_catalog::MemStore::new()),
        files: Box::new(files.clone()),
        on_disk: false,
    };
    s.open_library_in(stores, true).unwrap();
    let e = refused(&mut s, "concepts.list", json!({}));
    assert!(e.contains("couldn't be read") && e.contains("input/output error"), "{e}");
    let e = refused(&mut s, "concepts.find", json!({"name": "Dress"}));
    assert!(e.contains("couldn't be read"), "the file is the problem, not the name: {e}");
    let e = refused(&mut s, "concepts.forget", json!({"name": "Dress"}));
    assert!(e.contains("couldn't be read") && e.contains("isn't overwritten"), "{e}");
    // the file is still what it was, once it can be read again
    files.fail_read.store(false, Ordering::SeqCst);
    assert_eq!(file(&mut s).as_deref(), Some(&br#"{"version":1,"concepts":[]}"#[..]));
}

/// `concepts.find` that cannot run (an unreadable concepts file, an object that is not there, no model) is refused
/// before the selection moves to the photo it was asked about.
#[test]
fn a_find_that_cannot_run_leaves_the_selection_where_it_was() {
    let (mut s, _) = session_with_faulty_files();
    s.segmenter.models_root = Some(std::env::temp_dir().join("no-such-models-folder"));
    let other = s.visible_cloned().iter().map(|p| p.0).find(|id| Some(*id) != s.active().map(|a| a.0)).unwrap();
    let selected = s.selection.clone();
    // not there
    let e = refused(&mut s, "concepts.find", json!({"name": "Dress", "id": other}));
    assert!(e.contains("no remembered object"), "{e}");
    assert_eq!(s.selection, selected);
    // there, but no model
    s.with_concepts(|st| st.teach("Dress", 1, json!(null))).unwrap().unwrap();
    refused(&mut s, "concepts.find", json!({"name": "dress", "id": other}));
    assert_eq!(s.selection, selected, "no model: the selection did not move");
    // a file that is damaged
    let (mut d, _) = session_with_faulty_files();
    let other = d.visible_cloned().iter().map(|p| p.0).find(|id| Some(*id) != d.active().map(|a| a.0)).unwrap();
    d.library.as_mut().unwrap().write_file(crate::concepts_store::FILE, b"{ nope").unwrap();
    let selected = d.selection.clone();
    let e = refused(&mut d, "concepts.find", json!({"name": "Dress", "id": other}));
    assert!(e.contains("damaged"), "{e}");
    assert_eq!(d.selection, selected);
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
