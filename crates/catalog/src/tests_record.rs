//! The classes of a photo record, `fp`, the merges and the replacement of a photo ([`crate::record`]).

use std::collections::BTreeSet;
use std::sync::Arc;

use proptest::prelude::*;

use crate::record::{self, MergeError, fp, fp_when_added, is_unchanged, restored, updated};
use crate::*;

fn photo(id: u64) -> Photo {
    Photo::new(PhotoId(id), Source::File { path: format!("/pics/{id}.jpg") }, &format!("{id}.jpg"), "JPEG", 40, 30, "2026-01-01T00:00:00")
}

fn settings(exposure: f64) -> Arc<lcc_develop::DevelopSettings> {
    let mut d = lcc_develop::DevelopSettings::default();
    d.light.exposure = exposure;
    Arc::new(d)
}

fn step(label: &str, exposure: f64) -> HistoryStep {
    HistoryStep { label: label.into(), settings: settings(exposure), batch: None }
}

fn version(name: &str, exposure: f64, auto: bool) -> Version {
    Version { name: name.into(), created: "2026-01-02T00:00:00".into(), settings: settings(exposure), auto }
}

fn skin_analysis() -> lcc_develop::SkinAnalysis {
    let s = lcc_develop::DevelopSettings::default();
    lcc_develop::SkinAnalysis {
        area: s.skin.area,
        person: s.skin.person,
        orientation: s.orientation,
        frame: lcc_develop::AnalysisFrame::Photo,
        seg: lcc_develop::SegMask::from_logits_in(4, &[12.0; 16], [0.25, 0.2, 0.7, 0.8]),
        faces: vec![],
    }
}

fn rect(v: u8) -> lcc_meta::Rect {
    lcc_meta::Rect { x0: 0.1, y0: 0.1, x1: 0.2 + f64::from(v) / 10.0, y1: 0.3 }
}

// ---- the table: every field of Photo and Meta, its class, and a way to give it a value

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Compared,
    Restored,
    Kept,
}

struct Field {
    /// The key in the record's JSON (`meta.title` for a field of the metadata).
    name: &'static str,
    class: Class,
    /// Whether someone chose the field's class (a field nobody chose one for is compared).
    named: bool,
    /// Gives the field value `v` (1 or 2: two different, non-empty values).
    set: fn(&mut Photo, u8),
    /// The field's value as text.
    get: fn(&Photo) -> String,
}

macro_rules! f {
    ($class:ident, $named:expr, $($path:ident).+, |$p:ident, $v:ident| $set:expr) => {
        Field {
            name: stringify!($($path).+),
            class: Class::$class,
            named: $named,
            set: |$p: &mut Photo, $v: u8| $set,
            get: |p: &Photo| format!("{:?}", p.$($path).+),
        }
    };
}

fn fields() -> Vec<Field> {
    use Class::*;
    let _ = (Compared, Restored, Kept);
    vec![
        // ---- Photo
        f!(Kept, true, id, |p, v| p.id = PhotoId(7 + u64::from(v))),
        f!(Kept, true, source, |p, v| p.source = Source::File { path: format!("/moved/{v}.jpg") }),
        f!(Kept, true, file_name, |p, v| p.file_name = format!("renamed{v}.jpg")),
        f!(Kept, true, kind, |p, v| p.kind = if v == 1 { MediaKind::Raw } else { MediaKind::Video }),
        f!(Kept, true, format, |p, v| p.format = format!("F{v}")),
        f!(Kept, true, width, |p, v| p.width = 100 + u32::from(v)),
        f!(Kept, true, height, |p, v| p.height = 200 + u32::from(v)),
        f!(Kept, true, file_size, |p, v| p.file_size = 1000 + u64::from(v)),
        f!(Compared, true, captured, |p, v| p.captured = Some(format!("2020-01-0{v}T00:00:00"))),
        f!(Compared, false, captured_fallback, |p, v| p.captured_fallback = Some(format!("2019-01-0{v}T00:00:00"))),
        f!(Compared, false, imported, |p, v| p.imported = format!("2026-02-0{v}T00:00:00")),
        f!(Compared, true, rating, |p, v| p.rating = v),
        f!(Compared, true, flag, |p, v| p.flag = if v == 1 { Flag::Pick } else { Flag::Reject }),
        f!(Compared, true, label, |p, v| p.label = Some(if v == 1 { ColorLabel::Red } else { ColorLabel::Blue })),
        f!(Restored, true, develop, |p, v| p.develop = settings(f64::from(v))),
        f!(Compared, true, edited, |p, v| p.edited = Some(format!("2025-01-0{v}T00:00:00"))),
        f!(Compared, true, versions, |p, v| p.versions = vec![version("Snapshot", f64::from(v), false)]),
        f!(Compared, true, history, |p, v| p.history = vec![step("Exposure", f64::from(v))]),
        f!(Compared, true, history_cursor, |p, v| p.history_cursor = Some(usize::from(v))),
        f!(Compared, true, deleted, |p, v| p.deleted = v == 1),
        f!(Compared, true, local, |p, v| p.local = v == 1),
        f!(Kept, true, duration, |p, v| p.duration = Some(f64::from(v))),
        f!(Kept, true, as_shot_wb, |p, v| p.as_shot_wb = Some((5000.0 + f64::from(v), 1.0))),
        f!(Kept, true, content_hash, |p, v| p.content_hash = Some(format!("hash{v}"))),
        f!(Kept, true, companion_jpeg, |p, v| p.companion_jpeg = Some(format!("/c{v}.jpg"))),
        f!(Kept, true, sensor_noise, |p, v| p.sensor_noise = Some(SensorNoiseRecord { a: 0.01 * f32::from(v), b: 0.02, version: 1 })),
        f!(Kept, true, embedded_lens, |p, v| p.embedded_lens = (v == 1).then(|| Box::new(lcc_develop::EmbeddedLens::default()))),
        f!(Compared, false, copy_of, |p, v| p.copy_of = Some(PhotoId(100 + u64::from(v)))),
        f!(Compared, false, copy_name, |p, v| p.copy_name = Some(format!("Copy {v}"))),
        f!(Compared, false, import_look, |p, v| p.import_look = Some(settings(f64::from(v)))),
        f!(Compared, false, import_state, |p, v| p.import_state = Some(settings(f64::from(v)))),
        f!(Compared, true, before, |p, v| p.before = Some(settings(f64::from(v)))),
        f!(Kept, true, exported, |p, v| p.exported = Some(format!("2026-03-0{v}T00:00:00"))),
        f!(Compared, false, merge_sources, |p, v| p.merge_sources = Some(Box::new(MergeSources { shot_count: u16::from(v), ..Default::default() }))),
        f!(Kept, true, analysis, |p, v| p.analysis = Some(Analysis { sharpness: f32::from(v), ..Default::default() })),
        f!(Kept, true, cull_report, |p, v| p.cull_report =
            Some(Box::new(CullReport::manual_only(if v == 1 { CullOverride::Select } else { CullOverride::Reject })))),
        f!(Kept, true, preview_only, |p, v| p.preview_only = Some(format!("why{v}"))),
        f!(Kept, true, preview_checked, |p, v| p.preview_checked = format!("v{v}")),
        f!(Restored, true, local_baseline, |p, v| p.local_baseline = Some(u64::from(v))),
        f!(Kept, true, sha1, |p, v| p.sha1 = Some(format!("{v}").repeat(40))),
        f!(Kept, true, xmp, |p, v| p.xmp = Some(crate::XmpStamp { fingerprint: u64::from(v), ..Default::default() })),
        f!(Kept, true, embedded, |p, v| p.embedded = Some(crate::EmbeddedStamp { refused: u64::from(v), ..Default::default() })),
        f!(Kept, true, rewritten, |p, v| p.rewritten = Some(Box::new(crate::Rewritten { from: format!("from{v}"), to: format!("to{v}") }))),
        f!(Kept, true, plugin_fields, |p, v| p.plugin_fields = [("a/b".to_string(), serde_json::json!(v))].into_iter().collect()),
        f!(Compared, false, video, |p, v| p.video = Some(VideoMeta {
            duration: 10.0,
            fps_num: 25,
            fps_den: 1,
            width: 10,
            height: 10,
            codec: "h264".into(),
            has_audio: false,
            trim_in: f64::from(v),
            trim_out: None,
            poster_time: None
        })),
        // ---- Meta
        f!(Kept, true, meta.camera, |p, v| p.meta.camera = format!("Cam {v}")),
        f!(Kept, true, meta.camera_make, |p, v| p.meta.camera_make = format!("Make {v}")),
        f!(Kept, true, meta.camera_model, |p, v| p.meta.camera_model = format!("Model {v}")),
        f!(Kept, true, meta.camera_serial, |p, v| p.meta.camera_serial = format!("SN{v}")),
        f!(Kept, true, meta.lens_make, |p, v| p.meta.lens_make = format!("LMake {v}")),
        f!(Kept, true, meta.lens, |p, v| p.meta.lens = format!("Lens {v}")),
        f!(Kept, true, meta.focal_mm, |p, v| p.meta.focal_mm = Some(f32::from(v))),
        f!(Kept, true, meta.aperture, |p, v| p.meta.aperture = Some(f32::from(v))),
        f!(Kept, true, meta.shutter, |p, v| p.meta.shutter = format!("1/{v}")),
        f!(Kept, true, meta.exposure_time, |p, v| p.meta.exposure_time = Some(f64::from(v))),
        f!(Kept, true, meta.iso, |p, v| p.meta.iso = Some(100 * u32::from(v))),
        f!(Kept, true, meta.flash, |p, v| p.meta.flash = Some(v == 1)),
        f!(Kept, true, meta.exposure_bias, |p, v| p.meta.exposure_bias = Some(f32::from(v))),
        f!(Kept, true, meta.lens_range, |p, v| p.meta.lens_range = Some((24.0, 70.0 + f32::from(v)))),
        f!(Compared, true, meta.location, |p, v| p.meta.location = format!("Place {v}")),
        f!(Compared, true, meta.city, |p, v| p.meta.city = format!("City {v}")),
        f!(Compared, true, meta.state, |p, v| p.meta.state = format!("State {v}")),
        f!(Compared, true, meta.country, |p, v| p.meta.country = format!("Country {v}")),
        f!(Compared, true, meta.country_code, |p, v| p.meta.country_code = format!("C{v}")),
        f!(Compared, true, meta.gps, |p, v| p.meta.gps = Some((f64::from(v), 10.0))),
        f!(Compared, false, meta.gps_removed, |p, v| p.meta.gps_removed = Some((f64::from(v), 10.0))),
        f!(Compared, true, meta.title, |p, v| p.meta.title = format!("Title {v}")),
        f!(Compared, true, meta.headline, |p, v| p.meta.headline = format!("Headline {v}")),
        f!(Compared, true, meta.caption, |p, v| p.meta.caption = format!("Caption {v}")),
        f!(Compared, true, meta.description_writer, |p, v| p.meta.description_writer = format!("Writer {v}")),
        f!(Compared, true, meta.category, |p, v| p.meta.category = format!("C{v}")),
        f!(Compared, true, meta.supplemental_categories, |p, v| p.meta.supplemental_categories = vec![format!("Cat {v}")]),
        f!(Compared, true, meta.subject_code, |p, v| p.meta.subject_code = vec![format!("Code {v}")]),
        f!(Compared, true, meta.alt_text, |p, v| p.meta.alt_text = format!("Alt {v}")),
        f!(Compared, true, meta.extended_description, |p, v| p.meta.extended_description = format!("Long {v}")),
        f!(Compared, true, meta.copyright, |p, v| p.meta.copyright = format!("(c) {v}")),
        f!(Compared, true, meta.copyright_status, |p, v| p.meta.copyright_status =
            if v == 1 { CopyrightStatus::Copyrighted } else { CopyrightStatus::PublicDomain }),
        f!(Compared, true, meta.usage_terms, |p, v| p.meta.usage_terms = format!("Terms {v}")),
        f!(Compared, true, meta.copyright_url, |p, v| p.meta.copyright_url = format!("https://example.test/{v}")),
        f!(Compared, true, meta.creator, |p, v| p.meta.creator = format!("Creator {v}")),
        f!(Compared, true, meta.contact, |p, v| p.meta.contact.job_title = format!("Job {v}")),
        f!(Compared, true, meta.keywords, |p, v| p.meta.keywords = vec![format!("kw{v}")]),
        f!(Compared, true, meta.regions, |p, v| p.meta.regions =
            vec![lcc_meta::Region { rect: rect(v), kind: lcc_meta::RegionKind::Face, name: Some(format!("Person {v}")), description: None }]),
        f!(Kept, true, meta.focus, |p, v| p.meta.focus = Some(lcc_meta::FocusPoint { rect: rect(v), mode: None, area: None, tracking: None })),
        f!(Kept, true, meta.source_colour, |p, v| p.meta.source_colour =
            Some(lcc_meta::SourceColour { profile: format!("icc{v}"), ..Default::default() })),
        f!(Kept, true, meta.image_number, |p, v| p.meta.image_number = Some(u32::from(v))),
        f!(Kept, true, meta.mechanical_shutter_count, |p, v| p.meta.mechanical_shutter_count = Some(u32::from(v))),
        f!(Kept, true, meta.camera_notes, |p, v| p.meta.camera_notes = (v == 1).then(|| Box::new(lcc_meta::CameraNotes::default()))),
        f!(Kept, true, meta.maker_serial, |p, v| p.meta.maker_serial = format!("MS{v}")),
        f!(Kept, true, meta.maker_lens, |p, v| p.meta.maker_lens = Some(MakerLens { name: format!("L{v}"), profile_name: String::new() })),
    ]
}

/// A record with every field of the table at value 1.
fn full() -> Photo {
    let mut p = photo(7);
    for f in fields() {
        (f.set)(&mut p, 1);
    }
    // (a second history step and a cursor inside it)
    p.id = PhotoId(7);
    p
}

fn json_keys(p: &Photo) -> BTreeSet<String> {
    let v = serde_json::to_value(p).unwrap();
    let mut keys = BTreeSet::new();
    for (k, v) in v.as_object().unwrap() {
        if k == "meta" {
            keys.extend(v.as_object().unwrap().keys().map(|m| format!("meta.{m}")));
        } else {
            keys.insert(k.clone());
        }
    }
    keys
}

#[test]
fn the_table_names_every_field_of_photo_and_meta_once() {
    let table: Vec<&str> = fields().iter().map(|f| f.name).collect();
    let unique: BTreeSet<&str> = table.iter().copied().collect();
    assert_eq!(unique.len(), table.len(), "a field twice in the table");
    // every key the populated record writes is in the table (`plugin_fields` is never written), and the table has no other
    let mut written = json_keys(&full());
    written.remove("meta");
    written.insert("plugin_fields".into());
    let mut named: BTreeSet<String> = unique.iter().map(|s| (*s).to_string()).collect();
    named.remove("meta");
    assert_eq!(written, named, "a field that the table does not fill, or one that is not a field");
    assert_eq!(table.len(), 45 + 45, "the 46 fields of Photo less `meta`, and the 45 of Meta");
}

#[test]
fn every_field_is_in_exactly_one_class_and_the_table_names_it() {
    // the class is not stated twice: it is read from where `split` puts the field, by changing the field
    let a = full();
    for f in fields() {
        let mut changed = full();
        (f.set)(&mut changed, 2);
        assert_ne!((f.get)(&changed), (f.get)(&a), "the table's second value of {} is not another value", f.name);
        let (x, y) = (record::split(&a), record::split(&changed));
        let seen = [
            (Class::Compared, x.compared != y.compared),
            (Class::Restored, format!("{:?}", x.restored) != format!("{:?}", y.restored)),
            (Class::Kept, format!("{:?}", x.kept) != format!("{:?}", y.kept)),
        ];
        let classes: Vec<Class> = seen.iter().filter(|(_, differs)| *differs).map(|(c, _)| *c).collect();
        assert_eq!(classes, [f.class], "{}", f.name);
    }
}

#[test]
fn each_compared_field_changes_fp_and_comes_from_the_before_image() {
    let base = full();
    let empty = photo(7);
    for f in fields().into_iter().filter(|f| f.class == Class::Compared) {
        // from nothing to something, and from one value to another
        let mut from_empty = empty.clone();
        (f.set)(&mut from_empty, 1);
        assert_ne!(fp(&empty).unwrap(), fp(&from_empty).unwrap(), "{}: set on an empty record", f.name);
        let mut changed = base.clone();
        (f.set)(&mut changed, 2);
        assert_ne!(fp(&base).unwrap(), fp(&changed).unwrap(), "{}: changed", f.name);
        // and it is a change an update sees
        assert!(!is_unchanged(&base, &changed), "{}: unchanged?", f.name);
        // a restore (before-image `base`, the photo has been changed since) brings the before-image's value back
        let back = restored(&base, &changed).unwrap();
        assert_eq!((f.get)(&back), (f.get)(&base), "{}: a restore takes it from the before-image", f.name);
        assert_eq!(fp(&back).unwrap(), fp(&base).unwrap(), "{}", f.name);
    }
}

#[test]
fn each_kept_field_leaves_fp_and_comes_from_the_current_record() {
    let base = full();
    for f in fields().into_iter().filter(|f| f.class == Class::Kept) {
        let mut changed = base.clone();
        (f.set)(&mut changed, 2);
        assert_eq!(fp(&base).unwrap(), fp(&changed).unwrap(), "{}: kept, so not in fp", f.name);
        assert!(is_unchanged(&base, &changed), "{}: kept, so not an update", f.name);
        if f.name == "id" {
            // (a planned record is hashed before it has its id; but a record is never put on another photo)
            assert_eq!(restored(&base, &changed), Err(MergeError::DifferentPhotos { from: base.id, current: changed.id }));
            assert_eq!(updated(&base, &changed), Err(MergeError::DifferentPhotos { from: base.id, current: changed.id }));
            continue;
        }
        let back = restored(&base, &changed).unwrap();
        assert_eq!((f.get)(&back), (f.get)(&changed), "{}: a restore keeps the current value", f.name);
        assert_ne!((f.get)(&back), (f.get)(&base), "{}", f.name);
        // an update keeps it as well
        let up = updated(&base, &changed).unwrap();
        assert_eq!((f.get)(&up), (f.get)(&changed), "{}: an update keeps the current value", f.name);
    }
}

#[test]
fn the_restored_fields_come_from_the_before_image_and_are_not_compared() {
    let base = full();
    for f in fields().into_iter().filter(|f| f.class == Class::Restored) {
        let mut changed = base.clone();
        (f.set)(&mut changed, 2);
        assert_eq!(fp(&base).unwrap(), fp(&changed).unwrap(), "{}: restored but not compared", f.name);
        let back = restored(&base, &changed).unwrap();
        assert_eq!((f.get)(&back), (f.get)(&base), "{}: put back from the before-image", f.name);
    }
}

#[test]
fn develop_is_guarded_by_edited_history_and_the_cursor_and_local_baseline_by_local() {
    let base = full();
    // develop alone: the app's own rewrite (an analysis, a lens refresh): not "changed since"
    let mut auto = base.clone();
    auto.develop = settings(9.0);
    assert_eq!(fp(&base).unwrap(), fp(&auto).unwrap());
    // a user's edit sets `edited` and adds a History step with the new settings: changed
    let mut user = auto.clone();
    user.edited = Some("2026-06-06T00:00:00".into());
    assert_ne!(fp(&base).unwrap(), fp(&user).unwrap(), "edited stands guard");
    let mut user = auto.clone();
    user.history.push(step("Exposure", 9.0));
    assert_ne!(fp(&base).unwrap(), fp(&user).unwrap(), "history stands guard");
    let mut user = auto.clone();
    user.history_cursor = Some(0);
    assert_ne!(fp(&base).unwrap(), fp(&user).unwrap(), "history_cursor stands guard");
    // and the restore puts the whole edit back
    assert_eq!(restored(&base, &user).unwrap().develop, base.develop);
    // local_baseline: a Local record's fingerprint, guarded by `local`
    let mut moved = base.clone();
    moved.local_baseline = Some(99);
    assert_eq!(fp(&base).unwrap(), fp(&moved).unwrap());
    moved.local = !base.local;
    assert_ne!(fp(&base).unwrap(), fp(&moved).unwrap(), "local stands guard");
    assert_eq!(restored(&base, &moved).unwrap().local_baseline, base.local_baseline);
}

#[test]
fn a_field_nobody_chose_a_class_for_is_compared() {
    // pinned here so that a change is seen
    let unnamed: Vec<&str> = fields().iter().filter(|f| !f.named).map(|f| f.name).collect();
    assert_eq!(
        unnamed,
        ["captured_fallback", "imported", "copy_of", "copy_name", "import_look", "import_state", "merge_sources", "video", "meta.gps_removed"]
    );
    assert!(fields().iter().filter(|f| !f.named).all(|f| f.class == Class::Compared));
}

#[test]
fn automatic_versions_are_ignored_and_a_renamed_or_updated_one_is_not() {
    let mut base = full();
    base.versions = vec![version("Lightroom", 1.0, false)];
    let mut with_auto = base.clone();
    with_auto.versions.push(version("Auto 1", 3.0, true));
    with_auto.versions.insert(0, version("Auto 0", 4.0, true));
    assert_eq!(fp(&base).unwrap(), fp(&with_auto).unwrap(), "an automatic version is added");
    assert!(is_unchanged(&base, &with_auto));
    // the user renames it: `auto` is cleared (the app's rule), so it is an ordinary version now
    let mut renamed = with_auto.clone();
    if let Some(v) = renamed.versions.iter_mut().find(|v| v.name == "Auto 1") {
        v.name = "Mine".into();
        v.auto = false;
    }
    assert_ne!(fp(&base).unwrap(), fp(&renamed).unwrap());
    assert!(!is_unchanged(&base, &renamed));
    // the user updates one (new settings, `auto` cleared)
    let mut updated_one = with_auto.clone();
    if let Some(v) = updated_one.versions.iter_mut().find(|v| v.name == "Auto 0") {
        v.settings = settings(5.0);
        v.auto = false;
    }
    assert_ne!(fp(&base).unwrap(), fp(&updated_one).unwrap());
    // a non-automatic version changed is a change, by name and by settings
    let mut other = base.clone();
    other.versions[0].name = "Lightroom 2".into();
    assert_ne!(fp(&base).unwrap(), fp(&other).unwrap());
    let mut other = base.clone();
    other.versions[0].settings = settings(2.0);
    assert_ne!(fp(&base).unwrap(), fp(&other).unwrap());
    // a restore brings back the before-image's list: with the automatic ones it had
    let back = restored(&with_auto, &renamed).unwrap();
    assert_eq!(back.versions, with_auto.versions);
}

#[test]
fn matched_and_unchanged_compares_snapshots_by_name_and_settings_not_by_created() {
    let mut live = full();
    live.versions = vec![version("Lightroom", 1.0, false)];
    let mut merged = live.clone();
    merged.versions[0].created = "2026-12-22T10:00:00".into();
    assert!(is_unchanged(&live, &merged), "the import time of a snapshot is not a change");
    assert_ne!(fp(&live).unwrap(), fp(&merged).unwrap(), "but fp is of the record: `created` is in it");
    // settings that differ only by an analysis are the same snapshot
    let mut with_analysis = lcc_develop::DevelopSettings::default();
    with_analysis.light.exposure = 1.0;
    with_analysis.skin_analysis = Some(skin_analysis());
    merged.versions[0].settings = Arc::new(with_analysis);
    assert!(is_unchanged(&live, &merged));
    // develop is by `same_ignoring_analyses`
    let mut d = (*live.develop).clone();
    d.skin_analysis = Some(skin_analysis());
    merged.develop = Arc::new(d);
    assert!(is_unchanged(&live, &merged));
    merged.develop = settings(5.0);
    assert!(!is_unchanged(&live, &merged), "develop changed");
    // kept fields are not looked at
    let mut kept = live.clone();
    kept.file_size = 1;
    kept.meta.iso = Some(3200);
    assert!(is_unchanged(&live, &kept));
}

// ---- gps_removed, history

#[test]
fn an_update_sets_gps_removed_by_the_rule_of_set_meta() {
    // the rule, for the four cases of (was, now)
    let a = Some((1.0, 2.0));
    let b = Some((3.0, 4.0));
    assert_eq!(Meta::gps_removed_after(a, b, None), None, "a position set forgets the mark");
    assert_eq!(Meta::gps_removed_after(a, b, b), None);
    assert_eq!(Meta::gps_removed_after(a, None, None), a, "a position cleared is remembered");
    assert_eq!(Meta::gps_removed_after(None, None, b), b, "nothing changed keeps the mark");
    assert_eq!(Meta::gps_removed_after(None, b, a), None);
    // the same rule through the catalog and through the merge
    for (was, now, mark) in [(a, b, None), (a, None, None), (None, None, b), (None, b, a), (None, None, None), (a, a, None)] {
        let mut live = photo(1);
        live.meta.gps = was;
        live.meta.gps_removed = mark;
        let mut planned = live.clone();
        planned.meta.gps = now;
        planned.meta.gps_removed = Some((9.0, 9.0)); // (the source says nothing of the mark: whatever it holds is not used)
        let merged = updated(&planned, &live).unwrap();
        let mut c = Catalog::new();
        c.apply(Op::AddPhoto { photo: Box::new(live.clone()) }).unwrap();
        c.apply(Op::SetMeta { id: live.id, meta: Box::new(planned.meta.clone()) }).unwrap();
        let via_op = c.photo(live.id).unwrap().meta.gps_removed;
        assert_eq!(merged.meta.gps_removed, via_op, "was {was:?} now {now:?} mark {mark:?}");
    }
    // a restore puts the before-image's mark back as it was
    let mut before = photo(1);
    before.meta.gps = None;
    before.meta.gps_removed = a;
    let mut live = before.clone();
    live.meta.gps = b;
    live.meta.gps_removed = None;
    assert_eq!(restored(&before, &live).unwrap().meta.gps_removed, a);
}

#[test]
fn the_merges_trim_history_as_add_photo_does_and_fp_is_taken_after() {
    let mut before = photo(1);
    before.history = (0..HISTORY_LIMIT + 5).map(|i| step(&format!("s{i}"), i as f64)).collect();
    before.history_cursor = Some(HISTORY_LIMIT + 2);
    let live = photo(1);
    for merged in [updated(&before, &live).unwrap(), restored(&before, &live).unwrap()] {
        assert_eq!(merged.history.len(), HISTORY_LIMIT);
        assert_eq!(merged.history_cursor, Some(HISTORY_LIMIT - 3));
        assert_eq!(merged.history.first().map(|s| s.label.as_str()), Some("s5"));
        // what the catalog holds after AddPhoto of it is the same record, and so has the same fp
        let mut c = Catalog::new();
        c.apply(Op::AddPhoto { photo: Box::new(merged.clone()) }).unwrap();
        let held = c.photo(PhotoId(1)).unwrap();
        assert_eq!(**held, merged);
        assert_eq!(fp(&merged).unwrap(), fp(held).unwrap());
    }
    // fp of a record about to be added: after the cut, and the same one function (`trim_history`) does it
    assert_ne!(fp(&before).unwrap(), fp_when_added(&before).unwrap());
    let mut c = Catalog::new();
    c.apply(Op::AddPhoto { photo: Box::new(before.clone()) }).unwrap();
    assert_eq!(fp_when_added(&before).unwrap(), fp(c.photo(PhotoId(1)).unwrap()).unwrap());
    // at the limit and just over it (the boundary: `>` and not `>=`)
    for (n, cut) in [(HISTORY_LIMIT - 1, false), (HISTORY_LIMIT, false), (HISTORY_LIMIT + 1, true)] {
        let mut p = photo(2);
        p.history = (0..n).map(|i| step(&format!("s{i}"), i as f64)).collect();
        assert_eq!(fp(&p).unwrap() != fp_when_added(&p).unwrap(), cut, "{n} steps");
    }
}

// ---- the hash

#[test]
fn the_hash_of_a_fixed_record_is_pinned() {
    // A record built only from constants (nothing from the clock, the file system or an id counter). If this fails the
    // encoding or the classes changed: every `fp` stored by an earlier build now reads as "changed since". Change the number
    // only on purpose, and say so in the release note.
    let mut p = Photo::new(PhotoId(42), Source::File { path: "/pics/a.nef".into() }, "a.nef", "NEF", 6000, 4000, "2026-01-01T00:00:00");
    p.rating = 3;
    p.flag = Flag::Pick;
    p.label = Some(ColorLabel::Green);
    p.captured = Some("2025-07-04T12:30:00".into());
    p.edited = Some("2026-01-02T00:00:00".into());
    p.meta.title = "Pier".into();
    p.meta.keywords = vec!["sea".into(), "pier".into()];
    p.meta.gps = Some((52.5, -1.25));
    p.meta.iso = Some(100); // kept: not in the value
    p.history = vec![step("Exposure +1", 1.0)];
    p.versions = vec![version("Lightroom", 1.0, false), version("auto", 2.0, true)];
    // (a constant too, not the process that new photos get, which moves on without a stored record changing)
    let process = lcc_develop::ProcessVersion(16);
    Arc::make_mut(&mut p.develop).process = process;
    p.history.iter_mut().for_each(|h| Arc::make_mut(&mut h.settings).process = process);
    p.versions.iter_mut().for_each(|v| Arc::make_mut(&mut v.settings).process = process);
    assert_eq!(fp(&p).unwrap(), 0xa0da_1788_7673_a979, "{:#018x}", fp(&p).unwrap());
}

#[test]
fn the_hash_does_not_depend_on_a_checkpoint_in_progress_or_on_arc_sharing() {
    let p = full();
    let plain = fp(&p).unwrap();
    // settings shared or not: the same value
    let mut shared = p.clone();
    shared.import_state = Some(shared.develop.clone());
    let mut copied = p.clone();
    copied.import_state = Some(Arc::new((*copied.develop).clone()));
    assert_eq!(fp(&shared).unwrap(), fp(&copied).unwrap());
    // inside the scope that a checkpoint writes settings by reference in, the value is the same
    let (inside, _) = crate::settings_ref::encode_scope(Arc::new(|_| false), || fp(&p).unwrap());
    assert_eq!(plain, inside);
}

#[test]
fn nan_and_negative_zero_in_a_record_hash_as_one_value_each() {
    let mut a = full();
    let mut b = full();
    (a.meta.gps, b.meta.gps) = (Some((0.0, 1.0)), Some((-0.0, 1.0)));
    assert_eq!(fp(&a).unwrap(), fp(&b).unwrap(), "-0.0 is 0.0");
    (a.meta.gps, b.meta.gps) = (Some((f64::NAN, 1.0)), Some((-f64::NAN, 1.0)));
    assert_eq!(fp(&a).unwrap(), fp(&b).unwrap(), "NaN is NaN");
    assert_ne!(fp(&a).unwrap(), fp(&full()).unwrap());
}

#[test]
fn a_record_read_back_from_its_json_has_the_same_hash() {
    // an older build's record: the fields it did not have are read as their defaults, and the hash is of the record
    let p = full();
    let v = serde_json::to_value(&p).unwrap();
    let back: Photo = serde_json::from_value(v.clone()).unwrap();
    assert_eq!(fp(&p).unwrap(), fp(&back).unwrap());
    let mut p = p;
    p.plugin_fields.clear(); // (never written)
    let mut old = v;
    for key in ["sensor_noise", "companion_jpeg", "merge_sources", "history_cursor", "local"] {
        old.as_object_mut().unwrap().remove(key);
    }
    let old: Photo = serde_json::from_value(old).unwrap();
    let mut expected = p.clone();
    (expected.sensor_noise, expected.companion_jpeg, expected.merge_sources, expected.history_cursor, expected.local) =
        (None, None, None, None, false);
    assert_eq!(old, expected);
    assert_eq!(fp(&old).unwrap(), fp(&expected).unwrap());
}

// ---- replacing a photo

/// The two catalogs hold the same records, counters and tables (the revision counts ops applied, so it differs after any).
fn assert_same(now: &Catalog, before: &Catalog) {
    let mut now = now.clone();
    assert_ne!(now.revision, before.revision, "ops were applied, so the revision moved on");
    now.revision = before.revision;
    assert_eq!(&now, before);
}

fn catalog_with_membership() -> (Catalog, [PhotoId; 4]) {
    let mut c = Catalog::new();
    let ids: Vec<PhotoId> = (1..=4)
        .map(|i| {
            let id = c.alloc_photo_id();
            c.apply(Op::AddPhoto { photo: Box::new(photo(id.0)) }).unwrap();
            assert_eq!(id.0, i);
            id
        })
        .collect();
    let a = c.alloc_album_id();
    c.apply(Op::AddAlbum { album: Album::new(a, "A") }).unwrap();
    c.apply(Op::SetAlbumPhotos { id: a, photos: vec![ids[2], ids[1], ids[3]] }).unwrap();
    c.apply(Op::SetAlbumPhotoOrder { id: a, order: vec![ids[3], ids[2], ids[1]] }).unwrap();
    c.apply(Op::SetAlbumCover { id: a, cover: Some(ids[1]) }).unwrap();
    let s = c.alloc_stack_id();
    c.apply(Op::AddStack { stack: Stack { id: s, photos: vec![ids[1], ids[0]], collapsed: true } }).unwrap();
    c.apply(Op::SetPreview { id: ids[1], entry: Some(PreviewEntry { size: 256, one_to_one: false, settings_hash: 9, built_at: "2026".into() }) })
        .unwrap();
    c.apply(Op::SetRemote {
        photo: ids[1],
        service: "svc".into(),
        account_id: "acct".into(),
        record: Some(Box::new(RemoteIdentity {
            photo_id: ids[1],
            service: "svc".into(),
            account_id: "acct".into(),
            remote_id: "r1".into(),
            remote_checksum: None,
            remote_updated_at: None,
            last_synced_at: None,
            sync_state: SyncState::default(),
        })),
    })
    .unwrap();
    // a virtual copy of the photo that is replaced
    let mut copy = photo(5);
    copy.copy_of = Some(ids[1]);
    c.apply(Op::AddPhoto { photo: Box::new(copy) }).unwrap();
    (c, [ids[0], ids[1], ids[2], ids[3]])
}

#[test]
fn replacing_a_photo_keeps_albums_stacks_order_cover_previews_links_and_copies_and_its_inverse_restores_all() {
    let (mut c, ids) = catalog_with_membership();
    let target = ids[1];
    let before_catalog = c.clone();
    let mut merged = (**c.photo(target).unwrap()).clone();
    merged.rating = 5;
    merged.meta.title = "Replaced".into();
    let op = c.replace_photo_ops(merged.clone()).unwrap();
    let inverse = c.apply(op).unwrap();
    assert_eq!(c.photo(target).map(|p| (p.rating, p.meta.title.clone())), Some((5, "Replaced".to_string())));
    for album in before_catalog.albums() {
        let now = c.album(album.id).unwrap();
        assert_eq!(now.photos, album.photos, "membership and its order");
        assert_eq!(now.photo_order, album.photo_order, "custom order");
        assert_eq!(now.cover, album.cover, "cover");
    }
    for stack in before_catalog.stacks() {
        assert_eq!(c.stack(stack.id), Some(stack), "members, top and collapsed");
        assert_eq!(c.stack_of(target).map(|s| s.id), Some(stack.id));
    }
    assert_eq!(c.albums_of(target), before_catalog.albums_of(target));
    assert_eq!(c.preview_entry(target), before_catalog.preview_entry(target), "previews index");
    assert_eq!(c.remote.keys_of(target).len(), 1, "remote links");
    assert_eq!(c.photo(PhotoId(5)).map(|p| p.copy_of), Some(Some(target)), "the copy still points at its master");
    // the inverse brings the catalog back exactly
    c.apply(inverse).unwrap();
    assert_same(&c, &before_catalog);
    // and the whole thing again in a batch with other ops (the chunk's batch), failing midway: rolled back
    let mut other = (**c.photo(ids[2]).unwrap()).clone();
    other.rating = 2;
    let batch =
        Op::Batch { ops: vec![c.replace_photo_ops(merged).unwrap(), c.replace_photo_ops(other).unwrap(), Op::RemovePhoto { id: PhotoId(999) }] };
    assert!(c.apply(batch).is_err());
    assert_same(&c, &before_catalog);
}

#[test]
fn replacing_a_photo_that_is_not_there_is_refused() {
    let (c, _) = catalog_with_membership();
    assert_eq!(c.replace_photo_ops(photo(77)).unwrap_err(), CatalogError::NoPhoto(PhotoId(77)));
}

#[test]
fn replacing_a_photo_changes_what_it_says_and_the_keyword_index_follows() {
    let (mut c, ids) = catalog_with_membership();
    let mut merged = (**c.photo(ids[0]).unwrap()).clone();
    merged.meta.keywords = vec!["harbour".into()];
    let op = c.replace_photo_ops(merged).unwrap();
    c.apply(op).unwrap();
    assert!(c.photo(ids[0]).unwrap().meta.keywords.contains(&"harbour".to_string()));
    assert!(c.keyword_tree().iter().any(|k| k.name == "harbour"), "the keyword list sees the new keyword");
}

// ---- a restore, as a property

fn arb_photo(id: u64) -> impl Strategy<Value = Photo> {
    (
        0u8..=5,
        any::<bool>(),
        "[a-z]{0,6}",
        proptest::collection::vec("[a-z]{1,4}", 0..4),
        proptest::option::of((-90i32..90, -180i32..180)),
        proptest::option::of("[a-z0-9/]{1,10}"),
        (1u32..9000, 1u32..9000, 0u64..10_000_000),
        proptest::option::of(1u32..6400),
        proptest::collection::vec((0.0f64..4.0, any::<bool>()), 0..4),
        0.0f64..2.0,
        proptest::option::of(0usize..3),
        any::<bool>(),
    )
        .prop_map(move |(rating, pick, title, keywords, gps, path, dims, iso, versions, exposure, cursor, deleted)| {
            let mut p = photo(id);
            p.rating = rating;
            p.flag = if pick { Flag::Pick } else { Flag::None };
            p.meta.title = title;
            p.meta.keywords = keywords;
            p.meta.gps = gps.map(|(a, b)| (f64::from(a), f64::from(b)));
            if let Some(path) = path {
                p.source = Source::File { path: format!("/{path}") };
            }
            (p.width, p.height, p.file_size) = dims;
            p.meta.iso = iso;
            p.versions = versions.into_iter().enumerate().map(|(i, (e, auto))| version(&format!("v{i}"), e, auto)).collect();
            p.develop = settings(exposure);
            p.history = vec![step("a", exposure), step("b", exposure + 1.0)];
            p.history_cursor = cursor;
            p.deleted = deleted;
            p
        })
}

proptest! {
    #[test]
    fn a_restore_gives_the_before_images_compared_fields_and_the_current_kept_ones(before in arb_photo(9), current in arb_photo(9), kept_only in arb_photo(9)) {
        let back = restored(&before, &current).unwrap();
        let (b, c, r) = (record::split(&before), record::split(&current), record::split(&back));
        prop_assert_eq!(r.compared, b.compared);
        prop_assert_eq!(&r.restored.develop, &b.restored.develop);
        prop_assert_eq!(fp(&back).unwrap(), fp(&before).unwrap());
        prop_assert_eq!(format!("{:?}", r.kept), format!("{:?}", c.kept));
        // after any change of kept fields only, the result is the same compared part
        let mut moved = current.clone();
        let k = record::split(&kept_only).kept;
        moved.source = k.source.clone();
        moved.width = *k.width;
        moved.height = *k.height;
        moved.file_size = *k.file_size;
        moved.meta.iso = *k.meta.iso;
        let back_moved = restored(&before, &moved).unwrap();
        prop_assert_eq!(fp(&back_moved).unwrap(), fp(&before).unwrap());
        prop_assert_eq!(&back_moved.source, &moved.source);
        prop_assert_eq!(back_moved.width, moved.width);
        prop_assert_eq!(back_moved.meta.iso, moved.meta.iso);
        // restoring twice is the same as once
        prop_assert_eq!(restored(&before, &back).unwrap(), back);
    }

    #[test]
    fn an_update_of_an_unchanged_photo_is_unchanged(live in arb_photo(3)) {
        let merged = updated(&live, &live).unwrap();
        prop_assert!(is_unchanged(&live, &merged));
        prop_assert_eq!(fp(&live).unwrap(), fp(&merged).unwrap());
    }
}

/// What is kept of where the photos' files are is out of date after a relink, a rename and their undo, and after nothing else.
#[test]
fn the_catalog_says_when_a_photo_was_given_another_file() {
    let mut c = Catalog::new();
    c.apply(Op::AddPhoto { photo: Box::new(photo(1)) }).unwrap();
    let at = c.files_changed_at();
    c.apply(Op::SetRating { id: PhotoId(1), rating: 3 }).unwrap();
    assert_eq!(c.files_changed_at(), at);
    let relink = |path: &str| Op::Relink { id: PhotoId(1), file_name: "b.jpg".into(), source: Source::File { path: path.into() }, format: None };
    // one that is refused with its batch leaves no trace: the next one that goes through is told apart from what was seen here
    let refused = Op::Batch { ops: vec![relink("/x/b.jpg"), Op::SetRating { id: PhotoId(99), rating: 1 }] };
    assert!(c.apply(refused).is_err());
    let seen = c.files_changed_at();
    assert_eq!(seen, at);
    let undo = c.apply(relink("/x/b.jpg")).unwrap();
    let relinked = c.files_changed_at();
    assert_ne!(relinked, seen);
    c.apply(undo).unwrap();
    let undone = c.files_changed_at();
    assert_ne!(undone, relinked);
    c.apply(Op::SetFile { id: PhotoId(1), file_name: "c.jpg".into(), source: Source::File { path: "/x/c.jpg".into() } }).unwrap();
    assert_ne!(c.files_changed_at(), undone);
}
