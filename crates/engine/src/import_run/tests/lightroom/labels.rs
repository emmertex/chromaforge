//! The colour labels of folders and of albums that were there: what each importer sets, and what taking an import back does with them.

use lcc_catalog::{ColorLabel, folders::FolderRecord};

use super::*;
use crate::lightroom_labels::{CollectionLabel, FolderLabel};
use ColorLabel::{Blue, Green, Red, Yellow};

fn labelled(of: &[(&str, ColorLabel)]) -> CatalogImport {
    let mut data = masters(1..=2);
    data.folder_labels = of.iter().zip(1..).map(|((path, label), folder)| FolderLabel { folder, path: (*path).into(), label: *label }).collect();
    data
}

fn set(s: &mut Session, folder: &str, record: Option<FolderRecord>) {
    s.commit("Edit", Op::SetFolderRecord { folder: folder.into(), record }).unwrap();
    s.persist().unwrap();
}

fn of(s: &Session, folder: &str) -> Option<ColorLabel> {
    s.catalog.folder_color_label(folder)
}

/// An import of `data` stopped once the labels have landed and before it completes.
fn stopped_after_the_labels(s: &mut Session, data: &CatalogImport, update_existing: bool) -> ImportId {
    let mut run = s.begin_import(begin_source(update_existing), RunOptions::default()).unwrap();
    let mut units = source(s, data);
    loop {
        assert!(!matches!(run.step(s, TurnHost::Frame, &mut units), Step::Ended(_)), "the labels land before the end");
        if s.catalog.imports().values().any(|rec| rec.before.values().any(|b| !b.labels.is_empty())) {
            break;
        }
    }
    run.cancel();
    let ended = finish(s, &mut run, &mut units);
    assert_eq!(ended.end, End::Cancelled);
    ended.import
}

#[test]
fn a_folder_gets_its_label_and_one_it_has_stays_unless_the_import_updates() {
    for update in [false, true] {
        let (_dir, mut s) = on_disk(&format!("folder-labels-{update}"));
        let mine = FolderRecord { label: Some(Blue), photo_order: vec![PhotoId(7)], kept: Some("/lr/mine".into()) };
        set(&mut s, "/lr/mine", Some(mine.clone()));
        set(&mut s, "/lr/own", Some(FolderRecord { label: Some(Green), ..Default::default() }));
        let data = labelled(&[("/lr", Yellow), ("/lr/mine", Red), ("/not/../a folder", Red), ("relative", Red)]);
        let mut t = twin(&s);
        import(&mut s, &data, update);
        in_one_step(&mut t, &data, update, &mut ImportIndex::default());
        for (how, s) in [("streamed", &s), ("in one step", &t)] {
            assert_eq!(of(s, "/lr"), Some(Yellow), "{how}: a folder without a label gets it");
            let want = FolderRecord { label: Some(if update { Red } else { Blue }), ..mine.clone() };
            assert_eq!(s.catalog.folder_record("/lr/mine"), Some(&want), "{how}: only the label of a folder that has one may change");
            assert_eq!(of(s, "/lr/own"), Some(Green), "{how}: a folder Lightroom has no label for keeps its own");
        }
    }
}

#[test]
fn more_labels_than_a_chunk_takes_all_land_and_the_stacks_after_them() {
    let (_dir, mut s) = on_disk("many-folder-labels");
    let paths: Vec<String> = (0..7).map(|n| format!("/lr/{n}")).collect();
    let mut data = labelled(&paths.iter().map(|p| (p.as_str(), Red)).collect::<Vec<_>>());
    data.stacks = (1..=2).map(|i| row(json!({"stack": 1, "image": i, "position": i, "collapsed": 0}))).collect();
    let ended = streamed(&mut s, &data, false, &ImportIndex::default(), 3);
    assert_eq!(ended.end, End::Complete);
    assert!(paths.iter().all(|p| of(&s, p) == Some(Red)));
    assert_eq!(s.catalog.stacks().count(), 1);
}

#[test]
fn taking_an_import_back_after_the_library_was_closed_puts_the_labels_back_except_one_changed_since() {
    for turn in [1, 1000] {
        let (dir, mut s) = on_disk(&format!("labels-back-{turn}"));
        for folder in ["/lr/had", "/lr/changed"] {
            set(&mut s, folder, Some(FolderRecord { label: Some(Blue), ..Default::default() }));
        }
        let data = labelled(&[("/lr", Yellow), ("/lr/had", Red), ("/lr/changed", Red)]);
        let id = stopped_after_the_labels(&mut s, &data, true);
        assert_eq!((of(&s, "/lr"), of(&s, "/lr/had"), of(&s, "/lr/changed")), (Some(Yellow), Some(Red), Some(Red)));
        set(&mut s, "/lr/changed", Some(FolderRecord { label: Some(Green), ..Default::default() }));
        drop(s);
        let mut s = reopen(&dir);
        let ended = start_over(&mut s, id, turn);
        assert_eq!((ended.end, ended.counts.labels_restored), (End::Complete, 2));
        assert_eq!((of(&s, "/lr"), of(&s, "/lr/had"), of(&s, "/lr/changed")), (None, Some(Blue), Some(Green)));
        assert!(s.catalog.folder_record("/lr").is_none(), "nothing is left of a label that was not there");
    }
}

#[test]
fn an_import_that_goes_on_does_not_set_a_label_again_that_was_changed_since() {
    for update in [false, true] {
        let (_dir, mut s) = on_disk(&format!("labels-continued-{update}"));
        let data = labelled(&[("/lr", Yellow), ("/lr/b", Red)]);
        let id = stopped_after_the_labels(&mut s, &data, update);
        set(&mut s, "/lr", None);
        set(&mut s, "/lr/b", Some(FolderRecord { label: Some(Blue), ..Default::default() }));
        let mut run = s.continue_import(id, continue_source(update), RunOptions::default()).unwrap();
        let mut units = source(&s, &data);
        assert_eq!(finish(&mut s, &mut run, &mut units).end, End::Complete);
        assert_eq!((of(&s, "/lr"), of(&s, "/lr/b")), (None, Some(Blue)), "updateExisting {update}");
    }
}

/// Collections 1 to 5, each with a label, of which 1 to 3 are albums of the library (`mine`: their labels), made by an import
/// before; 4 is a set and 5 a smart collection.
fn with_collections(s: &mut Session, mine: [Option<ColorLabel>; 3]) -> (CatalogImport, [lcc_catalog::AlbumId; 3]) {
    let mut data = masters(1..=2);
    let kinds = ["collection", "collection", "collection", "group", "smart_collection"];
    data.collections = (1..=3)
        .zip(kinds)
        .map(|(id, kind)| row(json!({"id_local": id, "name": format!("C{id}"), "creationId": format!("com.adobe.ag.library.{kind}")})))
        .collect();
    import(s, &data, false);
    let album = |n: usize| s.catalog.albums().find(|a| a.name == format!("C{n}")).unwrap().id;
    let ids = [album(1), album(2), album(3)];
    for (id, label) in ids.into_iter().zip(mine) {
        label_album(s, id, label);
    }
    data.collections = (1..=5)
        .zip(kinds)
        .map(|(id, kind)| row(json!({"id_local": id, "name": format!("C{id}"), "creationId": format!("com.adobe.ag.library.{kind}")})))
        .collect();
    data.collection_content.push(row(json!({"collection": 5, "owningModule": "ag.library.smart_collection", "content": RULES[1]})));
    data.collection_labels = (1..=5).map(|collection| CollectionLabel { collection, label: Red }).collect();
    (data, ids)
}

fn label_album(s: &mut Session, id: lcc_catalog::AlbumId, label: Option<ColorLabel>) {
    s.commit("Edit", Op::SetAlbumLabel { id, label }).unwrap();
    s.persist().unwrap();
}

fn album_labels(s: &Session) -> Vec<Option<ColorLabel>> {
    (1..=5).filter_map(|n| s.catalog.albums().find(|a| a.name == format!("C{n}"))).map(|a| a.label).collect()
}

#[test]
fn an_album_that_is_made_has_its_label_and_one_that_was_there_keeps_its_own_unless_the_import_updates() {
    for update in [false, true] {
        let (_dir, mut s) = on_disk(&format!("album-labels-{update}"));
        let (data, _) = with_collections(&mut s, [None, Some(Blue), Some(Red)]);
        let ended = streamed(&mut s, &data, update, &ImportIndex::default(), 1);
        assert_eq!(ended.end, End::Complete);
        let second = if update { Red } else { Blue };
        assert_eq!(album_labels(&s), [Some(Red), Some(second), Some(Red), Some(Red), Some(Red)], "updateExisting {update}");
    }
}

#[test]
fn taking_an_import_back_puts_album_labels_back_except_one_changed_since_and_going_on_leaves_them() {
    for back in [true, false] {
        let (dir, mut s) = on_disk(&format!("album-labels-back-{back}"));
        let (data, [_, second, third]) = with_collections(&mut s, [None, Some(Blue), Some(Blue)]);
        let id = stopped_after_the_labels(&mut s, &data, true);
        assert_eq!(album_labels(&s), [Some(Red); 5]);
        label_album(&mut s, third, Some(Green));
        drop(s);
        let mut s = reopen(&dir);
        if back {
            let ended = start_over(&mut s, id, 1);
            assert_eq!((ended.end, ended.counts.labels_restored), (End::Complete, 2));
            assert_eq!(album_labels(&s), [None, Some(Blue), Some(Green)], "the albums it made are gone");
        } else {
            label_album(&mut s, second, None);
            let set = s.catalog.albums().find(|a| a.name == "C4").unwrap().id;
            label_album(&mut s, set, None);
            let mut run = s.continue_import(id, continue_source(true), RunOptions::default()).unwrap();
            let mut units = source(&s, &data);
            assert_eq!(finish(&mut s, &mut run, &mut units).end, End::Complete);
            assert_eq!(album_labels(&s), [Some(Red), None, Some(Green), None, Some(Red)], "what was changed since stays");
        }
    }
}
