//! `query::SortCache` matches fresh sorts across all ops.

use std::sync::Arc;

use lcc_develop::DevelopSettings;

use crate::*;

fn photo(c: &mut Catalog, i: u64) -> Photo {
    let id = c.alloc_photo_id();
    let mut p = Photo::new(
        id,
        Source::File { path: format!("/pics/{}/IMG_{:05}.jpg", i % 7, (i * 7919) % 5000) },
        &format!("IMG_{:05}.jpg", (i * 7919) % 5000),
        "JPEG",
        10,
        10,
        &format!("2026-0{}-01T00:00:00", 1 + i % 3),
    );
    // shared capture times + None to exercise tie-breakers
    p.captured = if i.is_multiple_of(11) { None } else { Some(format!("20{:02}-01-01T00:00:00", 10 + i % 5)) };
    p.rating = (i % 6) as u8;
    p.file_size = (i * 31) % 1000;
    p.deleted = i.is_multiple_of(13);
    // every fourth photo is unscanned; the scores tie in places and differ by less than a thousandth in others
    p.analysis = (!i.is_multiple_of(4)).then(|| Analysis {
        quality: Some(QualityScan { score: ((i * 7919) % 500) as f32 / 5.0 + (i % 3) as f32 * 0.0004, ..Default::default() }),
        // and every fifth of those has no AI aesthetic score; the others tie in places
        ai_aesthetic: (!i.is_multiple_of(5)).then(|| 1.0 + ((i * 31) % 90) as f32 / 10.0),
        ..Default::default()
    });
    p
}

fn sorts() -> Vec<Sort> {
    let keys = [
        SortKey::CaptureDate,
        SortKey::ImportDate,
        SortKey::EditDate,
        SortKey::FileName,
        SortKey::Rating,
        SortKey::FileSize,
        SortKey::Random,
        SortKey::Quality,
        SortKey::AiAesthetic,
        SortKey::Custom,
    ];
    keys.iter().flat_map(|k| [true, false].map(|asc| Sort { key: *k, ascending: asc, seed: 7, ..Default::default() })).collect()
}

fn filters() -> Vec<Filter> {
    vec![Filter::default(), Filter { rating: 3, ..Default::default() }, Filter { text: "IMG_01".into(), ..Default::default() }]
}

fn check(c: &Catalog, what: &str) {
    for s in sorts() {
        for f in filters() {
            assert_eq!(c.query(&f, &s), c.query_with(&f, &s, false), "{what}: {s:?} {f:?}");
        }
    }
}

#[test]
fn kept_orders_match_a_fresh_sort_across_ops() {
    let mut c = Catalog::new();
    // > CACHE_SORT_FROM to activate sort cache
    for i in 0..2400 {
        let p = photo(&mut c, i);
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    check(&c, "fresh");
    let ids: Vec<PhotoId> = c.photos().map(|p| p.id).collect();
    let edits: Vec<(&str, Op)> = vec![
        ("rating", Op::SetRating { id: ids[5], rating: 5 }),
        ("captured", Op::SetCaptured { id: ids[6], captured: Some("1999-01-01T00:00:00".into()) }),
        (
            "develop",
            Op::SetDevelop {
                id: ids[7],
                settings: Arc::new(DevelopSettings::default()),
                label: "x".into(),
                edited: Some("2030-01-01T00:00:00".into()),
            },
        ),
        ("file", Op::SetFile { id: ids[8], file_name: "aaa.jpg".into(), source: Source::File { path: "/pics/aaa.jpg".into() } }),
        (
            "content",
            Op::SetContent {
                id: ids[9],
                width: 1,
                height: 1,
                file_size: 999_999,
                content_hash: None,
                preview_only: None,
                preview_checked: String::new(),
            },
        ),
        (
            "analysis",
            Op::SetAnalysis {
                id: ids[14],
                analysis: Some(Analysis { quality: Some(QualityScan { score: 99.9, ..Default::default() }), ..Default::default() }),
            },
        ),
        ("analysis cleared", Op::SetAnalysis { id: ids[15], analysis: None }),
        ("remove", Op::RemovePhoto { id: ids[10] }),
        ("deleted", Op::SetDeleted { id: ids[11], deleted: true }),
        ("batch", Op::Batch { ops: vec![Op::SetRating { id: ids[12], rating: 0 }, Op::SetCaptured { id: ids[13], captured: None }] }),
    ];
    for (what, op) in edits {
        let inv = c.apply(op).unwrap();
        check(&c, what);
        c.apply(inv).unwrap();
        check(&c, &format!("{what} undone"));
    }
    let p = photo(&mut c, 9999);
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    check(&c, "added");
    check(&c.clone(), "clone");
}

/// An Image Quality scan writes scores with `SetAnalysis`: a Quality order kept before it is not served after it, in
/// either direction, though no other sort key changed; and the orders of the other keys are not given up for it.
#[test]
fn a_quality_scan_retires_the_kept_quality_order() {
    let mut c = Catalog::new();
    for i in 0..2100 {
        let mut p = photo(&mut c, i);
        p.analysis = None;
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let f = Filter::default();
    let ids: Vec<PhotoId> = c.photos().map(|p| p.id).collect();
    let sort = |ascending| Sort { key: SortKey::Quality, ascending, ..Default::default() };
    let scored = |score: f32| Analysis { quality: Some(QualityScan { score, ..Default::default() }), ..Default::default() };
    for ascending in [false, true] {
        let _ = c.query(&f, &sort(ascending)); // builds the kept order
    }
    for (k, id) in ids[1000..1005].iter().enumerate() {
        c.apply(Op::SetAnalysis { id: *id, analysis: Some(scored(90.0 + k as f32)) }).unwrap();
    }
    for ascending in [false, true] {
        let kept = c.query(&f, &sort(ascending));
        let fresh = c.query_with(&f, &sort(ascending), false);
        assert_eq!(kept[..8], fresh[..8], "ascending={ascending}: the first photos of the kept order are the fresh sort's");
        assert_eq!(kept, fresh, "ascending={ascending}: kept Quality order after the scan");
    }
    // a scan that scores again, and one that clears a score, are as visible
    c.apply(Op::SetAnalysis { id: ids[1000], analysis: Some(scored(10.0)) }).unwrap();
    c.apply(Op::SetAnalysis { id: ids[1004], analysis: None }).unwrap();
    for ascending in [false, true] {
        assert_eq!(c.query(&f, &sort(ascending)), c.query_with(&f, &sort(ascending), false), "ascending={ascending}: rescored and cleared");
    }
}

/// What a scan and a rating each retire: a scan retires the Quality order and no other kept order; a rating retires
/// the rating order and not the Quality one (which reads nothing of a photo but its scan, name and id).
#[test]
fn a_scan_retires_only_the_quality_order_and_a_rating_not_the_quality_order() {
    let mut c = Catalog::new();
    for i in 0..2100 {
        let p = photo(&mut c, i);
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let len = c.photos().count();
    let f = Filter::default();
    let keys = [SortKey::Rating, SortKey::Quality];
    let build = |c: &Catalog| {
        for key in keys {
            let _ = c.query(&f, &Sort { key, ascending: true, ..Default::default() });
        }
    };
    let kept = |c: &Catalog, key| c.sort_cache.kept(key, 0, len);
    build(&c);
    let (rating, quality) = (kept(&c, SortKey::Rating).unwrap(), kept(&c, SortKey::Quality).unwrap());
    let id = c.photos().next().unwrap().id;
    c.apply(Op::SetAnalysis {
        id,
        analysis: Some(Analysis { quality: Some(QualityScan { score: 77.0, ..Default::default() }), ..Default::default() }),
    })
    .unwrap();
    assert!(kept(&c, SortKey::Quality).is_none(), "a scan retires the Quality order");
    assert!(kept(&c, SortKey::Rating).is_some_and(|e| Arc::ptr_eq(&e, &rating)), "and leaves the rating order");
    build(&c);
    let quality = kept(&c, SortKey::Quality).unwrap_or(quality);
    c.apply(Op::SetRating { id, rating: 5 }).unwrap();
    assert!(kept(&c, SortKey::Rating).is_none(), "a rating retires the rating order");
    assert!(kept(&c, SortKey::Quality).is_some_and(|e| Arc::ptr_eq(&e, &quality)), "and not the Quality one");
}
