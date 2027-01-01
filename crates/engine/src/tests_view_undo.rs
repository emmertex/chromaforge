//! Navigation is on the undo stack: a new source, a new filter and a new selection are steps, so Undo
//! never changes a photo the person can't see.

use lcc_catalog::PhotoId;
use serde_json::json;

use crate::{LibrarySource, Selection, Session};

fn rating(s: &Session, id: PhotoId) -> u8 {
    s.catalog.photo(id).unwrap().rating
}

fn demo_with_album() -> (Session, u64) {
    let mut s = Session::with_demo();
    let id = s.execute("album.create", &json!({"name": "Trip", "addSelected": true})).unwrap()["id"].as_u64().unwrap();
    (s, id)
}

#[test]
fn choosing_a_source_is_an_undo_step() {
    let (mut s, album) = demo_with_album();
    s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
    assert_eq!(s.source, LibrarySource::Album(lcc_catalog::AlbumId(album)));
    let label = s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.source, LibrarySource::All, "Undo goes back to the previous source: {label}");
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.source, LibrarySource::Album(lcc_catalog::AlbumId(album)), "Redo shows it again");
}

#[test]
fn changing_the_filter_is_an_undo_step() {
    let mut s = Session::with_demo();
    s.execute("library.filter", &json!({"rating": 3})).unwrap();
    assert_eq!(s.filter.rating, 3);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.filter.rating, 0, "Undo restores the previous filter");
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.filter.rating, 3);
}

#[test]
fn changing_the_selection_is_an_undo_step_and_a_repeat_is_not() {
    let mut s = Session::with_demo();
    let vis = s.visible_cloned();
    s.execute("library.select", &json!({"ids": [vis[0].0]})).unwrap();
    let steps = s.undo.len();
    s.execute("library.select", &json!({"ids": [vis[0].0]})).unwrap();
    assert_eq!(s.undo.len(), steps, "selecting what is selected already adds no step");
    s.execute("library.select", &json!({"ids": [vis[1].0, vis[2].0], "active": vis[2].0})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.selection, Selection::single(vis[0]), "Undo restores the selected photos and the active one");
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.selection.ids, vec![vis[1], vis[2]]);
    assert_eq!(s.selection.active, Some(vis[2]));
}

#[test]
fn undo_after_an_edit_and_a_source_change_shows_the_photo_before_it_reverts_it() {
    let (mut s, album) = demo_with_album();
    let vis = s.visible_cloned();
    let edited = vis.iter().copied().find(|id| !s.catalog.albums_of(*id).contains(&lcc_catalog::AlbumId(album))).unwrap();
    s.execute("library.select", &json!({"ids": [edited.0]})).unwrap();
    let before = rating(&s, edited);
    s.execute("photo.rate", &json!({"rating": if before == 4 { 2 } else { 4 }})).unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
    assert!(!s.visible().contains(&edited), "the edited photo is no longer in the view");

    s.execute("edit.undo", &json!({})).unwrap();
    assert_ne!(rating(&s, edited), before, "the first Undo only takes the view back: the edit stays");
    assert!(s.visible().contains(&edited) && s.selection.active == Some(edited), "the edited photo is shown and selected again");

    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(rating(&s, edited), before, "the second Undo reverts the edit on the photo that is on screen");
}

#[test]
fn a_new_navigation_or_edit_clears_redo() {
    let mut s = Session::with_demo();
    s.execute("library.filter", &json!({"rating": 3})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(!s.redo.is_empty());
    s.execute("library.source", &json!({"kind": "picks"})).unwrap();
    assert!(s.redo.is_empty(), "navigation after an Undo ends the Redo chain, as an edit does");
}

#[test]
fn an_edit_is_one_step_even_though_it_leaves_the_view_alone() {
    let mut s = Session::with_demo();
    let steps = s.undo.len();
    s.execute("photo.rate", &json!({"rating": 5})).unwrap();
    assert_eq!(s.undo.len(), steps + 1);
}

#[test]
fn a_navigation_step_writes_nothing_to_the_catalog_log() {
    let mut s = Session::with_demo();
    let log = s.pending_log.len();
    s.execute("library.filter", &json!({"rating": 2})).unwrap();
    s.execute("library.source", &json!({"kind": "picks"})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.pending_log.len(), log, "a navigation step and its Undo and Redo are not catalog changes");
}

#[test]
fn bringing_back_a_view_with_a_collection_that_has_gone_shows_all_photos() {
    let mut s = Session::with_demo();
    let mut view = s.view_state();
    view.source = LibrarySource::Album(lcc_catalog::AlbumId(999_999));
    s.apply_view_state(&view);
    assert_eq!(s.source, LibrarySource::All, "no panic, and the view points at what is there");
    // (a step whose collection went is still taken, and the history goes on)
    s.execute("library.filter", &json!({"rating": 2})).unwrap();
    assert!(s.undo_step().is_ok());
}

#[test]
fn typing_in_the_text_filter_is_one_step_for_the_whole_word() {
    let mut s = Session::with_demo();
    let steps = s.undo.len();
    for text in ["b", "be", "bea", "beach"] {
        s.execute("library.filter", &json!({"text": text})).unwrap();
    }
    assert_eq!(s.undo.len(), steps + 1, "one step, not one per key");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.filter.text, "", "Undo takes back the whole word");
}

#[test]
fn stepping_to_the_next_photo_is_labelled_as_lightroom_does() {
    let mut s = Session::with_demo();
    let vis = s.visible_cloned();
    s.execute("library.select", &json!({"ids": [vis[0].0]})).unwrap();
    s.execute("library.next", &json!({})).unwrap();
    assert_eq!(s.undo.last().map(|e| e.label.as_str()), Some("Go to Next Photo"));
}

#[test]
fn a_word_finished_with_enter_starts_a_new_step() {
    let mut s = Session::with_demo();
    let steps = s.undo.len();
    s.execute("library.filter", &json!({"text": "be"})).unwrap();
    s.execute("library.filter", &json!({"text": "beach"})).unwrap();
    s.end_typing();
    s.execute("library.filter", &json!({"text": "beach sunset"})).unwrap();
    assert_eq!(s.undo.len(), steps + 2, "one step for the first word, one for what came after Enter");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.filter.text, "beach");
}

#[test]
fn the_steps_hold_a_bounded_number_of_photo_ids() {
    let mut s = Session::with_demo();
    let everything = |n: u64| Selection { ids: (1..=n).map(PhotoId).collect(), active: None };
    for _ in 0..4 {
        let mut before = s.view_state();
        before.selection = everything(900_000);
        s.view_changed("library.select", before);
    }
    let held: usize = s.undo.iter().filter_map(|e| e.view.as_ref()).map(|v| v.apply.selection.ids.len() + v.inverse.selection.ids.len()).sum();
    assert!(held <= 2_000_000, "the oldest steps give way: {held} ids held");
    assert!(s.undo.last().is_some_and(|e| e.view.is_some()), "the newest step stays");
}

#[test]
fn a_by_hand_change_of_the_view_is_a_step() {
    let mut s = Session::with_demo();
    let vis = s.visible_cloned();
    s.execute("library.select", &json!({"ids": [vis[0].0, vis[1].0], "active": vis[0].0})).unwrap();
    s.navigating(|s| s.selection.active = Some(vis[1]));
    assert_eq!(s.selection.active, Some(vis[1]));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.selection.active, Some(vis[0]));
}

#[test]
fn navigation_goes_before_the_edits_when_the_history_is_full() {
    let mut s = Session::with_demo();
    let vis = s.visible_cloned();
    s.execute("photo.rate", &json!({"rating": 4})).unwrap();
    for i in 0..(crate::UNDO_STEPS + 200) {
        s.execute("library.select", &json!({"ids": [vis[i % 2].0]})).unwrap();
    }
    assert!(s.undo.len() <= crate::UNDO_STEPS);
    assert!(s.undo.iter().any(|e| e.label == "Set Rating"), "holding an arrow key must not push the person's edits out of the history");
}

#[test]
fn the_newest_step_stays_even_when_it_alone_is_over_the_id_budget() {
    let mut s = Session::with_demo();
    let mut before = s.view_state();
    before.selection = Selection { ids: (1..=3_000_000).map(PhotoId).collect(), active: None };
    s.view_changed("library.select", before);
    assert!(s.undo.last().is_some_and(|e| e.is_navigation()), "the last thing the person did can still be undone");
}

#[test]
fn a_run_that_folds_its_steps_leaves_the_navigation_between_them_as_steps() {
    let mut s = Session::with_demo();
    let vis = s.visible_cloned();
    let steps = s.undo.len();
    s.execute("photo.rate", &json!({"rating": 1})).unwrap();
    s.execute("library.select", &json!({"ids": [vis[1].0]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 2})).unwrap();
    s.merge_undo(s.undo.len() - steps, "Import");
    let labels: Vec<&str> = s.undo.iter().skip(steps).map(|e| e.label.as_str()).collect();
    assert_eq!(labels, ["Import", "Selection"], "the two edits are one step, the move stays");
}

#[test]
fn while_the_app_moves_the_view_by_itself_nothing_is_a_step() {
    let mut s = Session::with_demo();
    let vis = s.visible_cloned();
    let steps = s.undo.len();
    let was = s.record_navigation(false);
    s.execute("library.select", &json!({"ids": [vis[1].0]})).unwrap();
    s.navigating(|s| s.selection = Selection::single(vis[2]));
    s.record_navigation(was);
    assert_eq!(s.undo.len(), steps);
    s.execute("library.select", &json!({"ids": [vis[0].0]})).unwrap();
    assert_eq!(s.undo.len(), steps + 1, "and it is back on afterwards");
}

#[test]
fn stepping_back_a_photo_is_labelled_too() {
    let mut s = Session::with_demo();
    let vis = s.visible_cloned();
    s.execute("library.select", &json!({"ids": [vis[2].0]})).unwrap();
    s.execute("library.previous", &json!({})).unwrap();
    assert_eq!(s.undo.last().map(|e| e.label.as_str()), Some("Go to Previous Photo"));
}

#[test]
fn undoing_back_to_a_collection_that_was_deleted_shows_all_photos_and_the_history_goes_on() {
    let (mut s, album) = demo_with_album();
    s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    s.execute("album.delete", &json!({"id": album})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap(); // the deletion comes back
    s.execute("album.delete", &json!({"id": album})).unwrap();
    // the step that shows the deleted collection is still on the stack
    let mut steps = 0;
    while s.undo_step().is_ok() && steps < 10 {
        steps += 1;
        assert!(
            match s.source {
                LibrarySource::Album(a) => s.catalog.album(a).is_some(),
                _ => true,
            },
            "the view never points at a collection that is gone"
        );
    }
    assert!(steps >= 2, "Undo kept going through the steps around the deleted collection");
}

#[test]
fn a_navigation_step_and_its_undo_and_redo_commit_nothing() {
    let mut s = Session::with_demo();
    let commits = s.commits();
    s.execute("library.filter", &json!({"rating": 2})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.commits(), commits, "the library is not marked changed by navigation");
}

#[test]
fn an_edit_after_an_undo_clears_redo() {
    let mut s = Session::with_demo();
    s.execute("library.filter", &json!({"rating": 3})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(!s.redo.is_empty());
    s.execute("photo.rate", &json!({"rating": 5})).unwrap();
    assert!(s.redo.is_empty(), "a new edit ends the Redo chain");
}

/// Select `ids` (the first is active), change them, then let the app move on by itself, as Auto Advance does.
fn change_a_selection_and_move_on(s: &mut Session, ids: &[PhotoId], active: PhotoId, move_to: PhotoId) {
    let raw: Vec<u64> = ids.iter().map(|p| p.0).collect();
    s.execute("library.select", &json!({"ids": raw, "active": active.0})).unwrap();
    s.undo.clear();
    s.execute("photo.rate", &json!({"rating": 4})).unwrap();
    let was = s.record_navigation(false);
    s.execute("library.select", &json!({"ids": [move_to.0]})).unwrap();
    s.record_navigation(was);
}

#[test]
fn undoing_a_change_to_a_range_selects_the_range_again_with_its_active_photo() {
    let mut s = Session::with_demo();
    let vis = s.visible_cloned();
    let range = [vis[0], vis[1], vis[2]];
    change_a_selection_and_move_on(&mut s, &range, vis[1], vis[5]);
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(range.iter().all(|p| rating(&s, *p) != 4), "the ratings are back");
    assert_eq!(s.selection.ids, range, "the range is selected again");
    assert_eq!(s.selection.active, Some(vis[1]), "and its most-selected photo is the active one");
    assert!(s.undo.is_empty(), "putting the selection back is no step");
}

#[test]
fn redoing_a_change_restores_the_selection_it_ended_with() {
    let mut s = Session::with_demo();
    let vis = s.visible_cloned();
    let range = [vis[0], vis[1], vis[2]];
    change_a_selection_and_move_on(&mut s, &range, vis[1], vis[5]);
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.redo", &json!({})).unwrap();
    assert!(range.iter().all(|p| rating(&s, *p) == 4), "the change is made again");
    assert_eq!(s.selection.ids, range, "Redo shows the photos it changed");
    assert_eq!(s.selection.active, Some(vis[1]));
}

#[test]
fn undoing_a_change_that_took_a_photo_out_of_the_filter_brings_it_back_as_the_active_one() {
    let mut s = Session::with_demo();
    s.execute("library.selectAll", &json!({})).unwrap();
    s.execute("photo.rate", &json!({"rating": 1})).unwrap();
    s.execute("library.filter", &json!({"rating": 1, "ratingOp": "exactly"})).unwrap();
    let vis = s.visible_cloned();
    s.execute("library.select", &json!({"ids": [vis[2].0]})).unwrap();
    s.undo.clear();
    s.execute("photo.rate", &json!({"rating": 0})).unwrap();
    assert!(!s.visible_cloned().contains(&vis[2]), "the filter now hides it");
    assert_ne!(s.selection.active, Some(vis[2]));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(rating(&s, vis[2]), 1);
    assert_eq!(s.selection.active, Some(vis[2]), "the photo that was changed is the active one, not its neighbour");
    assert_eq!(s.selection.ids, vec![vis[2]]);
}

#[test]
fn photos_that_are_gone_or_hidden_are_left_out_of_the_selection_an_undo_restores() {
    let mut s = Session::with_demo();
    let vis = s.visible_cloned();
    change_a_selection_and_move_on(&mut s, &[vis[0], vis[1]], vis[0], vis[5]);
    let gone = PhotoId(9_999_999);
    let memo = crate::view_undo::SelectionMemo::new(Selection { ids: vec![gone, vis[1]], active: Some(gone) }, Selection::single(vis[5]));
    s.undo.last_mut().unwrap().selection = Some(memo);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.selection.ids, vec![vis[1]], "a photo that is not there is dropped");
    assert_eq!(s.selection.active, Some(vis[1]), "and the active one falls to what is left");
}

#[test]
fn when_no_photo_of_the_remembered_selection_remains_the_selection_is_left_alone() {
    let mut s = Session::with_demo();
    let vis = s.visible_cloned();
    change_a_selection_and_move_on(&mut s, &[vis[0], vis[1]], vis[0], vis[5]);
    let gone = PhotoId(9_999_999);
    let memo = crate::view_undo::SelectionMemo::new(Selection::single(gone), Selection::single(vis[5]));
    s.undo.last_mut().unwrap().selection = Some(memo);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.selection, Selection::single(vis[5]), "nothing to put back: the selection stays as it was");
}

#[test]
fn the_selections_edits_remember_stay_within_the_id_budget() {
    let mut s = Session::with_demo();
    let big = Selection { ids: (1..=900_000).map(PhotoId).collect(), active: None };
    for _ in 0..4 {
        let mut before = s.view_state();
        before.selection = big.clone();
        s.undo.push(crate::UndoEntry {
            label: "Set Rating".into(),
            op: lcc_catalog::Op::Batch { ops: Vec::new() },
            folder: None,
            profile: None,
            retry_inverse: Vec::new(),
            retry_sidecars: Vec::new(),
            moves_companions: false,
            repointed: Vec::new(),
            kept_sidecars: Vec::new(),
            view: None,
            selection: Some(crate::view_undo::SelectionMemo::new(big.clone(), big.clone())),
        });
        s.view_changed("library.select", before);
    }
    let held: usize = s.undo.iter().map(crate::UndoEntry::held_ids).sum();
    assert!(held <= 2_000_000, "{held} ids held");
    assert!(s.undo.iter().filter(|e| e.view.is_none()).count() == 4, "no edit is dropped for it");
}

#[test]
fn undoing_a_change_to_a_range_that_left_the_filter_brings_the_whole_range_back() {
    let mut s = Session::with_demo();
    s.execute("library.selectAll", &json!({})).unwrap();
    s.execute("photo.rate", &json!({"rating": 1})).unwrap();
    s.execute("library.filter", &json!({"rating": 1, "ratingOp": "exactly"})).unwrap();
    let vis = s.visible_cloned();
    let range = [vis[1], vis[2], vis[3]];
    s.execute("library.select", &json!({"ids": range.map(|p| p.0), "active": vis[2].0})).unwrap();
    s.undo.clear();
    s.execute("photo.rate", &json!({"rating": 0})).unwrap();
    assert!(range.iter().all(|p| !s.visible_cloned().contains(p)), "the filter hides the range");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.selection.ids, range, "the whole range is selected again, so the next key changes these photos");
    assert_eq!(s.selection.active, Some(vis[2]));
}

#[test]
fn undoing_an_edit_made_on_a_photo_that_was_not_selected_shows_that_photo() {
    let mut s = Session::with_demo();
    let vis = s.visible_cloned();
    s.execute("library.select", &json!({"ids": [vis[0].0, vis[1].0], "active": vis[0].0})).unwrap();
    s.undo.clear();
    let was = rating(&s, vis[6]);
    // a command given its photo by id (the CLI, a menu on another photo) while others are selected
    s.execute("photo.rate", &json!({"rating": 4, "ids": [vis[6].0]})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(rating(&s, vis[6]), was);
    assert_eq!(s.selection.active, Some(vis[6]), "the photo that was changed is on screen, as before");
}

#[test]
fn undo_and_redo_save_no_version_of_the_photo_they_leave() {
    let mut s = Session::with_demo();
    let vis = s.visible_cloned();
    let (x, y) = (vis[2], vis[6]);
    s.execute("library.select", &json!({"ids": [x.0]})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    let versions = |s: &Session| s.catalog.photo(x).unwrap().versions.len();
    let before = versions(&s);
    // a change to another photo, by id: Undo and Redo show it, and so move off the edited photo
    s.execute("photo.rate", &json!({"rating": 4, "ids": [y.0]})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.selection.active, Some(y), "Undo moved to the photo it changed");
    assert_eq!(versions(&s), before, "leaving the edited photo that way writes no automatic version");
    s.selection = Selection::single(x); // (not a step, which would end Redo)
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(versions(&s), before, "nor does Redo");
}

#[test]
fn navigation_set_aside_from_the_top_comes_back_in_order() {
    let mut s = Session::with_demo();
    assert!(s.set_aside_navigation().is_empty(), "an empty history has nothing to set aside");
    let vis = s.visible_cloned();
    s.execute("photo.rate", &json!({"rating": 4})).unwrap();
    s.execute("library.select", &json!({"ids": [vis[1].0]})).unwrap();
    s.execute("library.select", &json!({"ids": [vis[0].0]})).unwrap();
    let before: Vec<String> = s.undo.iter().map(|e| e.label.clone()).collect();
    let held = s.set_aside_navigation();
    assert_eq!(held.len(), 2, "the moves above the rating");
    assert!(held.iter().all(|e| e.is_navigation()));
    assert!(s.undo.last().is_some_and(|e| !e.is_navigation()), "the edit is the newest step meanwhile");
    s.restore_navigation(held);
    let after: Vec<String> = s.undo.iter().map(|e| e.label.clone()).collect();
    assert_eq!(after, before, "the same steps in the same order");
}

#[test]
fn a_history_of_only_moves_is_all_set_aside_and_restored() {
    let mut s = Session::with_demo();
    let vis = s.visible_cloned();
    s.execute("library.select", &json!({"ids": [vis[1].0]})).unwrap();
    let n = s.undo.len();
    let held = s.set_aside_navigation();
    assert_eq!(held.len(), n);
    assert!(s.undo.is_empty());
    s.restore_navigation(held);
    assert_eq!(s.undo.len(), n);
}
