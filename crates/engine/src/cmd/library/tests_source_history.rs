//! Go Back / Go Forward through the sources `library.source` showed.
use lcc_catalog::{AlbumId, MediaKind, Op, Photo, PhotoId, Source};
use serde_json::json;

use crate::{LibrarySource, Session};

fn session() -> (Session, u64, u64) {
    let mut s = Session::new();
    for id in 1..=3u64 {
        let photo = Photo::new(PhotoId(id), Source::File { path: format!("/hist/{id}.jpg") }, &format!("{id}.jpg"), "JPEG", 40, 30, "2026-11-10");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    let mut make = |name: &str| s.execute("album.create", &json!({"name": name})).unwrap()["id"].as_u64().unwrap();
    let (a, b) = (make("A"), make("B"));
    (s, a, b)
}

fn can(s: &Session, id: &str) -> bool {
    s.commands().into_iter().find(|c| c.id == id).map(|c| c.enabled).unwrap_or(false)
}

fn show_album(s: &mut Session, id: u64) {
    s.execute("library.source", &json!({"kind": "album", "id": id})).unwrap();
}

#[test]
fn memories_filter_previous_years_and_restore_the_chosen_day() {
    let mut s = Session::new();
    for (id, date) in [(1, "2023-11-30T12:00:00"), (2, "2025-11-30T12:00:00"), (3, "2026-11-30T12:00:00"), (4, "2025-11-29T12:00:00")] {
        let mut p = Photo::new(PhotoId(id), Source::File { path: format!("/memories/{id}.jpg") }, "photo.jpg", "JPEG", 40, 30, "2026-11-30");
        p.captured = Some(date.to_string());
        if id == 2 {
            p.kind = MediaKind::Video;
        }
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    s.execute("library.memories", &json!({"day": "11-30"})).unwrap();
    assert_eq!(s.source, LibrarySource::Memories);
    assert_eq!(s.memories_day, "11-30");
    assert_eq!(s.visible(), &[PhotoId(2), PhotoId(1)]);
    // the view's own order and grouping: the sort chosen for other views is not touched
    let sort = s.sort;
    assert_eq!(sort, lcc_catalog::Sort::default(), "On This Day does not change the sort");
    assert!(s.execute("library.memories", &json!({"day": "02-30"})).is_err());
    assert_eq!(s.memories_day, "11-30", "invalid dates must not change the source");
    s.execute("library.memories", &json!({"day": "11-29"})).unwrap();
    s.execute("library.sourceBack", &json!({})).unwrap();
    assert_eq!(s.source, LibrarySource::Memories);
    assert_eq!(s.memories_day, "11-30", "Go Back restores the month/day too");
    assert_eq!(s.undo.last().map(|u| u.label.as_str()), Some("Change Source"), "another day is another view, not a selection");
}

/// Another day of On This Day while a filter narrows the view: the count beside the grid is that
/// day's ("5 of 50 photos"), not the day before's, and the sort the person chose for the library
/// is theirs again once they leave.
#[test]
fn memories_keep_their_own_total_and_leave_the_sort_alone() {
    let mut s = Session::new();
    for (id, date, rating) in [(1, "2021-10-01T12:00:00", 5), (2, "2022-10-01T12:00:00", 5), (3, "2023-10-02T12:00:00", 1)] {
        let mut p = Photo::new(PhotoId(id), Source::File { path: format!("/memories/{id}.jpg") }, "photo.jpg", "JPEG", 40, 30, "2026-11-30");
        p.captured = Some(date.to_string());
        p.rating = rating;
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    s.execute("library.sort", &json!({"key": "fileName", "ascending": true, "group": "month"})).unwrap();
    let chosen = s.sort;
    s.execute("library.memories", &json!({"day": "10-01"})).unwrap();
    s.execute("library.filter", &json!({"rating": 3})).unwrap();
    assert_eq!((s.visible().len(), s.source_total()), (2, Some(2)));
    s.execute("library.memories", &json!({"day": "10-02"})).unwrap();
    assert_eq!((s.visible().len(), s.source_total()), (0, Some(1)), "the other day's photos, counted for itself");
    // the filter itself shows as a chip and in the filter's description
    s.execute("library.filter", &json!({"captureMonthDay": "10-02"})).unwrap();
    let chips = crate::filter_chips(&s.filter, &s.catalog);
    assert!(chips.iter().any(|c| c.clear.get("captureMonthDay").is_some() && c.label.contains("10-02")), "{chips:?}");
    assert!(s.filter.describe().contains("captured on 10-02"), "{}", s.filter.describe());
    assert!(s.execute("library.filter", &json!({"captureMonthDay": null, "captureBeforeYear": 2020})).is_err(), "a year needs a day");
    assert!(s.execute("library.filter", &json!({"captureMonthDay": "02-30"})).is_err());
    // a smart collection from the view keeps the day (it is part of what the view shows)
    s.execute("library.clearFilter", &json!({})).unwrap();
    let made = s.execute("album.createSmart", &json!({"name": "Then"})).unwrap();
    assert_eq!(made["count"], 1, "{made}");
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    assert_eq!(s.sort, chosen, "the sort chosen before is back with the other views");
}

/// A typed Memories day and an impossible one in a smart collection's rules are refused alike.
#[test]
fn smart_collection_rules_check_the_memories_fields() {
    let mut s = Session::new();
    let id = s.execute("album.createSmart", &json!({"name": "Mine"})).unwrap()["id"].as_u64().unwrap();
    let bad = s.execute("album.setRules", &json!({"id": id, "rules": {"captureBeforeYear": 2020}}));
    assert!(bad.is_err(), "{bad:?}");
    let ok = s.execute("album.setRules", &json!({"id": id, "rules": {"captureMonthDay": "11-30", "captureBeforeYear": 2026}}));
    assert!(ok.is_ok(), "{ok:?}");
}

/// Captures that only look like a date (a month alone, a padded or signed year, a non-ASCII
/// digit, February 30) are not a calendar-day match.
#[test]
fn memories_match_only_a_full_calendar_date() {
    let mut c = lcc_catalog::Catalog::new();
    let mut ids = Vec::new();
    for (i, date) in ["2021-11-30T08:00:00", "2021-11", "2021", "+2021-11-30", "2021-1-30", "２０２１-11-30", "2021-02-30", "bad", "é021-11-30"]
        .into_iter()
        .enumerate()
    {
        let mut p = Photo::new(PhotoId(i as u64), Source::File { path: format!("/d/{i}.jpg") }, "p.jpg", "JPEG", 40, 30, "2026-11-30");
        p.captured = Some(date.to_string());
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        ids.push(PhotoId(i as u64));
    }
    let f = lcc_catalog::Filter { capture_month_day: Some("11-30".into()), capture_before_year: Some(2022), ..Default::default() };
    assert_eq!(c.query(&f, &lcc_catalog::Sort::default()), vec![PhotoId(0)]);
    let f = lcc_catalog::Filter { capture_month_day: Some("02-30".into()), ..Default::default() };
    assert!(c.query(&f, &lcc_catalog::Sort::default()).is_empty());
    let _ = ids;
}

#[test]
fn undo_and_redo_restore_the_memories_date() {
    let mut s = Session::new();
    s.execute("library.memories", &json!({"day": "11-30"})).unwrap();
    s.execute("library.memories", &json!({"day": "11-29"})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.memories_day(), "11-30");
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.memories_day(), "11-29");
}

#[test]
fn back_and_forward_walk_the_source_history() {
    // back and forward walk the sources and are off at the ends
    {
        let (mut s, a, b) = session();
        assert!(!can(&s, "library.sourceBack") && !can(&s, "library.sourceForward"));
        show_album(&mut s, a);
        show_album(&mut s, b);
        assert!(can(&s, "library.sourceBack") && !can(&s, "library.sourceForward"));
        s.execute("library.sourceBack", &json!({})).unwrap();
        assert_eq!(s.source, LibrarySource::Album(AlbumId(a)));
        s.execute("library.sourceBack", &json!({})).unwrap();
        assert_eq!(s.source, LibrarySource::All, "the source shown before the first choice starts the history");
        assert!(!can(&s, "library.sourceBack") && can(&s, "library.sourceForward"));
        assert!(s.execute("library.sourceBack", &json!({})).is_err());
        s.execute("library.sourceForward", &json!({})).unwrap();
        s.execute("library.sourceForward", &json!({})).unwrap();
        assert_eq!(s.source, LibrarySource::Album(AlbumId(b)));
        assert!(!can(&s, "library.sourceForward"));
    }
    // choosing a new source clears the forward half
    {
        let (mut s, a, b) = session();
        show_album(&mut s, a);
        show_album(&mut s, b);
        s.execute("library.sourceBack", &json!({})).unwrap();
        s.execute("library.source", &json!({"kind": "picks"})).unwrap();
        assert!(!can(&s, "library.sourceForward"));
        s.execute("library.sourceBack", &json!({})).unwrap();
        assert_eq!(s.source, LibrarySource::Album(AlbumId(a)), "B is gone from the history");
    }
    // sources that no longer exist are skipped
    {
        let (mut s, a, b) = session();
        show_album(&mut s, a);
        show_album(&mut s, b);
        s.execute("library.source", &json!({"kind": "picks"})).unwrap();
        s.execute("album.delete", &json!({"id": b})).unwrap();
        s.execute("library.sourceBack", &json!({})).unwrap();
        assert_eq!(s.source, LibrarySource::Album(AlbumId(a)), "the deleted collection is stepped over");
        s.execute("library.sourceForward", &json!({})).unwrap();
        assert_eq!(s.source, LibrarySource::Picks);
    }
    // the history is bounded
    {
        let (mut s, _, _) = session();
        for i in 0..120 {
            let kind = if i % 2 == 0 { "picks" } else { "all" };
            s.execute("library.source", &json!({"kind": kind})).unwrap();
        }
        let mut steps = 0;
        while s.execute("library.sourceBack", &json!({})).is_ok() {
            steps += 1;
        }
        assert!(steps < crate::view::SourceHistory::MAX && steps > 10, "got {steps}");
    }
}
