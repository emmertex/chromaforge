//! Catalog tests for Assisted Culling persistence, threshold re-evaluation, overrides, filters,
//! tallies, and smart-collection rules (issue #1996).

use serde_json::json;

use crate::{
    CULL_REPORT_VERSION, Catalog, CullBadge, CullOverride, CullReasons, CullReport, CullThresholds, EyesState, FaceCullScore, Filter, Op, Photo,
    PhotoId, RuleSet, Source,
};

fn add_photo(cat: &mut Catalog, name: &str) -> PhotoId {
    let id = cat.alloc_photo_id();
    let p = Photo::new(id, Source::Demo { scene: 0 }, name, "demo", 100, 100, "2026-12-06T00:00:00Z");
    cat.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id
}

fn sample_report(subject_focus: f32, misfire: f32, under: f32, over: f32, doc: f32, overall: f32, faces: Vec<FaceCullScore>) -> CullReport {
    let mut r = CullReport {
        version: CULL_REPORT_VERSION,
        content_stamp: Some("demo:0".into()),
        subject_focus,
        frame_focus: subject_focus,
        face_aware: !faces.is_empty(),
        eye_focus: None,
        eyes: EyesState::None,
        misfire,
        underexposed: under,
        overexposed: over,
        document: doc,
        clipped: 0.01,
        aesthetic: 7.0,
        overall,
        burst_group: None,
        burst_best: false,
        signature_q: vec![128; 64],
        faces,
        auto_badge: CullBadge::Review,
        manual: None,
        reasons: CullReasons::default(),
        thresholds: CullThresholds::default(),
    };
    r.evaluate(CullThresholds::default());
    r
}

fn face(main_subject: bool, face_sharpness: f32, eye_sharpness: Option<f32>, eyes: EyesState) -> FaceCullScore {
    FaceCullScore {
        rect: [0.2, 0.2, 0.5, 0.5],
        person: None,
        main_subject,
        face_sharpness,
        eye_sharpness,
        eyes,
        eye_openness: match eyes {
            EyesState::Open => Some(0.8),
            EyesState::Closed => Some(0.05),
            _ => None,
        },
        sunglasses: false,
        from_eye_model: false,
    }
}

#[test]
fn evaluate_thresholds_and_main_subject_eyes() {
    let faces = vec![face(true, 78.0, Some(72.0), EyesState::Open), face(false, 50.0, Some(20.0), EyesState::Closed)];
    let mut r = sample_report(78.0, 5.0, 5.0, 5.0, 2.0, 82.0, faces);
    // Main subject only (default): background person's blink is ignored -> Select
    assert_eq!(r.auto_badge, CullBadge::Select);
    assert_eq!(r.eyes, EyesState::Open);
    assert_eq!(r.eye_focus, Some(72.0));

    // Include everyone: background person's closed + soft eyes trigger Reject
    r.evaluate(CullThresholds { main_subjects_only: false, ..Default::default() });
    assert_eq!(r.auto_badge, CullBadge::Reject);
    assert_eq!(r.eyes, EyesState::Closed);
    assert!(r.reasons.closed_eyes && r.reasons.soft_eyes);

    // Uncertain eyes on main subject yield Review (not hard Reject)
    let mut u = sample_report(75.0, 5.0, 5.0, 5.0, 2.0, 80.0, vec![face(true, 75.0, Some(70.0), EyesState::Uncertain)]);
    assert_eq!(u.auto_badge, CullBadge::Review);
    assert!(u.reasons.eyes_uncertain && !u.reasons.closed_eyes);
    u.evaluate(CullThresholds { require_eyes_open: false, ..Default::default() });
    assert_eq!(u.auto_badge, CullBadge::Select);
}

#[test]
fn manual_override_and_cleared_survive_reevaluation() {
    let mut r = sample_report(15.0, 90.0, 5.0, 5.0, 2.0, 12.0, vec![]);
    assert_eq!(r.effective_badge(), Some(CullBadge::Reject));
    r.manual = Some(CullOverride::Select);
    r.evaluate(CullThresholds { subject_focus: 80.0, ..Default::default() });
    assert_eq!(r.auto_badge, CullBadge::Reject);
    assert_eq!(r.effective_badge(), Some(CullBadge::Select));

    r.manual = Some(CullOverride::Cleared);
    r.evaluate(CullThresholds::default());
    assert_eq!(r.effective_badge(), None);
    assert_eq!(r.badge_key(), "cleared");
}

#[test]
fn op_set_cull_report_round_trips_and_undoes() {
    let mut cat = Catalog::new();
    let id = add_photo(&mut cat, "keeper.jpg");
    let report = sample_report(80.0, 2.0, 3.0, 4.0, 1.0, 85.0, vec![face(true, 80.0, Some(76.0), EyesState::Open)]);
    let undo = cat.apply(Op::SetCullReport { id, report: Some(Box::new(report.clone())) }).unwrap();
    assert_eq!(cat.photo(id).unwrap().cull_report.as_deref(), Some(&report));
    assert!(cat.any_cull_scanned());
    assert_eq!(cat.cull_scanned(), 1);

    let snap = cat.to_snapshot();
    let restored = Catalog::from_snapshot(&snap).unwrap();
    assert_eq!(restored.photo(id).unwrap().cull_report.as_deref(), Some(&report));

    cat.apply(undo).unwrap();
    assert!(cat.photo(id).unwrap().cull_report.is_none());
    assert!(!cat.any_cull_scanned());
}

#[test]
fn filter_tally_and_smart_rules_cover_cull_fields() {
    let mut cat = Catalog::new();
    let a = add_photo(&mut cat, "select.jpg");
    let b = add_photo(&mut cat, "doc.jpg");
    let c = add_photo(&mut cat, "dark.jpg");
    let d = add_photo(&mut cat, "unscanned.jpg");

    let ra = sample_report(82.0, 4.0, 5.0, 5.0, 2.0, 86.0, vec![face(true, 82.0, Some(78.0), EyesState::Open)]);
    let rb = sample_report(70.0, 5.0, 2.0, 8.0, 88.0, 62.0, vec![]);
    let rc = sample_report(60.0, 10.0, 90.0, 0.0, 0.0, 40.0, vec![]);
    cat.apply(Op::SetCullReport { id: a, report: Some(Box::new(ra)) }).unwrap();
    cat.apply(Op::SetCullReport { id: b, report: Some(Box::new(rb)) }).unwrap();
    cat.apply(Op::SetCullReport { id: c, report: Some(Box::new(rc)) }).unwrap();

    let t = cat.tally(&Filter::default());
    assert_eq!((t.cull_select, t.cull_review, t.cull_reject, t.cull_cleared, t.cull_unscanned), (1, 0, 2, 0, 1));

    let f_sel = Filter { cull_badge: Some("select".into()), ..Default::default() };
    assert!(f_sel.matches(cat.photo(a).unwrap(), &cat));
    assert!(!f_sel.matches(cat.photo(b).unwrap(), &cat));

    let f_doc = Filter { cull_reason: Some("document".into()), ..Default::default() };
    assert!(f_doc.matches(cat.photo(b).unwrap(), &cat));
    assert!(!f_doc.matches(cat.photo(c).unwrap(), &cat));

    let f_exp = Filter { cull_reason: Some("exposure".into()), ..Default::default() };
    assert!(f_exp.matches(cat.photo(c).unwrap(), &cat));

    let f_un = Filter { cull_badge: Some("unscanned".into()), ..Default::default() };
    assert!(f_un.matches(cat.photo(d).unwrap(), &cat));

    let rs: RuleSet = serde_json::from_value(json!({
        "match": "all",
        "rules": [
            {"field": "cullBadge", "op": "is", "value": "select"},
            {"field": "subjectFocus", "op": "gte", "value": 75},
            {"field": "eyesState", "op": "is", "value": "open"}
        ]
    }))
    .unwrap();
    assert!(rs.check(&cat).is_empty(), "{:?}", rs.check(&cat));
    assert!(rs.matches(cat.photo(a).unwrap(), &cat));
    assert!(!rs.matches(cat.photo(b).unwrap(), &cat));
}

#[test]
fn sanitize_strips_non_finite_scores() {
    let mut r = sample_report(f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 120.0, -5.0, f32::NAN, vec![]);
    r.eye_focus = Some(f32::NAN);
    r.sanitize();
    assert_eq!(r.subject_focus, 0.0);
    assert_eq!(r.misfire, 0.0);
    assert_eq!(r.underexposed, 0.0);
    assert_eq!(r.overexposed, 100.0);
    assert_eq!(r.document, 0.0);
    assert_eq!(r.eye_focus, None);
    let mut cat = Catalog::new();
    let id = add_photo(&mut cat, "sanitized.jpg");
    cat.apply(Op::SetCullReport { id, report: Some(Box::new(r)) }).unwrap();
}
