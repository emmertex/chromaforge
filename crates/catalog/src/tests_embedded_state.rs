//! The embedded-metadata sync baseline (issue #2258): the per-category state table, what a read records, the derived
//! pending state, what the prints do and don't follow, hostile stamps, and the format-34 op and field.

use std::sync::Arc;

use crate::embedded_state::{
    CAPTION, COPYRIGHT, CREATOR, EMBEDDED_ALL, EMBEDDED_CATEGORIES, GPS, KEYWORDS, LABEL, PEOPLE, PICK, RATING, TITLE, embedded_fold, people_of,
};
use crate::journal::{SNAPSHOT, decode_record, encode_record};
use crate::{
    Catalog, ColorLabel, EmbeddedCategoryState, EmbeddedPrints, EmbeddedProblem, EmbeddedSnapshot, EmbeddedStamp, EmbeddedState, Flag, Journal,
    MemStore, Op, Photo, PhotoId, Rewritten, Source,
};

fn add_photo(cat: &mut Catalog, name: &str) -> PhotoId {
    let id = cat.alloc_photo_id();
    let p = Photo::new(id, Source::File { path: format!("/x/{name}") }, name, "JPEG", 100, 100, "2026-12-06T00:00:00Z");
    cat.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id
}

/// The catalog's side of photo `id`, and its prints.
fn side(cat: &Catalog, id: PhotoId) -> (EmbeddedSnapshot, EmbeddedPrints) {
    let snap = cat.embedded_snapshot(cat.photo(id).unwrap());
    let prints = snap.prints();
    (snap, prints)
}

fn region(kind: lcc_meta::RegionKind, name: Option<&str>) -> lcc_meta::Region {
    lcc_meta::Region { rect: lcc_meta::Rect { x0: 0.1, y0: 0.1, x1: 0.4, y1: 0.5 }, kind, name: name.map(str::to_string), description: None }
}

/// A stamp whose baseline is `catalog` on the catalog's side and `file` on the file's, in every category.
fn baseline(catalog: u64, file: u64) -> EmbeddedStamp {
    EmbeddedStamp { catalog: vec![catalog; 10], file: vec![file; 10], ..Default::default() }
}

#[test]
fn category_states_follow_each_sides_own_baseline() {
    // the two sides' prints are never compared with each other: 5 and 7 are in sync
    let s = baseline(5, 7);
    assert_eq!(s.category(RATING, 5), EmbeddedCategoryState::Same);
    assert_eq!(s.category(RATING, 6), EmbeddedCategoryState::CatalogNewer);
    let read = EmbeddedStamp { seen: vec![8; 10], ..s.clone() };
    assert_eq!(read.category(RATING, 5), EmbeddedCategoryState::FileNewer);
    assert_eq!(read.category(RATING, 6), EmbeddedCategoryState::Conflict);
    // a read that found the baseline again, and one recorded for some categories only
    assert_eq!(EmbeddedStamp { seen: vec![7; 10], ..s.clone() }.category(GPS, 5), EmbeddedCategoryState::Same);
    let partly = EmbeddedStamp { seen: vec![0, 8], ..s.clone() };
    assert_eq!(partly.category(RATING, 5), EmbeddedCategoryState::Same);
    assert_eq!(partly.category(LABEL, 5), EmbeddedCategoryState::FileNewer);
    assert_eq!(partly.category(PICK, 5), EmbeddedCategoryState::Same);
    // no baseline, and a provisional one (the file was never seen to agree), say nothing either way
    assert_eq!(EmbeddedStamp::default().category(RATING, 5), EmbeddedCategoryState::Unknown);
    let provisional = EmbeddedStamp::provisional(&[5; 10]);
    assert_eq!(provisional.category(RATING, 5), EmbeddedCategoryState::Unknown);
    assert_eq!(provisional.category(RATING, 6), EmbeddedCategoryState::Unknown);
    assert_eq!(EmbeddedStamp { seen: vec![8; 10], ..provisional }.category(RATING, 6), EmbeddedCategoryState::Unknown);
}

#[test]
fn photo_state_orders_conflict_unknown_and_direction() {
    let now: EmbeddedPrints = [5; 10];
    let mut edited = now;
    edited[RATING] = 6;
    let base = baseline(5, 7);
    assert_eq!(base.state(&now, EMBEDDED_ALL), EmbeddedState::InSync);
    assert_eq!(base.state(&edited, EMBEDDED_ALL), EmbeddedState::CatalogNewer);
    let mut seen = vec![7u64; 10];
    seen[TITLE] = 9;
    let read = EmbeddedStamp { seen, ..base.clone() };
    assert_eq!(read.state(&now, EMBEDDED_ALL), EmbeddedState::FileNewer);
    // one side moved in one category and the other in another: neither may overwrite the other
    assert_eq!(read.state(&edited, EMBEDDED_ALL), EmbeddedState::Conflict);
    // a category that is not enabled takes no part
    let (no_title, no_rating) = (EMBEDDED_ALL & !(1u16 << TITLE), EMBEDDED_ALL & !(1u16 << RATING));
    assert_eq!(read.state(&edited, no_title), EmbeddedState::CatalogNewer);
    assert_eq!(read.state(&edited, no_rating), EmbeddedState::FileNewer);
    assert_eq!(read.state(&edited, 0), EmbeddedState::InSync);
    // a category without a baseline outranks a direction, not a conflict
    let mut catalog = vec![5u64; 10];
    catalog[GPS] = 0;
    let partial = EmbeddedStamp { catalog, ..read.clone() };
    assert_eq!(partial.state(&now, EMBEDDED_ALL), EmbeddedState::Unknown);
    assert_eq!(partial.state(&edited, EMBEDDED_ALL), EmbeddedState::Conflict);
    assert_eq!(partial.state(&now, EMBEDDED_ALL & !(1u16 << GPS)), EmbeddedState::FileNewer);
    // a file that can't be compared says so whatever the baseline; one that only can't be written still compares
    for (problem, want) in [
        (EmbeddedProblem::Missing, EmbeddedState::Missing),
        (EmbeddedProblem::Unreadable, EmbeddedState::Unreadable),
        (EmbeddedProblem::ExtendedXmp, EmbeddedState::Unsupported),
        (EmbeddedProblem::MultiPicture, EmbeddedState::CatalogNewer),
        (EmbeddedProblem::ReadOnly, EmbeddedState::CatalogNewer),
    ] {
        let failed = EmbeddedStamp::failed(Some(&base), problem);
        assert_eq!(failed.state(&edited, EMBEDDED_ALL), want, "{problem:?}");
        assert_eq!((&failed.catalog, &failed.file), (&base.catalog, &base.file), "the baseline is kept");
    }
    assert_eq!(EmbeddedStamp::failed(None, EmbeddedProblem::Missing).state(&now, EMBEDDED_ALL), EmbeddedState::Missing);
    // the names the states and problems go by
    let keys: Vec<&str> = [
        EmbeddedState::InSync,
        EmbeddedState::CatalogNewer,
        EmbeddedState::FileNewer,
        EmbeddedState::Conflict,
        EmbeddedState::Unknown,
        EmbeddedState::Unsupported,
        EmbeddedState::Missing,
        EmbeddedState::Unreadable,
    ]
    .into_iter()
    .map(EmbeddedState::key)
    .collect();
    assert_eq!(keys, ["inSync", "catalogNewer", "fileNewer", "conflict", "unknown", "unsupported", "missing", "unreadable"]);
    for problem in [
        EmbeddedProblem::Missing,
        EmbeddedProblem::Unreadable,
        EmbeddedProblem::ExtendedXmp,
        EmbeddedProblem::MultiPicture,
        EmbeddedProblem::TrailingData,
        EmbeddedProblem::SignedContent,
        EmbeddedProblem::Linked,
        EmbeddedProblem::ReadOnly,
        EmbeddedProblem::TooLarge,
        EmbeddedProblem::Held,
    ] {
        assert_eq!(serde_json::to_string(&problem).unwrap(), format!("\"{}\"", problem.key()), "stored under the name it reports");
    }
}

#[test]
fn observed_sets_a_baseline_only_on_equality_and_verifies_a_provisional_one() {
    let mut cat = Catalog::new();
    let id = add_photo(&mut cat, "a.jpg");
    let (catalog, prints) = side(&cat, id);
    // both sides say the same: that is the baseline
    let agreed = EmbeddedStamp::observed(None, &catalog, &catalog);
    assert_eq!(agreed.state(&prints, EMBEDDED_ALL), EmbeddedState::InSync);
    assert!(agreed.seen.is_empty(), "a read that found the baseline stores it once: {agreed:?}");
    assert_eq!(EmbeddedStamp::observed(Some(&agreed), &catalog, &catalog), agreed);
    // they differ and nothing says which one moved: no baseline for that category, the others agree
    let file = EmbeddedSnapshot { rating: 4, ..catalog.clone() }.canonical();
    let differing = EmbeddedStamp::observed(None, &catalog, &file);
    assert_eq!(differing.category(RATING, prints[RATING]), EmbeddedCategoryState::Unknown);
    assert_eq!(differing.category(TITLE, prints[TITLE]), EmbeddedCategoryState::Same);
    assert_eq!(differing.state(&prints, EMBEDDED_ALL), EmbeddedState::Unknown);
    assert_eq!(differing.state(&prints, EMBEDDED_ALL & !(1u16 << RATING)), EmbeddedState::InSync);
    assert_eq!(EmbeddedStamp::observed(Some(&differing), &catalog, &file), differing);
    // a provisional baseline, an edit in the catalog, then the file is seen to be as the catalog was: the catalog moved
    let provisional = EmbeddedStamp::provisional(&prints);
    let edited = EmbeddedSnapshot { rating: 3, ..catalog.clone() }.canonical();
    let verified = EmbeddedStamp::observed(Some(&provisional), &edited, &catalog);
    assert_eq!(verified.category(RATING, edited.prints()[RATING]), EmbeddedCategoryState::CatalogNewer);
    assert_eq!(verified.state(&edited.prints(), EMBEDDED_ALL), EmbeddedState::CatalogNewer);
    assert_eq!(EmbeddedStamp::observed(Some(&verified), &edited, &catalog), verified, "a second look changes nothing");
    // the file is neither as the catalog is nor as it was: still nothing to go by
    let unverified = EmbeddedStamp::observed(Some(&provisional), &edited, &file);
    assert_eq!(unverified.category(RATING, edited.prints()[RATING]), EmbeddedCategoryState::Unknown);
    assert_eq!(unverified.state(&edited.prints(), EMBEDDED_ALL), EmbeddedState::Unknown);
    // with a baseline, a file that moved is recorded as seen and the baseline stays; moving back clears it
    let moved = EmbeddedStamp::observed(Some(&agreed), &catalog, &file);
    assert_eq!((&moved.catalog, &moved.file), (&agreed.catalog, &agreed.file));
    assert!(!moved.seen.is_empty());
    assert_eq!(moved.state(&prints, EMBEDDED_ALL), EmbeddedState::FileNewer);
    assert_eq!(EmbeddedStamp::observed(Some(&moved), &catalog, &catalog), agreed);
    // a baseline of both sides, which spell one value each their own way, stays when the file comes to state what the
    // catalog did: only the catalog's half of one is made real by that
    let label = |name: &str| EmbeddedSnapshot { label: name.into(), ..catalog.clone() };
    let both = EmbeddedStamp { catalog: label("urgent").prints().to_vec(), file: label("red").prints().to_vec(), ..Default::default() };
    let after = EmbeddedStamp::observed(Some(&both), &label("later"), &label("urgent"));
    assert_eq!((&after.catalog, &after.file), (&both.catalog, &both.file));
    assert_eq!(after.category(LABEL, label("later").prints()[LABEL]), EmbeddedCategoryState::Conflict);
    // a read clears the problem of the one before and keeps a standing refusal
    let failed = EmbeddedStamp { refused: 9, ..EmbeddedStamp::failed(Some(&agreed), EmbeddedProblem::Unreadable) };
    let again = EmbeddedStamp::observed(Some(&failed), &catalog, &catalog);
    assert_eq!((again.problem, again.refused), (None, 9));
}

/// A record brought along to another file keeps the catalog's half, and of the file's only what the new file says too.
#[test]
fn a_repointed_record_keeps_of_the_file_only_what_the_new_one_says_too() {
    let mut cat = Catalog::new();
    let id = add_photo(&mut cat, "a.jpg");
    let (catalog, prints) = side(&cat, id);
    let with = |rating: u8, title: &str| EmbeddedSnapshot { rating, title: title.into(), ..catalog.clone() }.canonical();
    let (agreed, edited) = (with(2, "Before"), with(2, "After"));
    let old = EmbeddedStamp { problem: Some(EmbeddedProblem::ReadOnly), refused: 9, ..EmbeddedStamp::observed(None, &agreed, &agreed) };
    // the same values: everything stays, the refusal included, and what waits goes on waiting
    let same = old.repointed(&edited, Some(&agreed), None);
    assert_eq!((&same.catalog, &same.file, same.problem, same.refused), (&old.catalog, &old.file, Some(EmbeddedProblem::ReadOnly), 9));
    assert_eq!(same.category(TITLE, edited.prints()[TITLE]), EmbeddedCategoryState::CatalogNewer);
    // one value differs: that category has nothing of the file, and the problem and the refusal were of the old file
    let other = old.repointed(&edited, Some(&with(4, "Before")), None);
    assert_eq!((other.file[RATING], other.catalog[RATING]), (0, old.catalog[RATING]));
    assert_eq!((other.file[TITLE], other.problem, other.refused), (old.file[TITLE], None, 0));
    assert_eq!(other.category(RATING, edited.prints()[RATING]), EmbeddedCategoryState::Unknown);
    // a file that says what the catalog does now is agreed with
    let written = old.repointed(&edited, Some(&edited), None);
    assert_eq!(written.category(TITLE, edited.prints()[TITLE]), EmbeddedCategoryState::Same);
    // what the old file said at its last read stays newer in a file that says it too
    let moved = EmbeddedStamp::observed(Some(&old), &agreed, &with(5, "Before"));
    let copy = moved.repointed(&agreed, Some(&with(5, "Before")), None);
    assert_eq!(copy.category(RATING, agreed.prints()[RATING]), EmbeddedCategoryState::FileNewer);
    // a file that could not be read leaves the catalog's half alone
    let unread = old.repointed(&edited, None, None);
    assert_eq!((&unread.catalog, unread.file.len(), unread.seen.len(), unread.problem, unread.refused), (&old.catalog, 0, 0, None, 0));
    assert!(unread.pending(&edited.prints(), EMBEDDED_ALL));
    // a record of the catalog's half alone, refused for another file, waits again
    let provisional = EmbeddedStamp { refused: 9, ..EmbeddedStamp::failed(Some(&EmbeddedStamp::provisional(&prints)), EmbeddedProblem::Held) };
    assert_eq!(provisional.repointed(&catalog, None, None), EmbeddedStamp::provisional(&prints));
    // a file that is gone says so of the old place only
    let gone = EmbeddedStamp::failed(Some(&old), EmbeddedProblem::Missing);
    assert_eq!(gone.repointed(&agreed, Some(&agreed), None).problem, None);
    // records too short or empty are no reason to fail
    for odd in [EmbeddedStamp::default(), EmbeddedStamp { file: vec![1], seen: vec![0; 40], ..Default::default() }] {
        let after = odd.repointed(&catalog, Some(&agreed), None);
        assert!(after.file.len() <= EMBEDDED_CATEGORIES.len(), "{after:?}");
    }
}

/// A detached record has nothing to compare with, holds nothing waiting, and stays so through all that is recorded on it
/// until the app has written the file or taken values from it.
#[test]
fn a_detached_record_holds_nothing_waiting_until_it_is_attached() {
    let mut cat = Catalog::new();
    let id = add_photo(&mut cat, "a.jpg");
    let (catalog, prints) = side(&cat, id);
    let edited = EmbeddedSnapshot { rating: 3, ..catalog.clone() }.canonical();
    let detached = EmbeddedStamp::detached();
    assert!(detached.is_detached() && detached.catalog.is_empty() && detached.file.is_empty());
    assert!(!EmbeddedStamp::default().is_detached());
    // (with a baseline it would be pending: the mark alone holds it back)
    let mut marked = EmbeddedStamp::provisional(&prints);
    assert!(marked.pending(&edited.prints(), EMBEDDED_ALL));
    marked.refused = EmbeddedStamp::detached().refused;
    assert!(!marked.pending(&edited.prints(), EMBEDDED_ALL));
    for fold in [0, 9] {
        marked.set_refused(fold);
        assert!(marked.is_detached(), "{fold}");
    }
    assert!(EmbeddedStamp::observed(Some(&marked), &edited, &catalog).is_detached());
    assert!(EmbeddedStamp::failed(Some(&marked), EmbeddedProblem::Missing).is_detached());
    assert!(marked.repointed(&edited, Some(&catalog), None).is_detached());
    assert!(marked.repointed(&edited, None, None).is_detached());
    marked.attach();
    assert_eq!(marked.refused, 0);
    assert!(marked.pending(&edited.prints(), EMBEDDED_ALL));
    // neither touches a refusal of a record that is not detached
    marked.set_refused(9);
    marked.attach();
    assert_eq!(marked.refused, 9);
}

/// A file agrees with a record's half of the file where it says, in every category that has one, what the file said at
/// the baseline or at the last read.
#[test]
fn a_file_agrees_with_a_record_by_its_baseline_or_its_last_read() {
    let mut record = baseline(5, 7);
    let mut file = [7; 10];
    assert!(record.file_says(&file));
    file[TITLE] = 8;
    assert!(!record.file_says(&file));
    record.seen = vec![7; 10];
    record.seen[TITLE] = 8;
    assert!(record.file_says(&file), "as last read");
    // a category with no half of the file's says nothing against it; one the file gives no print of does
    record.file[TITLE] = 0;
    file[TITLE] = 9;
    assert!(record.file_says(&file));
    file[RATING] = 0;
    record.seen.clear();
    assert!(!record.file_says(&file));
    assert!(EmbeddedStamp::default().file_says(&[0; 10]));
}

/// A photo's file has one other form once the app has written into it: the content before, or the content written.
#[test]
fn a_written_file_has_another_form_either_way() {
    let mut cat = Catalog::new();
    let id = add_photo(&mut cat, "a.jpg");
    let mut p = (**cat.photo(id).unwrap()).clone();
    p.rewritten = Some(Box::new(Rewritten { from: "first".into(), to: "written".into() }));
    for (hash, other) in [
        (None, None),
        (Some("written"), Some("first")),
        (Some("first"), Some("written")),
        (Some("first:dup7"), Some("written:dup7")),
        (Some("another"), None),
    ] {
        p.content_hash = hash.map(str::to_string);
        assert_eq!(p.other_content_hash().as_deref(), other, "{hash:?}");
        assert_eq!(p.content_hashes().collect::<Vec<_>>(), hash.into_iter().chain(other).collect::<Vec<_>>(), "{hash:?}");
    }
    p.content_hash = Some("written".into());
    p.rewritten = Some(Box::new(Rewritten { from: String::new(), to: "written".into() }));
    assert_eq!(p.other_content_hash(), None);
}

#[test]
fn pending_is_derived_and_leaves_when_undone_or_refused() {
    let mut cat = Catalog::new();
    let id = add_photo(&mut cat, "a.jpg");
    let pending = |cat: &Catalog, mask: u16| cat.embedded_pending(cat.photo(id).unwrap(), mask);
    let state = |cat: &Catalog| cat.embedded_state(cat.photo(id).unwrap(), EMBEDDED_ALL);
    // no stamp: nothing is known, nothing is pending
    assert_eq!((state(&cat), pending(&cat, EMBEDDED_ALL)), (EmbeddedState::Unknown, false));
    let (snap, _) = side(&cat, id);
    let agreed = EmbeddedStamp::observed(None, &snap, &snap);
    cat.apply(Op::SetEmbeddedStamp { id, stamp: Some(agreed.clone()) }).unwrap();
    assert_eq!((state(&cat), pending(&cat, EMBEDDED_ALL)), (EmbeddedState::InSync, false));
    // an edit makes it pending with no bookkeeping of its own, and undoing the edit takes it back out
    let undo = cat.apply(Op::SetRating { id, rating: 4 }).unwrap();
    assert_eq!((state(&cat), pending(&cat, EMBEDDED_ALL)), (EmbeddedState::CatalogNewer, true));
    assert!(!pending(&cat, EMBEDDED_ALL & !(1u16 << RATING)), "the rating is not one of the enabled categories");
    let redo = cat.apply(undo).unwrap();
    assert_eq!((state(&cat), pending(&cat, EMBEDDED_ALL)), (EmbeddedState::InSync, false));
    cat.apply(redo).unwrap();
    assert!(pending(&cat, EMBEDDED_ALL));
    // a write that was refused for a standing reason is not tried again for the same catalog state
    let (_, now) = side(&cat, id);
    let refused = EmbeddedStamp { refused: embedded_fold(&now, EMBEDDED_ALL), ..agreed.clone() };
    cat.apply(Op::SetEmbeddedStamp { id, stamp: Some(refused) }).unwrap();
    assert!(!pending(&cat, EMBEDDED_ALL));
    assert_eq!(state(&cat), EmbeddedState::CatalogNewer, "it is still out of date");
    // ... until the catalog changes again
    cat.apply(Op::SetFlag { id, flag: Flag::Pick }).unwrap();
    assert!(pending(&cat, EMBEDDED_ALL));
    // a provisional baseline counts: the edit made since is pending though the file was never read
    cat.apply(Op::SetEmbeddedStamp { id, stamp: Some(EmbeddedStamp::provisional(&snap.prints())) }).unwrap();
    assert_eq!((state(&cat), pending(&cat, EMBEDDED_ALL)), (EmbeddedState::Unknown, true));
    // the file moved as well: a conflict is never pending
    let file = EmbeddedSnapshot { title: "from the file".into(), ..snap.clone() }.canonical();
    let (catalog_now, _) = side(&cat, id);
    cat.apply(Op::SetEmbeddedStamp { id, stamp: Some(EmbeddedStamp::observed(Some(&agreed), &catalog_now, &file)) }).unwrap();
    assert_eq!((state(&cat), pending(&cat, EMBEDDED_ALL)), (EmbeddedState::Conflict, false));
    // ... nor while its file can't be looked at: a drive going offline does not put the conflict in the queue
    let conflicting = cat.photo(id).unwrap().embedded.clone().unwrap();
    for (problem, shown) in [
        (EmbeddedProblem::Missing, EmbeddedState::Missing),
        (EmbeddedProblem::Unreadable, EmbeddedState::Unreadable),
        (EmbeddedProblem::ExtendedXmp, EmbeddedState::Unsupported),
        (EmbeddedProblem::ReadOnly, EmbeddedState::Conflict),
    ] {
        cat.apply(Op::SetEmbeddedStamp { id, stamp: Some(EmbeddedStamp::failed(Some(&conflicting), problem)) }).unwrap();
        assert_eq!((state(&cat), pending(&cat, EMBEDDED_ALL)), (shown, false), "{problem:?}");
    }
    // a change that is not in conflict stays pending through the same problem: it is written when the file is back
    cat.apply(Op::SetEmbeddedStamp { id, stamp: Some(EmbeddedStamp::failed(Some(&agreed), EmbeddedProblem::Missing)) }).unwrap();
    assert_eq!((state(&cat), pending(&cat, EMBEDDED_ALL)), (EmbeddedState::Missing, true));
    // the fold is one number per catalog state and set of categories, never the "none" value
    assert_ne!(embedded_fold(&now, EMBEDDED_ALL), embedded_fold(&snap.prints(), EMBEDDED_ALL));
    assert_ne!(embedded_fold(&now, EMBEDDED_ALL), embedded_fold(&now, 1));
    assert!(embedded_fold(&now, 0) != 0 && embedded_fold(&[0; 10], u16::MAX) != 0);
}

#[test]
fn prints_ignore_what_is_not_metadata() {
    let mut cat = Catalog::new();
    let id = add_photo(&mut cat, "a.jpg");
    let mut meta = cat.photo(id).unwrap().meta.clone();
    meta.title = "Harbour".into();
    meta.caption = "First line\r\nsecond line".into();
    meta.creator = "A. Person".into();
    meta.copyright = "© A. Person".into();
    meta.keywords = vec!["Birds".into(), "travel|Asia".into()];
    meta.regions = vec![region(lcc_meta::RegionKind::Face, Some("Anna")), region(lcc_meta::RegionKind::Pet, Some("Rex"))];
    meta.gps = Some((48.85837, 2.294481));
    cat.apply(Op::SetMeta { id, meta: Box::new(meta.clone()) }).unwrap();
    cat.apply(Op::SetLabel { id, label: Some(ColorLabel::Red) }).unwrap();
    cat.apply(Op::SetRating { id, rating: 3 }).unwrap();
    let (snap, before) = side(&cat, id);
    assert!((0..EMBEDDED_CATEGORIES.len()).all(|c| c == PICK || !snap.is_empty(c)), "every category but the flag is stated: {snap:?}");
    assert!(before.iter().all(|p| *p != 0), "a print is never the \"none\" value: {before:?}");
    assert!(EmbeddedSnapshot::default().prints().iter().all(|p| *p != 0));

    // the same metadata said another way: keyword order and case, line ends, an unnamed detection, the order of regions
    let mut respelled = meta.clone();
    respelled.keywords = vec!["TRAVEL | asia".into(), "birds".into(), "Birds".into()];
    respelled.caption = "  First line\nsecond line ".into();
    respelled.regions.reverse();
    respelled.regions.push(region(lcc_meta::RegionKind::Face, None));
    respelled.regions.push(region(lcc_meta::RegionKind::Face, Some("   ")));
    cat.apply(Op::SetMeta { id, meta: Box::new(respelled) }).unwrap();
    assert_eq!(side(&cat, id).1, before);
    assert_eq!(people_of(&cat.photo(id).unwrap().meta.regions), ["face\u{1f}Anna", "pet\u{1f}Rex"]);

    // what is not one of the categories: develop settings, the remembered removed position, other fields of the photo
    let mut p = (**cat.photo(id).unwrap()).clone();
    let mut develop = lcc_develop::DevelopSettings::default();
    develop.light.exposure = 1.5;
    p.develop = Arc::new(develop);
    p.meta.gps_removed = Some((1.0, 2.0));
    p.meta.headline = "not synced".into();
    p.file_size = 99;
    assert_eq!(EmbeddedSnapshot::of(&p, Some("Red")).prints(), before);

    // each category's value is its own print
    let moved = |change: &dyn Fn(&mut Photo)| -> Vec<usize> {
        let mut q = p.clone();
        change(&mut q);
        let now = EmbeddedSnapshot::of(&q, Some("Red")).prints();
        (0..now.len()).filter(|c| now[*c] != before[*c]).collect()
    };
    assert_eq!(moved(&|q| q.rating = 4), [RATING]);
    assert_eq!(moved(&|q| q.flag = Flag::Reject), [PICK]);
    assert_eq!(moved(&|q| q.meta.caption.push('!')), [CAPTION]);
    assert_eq!(moved(&|q| q.meta.keywords.push("new".into())), [KEYWORDS]);
    assert_eq!(moved(&|q| q.meta.regions.push(region(lcc_meta::RegionKind::Face, Some("Ben")))), [PEOPLE]);
    assert_eq!(moved(&|q| q.meta.regions.retain(|r| r.name.as_deref() != Some("Rex"))), [PEOPLE]);
    assert_eq!(moved(&|q| q.meta.copyright_status = crate::CopyrightStatus::Copyrighted), [COPYRIGHT]);
    assert_eq!(moved(&|q| q.meta.gps = None), [GPS]);

    // the label is compared by the name the label set gives it, so renaming the set is a change of every photo with it
    cat.apply(Op::SetLabelName { label: ColorLabel::Red, name: Some("Print".into()) }).unwrap();
    let renamed = side(&cat, id).1;
    assert_eq!((0..renamed.len()).filter(|c| renamed[*c] != before[*c]).collect::<Vec<_>>(), [LABEL]);

    // hostile values: a position that is not a number is no position, a rating past five is five
    let hostile = EmbeddedSnapshot { gps: Some((f64::NAN, f64::INFINITY)), rating: 200, ..Default::default() };
    assert_eq!(hostile.prints()[GPS], EmbeddedSnapshot::default().prints()[GPS]);
    assert!(hostile.is_empty(GPS) && hostile.same(&EmbeddedSnapshot::default(), GPS));
    let canonical = hostile.canonical();
    assert_eq!((canonical.gps, canonical.rating), (None, 5));
    p.meta.gps = Some((f64::NEG_INFINITY, 1.0));
    assert_eq!(EmbeddedSnapshot::of(&p, None).gps, None);
}

#[test]
fn positions_within_rounding_are_the_same() {
    let at = |lat: f64, lon: f64| EmbeddedSnapshot { gps: Some((lat, lon)), ..Default::default() };
    let (catalog, file) = (at(48.8583704, 2.2944813), at(48.85837, 2.294481));
    assert!(catalog.same(&file, GPS) && file.same(&catalog, GPS));
    assert!(!catalog.same(&at(48.8584, 2.294481), GPS), "thirty millionths of a degree is another place");
    assert!(!catalog.same(&at(48.8583704, 2.2945), GPS));
    // two millionths of a degree apart is still the same place, on either axis (from zero the difference is exact)
    for (d, same) in [(1.9e-6, true), (2.0e-6, true), (2.1e-6, false)] {
        assert_eq!(at(0.0, 10.0).same(&at(d, 10.0), GPS), same, "latitude {d}");
        assert_eq!(at(10.0, 0.0).same(&at(10.0, d), GPS), same, "longitude {d}");
    }
    assert!(!catalog.same(&EmbeddedSnapshot::default(), GPS) && !EmbeddedSnapshot::default().same(&file, GPS));
    assert!(EmbeddedSnapshot::default().same(&EmbeddedSnapshot::default(), GPS));
    // a read of the two records them as agreeing, each under its own print
    let stamp = EmbeddedStamp::observed(None, &catalog, &file);
    assert_ne!(catalog.prints()[GPS], file.prints()[GPS]);
    assert_eq!(stamp.category(GPS, catalog.prints()[GPS]), EmbeddedCategoryState::Same);
    assert_eq!(stamp.state(&catalog.prints(), EMBEDDED_ALL), EmbeddedState::InSync);
    // a category that does not exist is no difference, and states nothing
    assert!(catalog.same(&file, 99) && catalog.is_empty(99));
}

#[test]
fn hostile_stamps_do_not_panic() {
    let now: EmbeddedPrints = [3; 10];
    let (catalog, file) = (EmbeddedSnapshot::default(), EmbeddedSnapshot { rating: 2, ..Default::default() });
    for n in [0usize, 3, 40] {
        let stamp = EmbeddedStamp { catalog: vec![3; n], file: vec![u64::MAX; n], seen: vec![1; n], problem: None, refused: u64::MAX };
        for c in [0, 2, 3, 9, 10, 39, 40, usize::MAX] {
            let _ = stamp.category(c, 3);
        }
        for mask in [0, 1, EMBEDDED_ALL, u16::MAX] {
            let _ = (stamp.state(&now, mask), stamp.dirty(&now, mask), stamp.pending(&now, mask), embedded_fold(&now, mask));
        }
        let read = EmbeddedStamp::observed(Some(&stamp), &catalog, &file);
        assert_eq!((read.catalog.len(), read.file.len()), (10, 10), "a read leaves a stamp of the categories there are");
        assert_eq!(EmbeddedStamp::observed(Some(&read), &catalog, &file), read);
        assert_eq!(EmbeddedStamp::failed(Some(&stamp), EmbeddedProblem::Held).catalog.len(), n);
    }
    // a short stamp: the categories past its end have no baseline
    let short = EmbeddedStamp { catalog: vec![3; 3], file: vec![3; 3], ..Default::default() };
    assert_eq!(short.category(2, 3), EmbeddedCategoryState::Same);
    assert_eq!(short.category(3, 3), EmbeddedCategoryState::Unknown);
    assert_eq!(short.state(&now, 0b111), EmbeddedState::InSync);
    assert_eq!(short.state(&now, EMBEDDED_ALL), EmbeddedState::Unknown);
    assert!(!short.dirty(&now, EMBEDDED_ALL) && short.dirty(&[4; 10], EMBEDDED_ALL));
    // a stored stamp with fields missing, lists of any length and a field this build does not know
    let stored: EmbeddedStamp = serde_json::from_str(r#"{"catalog":[1],"seen":[18446744073709551615,0,0,0,0,0,0,0,0,0,0,7],"later":true}"#).unwrap();
    assert_eq!((stored.catalog.len(), stored.file.len(), stored.seen.len(), stored.problem, stored.refused), (1, 0, 12, None, 0));
    assert_eq!(stored.state(&now, u16::MAX), EmbeddedState::Unknown);
    assert!(serde_json::from_str::<EmbeddedStamp>(r#"{"catalog":[-1]}"#).is_err());
    assert!(serde_json::from_str::<EmbeddedStamp>(r#"{"catalog":"x"}"#).is_err());
}

/// What a file was before the app wrote into it counts only while the catalog describes the file that was written.
#[test]
fn what_a_file_was_counts_for_the_file_that_was_written() {
    let mut cat = Catalog::new();
    let id = add_photo(&mut cat, "a.jpg");
    let pair = Rewritten { from: "first".into(), to: "written".into() };
    let op = Op::SetRewritten { id, rewritten: Some(Box::new(pair)) };
    let undo = cat.apply(op.clone()).unwrap();
    assert_eq!(undo, Op::SetRewritten { id, rewritten: None });
    let json = serde_json::to_string(&op).unwrap();
    assert_eq!(serde_json::from_str::<Op>(&json).unwrap(), op, "{json}");
    let mut p = (**cat.photo(id).unwrap()).clone();
    for (hash, names, earlier) in [
        (None, None, None),
        (Some("written"), Some("first"), Some("first")),
        (Some("written:dup7"), Some("first:dup7"), Some("first:dup7")),
        (Some("another"), Some("another"), None),
        (Some("first"), Some("first"), None),
        (Some(""), Some(""), None),
        (Some(":dup7"), Some(":dup7"), None),
    ] {
        p.content_hash = hash.map(str::to_string);
        assert_eq!((p.first_content_hash().as_deref(), p.earlier_content_hash().as_deref()), (names, earlier), "{hash:?}");
    }
    // a damaged pair names nothing
    p.content_hash = Some("written".into());
    p.rewritten = Some(Box::new(Rewritten { from: String::new(), to: "written".into() }));
    assert_eq!(p.first_content_hash().as_deref(), Some("written"));
    cat.apply(undo).unwrap();
    assert!(cat.photo(id).unwrap().rewritten.is_none());
    assert!(cat.apply(Op::SetRewritten { id: PhotoId(9999), rewritten: None }).is_err());
}

#[test]
fn stamp_op_round_trips_and_inverts() {
    let mut cat = Catalog::new();
    let id = add_photo(&mut cat, "a.jpg");
    assert!(!cat.to_snapshot().contains("\"embedded\""), "unset, it is not written");
    let stamp = EmbeddedStamp { catalog: vec![1, 2], file: vec![1, 3], seen: vec![0, 4], problem: Some(EmbeddedProblem::ReadOnly), refused: 7 };
    assert_eq!(serde_json::to_string(&stamp).unwrap(), r#"{"catalog":[1,2],"file":[1,3],"seen":[0,4],"problem":"readOnly","refused":7}"#);
    assert_eq!(serde_json::to_string(&EmbeddedStamp::default()).unwrap(), "{}");
    // applying it hands back the stamp it replaced, as every op does
    let op = Op::SetEmbeddedStamp { id, stamp: Some(stamp.clone()) };
    let undo = cat.apply(op.clone()).unwrap();
    assert_eq!(undo, Op::SetEmbeddedStamp { id, stamp: None });
    assert_eq!(cat.photo(id).unwrap().embedded.as_ref(), Some(&stamp));
    // the log record and the snapshot carry it
    let line = encode_record(1, &op);
    assert!(line.contains("\"op\":\"setEmbeddedStamp\""), "{line}");
    assert_eq!(decode_record(&line), Some((1, op.clone())));
    let snap = cat.to_snapshot();
    assert_eq!(Catalog::from_snapshot(&snap).unwrap().photo(id).unwrap().embedded.as_ref(), Some(&stamp));
    let redo = cat.apply(undo).unwrap();
    assert_eq!(cat.photo(id).unwrap().embedded, None);
    assert_eq!(redo, op);
    // a photo that isn't there is an error and changes nothing
    let before = cat.to_snapshot();
    assert!(cat.apply(Op::SetEmbeddedStamp { id: PhotoId(9999), stamp: Some(stamp) }).is_err());
    assert_eq!(cat.to_snapshot(), before);

    // a library saved by the previous format has no such field: it opens with no baseline, and is upgraded
    let m = MemStore::new();
    m.set(SNAPSHOT, format!("{{\"format\":\"lcc-catalog\",\"version\":29,\"seq\":2,\"catalog\":{before}}}\n").into_bytes());
    let (_, loaded, r) = Journal::open(Box::new(m.clone())).unwrap();
    assert_eq!(loaded.photo(id).unwrap().embedded, None);
    assert_eq!(r.upgraded_from, Some(29));
}

#[test]
fn unsupported_reasons() {
    let mut cat = Catalog::new();
    let id = add_photo(&mut cat, "a.jpg");
    let p = (**cat.photo(id).unwrap()).clone();
    assert_eq!(p.embedded_unsupported(), None);
    let cases = [
        (Photo { copy_of: Some(PhotoId(1)), ..p.clone() }, "virtualCopy"),
        (Photo { local: true, ..p.clone() }, "browsed"),
        (Photo { format: "PNG".into(), ..p.clone() }, "format"),
        (Photo { format: "jpeg".into(), ..p.clone() }, "format"),
        (Photo { source: Source::Demo { scene: 0 }, ..p.clone() }, "notAFile"),
        (Photo { deleted: true, ..p.clone() }, "deleted"),
        // a JPEG that stands in for an original kept elsewhere (a linked photo's preview from its server)
        (Photo { preview_only: Some("the original stays on the server".into()), ..p.clone() }, "previewOnly"),
        // a raw shown from its embedded preview is its own original, and is refused as any raw is
        (Photo { preview_only: Some("no decoder for this raw".into()), format: "NEF".into(), ..p.clone() }, "format"),
    ];
    for (mut q, why) in cases {
        assert_eq!(q.embedded_unsupported(), Some(why));
        // whatever its stamp says: a baseline the catalog has moved away from
        q.embedded = Some(baseline(1, 1));
        assert_eq!(cat.embedded_state(&q, EMBEDDED_ALL), EmbeddedState::Unsupported, "{why}");
        assert!(!cat.embedded_pending(&q, EMBEDDED_ALL), "{why}");
    }
    // the same stamp on a JPEG original of the catalog is a pending change
    let q = Photo { embedded: Some(baseline(1, 1)), ..p };
    assert_eq!(cat.embedded_state(&q, EMBEDDED_ALL), EmbeddedState::CatalogNewer);
    assert!(cat.embedded_pending(&q, EMBEDDED_ALL));
}

/// A baseline describes the files of the catalog that recorded it: a photo exported to a catalog of its own, or
/// imported from another one, starts without, so nothing waits to be written into the file on its account.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_baseline_does_not_go_to_another_catalog() {
    use crate::transfer::{ConflictRule, ExportOptions, plan_import, subset};
    let mut cat = Catalog::new();
    let id = add_photo(&mut cat, "a.jpg");
    cat.apply(Op::SetEmbeddedStamp { id, stamp: Some(baseline(1, 2)) }).unwrap();
    assert!(cat.embedded_pending(cat.photo(id).unwrap(), EMBEDDED_ALL));

    let exported = subset(&cat, &ExportOptions { photos: vec![id], ..Default::default() });
    let p = exported.photo(id).unwrap();
    assert_eq!(p.embedded, None);
    assert!(!exported.embedded_pending(p, EMBEDDED_ALL));

    let mut here = Catalog::new();
    let plan = plan_import(&here, &cat);
    assert_eq!(plan.new_photos, vec![id]);
    let op = plan.ops(&mut here, &cat, ConflictRule::Keep);
    here.apply(op).unwrap();
    let p = here.photos().next().unwrap();
    assert_eq!((p.file_name.as_str(), &p.embedded), ("a.jpg", &None));
    assert!(!here.embedded_pending(p, EMBEDDED_ALL));
    assert!(cat.photo(id).unwrap().embedded.is_some(), "the source keeps its own");
}

// ---- the stored form: prints and category order are in every user's catalog (release 26.53.0) ----
//
// A stamp holds these numbers, and later builds compare against them. A failure here means every stamped photo would
// read as changed, and with write-on-quit would wait to be written: don't update the numbers, keep the old rule, or
// give the stamp a version and a way over from these.

/// A photo whose values go through each step of the canonical form.
fn pinned_photo() -> Photo {
    let mut p = Photo::new(PhotoId(1), Source::File { path: "pinned.jpg".into() }, "pinned.jpg", "JPEG", 100, 100, "2026-12-06T00:00:00Z");
    p.rating = 7;
    p.flag = Flag::Pick;
    p.meta.title = "  Dunes\r\nat dawn  ".into();
    p.meta.caption = "First\rSecond".into();
    p.meta.keywords = vec!["Animals | Dog".into(), " Beach ".into(), "beach".into(), "ÉTÉ".into(), "".into()];
    p.meta.regions = vec![
        region(lcc_meta::RegionKind::Pet, Some("Rex")),
        region(lcc_meta::RegionKind::Face, Some(" Ada ")),
        region(lcc_meta::RegionKind::Face, None),
        region(lcc_meta::RegionKind::IgnoredFace, Some("Bob")),
        region(lcc_meta::RegionKind::Focus, Some("Eye")),
        region(lcc_meta::RegionKind::Other("Thing".into()), Some("Kite")),
    ];
    p.meta.creator = " Ada Example ".into();
    p.meta.copyright = "(c) Ada".into();
    p.meta.copyright_status = crate::CopyrightStatus::Copyrighted;
    p.meta.gps = Some((-33.856_8, 151.215_3));
    p
}

#[test]
fn the_category_order_is_the_stored_one() {
    assert_eq!(EMBEDDED_CATEGORIES, ["rating", "label", "pick", "title", "caption", "keywords", "people", "creator", "copyright", "gps"]);
    assert_eq!([RATING, LABEL, PICK, TITLE, CAPTION, KEYWORDS, PEOPLE, CREATOR, COPYRIGHT, GPS], [0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
    assert_eq!(EMBEDDED_ALL, 0x03ff);
}

#[test]
fn the_canonical_form_is_the_stored_one() {
    let snap = EmbeddedSnapshot::of(&pinned_photo(), Some("  Urgent "));
    assert_eq!(
        snap,
        EmbeddedSnapshot {
            rating: 5,
            pick: Flag::Pick,
            label: "urgent".into(),
            title: "Dunes\nat dawn".into(),
            caption: "First\nSecond".into(),
            keywords: vec!["animals|dog".into(), "beach".into(), "été".into()],
            people: ["Thing\u{1f}Kite", "face\u{1f}Ada", "pet\u{1f}Rex", "region\u{1f}Bob", "region\u{1f}Eye"].map(String::from).to_vec(),
            creator: "Ada Example".into(),
            copyright: "(c) Ada".into(),
            copyright_marked: Some(true),
            gps: Some((-33.856_8, 151.215_3)),
        }
    );
}

#[test]
fn the_prints_are_the_stored_ones() {
    let full = EmbeddedSnapshot::of(&pinned_photo(), Some("  Urgent ")).prints();
    let empty = EmbeddedSnapshot::default().prints();
    let other = EmbeddedSnapshot { pick: Flag::Reject, copyright_marked: Some(false), ..Default::default() }.canonical().prints();
    assert_eq!(
        full,
        [
            15653410698980016976,
            8637896813443803029,
            16905571924252054550,
            14879678786260533956,
            12905325796323607443,
            2387421966859427842,
            12607427229337543742,
            2428829988151997766,
            417744762058413378,
            5597426490827531350,
        ]
    );
    assert_eq!(
        empty,
        [
            15658197972608301545,
            589734089773848310,
            16906488916949793299,
            591634045867018468,
            586851170285246743,
            12638147618137026400,
            12638150916671911033,
            587834133680678152,
            2191388352356731343,
            597404282890734446,
        ]
    );
    assert_eq!((other[PICK], other[COPYRIGHT]), (16908459241787168961, 15240140190981688205));
    // what a refusal is kept by, for all categories and for the default choice of them
    assert_eq!((embedded_fold(&full, EMBEDDED_ALL), embedded_fold(&full, 0x01fb)), (1491180123756790876, 5016481009936145779));
}

/// A file that says "Red" where the label set calls red "Urgent" agrees with a catalog that says "urgent".
#[test]
fn a_colours_own_name_and_the_label_sets_name_for_it_agree() {
    let label = |name: &str| EmbeddedSnapshot { label: name.into(), ..Default::default() }.canonical();
    let state = |stamp: &EmbeddedStamp, now: &str| stamp.category(LABEL, label(now).prints()[LABEL]);
    let observed =
        |old: Option<&EmbeddedStamp>, catalog: &str, named: Option<&str>| EmbeddedStamp::observed_named(old, &label(catalog), &label("Red"), named);
    // no baseline yet: the two names are one value, and each side keeps its own spelling
    let agreed = observed(None, "urgent", Some("Urgent"));
    assert_eq!(state(&agreed, "urgent"), EmbeddedCategoryState::Same);
    assert_eq!(state(&agreed, "green"), EmbeddedCategoryState::CatalogNewer);
    assert_eq!(observed(Some(&agreed), "urgent", Some("Urgent")), agreed, "a second look changes nothing");
    // another colour in the catalog, or a text that stands for none: nothing to go by
    for (catalog, named) in [("green", Some("Urgent")), ("urgent", None), ("", Some("Urgent"))] {
        assert_eq!(state(&observed(None, catalog, named), catalog), EmbeddedCategoryState::Unknown, "{catalog:?} {named:?}");
    }
    // the catalog had that name at its provisional baseline and has moved since: the catalog's change
    let imported = EmbeddedStamp::provisional(&label("urgent").prints());
    let relabelled = observed(Some(&imported), "green", Some("Urgent"));
    assert_eq!(state(&relabelled, "green"), EmbeddedCategoryState::CatalogNewer);
    // it had another name then: nothing to go by
    let other = EmbeddedStamp::provisional(&label("green").prints());
    assert_eq!(state(&observed(Some(&other), "urgent", Some("Urgent")), "urgent"), EmbeddedCategoryState::Unknown);
    // a baseline of both halves is not moved by it
    let real = EmbeddedStamp { catalog: label("later").prints().to_vec(), file: label("red").prints().to_vec(), ..Default::default() };
    let kept = observed(Some(&real), "urgent", Some("Urgent"));
    assert_eq!((&kept.catalog, &kept.file), (&real.catalog, &real.file));
}
