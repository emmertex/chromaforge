//! Evicting untouched Local browse records (`crate::local`).

use std::collections::HashSet;
use std::sync::Arc;

use lcc_develop::DevelopSettings;

use crate::*;

const OLD: &str = "2026-08-01T10:00:00";
const NOW: &str = "2026-10-05T10:00:00";

fn local(c: &mut Catalog, folder: &str, i: u32) -> PhotoId {
    let id = c.alloc_photo_id();
    let mut p = Photo::new(id, Source::File { path: format!("/pics/{folder}/IMG_{i}.JPG") }, &format!("IMG_{i}.JPG"), "JPEG", 60, 40, OLD);
    p.meta.camera = "Cam".into();
    p.meta.creator = "From EXIF".into(); // EXIF metadata is baseline, not a user edit
    p.focal_and_wb_for_test();
    p.local = true;
    p.set_local_baseline();
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id
}

impl Photo {
    fn focal_and_wb_for_test(&mut self) {
        self.meta.focal_mm = Some(35.3);
        self.as_shot_wb = Some((5123.4, 3.1));
    }
}

fn browsed(c: &mut Catalog, folder: &str, at: &str) {
    c.apply(Op::SetBrowsed { folder: format!("/pics/{folder}"), at: Some(at.into()) }).unwrap();
}

fn plan(c: &Catalog, days: u32) -> ForgetPlan {
    c.forget_local_plan(NOW, days, &|_| false)
}

fn run(c: &mut Catalog, days: u32) -> ForgetPlan {
    let p = plan(c, days);
    for op in p.ops() {
        c.apply(op).unwrap();
    }
    p
}

#[test]
fn untouched_records_of_old_folders_are_forgotten() {
    let mut c = Catalog::new();
    let old: Vec<_> = (0..5).map(|i| local(&mut c, "old", i)).collect();
    let recent: Vec<_> = (0..3).map(|i| local(&mut c, "recent", i)).collect();
    browsed(&mut c, "old", OLD);
    browsed(&mut c, "recent", "2026-10-01T09:00:00");
    // a library photo in the old folder is never a candidate
    let lib = c.alloc_photo_id();
    let mut p = Photo::new(lib, Source::File { path: "/pics/old/LIB.JPG".into() }, "LIB.JPG", "JPEG", 6, 4, OLD);
    p.set_local_baseline();
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();

    let dry = plan(&c, 30);
    assert_eq!((dry.local, dry.evict.len(), dry.kept_recent), (8, 5, 3), "{dry:?}");
    assert_eq!(dry.evict, old);
    assert_eq!(c.len(), 9, "a plan changes nothing");
    let done = run(&mut c, 30);
    assert_eq!(done.evict.len(), 5);
    assert!(old.iter().all(|id| c.photo(*id).is_none()));
    assert!(recent.iter().all(|id| c.photo(*id).is_some()));
    assert!(c.photo(lib).is_some());
    // the folder has no Local records left: its time goes
    assert_eq!(done.unstamp, vec!["/pics/old".to_string()]);
    assert_eq!(c.last_browsed("/pics/old"), None);
    assert_eq!(c.last_browsed("/pics/recent/"), Some("2026-10-01T09:00:00"));
    // 0 days = never
    browsed(&mut c, "recent", OLD);
    assert!(plan(&c, 0).evict.is_empty());
    assert_eq!(plan(&c, 30).evict.len(), 3);
}

#[test]
fn any_user_change_keeps_a_record() {
    type Change = Box<dyn Fn(&mut Catalog, PhotoId)>;
    let set = |f: fn(&mut Photo)| -> Change {
        Box::new(move |c: &mut Catalog, id: PhotoId| {
            let mut p = (**c.photo(id).unwrap()).clone();
            f(&mut p);
            c.apply(Op::RemovePhoto { id }).unwrap();
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        })
    };
    let op = |f: fn(PhotoId) -> Op| -> Change { Box::new(move |c: &mut Catalog, id: PhotoId| drop(c.apply(f(id)).unwrap())) };
    let edited = || {
        let mut d = DevelopSettings::default();
        d.light.exposure = 0.3;
        Arc::new(d)
    };
    let changes: Vec<(&str, Change)> = vec![
        ("rating", op(|id| Op::SetRating { id, rating: 3 })),
        ("flag", op(|id| Op::SetFlag { id, flag: Flag::Reject })),
        ("label", op(|id| Op::SetLabel { id, label: Some(ColorLabel::Red) })),
        ("develop", Box::new(move |c, id| drop(c.apply(Op::SetDevelop { id, settings: edited(), label: "Exposure".into(), edited: None }).unwrap()))),
        ("crop", set(|p| Arc::make_mut(&mut p.develop).crop.flip_h = true)),
        (
            "history only",
            Box::new(|c, id| {
                let step = HistoryStep { label: "Reset".into(), settings: Arc::new(DevelopSettings::default()), batch: None };
                drop(c.apply(Op::PushHistory { id, step }).unwrap())
            }),
        ),
        ("versions", set(|p| p.versions.push(Version { name: "v".into(), created: NOW.into(), settings: p.develop.clone(), auto: false }))),
        ("title", set(|p| p.meta.title = "T".into())),
        ("caption", set(|p| p.meta.caption = "C".into())),
        ("keywords", set(|p| p.meta.keywords.push("k".into()))),
        ("location", set(|p| p.meta.city = "Oslo".into())),
        ("gps", set(|p| p.meta.gps = Some((1.0, 2.0)))),
        ("copyright", set(|p| p.meta.copyright = "© me".into())),
        ("creator edit", set(|p| p.meta.creator = "Me".into())),
        ("capture time", op(|id| Op::SetCaptured { id, captured: Some("2020-01-01T00:00:00".into()) })),
        ("rename", set(|p| p.file_name = "renamed.JPG".into())),
        ("culling", op(|id| Op::SetAnalysis { id, analysis: Some(Analysis::default()) })),
        ("deleted", op(|id| Op::SetDeleted { id, deleted: true })),
        ("pick", op(|id| Op::SetFlag { id, flag: Flag::Pick })),
        (
            "album",
            Box::new(|c, id| {
                let a = c.alloc_album_id();
                let mut al = Album::new(a, "A");
                al.photos.push(id);
                drop(c.apply(Op::AddAlbum { album: al }).unwrap())
            }),
        ),
        (
            "stack",
            Box::new(|c, id| {
                let other = local(c, "elsewhere", 99);
                let s = c.alloc_stack_id();
                drop(c.apply(Op::AddStack { stack: Stack { id: s, photos: vec![id, other], collapsed: false } }).unwrap())
            }),
        ),
        (
            "virtual copy",
            Box::new(|c, id| {
                let mut v = (**c.photo(id).unwrap()).clone();
                v.id = c.alloc_photo_id();
                v.copy_of = Some(id);
                v.copy_name = Some("Copy 1".into());
                v.local = false;
                drop(c.apply(Op::AddPhoto { photo: Box::new(v) }).unwrap())
            }),
        ),
    ];
    for (what, change) in changes {
        let mut c = Catalog::new();
        let id = local(&mut c, "old", 1);
        let control = local(&mut c, "old", 2);
        browsed(&mut c, "old", OLD);
        change(&mut c, id);
        let p = plan(&c, 30);
        assert_eq!(p.evict, vec![control], "{what}: {p:?}");
        assert_eq!(p.kept_touched + p.kept_in_use, 1, "{what}: {p:?}");
        // the stamp stays: a record in the folder remains
        assert!(p.unstamp.is_empty(), "{what}");
    }
    // a change undone (back to the browse state) is untouched again
    let mut c = Catalog::new();
    let id = local(&mut c, "old", 1);
    browsed(&mut c, "old", OLD);
    let inv = c.apply(Op::SetRating { id, rating: 2 }).unwrap();
    assert!(plan(&c, 30).evict.is_empty());
    c.apply(inv).unwrap();
    assert_eq!(plan(&c, 30).evict, vec![id]);
}

/// Catalogs from before last-browsed times (and baselines): nothing is forgotten on the first
/// run — the folders are stamped now — and baseline-less records are judged by their data.
/// Upstream #4391 (issue #4255): a baseline-less raw record from before Remove Hot Pixels existed has
/// the box off, one from since has it on: both are untouched, and an edit on top of either is not.
#[test]
fn remove_hot_pixels_on_or_off_leaves_a_legacy_raw_untouched() {
    let mut p = Photo::new(PhotoId(1), Source::File { path: "/pics/a/L.ARW".into() }, "L.ARW", "ARW", 6, 4, OLD);
    p.kind = MediaKind::Raw;
    p.local = true;
    let now = p.import_defaults();
    assert!(now.detail.nr_outliers, "a raw imported now has the box on");
    let mut before = now.clone();
    before.detail.nr_outliers = false;
    for (settings, what) in [(before, "from before the box"), (now, "from since")] {
        p.develop = Arc::new(settings.clone());
        assert!(p.untouched_local(), "{what}");
        let mut edited = settings;
        edited.light.exposure = 0.5;
        p.develop = Arc::new(edited);
        assert!(!p.untouched_local(), "{what}: an edit is kept");
    }
}

#[test]
fn upgrade_without_times_forgets_nothing_then_counts_from_then() {
    let mut c = Catalog::new();
    let a = local(&mut c, "a", 1);
    // legacy records: no baseline
    let legacy = |c: &mut Catalog, i: u32, f: fn(&mut Photo)| {
        let id = c.alloc_photo_id();
        let mut p = Photo::new(id, Source::File { path: format!("/pics/a/L{i}.JPG") }, "L.JPG", "JPEG", 6, 4, OLD);
        p.meta.camera = "Cam".into();
        p.local = true;
        f(&mut p);
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    };
    let clean = legacy(&mut c, 1, |_| {});
    let rated = legacy(&mut c, 2, |p| p.rating = 1);
    let with_creator = legacy(&mut c, 3, |p| p.meta.creator = "maybe the user".into());
    let p = run(&mut c, 30);
    assert!(p.evict.is_empty(), "{p:?}");
    assert_eq!(p.stamp, vec!["/pics/a".to_string()]);
    assert_eq!(c.last_browsed("/pics/a"), Some(NOW));
    // 30+ days later
    let later = c.forget_local_plan("2026-11-06T10:00:00", 30, &|_| false);
    let mut evict = later.evict.clone();
    evict.sort();
    assert_eq!(evict, vec![a, clean]);
    assert_eq!(later.kept_touched, 2, "{rated:?} {with_creator:?}");
}

#[test]
fn in_use_records_are_kept() {
    let mut c = Catalog::new();
    let a = local(&mut c, "old", 1);
    let b = local(&mut c, "old", 2);
    browsed(&mut c, "old", OLD);
    let p = c.forget_local_plan(NOW, 30, &|p| p.id == a);
    assert_eq!((p.evict.clone(), p.kept_in_use), (vec![b], 1));
}

/// The ops are journaled: a crash right after forgetting reloads the same catalog, and a
/// fingerprint survives the snapshot round trip (a reloaded record is still untouched).
#[test]
fn forgetting_is_journaled_and_replays() {
    let m = MemStore::new();
    let (mut j, mut c, _) = Journal::open(Box::new(m.clone())).unwrap();
    let mut ops = Vec::new();
    for i in 0..10 {
        local(&mut c, if i % 2 == 0 { "old" } else { "new" }, i);
    }
    // log what was built so far: the ops are the records as added
    for p in c.photos() {
        ops.push(Op::AddPhoto { photo: Box::new((**p).clone()) });
    }
    ops.push(Op::SetBrowsed { folder: "/pics/old".into(), at: Some(OLD.into()) });
    ops.push(Op::SetBrowsed { folder: "/pics/new".into(), at: Some(NOW.into()) });
    browsed(&mut c, "old", OLD);
    browsed(&mut c, "new", NOW);
    j.append(&c, &ops).unwrap();
    j.snapshot(&c).unwrap();
    drop(j);
    // reload from the snapshot: baselines still match
    let (mut j, mut c, _) = Journal::open(Box::new(m.clone())).unwrap();
    let p = c.forget_local_plan(NOW, 30, &|_| false);
    assert_eq!(p.evict.len(), 5, "{p:?}");
    let ops = p.ops();
    for op in &ops {
        c.apply(op.clone()).unwrap();
    }
    j.append(&c, &ops).unwrap();
    let expect = c.to_snapshot();
    drop(j); // crash: replay the log
    let (_, c2, r) = Journal::open(Box::new(m)).unwrap();
    assert_eq!(r.failed, 0);
    assert_eq!(c2.to_snapshot(), expect);
    assert_eq!(c2.len(), 5);
    // nothing left to forget
    assert!(c2.forget_local_plan(NOW, 30, &|_| false).evict.is_empty());
}

#[test]
fn op_photo_ids_cover_nested_ops() {
    let op = Op::Batch {
        ops: vec![
            Op::SetRating { id: PhotoId(1), rating: 1 },
            Op::SetAlbumPhotos { id: AlbumId(1), photos: vec![PhotoId(2), PhotoId(3)] },
            Op::Batch { ops: vec![Op::RemovePhoto { id: PhotoId(4) }] },
        ],
    };
    let mut ids = Vec::new();
    op.photo_ids(&mut |id| ids.push(id.0));
    assert_eq!(ids, vec![1, 2, 3, 4]);
}

#[test]
fn drive_and_share_root_records_are_forgotten() {
    for (path, folder) in [("C:\\IMG_1.JPG", "C:\\"), ("//srv/share/x.jpg", "//srv/share/")] {
        let mut c = Catalog::new();
        let id = c.alloc_photo_id();
        let mut p = Photo::new(id, Source::File { path: path.into() }, "x.jpg", "JPEG", 60, 40, OLD);
        p.local = true;
        p.set_local_baseline();
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        c.apply(Op::SetBrowsed { folder: folder.into(), at: Some(OLD.into()) }).unwrap();
        assert_eq!(plan(&c, 30).evict, vec![id], "{path}");
    }
}

fn paths(folder: &str, ns: &[u32]) -> HashSet<String> {
    ns.iter().map(|i| format!("/pics/{folder}/IMG_{i}.JPG")).collect()
}

#[test]
fn local_records_of_files_tell_what_can_give_way_from_what_holds_something() {
    let mut c = Catalog::new();
    let untouched = local(&mut c, "trip", 1);
    let rated = local(&mut c, "trip", 2);
    let in_album = local(&mut c, "trip", 3);
    let _elsewhere = local(&mut c, "trip", 4);
    c.apply(Op::SetRating { id: rated, rating: 3 }).unwrap();
    let a = c.alloc_album_id();
    let mut album = Album::new(a, "A");
    album.photos.push(in_album);
    c.apply(Op::AddAlbum { album }).unwrap();

    let found = c.local_records_of(&paths("trip", &[1, 2, 3]));
    assert_eq!(found.untouched, vec![untouched]);
    assert_eq!(found.kept, vec![(rated, "/pics/trip/IMG_2.JPG".to_string()), (in_album, "/pics/trip/IMG_3.JPG".to_string())]);
}

#[test]
fn local_records_of_files_leave_out_library_photos_and_recently_deleted_ones() {
    let mut c = Catalog::new();
    let gone = local(&mut c, "trip", 1);
    c.apply(Op::SetDeleted { id: gone, deleted: true }).unwrap();
    let id = c.alloc_photo_id();
    let p = Photo::new(id, Source::File { path: "/pics/trip/IMG_2.JPG".into() }, "IMG_2.JPG", "JPEG", 60, 40, OLD);
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    assert_eq!(c.local_records_of(&paths("trip", &[1, 2])), LocalRecords::default());
    assert_eq!(c.local_records_of(&HashSet::new()), LocalRecords::default());
}

// ---- records with no baseline: every kind of user edit keeps them (#014)

/// A Local record with no baseline (a catalog from before baselines, or a device-sync record), nothing edited.
fn legacy(path: &str) -> Photo {
    let mut p = Photo::new(PhotoId(1), Source::File { path: path.into() }, "L.JPG", "JPEG", 6, 4, OLD);
    p.local = true;
    p
}

#[test]
fn every_kind_of_user_edit_keeps_a_record_that_has_no_baseline() {
    assert!(legacy("/pics/a/L.JPG").untouched_local(), "nothing edited: untouched");
    type Edit = fn(&mut Photo);
    let edits: Vec<(&str, Edit)> = vec![
        ("headline", |p| p.meta.headline = "H".into()),
        ("caption writer", |p| p.meta.description_writer = "W".into()),
        ("category", |p| p.meta.category = "NEW".into()),
        ("supplemental categories", |p| p.meta.supplemental_categories.push("S".into())),
        ("subject code", |p| p.meta.subject_code.push("01000000".into())),
        ("named faces", |p| {
            let r = lcc_meta::Region { rect: Default::default(), kind: lcc_meta::RegionKind::Face, name: Some("Ann".into()), description: None };
            p.meta.regions.push(r)
        }),
        ("a cleared position", |p| p.meta.gps_removed = Some((1.0, 2.0))),
        ("alt text", |p| p.meta.alt_text = "A".into()),
        ("long description", |p| p.meta.extended_description = "D".into()),
        ("usage terms", |p| p.meta.usage_terms = "U".into()),
        ("country code", |p| p.meta.country_code = "NO".into()),
        ("before view", |p| p.before = Some(Arc::new(DevelopSettings::default()))),
        ("export status", |p| p.exported = Some(NOW.into())),
        ("merge sources", |p| p.merge_sources = Some(Default::default())),
        ("plugin fields", |p| drop(p.plugin_fields.insert("x".into(), serde_json::json!(1)))),
        ("a trim start", |p| p.video = Some(video(|v| v.trim_in = 1.5))),
        ("a trim end", |p| p.video = Some(video(|v| v.trim_out = Some(2.0)))),
        ("a poster frame", |p| p.video = Some(video(|v| v.poster_time = Some(0.5)))),
    ];
    for (what, edit) in edits {
        let mut p = legacy("/pics/a/L.JPG");
        edit(&mut p);
        assert!(!p.untouched_local(), "{what}: an edit on a record with no baseline is kept");
    }
    // a clip nobody trimmed is as imported
    let mut clip = legacy("/pics/a/L.MP4");
    clip.video = Some(video(|_| {}));
    assert!(clip.untouched_local(), "a probed, untrimmed clip");
    // what the file says is not an edit
    let mut p = legacy("/pics/a/L.JPG");
    p.meta.camera = "Cam".into();
    p.meta.lens = "Lens".into();
    p.meta.iso = Some(100);
    p.companion_jpeg = Some("/pics/a/L.JPG".into());
    assert!(p.untouched_local(), "import-read fields don't count");
}

fn video(f: impl FnOnce(&mut VideoMeta)) -> VideoMeta {
    let mut v = VideoMeta {
        duration: 10.0,
        fps_num: 25,
        fps_den: 1,
        width: 1920,
        height: 1080,
        codec: "h264".into(),
        has_audio: true,
        trim_in: 0.0,
        trim_out: None,
        poster_time: None,
    };
    f(&mut v);
    v
}

// ---- the age boundary and unusable times (#207, #076)

#[test]
fn a_folder_browsed_exactly_the_days_ago_is_old_and_one_second_less_is_not() {
    for (browsed_at, evicted) in [
        ("2026-09-05T10:00:00", true),  // exactly 30 days before NOW
        ("2026-09-05T10:00:01", false), // one second short of it
        ("2026-09-05T09:59:59", true),  // one second past it
    ] {
        let mut c = Catalog::new();
        let id = local(&mut c, "old", 1);
        browsed(&mut c, "old", browsed_at);
        assert_eq!(plan(&c, 30).evict == vec![id], evicted, "browsed {browsed_at}");
    }
    // and a time that isn't one is never old
    let mut c = Catalog::new();
    local(&mut c, "old", 1);
    browsed(&mut c, "old", "last tuesday");
    assert!(plan(&c, 30).evict.is_empty());
}

#[test]
fn an_unusable_now_evicts_nothing_and_stamps_nothing() {
    let mut c = Catalog::new();
    local(&mut c, "never", 1);
    local(&mut c, "old", 2);
    browsed(&mut c, "old", OLD);
    for now in ["", "yesterday"] {
        let p = c.forget_local_plan(now, 30, &|_| false);
        assert!(p.evict.is_empty() && p.stamp.is_empty(), "{now:?}: {p:?}");
        assert!(p.ops().iter().all(|op| !matches!(op, Op::SetBrowsed { at: Some(_), .. })), "{now:?}: no folder gets an unparsable time");
    }
    // a good `now` stamps the folder never browsed
    assert_eq!(c.forget_local_plan(NOW, 30, &|_| false).stamp, vec!["/pics/never".to_string()]);
}

// ---- many candidates are checked in parallel with the same result (#208)

#[test]
fn a_large_set_is_judged_the_same_as_a_small_one() {
    for n in [255usize, 256, 257, 1000] {
        let mut c = Catalog::new();
        let ids: Vec<PhotoId> = (0..n).map(|i| local(&mut c, "old", u32::try_from(i).unwrap())).collect();
        browsed(&mut c, "old", OLD);
        // every seventh is edited, across chunk boundaries
        let touched: HashSet<PhotoId> = ids.iter().copied().step_by(7).collect();
        for id in &touched {
            c.apply(Op::SetRating { id: *id, rating: 4 }).unwrap();
        }
        let expect: Vec<PhotoId> = ids.iter().copied().filter(|id| c.photo(*id).unwrap().untouched_local()).collect();
        assert_eq!(expect.len(), n - touched.len());
        let p = plan(&c, 30);
        assert_eq!(p.evict, expect, "{n} photos: the plan");
        assert_eq!(c.forgettable_local(&ids), expect, "{n} photos: forgettable_local");
        assert_eq!(p.kept_touched, touched.len(), "{n} photos");
    }
}
