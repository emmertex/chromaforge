//! A user who edits, deletes or undoes between two turns: the import neither fails nor takes the change back unseen.
//!
//! What happens, by case (the report says the same):
//!
//! - a photo the plan replaces is **edited, deleted or changed by an undo** after the plan and before the bind: the unit is
//!   stale, nothing is applied as planned, and the units are asked for again from the records as they are now. The edit is then
//!   a record that an update replaces as any update does (the compared fields come from the source), and its before-image
//!   is the record **with the user's edit in it**, so a start over puts that back;
//! - a photo is **deleted**: a replan sees it gone and the maker decides (the test maker adds it again as new);
//! - an **album** the import made is deleted before its members come: the members are left out and counted;
//! - a **photo** is deleted before an album or a stack that names it: it is left out of the album (counted) and of the stack
//!   (the maker's own check);
//! - the user **adds a photo to an album** that the import appends to: the list is worked out at bind from the live album, so the
//!   user's photo stays, and the appended members follow it.

use super::*;
use crate::before_group::unpack_group;

fn photo_of(s: &Session, master: i64, src: &Src) -> PhotoId {
    let path = src.masters.iter().find(|m| m.id == master).unwrap().path.clone();
    s.catalog.photos().find(|p| p.copy_of.is_none() && matches!(&p.source, lcc_catalog::Source::File { path: q } if *q == path)).unwrap().id
}

#[test]
fn a_photo_edited_between_the_plan_and_the_bind_is_planned_again_and_its_before_image_holds_the_edit() {
    let src = Src::masters(6, 0);
    let before = Before { masters: src.masters.iter().map(|m| (m.id, Was::Different)).collect(), existing_album: None };
    let (_dir, mut s) = library("edit-between", &src, &before);
    let victim = photo_of(&s, 30, &src);
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
    let mut synth = Synth::new(src.clone());
    let mut done = false;
    synth.after_plan = Some(Box::new(move |p| {
        if !std::mem::replace(&mut done, true) {
            let mut meta = p.catalog().photo(victim).unwrap().meta.clone();
            meta.keywords.push("edited".into());
            p.catalog_mut().apply(Op::SetMeta { id: victim, meta: Box::new(meta) }).unwrap();
        }
    }));
    assert_eq!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Progress(Progress::Replanned), "stale: nothing was applied as planned");
    assert!(s.catalog.imports().is_empty(), "and nothing landed");
    assert!(matches!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Progress(Progress::Chunk { .. })));
    assert_eq!(run.counts().replans, 1);
    // the before-image is the record with the edit in it, the live record is the update on top of it
    let rec = s.catalog.import(run.import()).unwrap().clone();
    let kept: Vec<_> = rec.before[&0].groups.iter().flat_map(|g| unpack_group(g).unwrap()).collect();
    let k = kept.iter().find(|p| p.id == victim).unwrap();
    assert_eq!(k.meta.keywords, ["mine", "edited"]);
    let live = s.catalog.photo(victim).unwrap();
    assert_eq!((live.rating, live.meta.title.as_str(), live.meta.keywords.clone()), (3, "Title 3", vec!["mine".to_string(), "edited".into()]));
    assert_eq!(finish(&mut s, &mut run, &mut synth).end, End::Complete);
}

#[test]
fn a_photo_deleted_between_the_plan_and_the_bind_is_planned_again_from_the_library_as_it_is() {
    let src = Src::masters(6, 0);
    let before = Before { masters: src.masters.iter().map(|m| (m.id, Was::Different)).collect(), existing_album: None };
    let (_dir, mut s) = library("delete-between", &src, &before);
    let victim = photo_of(&s, 30, &src);
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
    let mut synth = Synth::new(src.clone());
    let mut done = false;
    synth.after_plan = Some(Box::new(move |p| {
        if !std::mem::replace(&mut done, true) {
            p.catalog_mut().apply(Op::RemovePhoto { id: victim }).unwrap();
        }
    }));
    let ended = finish(&mut s, &mut run, &mut synth);
    assert_eq!((ended.end, ended.counts.replans), (End::Complete, 1));
    // the source says the photo is there, so it is, as a new photo made from the source
    let back = s.catalog.photos().find(|p| p.file_name == "m0003.cr3").unwrap();
    assert_eq!((back.rating, back.meta.keywords.is_empty()), (3, true));
    assert_ne!(back.id, victim);
    assert_eq!(s.catalog.len(), 6 + 1);
}

#[test]
fn an_edit_and_its_undo_between_two_turns_make_the_unit_stale_once_and_the_import_goes_on() {
    let src = Src::masters(6, 0);
    let before = Before { masters: src.masters.iter().map(|m| (m.id, Was::Different)).collect(), existing_album: None };
    let (_dir, mut s) = library("undo-between", &src, &before);
    let victim = photo_of(&s, 30, &src);
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
    let mut synth = Synth::new(src.clone());
    // the first step plans, and waits for an interaction: the chunk is in hand
    s.selection = crate::Selection::single(victim);
    s.begin_interaction("drag").unwrap();
    assert_eq!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Waits(Wait::Interaction));
    s.end_interaction().unwrap();
    let was = (**s.catalog.photo(victim).unwrap()).clone();
    s.commit("edit", Op::SetRating { id: victim, rating: 5 }).unwrap();
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(**s.catalog.photo(victim).unwrap(), was, "the same record again, in a record of its own");
    let ended = finish(&mut s, &mut run, &mut synth);
    assert_eq!((ended.end, ended.counts.replans), (End::Complete, 1));
    assert_eq!(canonical(&s.catalog), expected(&src, &before, true, &no_left_out()));
}

/// Step until the stored cursor is in `phase` and `n` more chunks have landed there.
fn until(s: &mut Session, run: &mut Run, synth: &mut Synth, phase: Phase) {
    for _ in 0..1000 {
        if s.catalog.import(run.import()).is_some_and(|r| r.header.cursor.phase() == phase) {
            return;
        }
        assert!(!matches!(run.step(s, TurnHost::Frame, synth), Step::Ended(_)));
    }
    panic!("never reached {phase:?}");
}

#[test]
fn an_album_or_a_photo_deleted_between_turns_is_left_out_and_counted_and_the_import_completes() {
    let (src, before) = mixed();
    let (_dir, mut s) = library("delete-album", &src, &before);
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
    let mut synth = Synth::new(src.clone());
    until(&mut s, &mut run, &mut synth, Phase::Albums);
    // the creation chunk of the albums
    assert!(matches!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Progress(Progress::Chunk { phase: Phase::Albums, .. })));
    let best = s.catalog.albums().find(|a| a.name == "Best").unwrap().id;
    let gone = photo_of(&s, 30, &src);
    s.commit("user", Op::RemoveAlbum { id: best }).unwrap();
    s.commit("user", s.catalog.delete_photos_permanently_ops(&[gone])).unwrap();
    let ended = finish(&mut s, &mut run, &mut synth);
    assert_eq!(ended.end, End::Complete, "{ended:?}");
    assert_eq!(ended.counts.albums_gone, 1, "Best was deleted before its members came");
    assert_eq!(ended.counts.members_gone, 2, "and the photo of master 30 is in the source lists of Goa and of Existing: left out, counted");
    // what the library holds is the import of a source that never had them
    let mut want_src = src.clone();
    want_src.masters.retain(|m| m.id != 30);
    want_src.colls.retain(|c| c.id != 3);
    for c in &mut want_src.colls {
        c.members.retain(|m| *m != 30);
    }
    assert_eq!(canonical(&s.catalog), expected(&want_src, &before, true, &no_left_out()));
}

#[test]
fn a_photo_the_user_added_to_an_album_that_the_import_appends_to_stays_and_the_members_follow_it() {
    let (src, before) = mixed();
    let (_dir, mut s) = library("album-user", &src, &before);
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
    let mut synth = Synth::new(src.clone());
    until(&mut s, &mut run, &mut synth, Phase::Albums);
    assert!(matches!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Progress(Progress::Chunk { phase: Phase::Albums, .. })));
    let existing = s.catalog.albums().find(|a| a.name == "Existing").unwrap().clone();
    let extra = s.catalog.alloc_photo_id();
    let photo = lcc_catalog::Photo::new(
        extra,
        lcc_catalog::Source::File { path: "/user/extra.jpg".into() },
        "extra.jpg",
        "JPEG",
        600,
        400,
        "2026-01-01T00:00:00",
    );
    let mut list = existing.photos.clone();
    list.push(extra);
    s.commit("user", Op::Batch { ops: vec![Op::AddPhoto { photo: Box::new(photo) }, Op::SetAlbumPhotos { id: existing.id, photos: list.clone() }] })
        .unwrap();
    let ended = finish(&mut s, &mut run, &mut synth);
    assert_eq!(ended.end, End::Complete);
    let now = s.catalog.album(existing.id).unwrap();
    assert_eq!(&now.photos[..list.len()], &list[..], "the user's list, with their photo, is kept");
    assert!(now.photos.len() > list.len(), "and the import's members follow");
}
