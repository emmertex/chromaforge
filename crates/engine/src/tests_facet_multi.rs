//! `library.facetPick` with several values of one column (the Date, Flag, Rating and File Type columns, and the
//! bar's Flag icons and Type menu): any of the chosen values matches, ⌘-click is `toggle`, a ⇧-click's run and a plain
//! click are `replace`, and values of different types still combine with AND.

use lcc_catalog::{Filter, Flag, Op, PhotoId};
use serde_json::{Value, json};

use crate::Session;

/// The demo library with its photos given capture dates in 1995 to 1997 and flags and ratings of their own.
fn library() -> (Session, Vec<PhotoId>) {
    let mut s = Session::with_demo();
    let ids: Vec<_> = s.catalog.photos().filter(|p| p.in_library()).take(6).map(|p| p.id).collect();
    for (id, date) in [
        (ids[0], "1995-06-01T10:00:00"),
        (ids[1], "1995-06-02T10:00:00"),
        (ids[2], "1996-03-10T10:00:00"),
        (ids[3], "1996-07-05T10:00:00"),
        (ids[4], "1997-01-01T10:00:00"),
        (ids[5], "1997-02-02T10:00:00"),
    ] {
        s.catalog.apply(Op::SetCaptured { id, captured: Some(date.into()) }).unwrap();
    }
    for (id, flag, rating) in
        [(ids[0], "pick", 3), (ids[1], "reject", 5), (ids[2], "none", 3), (ids[3], "pick", 1), (ids[4], "reject", 0), (ids[5], "none", 5)]
    {
        s.execute("photo.flag", &json!({"ids": [id.0], "flag": flag})).unwrap();
        s.execute("photo.rate", &json!({"ids": [id.0], "rating": rating})).unwrap();
    }
    (s, ids)
}

fn pick(s: &mut Session, field: &str, mode: &str, values: &[&str]) -> Value {
    s.execute("library.facetPick", &json!({"field": field, "mode": mode, "values": values})).unwrap()
}

/// The photos the view shows that are among `ids`, in `ids` order.
fn shown(s: &mut Session, ids: &[PhotoId]) -> Vec<PhotoId> {
    let visible = s.visible().to_vec();
    ids.iter().copied().filter(|id| visible.contains(id)).collect()
}

#[test]
fn a_toggle_adds_and_removes_values_and_any_chosen_value_matches() {
    let (mut s, ids) = library();
    pick(&mut s, "year", "toggle", &["1995"]);
    assert_eq!(shown(&mut s, &ids), ids[..2], "1995 alone");
    let r = pick(&mut s, "year", "toggle", &["1996"]);
    assert_eq!(r["chosen"], json!(["1995", "1996"]));
    assert_eq!(shown(&mut s, &ids), ids[..4], "1995 or 1996");
    assert_eq!(s.visible().len(), 4, "no photo of another year");
    pick(&mut s, "year", "toggle", &["1995"]);
    assert_eq!(shown(&mut s, &ids), ids[2..4], "1995 taken off again");
    pick(&mut s, "year", "toggle", &["1996"]);
    assert_eq!(s.filter, Filter::default(), "taking off the last value clears the type, as All does");
}

#[test]
fn a_month_and_a_year_can_be_chosen_together() {
    let (mut s, ids) = library();
    pick(&mut s, "year", "replace", &["1996-03", "1997"]);
    assert_eq!(shown(&mut s, &ids), [ids[2], ids[4], ids[5]], "March 1996 and the year 1997");
    pick(&mut s, "year", "replace", &["1995-06-02", "1996-07"]);
    assert_eq!(shown(&mut s, &ids), [ids[1], ids[3]], "a day and a month");
    assert!(s.execute("library.facetPick", &json!({"field": "year", "mode": "replace", "values": ["1995", "soon"]})).is_err());
}

#[test]
fn replace_chooses_exactly_the_values_given_and_one_value_keeps_the_dedicated_field() {
    let (mut s, ids) = library();
    pick(&mut s, "year", "replace", &["1995", "1996"]);
    assert!(s.filter.date.is_none() && s.filter.facets.len() == 1, "{:?}", s.filter);
    pick(&mut s, "year", "replace", &["1997"]);
    assert_eq!((s.filter.date.as_deref(), s.filter.facets.len()), (Some("1997"), 0), "{:?}", s.filter);
    assert_eq!(shown(&mut s, &ids), ids[4..]);
    pick(&mut s, "year", "replace", &[]);
    assert_eq!(s.filter, Filter::default());
    for bad in [
        json!({"field": "year", "values": ["1995"]}),
        json!({"field": "year", "mode": "add", "values": ["1995"]}),
        json!({"field": "year", "mode": "toggle", "values": "1995"}),
    ] {
        assert!(s.execute("library.facetPick", &bad).is_err(), "{bad}");
    }
}

#[test]
fn two_flags_two_ratings_and_two_kinds_match_any_of_them() {
    let (mut s, ids) = library();
    pick(&mut s, "flag", "toggle", &["reject"]);
    pick(&mut s, "flag", "toggle", &["pick"]);
    assert_eq!(s.filter.flags_shown(), Some(vec![Flag::Pick, Flag::Reject]), "listed Picked, Unflagged, Rejected");
    assert!(s.filter.flag.is_none(), "the list is the choice, `flag` would AND with it");
    assert_eq!(shown(&mut s, &ids), [ids[0], ids[1], ids[3], ids[4]]);
    pick(&mut s, "flag", "replace", &[]);

    pick(&mut s, "rating", "toggle", &["3"]);
    pick(&mut s, "rating", "toggle", &["5"]);
    assert_eq!(shown(&mut s, &ids), [ids[0], ids[1], ids[2], ids[5]], "rated 3 or 5 exactly");
    assert_eq!((s.filter.rating, s.filter.facets.len()), (0, 1), "the stars take no part");
    pick(&mut s, "rating", "replace", &[]);

    // the demo library holds only photos of one kind, so "any of" shows in a pick that adds a kind it has none of
    let all = s.visible().len();
    pick(&mut s, "kind", "replace", &["raw"]);
    assert_eq!(s.visible().len(), 0, "the demo has no raws");
    pick(&mut s, "kind", "toggle", &["image"]);
    assert_eq!(s.filter.facets[0].values, ["raw", "image"]);
    assert_eq!(s.visible().len(), all, "raw or photo: every photo");
    pick(&mut s, "kind", "toggle", &["image"]);
    assert_eq!((s.filter.kind, s.filter.facets.len()), (Some(lcc_catalog::MediaKind::Raw), 0), "one value goes back to the dedicated field");
    // the merged kinds join the same choice
    pick(&mut s, "kind", "replace", &["raw", "hdr"]);
    assert_eq!(s.filter.facets[0].values, ["raw", "hdr"]);
    assert!(s.execute("library.facetPick", &json!({"field": "kind", "mode": "replace", "values": ["gif"]})).is_err());
}

#[test]
fn values_of_different_types_still_combine_with_and() {
    let (mut s, ids) = library();
    pick(&mut s, "year", "replace", &["1995", "1996"]);
    pick(&mut s, "flag", "replace", &["none"]);
    assert_eq!(shown(&mut s, &ids), [ids[2]], "unflagged, and from 1995 or 1996");
    pick(&mut s, "flag", "toggle", &["pick"]);
    assert_eq!(shown(&mut s, &ids), [ids[0], ids[2], ids[3]], "unflagged or picked, and from 1995 or 1996");
    // the other columns count what the choices leave, each without its own
    let f = s.execute("library.facets", &json!({"fields": ["year", "flag"]})).unwrap();
    assert_eq!(f["flag"]["chosen"], json!(["pick", "none"]));
    assert_eq!(f["year"]["chosen"], json!(["1995", "1996"]));
}

#[test]
fn one_chip_names_every_value_and_clears_only_its_type() {
    let (mut s, _) = library();
    pick(&mut s, "year", "replace", &["1995", "1996-03"]);
    pick(&mut s, "rating", "replace", &["3", "5"]);
    pick(&mut s, "flag", "replace", &["pick", "none"]);
    let chips = crate::filter_chips(&s.filter, &s.catalog);
    let labels: Vec<&str> = chips.iter().map(|c| c.label.as_str()).collect();
    assert!(labels.contains(&"Date: 1995 or March 1996"), "{labels:?}");
    assert!(labels.contains(&"Rating = 3★ or 5★"), "{labels:?}");
    assert!(labels.contains(&"Flag: pick or none"), "{labels:?}");
    assert_eq!(chips.len(), 3, "one chip a type: {labels:?}");
    let date = chips.iter().find(|c| c.label.starts_with("Date")).unwrap().clear.clone();
    s.execute("library.filter", &date).unwrap();
    let left: Vec<String> = crate::filter_chips(&s.filter, &s.catalog).into_iter().map(|c| c.label).collect();
    assert_eq!(left, ["Flag: pick or none", "Rating = 3★ or 5★"], "× on Date leaves the other types");
    let rating = crate::filter_chips(&s.filter, &s.catalog).into_iter().find(|c| c.label.starts_with("Rating")).unwrap().clear;
    s.execute("library.filter", &rating).unwrap();
    assert!(s.filter.facets.is_empty() && s.filter.flags.len() == 2, "{:?}", s.filter);
}

#[test]
fn a_saved_filter_keeps_every_chosen_value() {
    let (mut s, ids) = library();
    pick(&mut s, "year", "replace", &["1995", "1996"]);
    pick(&mut s, "rating", "replace", &["3", "5"]);
    pick(&mut s, "flag", "replace", &["pick", "reject"]);
    let before = shown(&mut s, &ids);
    assert!(!before.is_empty());
    s.execute("filter.savePreset", &json!({"name": "Several"})).unwrap();
    s.execute("library.filter", &json!({"facets": [], "flags": []})).unwrap();
    assert!(shown(&mut s, &ids).len() > before.len());
    s.execute("filter.applyPreset", &json!({"name": "Several"})).unwrap();
    assert_eq!(shown(&mut s, &ids), before);
    // and through the JSON the preset is kept as
    let json = serde_json::to_string(&s.filter).unwrap();
    assert_eq!(serde_json::from_str::<Filter>(&json).unwrap(), s.filter);
}

#[test]
fn the_older_value_form_still_toggles_and_sets_a_single_value() {
    let (mut s, ids) = library();
    s.execute("library.facetPick", &json!({"field": "year", "value": "1995"})).unwrap();
    s.execute("library.facetPick", &json!({"field": "year", "value": "1996"})).unwrap();
    assert_eq!(shown(&mut s, &ids), ids[2..4], "a single-valued field keeps the last value clicked");
    s.execute("library.facetPick", &json!({"field": "year", "value": "1996"})).unwrap();
    assert_eq!(s.filter, Filter::default(), "a second click clears it");
}
