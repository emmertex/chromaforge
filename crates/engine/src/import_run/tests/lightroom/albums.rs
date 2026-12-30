//! The collections and stacks of a Lightroom catalog: what the comparison with the import in one step can't show.

use std::collections::HashMap;

use lcc_catalog::imports::AlbumRow;
use lcc_catalog::{Album, AlbumId};

use super::*;

const SET: &str = "com.adobe.ag.library.group";
const PLAIN: &str = "com.adobe.ag.library.collection";
const SMART: &str = "com.adobe.ag.library.smart_collection";
const PRINT: &str = "com.adobe.ag.print";
/// Matches the collection "Trip".
const TESTS_TRIP: &str = "s = { { criteria = \"collection\", operation = \"==\", value = \"trip\" }, combine = \"union\" }";
const RATED: &str = "s = { { criteria = \"rating\", operation = \">=\", value = 3 }, combine = \"intersect\" }";

fn collection(data: &mut CatalogImport, id: i64, name: &str, kind: &str, parent: i64) {
    data.collections.push(row(json!({"id_local": id, "name": name, "creationId": kind, "parent": parent})));
}

fn members(data: &mut CatalogImport, id: i64, images: impl IntoIterator<Item = i64>) {
    let rows = images.into_iter().enumerate().map(|(n, i)| row(json!({"collection": id, "image": i, "positionInCollection": format!("{n:09}")})));
    data.members.extend(rows);
}

fn content(data: &mut CatalogImport, id: i64, content: &str) {
    let module = if content.contains("ngine") { "com.adobe.ag.print" } else { "ag.library.smart_collection" };
    data.collection_content.push(row(json!({"collection": id, "owningModule": module, "content": content})));
}

fn stack(data: &mut CatalogImport, id: i64, images: &[i64]) {
    let rows = images.iter().enumerate().map(|(n, i)| row(json!({"stack": id, "image": i, "position": n + 1, "collapsed": 1})));
    data.stacks.extend(rows);
}

fn album_rows(s: &Session, id: ImportId) -> Vec<AlbumRow> {
    s.catalog.import(id).unwrap().chunks.values().flat_map(|c| c.albums.iter().cloned()).collect()
}

/// The album of collection `id`, from the rows of the import.
fn album(s: &Session, import: ImportId, id: i64) -> &Album {
    let at = album_rows(s, import).into_iter().find(|r| r.source_id == id).and_then(|r| r.album).expect("a row with an album");
    s.catalog.album(at).expect("it is in the library")
}

/// The files of the photos of an album.
fn files(s: &Session, a: &Album) -> Vec<String> {
    a.photos.iter().map(|p| s.catalog.photo(*p).unwrap().file_name.clone()).collect()
}

/// The kinds and ids of the lines, those of images left out.
fn said(s: &Session, id: ImportId) -> Vec<(String, i64)> {
    let of = |l: &Value| (l["kind"].as_str().unwrap().to_string(), l["sourceId"].as_i64().unwrap());
    lines(s, id).iter().filter(|l| l["type"] == "exception" && !OF_IMAGES.contains(&l["kind"].as_str().unwrap())).map(of).collect()
}

fn one(kind: &str, id: i64) -> Vec<(String, i64)> {
    vec![(kind.to_string(), id)]
}

/// Images 1 to 4, a set (1) with the collection "Trip" (2) and the smart collection (3) that tests it.
fn small() -> CatalogImport {
    let mut data = masters(1..=4);
    collection(&mut data, 1, "Set", SET, 0);
    collection(&mut data, 2, "Trip", PLAIN, 1);
    collection(&mut data, 3, "Of trip", SMART, 1);
    members(&mut data, 2, [3, 1]);
    content(&mut data, 3, TESTS_TRIP);
    data
}

/// The records of these ids are ones the catalog refuses.
struct Refused {
    inner: LightroomStream,
    ids: Vec<i64>,
}

impl UnitSource for Refused {
    fn units(&mut self, ask: &Ask<'_>, ids: &mut Planner<'_>) -> Supply {
        let mut supply = self.inner.units(ask, ids);
        if let Supply::Ready(p) = &mut supply {
            for u in p.units.iter_mut().filter(|u| self.ids.contains(&u.source_id)) {
                if let Record::Album { ops, .. } = &mut u.record {
                    for op in ops {
                        if let Op::AddAlbum { album } = op {
                            album.parent = Some(AlbumId(u64::MAX));
                        }
                    }
                }
            }
        }
        supply
    }
}

fn import_refusing(s: &mut Session, data: &CatalogImport, ids: &[i64]) -> Ended {
    let options = RunOptions { on_rejected: OnRejected::Skip, skip_record: None };
    let mut run = s.begin_import(begin_source(false), options).unwrap();
    let mut source = Refused { inner: source(s, data), ids: ids.to_vec() };
    let ended = finish(s, &mut run, &mut source);
    assert_eq!(ended.end, End::Complete, "{ended:?}");
    ended
}

// ---- an album the catalog refuses

#[test]
fn what_is_in_a_set_that_is_refused_goes_to_the_top_level_and_that_is_said() {
    let (_dir, mut s) = on_disk("set-refused");
    let ended = import_refusing(&mut s, &small(), &[1]);
    assert_eq!(s.catalog.albums().count(), 2);
    assert_eq!((album(&s, ended.import, 2).parent, album(&s, ended.import, 3).parent), (None, None));
    assert!(album(&s, ended.import, 3).is_smart());
    let mut said = said(&s, ended.import);
    said.sort();
    assert_eq!(said, [one("applyRejected", 1), one("setNotCreated", 2), one("setNotCreated", 3)].concat());
    let rows = album_rows(&s, ended.import);
    let skipped: Vec<i64> = rows.iter().filter(|r| r.skipped).map(|r| r.source_id).collect();
    assert_eq!((rows.len(), skipped), (3, vec![1]), "each has one row");
}

#[test]
fn a_rule_that_tests_a_refused_collection_loses_it_and_that_is_said() {
    let (_dir, mut s) = on_disk("tested-refused");
    let mut data = small();
    // (another of that name is still tested)
    collection(&mut data, 4, "Trip", PLAIN, 0);
    let ended = import_refusing(&mut s, &data, &[2]);
    let mut said = said(&s, ended.import);
    said.sort();
    assert_eq!(said, [one("applyRejected", 2), one("smartRulesLost", 3)].concat());
    let tested = album(&s, ended.import, 3).smart.as_ref().unwrap().albums_tested();
    assert_eq!(tested, [album(&s, ended.import, 4).id]);
}

#[test]
fn an_import_that_stops_at_an_album_goes_on_with_it_and_makes_no_album_twice() {
    for stop_at in [1, 2, 3] {
        let (_dir, mut s) = on_disk("album-stop");
        let data = small();
        let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
        let mut refusing = Refused { inner: source(&s, &data), ids: vec![stop_at] };
        let ended = finish(&mut s, &mut run, &mut refusing);
        assert_eq!(ended.end, End::Failed(FailKind::RecordRejected), "{stop_at}");
        assert_eq!(ended.rejected.as_ref().map(|r| (r.phase, r.source_id)), Some((Phase::Albums, stop_at)));
        assert_eq!(s.catalog.albums().count() as i64, stop_at - 1, "those before it are made");
        let mut run = s.continue_import(ended.import, continue_source(false), RunOptions::default()).unwrap();
        let mut again = source(&s, &data);
        assert_eq!(finish(&mut s, &mut run, &mut again).end, End::Complete);
        let (_dir, mut t) = on_disk("album-no-stop");
        let whole = import(&mut t, &data, false);
        assert_eq!(canonical(&s.catalog), canonical(&t.catalog), "{stop_at}");
        assert_eq!(album_rows(&s, ended.import).len(), album_rows(&t, whole.import).len());
        assert_eq!(files(&s, album(&s, ended.import, 2)), ["0003.jpg", "0001.jpg"]);
    }
}

// ---- an album that was there

#[test]
fn an_album_gets_a_row_only_from_the_import_that_first_finds_it() {
    let (_dir, mut s) = on_disk("album-rows");
    let mut data = small();
    let first = import(&mut s, &data, false).import;
    assert!(album_rows(&s, first).iter().all(|r| r.added && !r.skipped));
    // (its album by the index of an import in one step, a second time by the row)
    let (_dir, mut t) = on_disk("album-rows-index");
    let mut index = ImportIndex::default();
    in_one_step(&mut t, &data, false, &mut index);
    let was: Vec<AlbumId> = t.catalog.albums().map(|a| a.id).collect();
    let bound = streamed(&mut t, &data, false, &index, 100).import;
    let rows = album_rows(&t, bound);
    assert_eq!(rows.iter().map(|r| (r.source_id, r.added)).collect::<Vec<_>>(), [(1, false), (2, false), (3, false)]);
    assert_eq!(t.catalog.albums().map(|a| a.id).collect::<Vec<_>>(), was);
    let again = streamed(&mut t, &data, false, &ImportIndex::default(), 100).import;
    assert_eq!((album_rows(&t, again).len(), t.catalog.albums().count()), (0, 3));
    // deleted: made again, with a row, and that row is the one that counts from then on
    let id = album(&s, first, 2).id;
    s.commit("Edit", Op::RemoveAlbum { id }).unwrap();
    members(&mut data, 2, [4]);
    let second = import(&mut s, &data, false).import;
    assert_eq!(album_rows(&s, second).iter().map(|r| (r.source_id, r.added)).collect::<Vec<_>>(), [(2, true)]);
    assert_ne!(album(&s, second, 2).id, id);
    let third = import(&mut s, &data, false).import;
    assert_eq!((album_rows(&s, third).len(), s.catalog.albums().count()), (0, 3));
}

#[test]
fn photos_go_after_those_of_an_album_that_was_there_and_the_user_s_order_stays() {
    let (_dir, mut s) = on_disk("album-order");
    let mut data = small();
    let first = import(&mut s, &data, false).import;
    let id = album(&s, first, 2).id;
    let mine = add(&mut s, "/me/mine.jpg");
    let photos = [vec![mine], s.catalog.album(id).unwrap().photos.iter().rev().copied().collect()].concat();
    s.commit("Edit", Op::SetAlbumPhotos { id, photos }).unwrap();
    s.commit("Edit", Op::RenameAlbum { id, name: "My trip".into() }).unwrap();
    members(&mut data, 2, [4, 1, 2]);
    import(&mut s, &data, true);
    let a = s.catalog.album(id).unwrap();
    // (the catalog lists 4 between the two others)
    let mut new = files(&s, a).split_off(3);
    new.sort();
    assert_eq!((a.name.as_str(), &files(&s, a)[..3]), ("My trip", &["mine.jpg", "0001.jpg", "0003.jpg"].map(String::from)[..]));
    assert_eq!(new, ["0002.jpg", "0004.jpg"]);
}

#[test]
fn an_album_that_is_a_folder_or_a_smart_album_by_now_gets_no_photos_and_that_is_said_when_there_are_any() {
    for folder in [true, false] {
        let (_dir, mut s) = on_disk("takes-none");
        let data = small();
        let first = import(&mut s, &data, false).import;
        let mut other = album(&s, first, 2).clone();
        let id = other.id;
        other.photos.clear();
        other.folder = folder;
        other.smart = (!folder).then(Default::default);
        s.commit("Edit", Op::Batch { ops: vec![Op::RemoveAlbum { id }, Op::AddAlbum { album: other.clone() }] }).unwrap();
        let again = import(&mut s, &data, false).import;
        assert_eq!(said(&s, again), one("albumTakesNoPhotos", 2), "{folder}");
        assert_eq!(s.catalog.album(id), Some(&other));
        let mut none = data.clone();
        none.members.clear();
        let again = import(&mut s, &none, false).import;
        assert_eq!(said(&s, again), [], "nothing was to be added");
    }
}

#[test]
fn an_import_in_one_step_says_too_when_an_album_can_t_be_given_photos() {
    for folder in [true, false] {
        let (_dir, mut s) = on_disk("takes-none-one-step");
        let data = small();
        let mut index = ImportIndex::default();
        assert!(!in_one_step(&mut s, &data, false, &mut index).iter().any(|w| w.contains("can't be given photos")));
        let id = s.catalog.albums().find(|a| a.name == "Trip").unwrap().id;
        let mut other = s.catalog.album(id).unwrap().clone();
        other.photos.clear();
        other.folder = folder;
        other.smart = (!folder).then(Default::default);
        s.commit("Edit", Op::Batch { ops: vec![Op::RemoveAlbum { id }, Op::AddAlbum { album: other }] }).unwrap();
        let warnings = in_one_step(&mut s, &data, false, &mut index);
        assert_eq!(warnings.iter().filter(|w| w.contains("can't be given photos")).count(), 1, "{folder}: {warnings:?}");
        let mut none = data.clone();
        none.members.clear();
        let warnings = in_one_step(&mut s, &none, false, &mut index);
        assert!(!warnings.iter().any(|w| w.contains("can't be given photos")), "nothing was to be added: {warnings:?}");
    }
}

#[test]
fn a_smart_collection_made_static_is_said_once_and_that_it_could_be_smart_by_now_every_time() {
    let (_dir, mut s) = on_disk("static");
    let mut data = masters(1..=2);
    collection(&mut data, 5, "Rated", SMART, 0);
    members(&mut data, 5, [2]);
    let first = import(&mut s, &data, false).import;
    assert_eq!(said(&s, first), one("smartMadeStatic", 5));
    assert_eq!(files(&s, album(&s, first, 5)), ["0002.jpg"], "it has the photos it had");
    let again = import(&mut s, &data, false).import;
    assert_eq!(said(&s, again), []);
    content(&mut data, 5, RATED);
    for _ in 0..2 {
        let again = import(&mut s, &data, false).import;
        assert_eq!(said(&s, again), one("smartMadeStatic", 5));
    }
    assert!(!album(&s, first, 5).is_smart());
}

#[test]
fn a_layout_is_not_added_to_an_album_that_was_there_and_one_that_cant_be_read_is_said_once() {
    let (_dir, mut s) = on_disk("layout");
    let mut data = masters(1..=2);
    collection(&mut data, 5, "Print", PRINT, 0);
    members(&mut data, 5, [2]);
    let first = import(&mut s, &data, false).import;
    assert_eq!(said(&s, first), one("layoutNotImported", 5));
    let again = import(&mut s, &data, false).import;
    assert_eq!(said(&s, again), []);
    content(&mut data, 5, PRINTS[0]);
    let again = import(&mut s, &data, false).import;
    assert_eq!(said(&s, again), one("layoutNotAdded", 5));
    assert_eq!(album(&s, first, 5).creation, None);
    // a new one has it, with the cell of an image that isn't in the catalog empty
    let (_dir, mut s) = on_disk("layout-new");
    let first = import(&mut s, &data, false).import;
    let creation = album(&s, first, 5).creation.clone().expect("a saved print");
    let doc = lcc_layout::Document::from_json(&creation.document).unwrap();
    assert!(doc.pages.is_empty(), "a saved print is its settings");
    let settings = lcc_print::PrintSettings::from_json(&doc.settings.unwrap().to_string()).unwrap();
    let lcc_print::LayoutStyle::CustomPackage { pages } = settings.layout else { panic!("a custom package") };
    let cells: Vec<_> = pages[0].cells.iter().filter_map(|c| c.as_photo()).map(|p| p.photo.clone()).collect();
    assert_eq!(cells, [Some(at_path(&s, "/lr/0001.jpg")[0].0.to_string()), None, None, None]);
    assert!(said(&s, first).iter().all(|l| l.0 == "layoutChanged") && !said(&s, first).is_empty());
    let again = import(&mut s, &data, false).import;
    assert_eq!(said(&s, again), [], "it has its layout");
}

#[test]
fn two_collections_never_share_an_album() {
    let (_dir, mut s) = on_disk("shared");
    let data = small();
    let mut index = ImportIndex::default();
    in_one_step(&mut s, &data, false, &mut index);
    let trip = s.catalog.albums().find(|a| a.name == "Trip").unwrap().id;
    // (a damaged index: the collection 4 has the album of 2)
    let mut data = data.clone();
    collection(&mut data, 4, "Other", PLAIN, 0);
    members(&mut data, 4, [2]);
    index.collections.insert(crate::lightroom_catalog::collection_key(SOURCE, 4), trip.0);
    let ended = streamed(&mut s, &data, false, &index, 100);
    assert_eq!((album(&s, ended.import, 2).id, album(&s, ended.import, 4).name.as_str()), (trip, "Other"));
    assert_eq!(files(&s, s.catalog.album(trip).unwrap()), ["0003.jpg", "0001.jpg"]);
}

#[test]
fn an_album_from_another_catalog_is_not_the_album_of_a_collection_with_its_id() {
    let (_dir, mut s) = on_disk("other-catalog");
    let first = import(&mut s, &small(), false).import;
    let mut other = small();
    other.source = "/lr/other.lrcat".into();
    let begin = crate::import_run::BeginSource { source: other.source.clone(), ..begin_source(false) };
    let mut run = s.begin_import(begin, RunOptions::default()).unwrap();
    let mut source = source(&s, &other);
    let ended = finish(&mut s, &mut run, &mut source);
    assert_eq!((ended.end, s.catalog.albums().count()), (End::Complete, 6));
    assert_ne!(album(&s, first, 2).id, album(&s, ended.import, 2).id);
}

/// What the import added to an album that was there is kept apart from what the album had.
#[test]
fn a_start_over_gives_back_the_library_as_it_was() {
    let steps = {
        let (_dir, mut s, data) = kinds("over-steps");
        let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
        let mut source = source_of_kinds(&s, &data);
        (1..).find(|_| matches!(run.step(&mut s, TurnHost::Frame, &mut source), Step::Ended(_))).unwrap()
    };
    let (_dir, mut s, data) = kinds("over");
    let was = dump(&s.catalog);
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
    let mut source = source_of_kinds(&s, &data);
    for _ in 1..steps {
        assert!(!matches!(run.step(&mut s, TurnHost::Frame, &mut source), Step::Ended(_)));
    }
    run.cancel();
    let id = finish(&mut s, &mut run, &mut source).import;
    assert_eq!((s.catalog.albums().count(), s.catalog.stacks().count()), (6, 2), "all of it is there");
    assert_ne!(dump(&s.catalog).albums, was.albums);
    start_over(&mut s, id, 3);
    assert_eq!(dump(&s.catalog), was);
}

// ---- what the user does between two turns

#[test]
fn an_album_deleted_after_it_was_made_is_not_made_again_by_that_import() {
    let (_dir, mut s) = on_disk("deleted-between");
    let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
    let mut source = source(&s, &small());
    while s.catalog.albums().count() < 3 {
        assert!(!matches!(run.step(&mut s, TurnHost::Frame, &mut source), Step::Ended(_)));
    }
    let trip = s.catalog.albums().find(|a| a.name == "Trip").unwrap().id;
    s.commit("Edit", Op::RemoveAlbum { id: trip }).unwrap();
    let ended = finish(&mut s, &mut run, &mut source);
    assert_eq!((ended.end, s.catalog.albums().count()), (End::Complete, 2));
    assert_eq!(said(&s, ended.import), []);
}

#[test]
fn an_album_deleted_between_the_plan_and_the_turn_ends_no_import() {
    let (_dir, mut s) = on_disk("plan-turn-album");
    let mut data = small();
    let first = import(&mut s, &data, false).import;
    let (set, trip) = (album(&s, first, 1).id, album(&s, first, 2).id);
    members(&mut data, 2, [4]);
    let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
    let then = move |cat: &mut Catalog| cat.apply(Op::RemoveAlbum { id: trip }).map(drop).unwrap();
    let mut source = Between { inner: source(&s, &data), then: Some(then) };
    let ended = finish(&mut s, &mut run, &mut source);
    assert_eq!(ended.end, End::Complete, "{ended:?}");
    assert!(s.catalog.album(set).is_some());
}

// ---- how much an ask holds

/// How many units each chunk of the albums had.
fn album_chunks(s: &mut Session, data: &CatalogImport, rows: usize) -> Vec<usize> {
    let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
    run.set_chunk_rows(rows);
    let mut source = source(s, data);
    let mut out = Vec::new();
    loop {
        match run.step(s, TurnHost::Frame, &mut source) {
            Step::Progress(Progress::Chunk { phase: Phase::Albums, units }) => out.push(units),
            Step::Ended(e) => {
                assert_eq!(e.end, End::Complete, "{e:?}");
                return out;
            }
            _ => {}
        }
    }
}

#[test]
fn an_ask_ends_before_its_albums_would_hold_more_than_a_hundred_thousand_photos() {
    // (images that aren't in the catalog are read as well)
    for (second, chunks) in [(39_999, vec![2, 2]), (40_000, vec![2, 2]), (40_001, vec![2, 1, 1])] {
        let (_dir, mut s) = on_disk("many-members");
        let mut data = masters(1..=1);
        for (id, n) in [(1, 60_000), (2, second)] {
            collection(&mut data, id, "Many", PLAIN, 0);
            members(&mut data, id, 1..=n);
        }
        assert_eq!(album_chunks(&mut s, &data, 100), chunks, "{second}");
        assert!(s.catalog.albums().all(|a| a.photos.len() == 1));
    }
    // one with more is an ask by itself
    let (_dir, mut s) = on_disk("too-many-members");
    let mut data = masters(1..=1);
    for (id, n) in [(1, 1), (2, 100_001), (3, 1)] {
        collection(&mut data, id, "Many", PLAIN, 0);
        members(&mut data, id, 1..=n);
    }
    assert_eq!(album_chunks(&mut s, &data, 100), [3, 1, 1, 1]);
}

#[test]
fn an_ask_looks_at_as_many_collections_as_a_chunk_takes() {
    for (n, chunks) in [(3, vec![3, 3]), (4, vec![4, 3, 1]), (2, vec![2, 2]), (6, vec![6, 3, 3])] {
        let (_dir, mut s) = on_disk("collections-ask");
        let mut data = masters(1..=1);
        for id in 1..=n {
            collection(&mut data, id, "A", PLAIN, 0);
            members(&mut data, id, [1]);
        }
        assert_eq!(album_chunks(&mut s, &data, 3), chunks, "{n}: all are made in one chunk, whatever its size");
    }
}

// ---- stacks

#[test]
fn a_stack_of_fewer_than_two_photos_is_not_made_and_that_is_said() {
    let (_dir, mut s) = on_disk("stacks");
    let mut data = masters(1..=5);
    stack(&mut data, 7, &[2, 1]);
    stack(&mut data, 8, &[3, 99]);
    stack(&mut data, 9, &[1, 4, 5]);
    let first = import(&mut s, &data, false).import;
    assert_eq!(said(&s, first), one("stackTooSmall", 8));
    let of = |s: &Session| -> Vec<Vec<String>> {
        s.catalog.stacks().map(|k| k.photos.iter().map(|p| s.catalog.photo(*p).unwrap().file_name.clone()).collect()).collect()
    };
    assert_eq!(of(&s), [vec!["0002.jpg", "0001.jpg"], vec!["0004.jpg", "0005.jpg"]], "a photo is in one stack, the first");
    // again: what is stacked stays as it is
    let before = dump(&s.catalog);
    let again = import(&mut s, &data, false).import;
    assert_eq!((dump(&s.catalog), said(&s, again)), (before, one("stackTooSmall", 8)), "and nothing is said of it");
}

#[test]
fn stacks_come_in_the_same_order_and_are_made_once_whatever_a_chunk_takes() {
    let mut data = masters(1..=9);
    for id in 1..=4 {
        stack(&mut data, 5 - id, &[2 * id, 2 * id + 1]);
    }
    let of = |rows| {
        let (_dir, mut s) = on_disk("stack-chunks");
        assert_eq!(streamed(&mut s, &data, false, &ImportIndex::default(), rows).end, End::Complete);
        dump(&s.catalog)
    };
    let want = of(100);
    for rows in [1, 2, 3, 4, 5] {
        assert_eq!(of(rows), want, "{rows}");
    }
}

// ---- of the whole catalog, and hostile ones

#[test]
fn records_of_no_collection_and_no_stack_are_named_in_the_warnings_and_not_in_the_lines() {
    let (_dir, mut s) = on_disk("warnings");
    let mut data = small();
    data.warnings = vec!["read with care".into()];
    assert_eq!(source(&s, &data).warnings(), ["read with care"]);
    data.members.push(row(json!({"collection": null, "image": 1})));
    data.members.push(row(json!({"collection": 2.5, "image": 1})));
    data.stacks.push(row(json!({"stack": null, "image": 1, "position": 1})));
    // (not of an image that isn't in the catalog)
    data.stacks.push(row(json!({"stack": null, "image": 99, "position": 1})));
    let said_of_it = source(&s, &data).warnings();
    assert_eq!(said_of_it.len(), 3, "{said_of_it:?}");
    assert!(said_of_it[1].contains("2 records") && said_of_it[2].contains('1'), "{said_of_it:?}");
    let ended = import(&mut s, &data, false);
    assert_eq!((said(&s, ended.import), s.catalog.stacks().count()), (vec![], 0));
}

#[test]
fn a_collection_only_lightroom_sees_is_no_album_and_a_duplicate_is_said() {
    let (_dir, mut s) = on_disk("system-only");
    let mut data = small();
    data.collections.push(row(json!({"id_local": 9, "name": "Quick", "creationId": PLAIN, "parent": 0, "systemOnly": 1})));
    members(&mut data, 9, [1]);
    collection(&mut data, 2, "Trip two", PLAIN, 0);
    // (a rule that tests it: it never had an album to lose)
    collection(&mut data, 10, "Of quick", SMART, 0);
    content(&mut data, 10, &TESTS_TRIP.replace("trip", "quick"));
    let ended = import(&mut s, &data, false);
    let mut said = said(&s, ended.import);
    said.retain(|l| *l != ("smartMadeStatic".to_string(), 10));
    assert_eq!((s.catalog.albums().count(), said), (4, one("collectionDuplicated", 2)));
}

#[test]
fn hostile_collections_and_stacks_neither_panic_nor_end_the_import() {
    let (_dir, mut s) = on_disk("hostile-albums");
    let mut data = masters(1..=3);
    let ids = [i64::MIN, -1, 0, 1, i64::MAX];
    for (n, id) in ids.into_iter().enumerate() {
        let kind = [SET, SMART, PRINT, PLAIN, SET][n];
        collection(&mut data, id, &"\u{0}\u{202e}é".repeat(400), kind, ids[(n + 1) % 5]);
        members(&mut data, id, [i64::MIN, 0, 1, 1, i64::MAX]);
        content(&mut data, id, &"{".repeat(100_000));
        stack(&mut data, id, &[i64::MAX, 1, 1, 2, 0]);
    }
    data.collections.push(row(json!({})));
    data.members.push(row(json!({"collection": [], "image": {}})));
    data.stacks.push(row(json!({"stack": 1e300, "image": 1e300, "position": -1e300})));
    import(&mut s, &data, true);
    let before = dump(&s.catalog);
    import(&mut s, &data, true);
    assert_eq!(dump(&s.catalog), before);
    // sets that are in each other
    let mut data = masters(1..=1);
    collection(&mut data, 1, "A", SET, 2);
    collection(&mut data, 2, "B", SET, 1);
    let before = dump(&s.catalog);
    let refused = LightroomStream::new(&s, data.clone(), ImportIndex::default()).err().expect("a catalog with sets in each other is refused");
    assert!(refused.contains("cycle") || refused.contains("deep") || refused.contains("loop"), "{refused}");
    assert_eq!(dump(&s.catalog), before);
}

#[test]
fn every_kind_of_note_has_a_kind_of_its_own_in_the_file() {
    let names = [
        ExceptionKind::NotMedia,
        ExceptionKind::CollectionDuplicated,
        ExceptionKind::CollectionMoved,
        ExceptionKind::SetNotCreated,
        ExceptionKind::SmartMadeStatic,
        ExceptionKind::SmartRulesLost,
        ExceptionKind::AlbumTakesNoPhotos,
        ExceptionKind::LayoutNotImported,
        ExceptionKind::LayoutChanged,
        ExceptionKind::LayoutNotAdded,
        ExceptionKind::StackTooSmall,
    ];
    let mut by_name: HashMap<String, ExceptionKind> = HashMap::new();
    for kind in names {
        let text = serde_json::to_string(&kind).unwrap();
        assert_eq!(serde_json::from_str::<ExceptionKind>(&text).unwrap(), kind);
        assert!(by_name.insert(text, kind).is_none());
    }
}
