//! Culling suggestions (issue #489): `photo.analyze` suggests 1–5 stars and a Pick / Reject flag
//! from the measured scores, and applies them only where the user has not rated or flagged.

use serde_json::json;

use lcc_catalog::Flag;

use crate::Session;

/// One test: analysing the demo library is the cost.
#[test]
fn analyze_suggests_and_applies_stars_and_flags() {
    let mut s = Session::with_demo();
    let vis = s.visible_cloned();
    assert!(vis.len() >= 2);

    // suggestions come back even without applying them: the answer alone is useful for bulk culling
    let before: Vec<(u8, Flag)> = vis
        .iter()
        .map(|id| {
            let p = s.catalog.photo(*id).unwrap();
            (p.rating, p.flag)
        })
        .collect();
    let r = s.execute("photo.analyze", &json!({"ids": vis.iter().map(|i| i.0).collect::<Vec<_>>(), "wait": true})).unwrap();
    for row in r["photos"].as_array().cloned().unwrap_or_default() {
        assert!((1..=5).contains(&row["suggestedStars"].as_u64().unwrap_or(0)));
    }
    for (id, (rating, flag)) in vis.iter().zip(before) {
        let p = s.catalog.photo(*id).unwrap();
        assert_eq!(p.rating, rating, "no rating applied");
        assert_eq!(p.flag, flag, "no flag applied");
    }

    // a photo the user rated and one they flagged: suggestions must not touch them
    s.execute("photo.rate", &json!({"ids": [vis[0].0], "rating": 3})).unwrap();
    s.execute("photo.flag", &json!({"ids": [vis[1].0], "flag": "pick"})).unwrap();

    let user_set: std::collections::HashMap<u64, (u8, Flag)> = vis
        .iter()
        .map(|id| {
            let p = s.catalog.photo(*id).unwrap();
            (id.0, (p.rating, p.flag))
        })
        .collect();
    let ids: Vec<u64> = vis.iter().map(|i| i.0).collect();
    let r = s.execute("photo.analyze", &json!({"ids": ids, "applyRatings": true, "applyFlags": true, "wait": true})).unwrap();

    // every photo gets a suggestion in its answer and on the record
    let photos = r["photos"].as_array().cloned().unwrap_or_default();
    assert_eq!(photos.len(), vis.len(), "one row per photo");
    for row in &photos {
        let stars = row["suggestedStars"].as_u64().unwrap_or(0);
        assert!((1..=5).contains(&stars), "stars {stars} out of range");
        assert!(matches!(row["suggestedFlag"].as_str(), Some("pick") | Some("reject") | Some("")));
        let id = row["id"].as_u64().unwrap_or(0);
        let p = s.catalog.photo(lcc_catalog::PhotoId(id)).unwrap_or_else(|| panic!("photo {id} gone"));
        let a = p.analysis.expect("analysis stored");
        assert_eq!(a.suggested, Some(stars as u8), "stored suggestion matches the answer");
        assert!(a.cull_score.is_some());
    }
    // what was written is what the answer suggested: the stars on an unrated photo, the named flag on an unflagged one
    let (mut want_rated, mut want_flagged) = (0, 0);
    for row in &photos {
        let id = row["id"].as_u64().unwrap_or(0);
        let (rating0, flag0) = user_set[&id];
        let p = s.catalog.photo(lcc_catalog::PhotoId(id)).unwrap();
        let stars = row["suggestedStars"].as_u64().unwrap_or(0) as u8;
        if rating0 == 0 {
            assert_eq!(p.rating, stars, "photo {id}: an unrated photo gets exactly the suggested stars");
            want_rated += 1;
        } else {
            assert_eq!(p.rating, rating0, "photo {id}: a rated photo keeps its rating");
        }
        let suggested = match row["suggestedFlag"].as_str() {
            Some("pick") => Flag::Pick,
            Some("reject") => Flag::Reject,
            _ => Flag::None,
        };
        if flag0 == Flag::None {
            assert_eq!(p.flag, suggested, "photo {id}: an unflagged photo gets exactly the suggested flag");
            want_flagged += usize::from(suggested != Flag::None);
        } else {
            assert_eq!(p.flag, flag0, "photo {id}: a flagged photo keeps its flag");
        }
    }
    assert_eq!(r["rated"].as_u64(), Some(want_rated), "the count of photos rated");
    assert_eq!(r["flagged"].as_u64(), Some(want_flagged as u64), "the count of photos flagged");
    // the user's choices survived
    let p0 = s.catalog.photo(vis[0]).unwrap();
    assert_eq!(p0.rating, 3, "a user rating is never overwritten");
    let p1 = s.catalog.photo(vis[1]).unwrap();
    assert_eq!(p1.flag, Flag::Pick, "a user flag is never overwritten");
    // somewhere in the library, unrated photos did get ratings and unflagged ones flags
    assert!(r["rated"].as_u64().unwrap_or(0) + r["flagged"].as_u64().unwrap_or(0) > 0, "nothing applied");
}

/// Without the face model, eyes-open is unknown, never a guess from a stored face box, and the
/// answer says why (a typed reason) instead of leaving the gap unexplained.
#[test]
fn a_stored_face_box_is_not_eyes_open_and_a_missing_model_is_reported() {
    use crate::tests_face_recognize::{region, set_regions};

    let mut s = Session::with_demo();
    let vis = s.visible_cloned();
    // every photo has a stored face region, as an imported XMP/MWG region would give
    for id in &vis {
        set_regions(&mut s, *id, vec![region(0.3, None)]);
    }
    let ids = vis.iter().map(|i| i.0).collect::<Vec<_>>();
    let r = s.execute("photo.analyze", &json!({"ids": ids, "wait": true})).unwrap();
    let rows = r["photos"].as_array().cloned().unwrap_or_default();
    assert_eq!(rows.len(), vis.len());
    for row in &rows {
        assert!(row["eyesOpen"].is_null(), "a face box is not a measurement of the eyes: {row}");
        let id = lcc_catalog::PhotoId(row["id"].as_u64().unwrap_or(0));
        assert_eq!(s.catalog.photo(id).and_then(|p| p.analysis).and_then(|a| a.eyes_open), None, "nothing stored as eyes_open");
        assert!(row["cullScore"].is_number(), "the score is still made, with the eyes term neutral");
    }
    let why = &r["eyesUnavailable"];
    assert!(matches!(why["reason"].as_str(), Some("modelNotInstalled" | "modelUnusable")), "typed reason: {why}");
    assert!(why["message"].as_str().is_some_and(|m| !m.is_empty()), "an actionable message: {why}");
    assert_eq!(why["photos"].as_u64(), Some(vis.len() as u64), "every photo's eyes went unmeasured");
}
