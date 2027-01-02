//! The names of colour labels an import gives a library that has none.

use lcc_catalog::ColorLabel;

use super::*;
use ColorLabel::{Blue, Green, Purple, Red};

/// A catalog with a photo for each of `labels`.
fn with_labels(labels: &[&str]) -> CatalogImport {
    let mut data = masters(1..=labels.len() as i64);
    for (photo, label) in data.photos.iter_mut().zip(labels) {
        photo.image.insert("colorLabels".into(), json!(label));
    }
    data
}

const GERMAN: [Option<&str>; 5] = [Some("Rot"), Some("Gelb"), Some("Grün"), Some("Blau"), Some("Lila")];

fn names(s: &Session) -> [Option<&str>; 5] {
    ColorLabel::ALL.map(|l| s.catalog.custom_label_name(l))
}

fn name(s: &mut Session, label: ColorLabel, name: Option<&str>) {
    s.commit("Edit", Op::SetLabelName { label, name: name.map(str::to_string) }).unwrap();
    s.persist().unwrap();
}

/// Import `data` whole, in chunks of one image → the names the run says it has set.
fn told(s: &mut Session, data: &CatalogImport, update_existing: bool) -> Vec<String> {
    let mut run = s.begin_import(begin_source(update_existing), RunOptions::default()).unwrap();
    run.set_chunk_rows(1);
    let mut units = source(s, data);
    assert_eq!(finish(s, &mut run, &mut units).end, End::Complete);
    told_by(&run)
}

fn told_by(run: &Run) -> Vec<String> {
    run.label_names().iter().map(|(l, n)| format!("{l:?} {n}")).collect()
}

#[test]
fn an_empty_library_takes_on_the_names_of_the_catalog_s_language_and_keeps_them() {
    let (dir, mut s) = on_disk("names-german");
    let told = told(&mut s, &with_labels(&["", "Rot", "Lila", "To print"]), false);
    assert_eq!(names(&s), GERMAN);
    assert_eq!(told, ["Red Rot", "Yellow Gelb", "Green Grün", "Blue Blau", "Purple Lila"]);
    let labels: Vec<_> = s.catalog.photos().map(|p| p.label).collect();
    assert_eq!(labels, [None, Some(Red), Some(Purple), None], "the names mean the same colours after it, and an unknown one none");
    drop(s);
    assert_eq!(names(&reopen(&dir)), GERMAN, "opened again");
}

#[test]
fn a_library_with_a_photo_or_a_name_of_its_own_and_one_of_english_names_change_nothing() {
    let data = with_labels(&["Rot", "Lila"]);
    let (_dir, mut s) = on_disk("names-photo");
    add(&mut s, "/mine/a.jpg");
    assert_eq!((told(&mut s, &data, true).len(), names(&s)), (0, [None; 5]));

    let (_dir, mut s) = on_disk("names-own");
    name(&mut s, Green, Some("Approved"));
    assert_eq!((told(&mut s, &data, false).len(), names(&s)), (0, [None, None, Some("Approved"), None, None]));

    let (_dir, mut s) = on_disk("names-english");
    assert_eq!((told(&mut s, &with_labels(&["Red", "purple"]), false).len(), names(&s)), (0, [None; 5]));
}

#[test]
fn nothing_is_named_before_a_photo_is_added_and_an_import_that_goes_on_ends_with_the_same_names() {
    let (dir, mut s) = on_disk("names-stopped");
    let mut data = with_labels(&["Gelb", "Rot", "Lila"]);
    data.photos[0].original = Original::Refused("it is on another computer".into());
    let stopped = |s: &mut Session, photos: usize| {
        let mut run = match s.unfinished_imports().first().map(|b| b.import) {
            Some(id) => s.continue_import(id, continue_source(false), RunOptions::default()).unwrap(),
            None => s.begin_import(begin_source(false), RunOptions::default()).unwrap(),
        };
        run.set_chunk_rows(1);
        let mut units = source(s, &data);
        while rows_of_any(s) < photos {
            assert!(!matches!(run.step(s, TurnHost::Frame, &mut units), Step::Ended(_)));
        }
        run.cancel();
        assert_eq!(finish(s, &mut run, &mut units).end, End::Cancelled);
        told_by(&run).len()
    };
    assert_eq!((stopped(&mut s, 1), names(&s)), (0, [None; 5]), "only a photo that was left out");
    assert_eq!((stopped(&mut s, 2), names(&s)), (5, GERMAN));
    // what the user does to them meanwhile stays
    name(&mut s, Red, Some("Keep"));
    drop(s);
    let mut s = reopen(&dir);
    let id = s.unfinished_imports()[0].import;
    let mut run = s.continue_import(id, continue_source(false), RunOptions::default()).unwrap();
    let mut units = source(&s, &data);
    assert_eq!(finish(&mut s, &mut run, &mut units).end, End::Complete);
    assert_eq!(told_by(&run).len(), 5, "the report tells of the whole import");
    assert_eq!(names(&s), [Some("Keep"), Some("Gelb"), Some("Grün"), Some("Blau"), Some("Lila")]);
}

/// How many images the one import has a row for.
fn rows_of_any(s: &Session) -> usize {
    s.catalog.imports().values().flat_map(|rec| rec.chunks.values()).map(|c| c.photos.len()).sum()
}

#[test]
fn taking_an_import_back_puts_the_names_back_except_one_changed_since() {
    for turn in [1, 1000] {
        let (dir, mut s) = on_disk(&format!("names-back-{turn}"));
        let data = with_labels(&["Rot", "Lila"]);
        let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
        let mut units = source(&s, &data);
        while rows_of_any(&s) < 2 {
            run.step(&mut s, TurnHost::Frame, &mut units);
        }
        run.cancel();
        let id = finish(&mut s, &mut run, &mut units).import;
        name(&mut s, Green, Some("Approved"));
        name(&mut s, Blue, None);
        drop(s);
        let mut s = reopen(&dir);
        assert_eq!(start_over(&mut s, id, turn).end, End::Complete);
        assert_eq!((s.catalog.photos().count(), names(&s)), (0, [None, None, Some("Approved"), None, None]));
    }
}

#[test]
fn a_record_that_is_left_out_neither_takes_the_names_with_it_nor_counts_for_them() {
    /// Which images bring names when image 1 is one to leave out.
    struct Asked(LightroomStream, Vec<i64>);
    impl UnitSource for Asked {
        fn units(&mut self, ask: &Ask<'_>, ids: &mut Planner<'_>) -> Supply {
            let skipped = [SkippedRecord { phase: Phase::Masters, source_id: 1, reason: "refused".into() }];
            let supply = self.0.units(
                &Ask { import: ask.import, cursor: ask.cursor, limit: ask.limit, update_existing: ask.update_existing, skipped: &skipped },
                ids,
            );
            if let Supply::Ready(planned) = &supply {
                let names = |u: &&Unit| matches!(&u.record, Record::AddPhoto { label_names, .. } if !label_names.is_empty());
                self.1.extend(planned.units.iter().filter(names).map(|u| u.source_id));
            }
            supply
        }
    }
    let (_dir, mut s) = on_disk("names-refused");
    let mut units = Asked(source(&s, &with_labels(&["Rot", "Lila"])), Vec::new());
    let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
    assert_eq!(finish(&mut s, &mut run, &mut units).end, End::Complete);
    assert_eq!((units.1, names(&s)), (vec![2], GERMAN));

    // a copy goes with the original that must not be looked at, and its French label with it
    let (_dir, mut s) = on_disk("names-of-a-copy");
    let mut data = with_labels(&["", "Rot", "Lila"]);
    data.photos[0].original = Original::Refused("it is on another computer".into());
    let mut copy = plain(4, 1, 0);
    copy.image.insert("colorLabels".into(), json!("Jaune"));
    data.photos.push(copy);
    told(&mut s, &data, false);
    assert_eq!(names(&s), GERMAN);
}

/// Asked about and answered on the way: the most used are listed, the rest counted, and all of it comes in.
#[test]
fn very_many_and_very_long_names_are_cut_short_and_import_without_a_label() {
    use crate::import_question::ImportQuestion;
    use crate::lightroom_import::labels::{self, Library};
    let (long, just) = ("ü".repeat(200_000), "x".repeat(labels::NAME_CHARS_MAX));
    let mut all = vec![long.clone(), long.clone(), just.clone()];
    all.extend((0..labels::NAMES_MAX + 200).map(|n| format!("name {n:04}")));
    let data = with_labels(&all.iter().map(String::as_str).collect::<Vec<_>>());
    let (_dir, mut s) = on_disk("names-many");
    let mut units = source(&s, &data);
    let library = Library::of(&s.catalog, None);
    let Some(ImportQuestion::Labels { names, more_names, more_photos, .. }) = labels::question("a", units.found_labels(), &library) else {
        panic!("no question")
    };
    assert_eq!((names.len(), more_names, more_photos), (labels::NAMES_MAX, 202, 203));
    assert!(names.iter().all(|n| n.name != long));
    // (one that was not listed can still be given a colour)
    let said = json!({"path": "a", "labelColors": {just: "green", "name 0699": "red"}, "useLabelNames": false});
    let said = crate::lightroom_import::Request::parse(&said).unwrap().labels;
    let settled = labels::settle(&said, units.found_labels(), &library).unwrap();
    assert!(settled.colors.0.len() <= labels::NAMES_MAX + 2, "{}", settled.colors.0.len());
    units.settle_labels(settled.colors.clone());
    let begin = crate::import_run::BeginSource { labels: Some(settled.colors), ..begin_source(false) };
    let mut run = s.begin_import(begin, RunOptions::default()).unwrap();
    assert_eq!(finish(&mut s, &mut run, &mut units).end, End::Complete);
    let labels: Vec<_> = s.catalog.photos().filter_map(|p| p.label).collect();
    assert_eq!((s.catalog.photos().count(), labels), (703, vec![Green, Red]));
}
