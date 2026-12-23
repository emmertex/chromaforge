//! Renaming and moving a raw with its companion JPEG and XMP sidecars: the pair stays whole
//! through rename, undo, redo and failures, and no file ends up beside another file's packet.

use std::path::{Path, PathBuf};

use lcc_catalog::{Op, Photo, PhotoId, Source};
use serde_json::json;

use crate::Session;
use crate::rename::tests::FakeFs;
use crate::rename::{MoveFs, move_all, plan_rename_photos};

/// A record of the file at `path`, spelled with the host's separator as the planner joins it.
fn record(id: u64, path: &str, companion: Option<&str>) -> Photo {
    let host = |p: &str| p.replace('/', std::path::MAIN_SEPARATOR_STR);
    let name = Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let mut p = Photo::new(PhotoId(id), Source::File { path: host(path) }, &name, "CR3", 1, 1, "2026-01-01T00:00:00");
    p.companion_jpeg = companion.map(host);
    p
}

fn session(photos: Vec<Photo>) -> Session {
    let mut s = Session::new();
    for photo in photos {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    s
}

fn source(s: &Session, id: u64) -> String {
    match &s.catalog.photo(PhotoId(id)).unwrap().source {
        Source::File { path } => path.replace('\\', "/"),
        Source::Demo { .. } => String::new(),
    }
}

fn companion(s: &Session, id: u64) -> Option<String> {
    s.catalog.photo(PhotoId(id)).unwrap().companion_jpeg.as_ref().map(|c| c.replace('\\', "/"))
}

fn owned(files: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut v: Vec<_> = files.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
    v.sort();
    v
}

const PAIR: &[(&str, &str)] = &[("/p/IMG.CR3", "raw"), ("/p/IMG.JPG", "jpg"), ("/p/IMG.xmp", "edits")];
const RENAMED: &[(&str, &str)] = &[("/p/Trip.CR3", "raw"), ("/p/Trip.JPG", "jpg"), ("/p/Trip.xmp", "edits")];

fn pair() -> Session {
    session(vec![record(1, "/p/IMG.CR3", Some("/p/IMG.JPG"))])
}

fn rename(s: &mut Session, fs: &dyn MoveFs, ids: &[u64], template: &str) -> crate::Result<usize> {
    let ids: Vec<PhotoId> = ids.iter().copied().map(PhotoId).collect();
    let plans = s.plan_rename_with(fs, &ids, template, 1);
    s.apply_rename_with(fs, &plans)
}

/// The pair's one `IMG.xmp` goes with it, through rename, undo and redo: nothing stays behind
/// under either name.
#[test]
fn a_pairs_stem_sidecar_moves_with_it_and_comes_back() {
    for ci in [false, true] {
        let fs = FakeFs::new(ci, PAIR);
        let mut s = pair();
        rename(&mut s, &fs, &[1], "Trip").unwrap();
        assert_eq!(fs.listing(), owned(RENAMED), "ci={ci}");
        s.undo_step_with(&fs).unwrap();
        assert_eq!(fs.listing(), owned(PAIR), "ci={ci}");
        assert_eq!((source(&s, 1), companion(&s, 1)), ("/p/IMG.CR3".into(), Some("/p/IMG.JPG".into())));
        s.redo_step_with(&fs).unwrap();
        assert_eq!(fs.listing(), owned(RENAMED), "ci={ci}");
    }
}

/// A destination holding the very same packet takes the source's place; a different one is never
/// replaced, and the source stays.
#[test]
fn only_an_identical_packet_at_the_destination_retires_the_source() {
    for (there, left) in [("edits", false), ("editz", true)] {
        let fs = FakeFs::new(false, &[("/p/a.jpg", "A"), ("/p/a.xmp", "edits"), ("/p/b.xmp", there)]);
        move_all(&fs, &[("/p/a.jpg".into(), "/p/b.jpg".into())]).unwrap();
        assert_eq!(fs.exists(Path::new("/p/a.xmp")), left, "{there}");
        assert!(fs.listing().contains(&("/p/b.xmp".into(), there.into())), "{there}");
    }
}

/// A volume that can't tell whether two spellings of a sidecar are one file: a change of letter
/// case never drops the "source", which may be the only packet there is.
#[test]
fn a_case_only_rename_never_drops_a_sidecar_it_cant_identify() {
    struct Unsure(FakeFs);
    impl MoveFs for Unsure {
        fn exists(&self, p: &Path) -> bool {
            self.0.exists(p)
        }
        fn is_file(&self, p: &Path) -> bool {
            self.0.is_file(p)
        }
        fn same_file(&self, a: &Path, b: &Path) -> bool {
            a.extension().is_none_or(|e| !e.eq_ignore_ascii_case("xmp")) && self.0.same_file(a, b)
        }
        fn rename_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
            self.0.rename_no_replace(a, b)
        }
        fn copy_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
            self.0.copy_no_replace(a, b)
        }
        fn remove_file(&self, p: &Path) -> std::io::Result<()> {
            self.0.remove_file(p)
        }
        fn stem_sibling(&self, sidecar: &Path) -> Option<String> {
            self.0.stem_sibling(sidecar)
        }
        fn listed(&self, p: &Path) -> bool {
            self.0.listed(p)
        }
        fn packet_version(&self, path: &Path) -> std::io::Result<crate::rename::PacketVersion> {
            self.0.packet_version(path)
        }
    }
    let fs = Unsure(FakeFs::new(true, &[("/p/img.jpg", "A"), ("/p/img.xmp", "edits")]));
    crate::rename::move_file_with(&fs, "/p/img.jpg", "/p/IMG.jpg").unwrap();
    assert!(fs.exists(Path::new("/p/img.xmp")), "{:?}", fs.0.listing());
}

/// A companion that can't move takes the whole pair back, sidecar copy included.
#[test]
fn a_failed_companion_leaves_the_pair_as_it_was() {
    let fs = FakeFs::new(false, PAIR);
    fs.fail.borrow_mut().push("IMG.JPG".into());
    let mut s = pair();
    assert!(rename(&mut s, &fs, &[1], "Trip").is_err());
    assert_eq!(fs.listing(), owned(PAIR));
    assert!(s.undo.is_empty());

    // the companion's own sidecar fails after the shared one was retired: that one comes back
    let files = &[("/p/IMG.CR3", "raw"), ("/p/IMG.JPG", "jpg"), ("/p/IMG.xmp", "edits"), ("/p/IMG.JPG.xmp", "own")];
    let fs = FakeFs::new(false, files);
    fs.fail.borrow_mut().push("IMG.JPG.xmp".into());
    let mut s = pair();
    assert!(rename(&mut s, &fs, &[1], "Trip").is_err());
    assert_eq!(fs.listing(), owned(files));

    // one file, the same packet already at the destination: a later failure leaves both as found
    let files = &[("/p/a.jpg", "A"), ("/p/a.xmp", "edits"), ("/p/a.jpg.xmp", "own"), ("/p/b.xmp", "edits")];
    let fs = FakeFs::new(false, files);
    fs.fail.borrow_mut().push("a.jpg.xmp".into());
    assert!(move_all(&fs, &[("/p/a.jpg".into(), "/p/b.jpg".into())]).is_err());
    assert_eq!(fs.listing(), owned(files));
}

/// A virtual copy shares the raw and its JPEG: undo and redo move each file once.
#[test]
fn a_virtual_copy_of_a_pair_undoes_and_redoes() {
    let fs = FakeFs::new(false, PAIR);
    let mut s = session(vec![record(1, "/p/IMG.CR3", Some("/p/IMG.JPG")), record(2, "/p/IMG.CR3", Some("/p/IMG.JPG"))]);
    assert_eq!(rename(&mut s, &fs, &[1, 2], "Trip").unwrap(), 2, "virtual copies count");
    for _ in 0..2 {
        s.undo_step_with(&fs).unwrap();
        assert_eq!(fs.listing(), owned(PAIR));
        assert_eq!((companion(&s, 1), companion(&s, 2)), (Some("/p/IMG.JPG".into()), Some("/p/IMG.JPG".into())));
        s.redo_step_with(&fs).unwrap();
        assert_eq!(fs.listing(), owned(RENAMED));
        assert_eq!(companion(&s, 2), Some("/p/Trip.JPG".into()));
    }
}

/// One pair is one photo in the count and the undo label.
#[test]
fn a_pair_counts_as_one_photo() {
    let fs = FakeFs::new(false, PAIR);
    let mut s = pair();
    assert_eq!(rename(&mut s, &fs, &[1], "Trip").unwrap(), 1);
    assert_eq!(s.undo.last().map(|e| e.label.as_str()), Some("Rename 1 Photo"));
}

const TWO_PAIRS: &[(&str, &str)] = &[("/p/a.CR3", "A"), ("/p/a.JPG", "a"), ("/p/b.CR3", "B"), ("/p/b.JPG", "b")];

fn two_pairs() -> Session {
    session(vec![record(1, "/p/a.CR3", Some("/p/a.JPG")), record(2, "/p/b.CR3", Some("/p/b.JPG"))])
}

/// A companion JPEG that can't be moved back after a failed batch keeps its new name, and its
/// record follows it; undoing that correction brings it back.
#[test]
fn a_stuck_companion_is_followed_by_its_record() {
    let fs = FakeFs::new(false, TWO_PAIRS);
    let mut s = two_pairs();
    fs.fail.borrow_mut().extend(["b.JPG".into(), "Trip-1.JPG".into()]);
    let err = rename(&mut s, &fs, &[1, 2], "Trip-{seq}").unwrap_err().to_string();
    assert!(err.contains("the library now points there"), "{err}");
    assert_eq!((source(&s, 1), companion(&s, 1)), ("/p/a.CR3".into(), Some("/p/Trip-1.JPG".into())));
    assert_eq!(companion(&s, 2), Some("/p/b.JPG".into()));
    assert_eq!(s.undo.last().map(|e| e.label.as_str()), Some("Rename 1 Photo (partly)"));
    fs.fail.borrow_mut().clear();
    s.undo_step_with(&fs).unwrap();
    assert_eq!(fs.listing(), owned(TWO_PAIRS));
    assert_eq!(companion(&s, 1), Some("/p/a.JPG".into()));
}

/// The same while undoing: the record follows the JPEG that stayed, and undoing again finishes.
#[test]
fn a_companion_stuck_during_undo_is_followed_and_retried() {
    let fs = FakeFs::new(false, TWO_PAIRS);
    let mut s = two_pairs();
    rename(&mut s, &fs, &[1, 2], "Trip-{seq}").unwrap();
    // (undo moves the companions in the reverse order: the second pair's first)
    fs.fail.borrow_mut().extend(["Trip-1.JPG".into(), "/p/b.JPG".into()]);
    assert!(s.undo_step_with(&fs).is_err());
    assert_eq!((source(&s, 2), companion(&s, 2)), ("/p/Trip-2.CR3".into(), Some("/p/b.JPG".into())));
    assert_eq!(companion(&s, 1), Some("/p/Trip-1.JPG".into()));
    fs.fail.borrow_mut().clear();
    s.undo_step_with(&fs).unwrap();
    assert_eq!(fs.listing(), owned(TWO_PAIRS));
    assert_eq!((companion(&s, 1), companion(&s, 2)), (Some("/p/a.JPG".into()), Some("/p/b.JPG".into())));
    s.redo_step_with(&fs).unwrap();
    assert_eq!((companion(&s, 1), companion(&s, 2)), (Some("/p/Trip-1.JPG".into()), Some("/p/Trip-2.JPG".into())));
    assert!(fs.exists(Path::new("/p/Trip-1.JPG")) && fs.exists(Path::new("/p/Trip-2.JPG")));
}

/// Records of one raw can differ in their companion: the JPEG goes along whichever is picked, and
/// only the record that has it is re-pointed.
#[test]
fn the_companion_of_any_record_of_the_raw_goes_along() {
    for picked in [1, 2] {
        let fs = FakeFs::new(false, PAIR);
        let mut s = session(vec![record(1, "/p/IMG.CR3", None), record(2, "/p/IMG.CR3", Some("/p/IMG.JPG"))]);
        rename(&mut s, &fs, &[picked], "Trip").unwrap();
        assert_eq!(fs.listing(), owned(RENAMED), "picked {picked}");
        assert_eq!((companion(&s, 1), companion(&s, 2)), (None, Some("/p/Trip.JPG".into())), "picked {picked}");
        s.undo_step_with(&fs).unwrap();
        assert_eq!(fs.listing(), owned(PAIR), "picked {picked}");
    }
}

/// A companion that is gone from the disk doesn't stop its raw from being renamed.
#[test]
fn a_missing_companion_does_not_stop_the_rename() {
    let fs = FakeFs::new(false, &[("/p/IMG.CR3", "raw")]);
    let mut s = pair();
    assert_eq!(rename(&mut s, &fs, &[1], "Trip").unwrap(), 1);
    assert_eq!(fs.listing(), owned(&[("/p/Trip.CR3", "raw")]));
}

/// A JPEG that is also a photo of its own stays with its own record when the raw is renamed, and
/// renaming both moves it once, the raw's link following it.
#[test]
fn a_companion_that_is_its_own_photo_stays_with_its_record() {
    let records = || session(vec![record(1, "/p/IMG.CR3", Some("/p/IMG.JPG")), record(2, "/p/IMG.JPG", None)]);
    let fs = FakeFs::new(false, PAIR);
    let mut s = records();
    rename(&mut s, &fs, &[1], "Trip").unwrap();
    // the shared packet is copied: the JPEG still uses the old one
    assert_eq!(fs.listing(), owned(&[("/p/IMG.JPG", "jpg"), ("/p/IMG.xmp", "edits"), ("/p/Trip.CR3", "raw"), ("/p/Trip.xmp", "edits")]));
    assert_eq!((source(&s, 2), companion(&s, 1)), ("/p/IMG.JPG".into(), Some("/p/IMG.JPG".into())));

    let fs = FakeFs::new(false, PAIR);
    let mut s = records();
    assert_eq!(rename(&mut s, &fs, &[1, 2], "Trip-{seq}").unwrap(), 2);
    assert_eq!(source(&s, 2), "/p/Trip-2.JPG");
    assert_eq!(companion(&s, 1), Some("/p/Trip-2.JPG".into()));
    s.undo_step_with(&fs).unwrap();
    assert_eq!(fs.listing(), owned(PAIR));
    assert_eq!(companion(&s, 1), Some("/p/IMG.JPG".into()));

    // renaming only the JPEG: the raw's link follows it
    let fs = FakeFs::new(false, PAIR);
    let mut s = records();
    assert_eq!(rename(&mut s, &fs, &[2], "Other").unwrap(), 1);
    assert_eq!(companion(&s, 1), Some("/p/Other.JPG".into()));
    s.undo_step_with(&fs).unwrap();
    assert_eq!(fs.listing(), owned(PAIR));
}

/// A change of letter case alone is recorded for the companion too, on either kind of volume.
#[test]
fn a_case_only_rename_records_the_companions_new_name() {
    for ci in [false, true] {
        let files = &[("/p/img.CR3", "raw"), ("/p/img.JPG", "jpg")];
        let fs = FakeFs::new(ci, files);
        let mut s = session(vec![record(1, "/p/img.CR3", Some("/p/img.JPG"))]);
        rename(&mut s, &fs, &[1], "IMG").unwrap();
        assert_eq!(fs.listing(), owned(&[("/p/IMG.CR3", "raw"), ("/p/IMG.JPG", "jpg")]), "ci={ci}");
        assert_eq!(companion(&s, 1), Some("/p/IMG.JPG".into()), "ci={ci}");
        s.undo_step_with(&fs).unwrap();
        assert_eq!(fs.listing(), owned(files), "ci={ci}");
        assert_eq!(companion(&s, 1), Some("/p/img.JPG".into()), "ci={ci}");
    }
}

/// Names that differ only in how an accent is composed are one name to APFS: the second of a
/// batch is numbered.
#[test]
fn composed_and_decomposed_names_are_one_name_in_a_batch() {
    let fs = FakeFs::new(false, &[("/p/1.jpg", "1"), ("/p/2.jpg", "2")]);
    let mut first = record(1, "/p/1.jpg", None);
    let mut second = record(2, "/p/2.jpg", None);
    first.meta.title = "Caf\u{e9}".into();
    second.meta.title = "Cafe\u{301}".into();
    let s = session(vec![first, second]);
    let plans = s.plan_rename_with(&fs, &[PhotoId(1), PhotoId(2)], "{title}", 1);
    assert_eq!((plans[0].to.as_str(), plans[1].to.as_str()), ("Caf\u{e9}.jpg", "Cafe\u{301}-1.jpg"));
}

/// With every number taken the planner gives up, and keeps the name as expanded for the move to
/// refuse.
#[test]
fn the_numbering_is_bounded() {
    let photo = std::sync::Arc::new(record(1, "/p/a.jpg", None));
    let plans = plan_rename_photos(&[photo], "b", 1, &|_| true);
    assert_eq!(plans[0].to, "b.jpg");
}

fn planned(files: &[(&str, &str)], photos: Vec<Photo>, template: &str) -> Vec<(String, Option<String>)> {
    let fs = FakeFs::new(false, files);
    let ids: Vec<PhotoId> = photos.iter().map(|p| p.id).collect();
    let s = session(photos);
    s.plan_rename_with(&fs, &ids, template, 1).into_iter().map(|p| (p.to, p.companion.map(|(_, to)| to.replace('\\', "/")))).collect()
}

fn one(files: &[(&str, &str)]) -> String {
    planned(files, vec![record(1, "/p/a.jpg", None)], "b").remove(0).0
}

/// A name whose sidecar name holds another file's packet is taken: the photo never lands beside it
/// leaving its own behind.
#[test]
fn a_name_with_another_files_sidecar_is_taken() {
    let own = [("/p/a.jpg", "A"), ("/p/a.xmp", "mine")];
    assert_eq!(one(&own), "b.jpg");
    assert_eq!(one(&[own[0], own[1], ("/p/b.xmp", "stray")]), "b-1.jpg");
    assert_eq!(one(&[own[0], own[1], ("/p/b.CR3", "raw"), ("/p/b.xmp", "the raw's")]), "b-1.jpg");
    assert_eq!(one(&[own[0], own[1], ("/p/b.jpg.xmp", "stray")]), "b-1.jpg", "a full name the photo brings nothing to");
    assert_eq!(one(&[own[0], own[1], ("/p/b.xmp", "mine")]), "b.jpg", "the same packet");
    // a photo with no sidecar of its own
    assert_eq!(one(&[own[0], ("/p/b.xmp", "stray")]), "b-1.jpg");
    assert_eq!(one(&[own[0], ("/p/b.XMP", "stray")]), "b-1.jpg");
    assert_eq!(one(&[own[0], ("/p/b.jpg.xmp", "stray")]), "b-1.jpg");
    assert_eq!(one(&[own[0], ("/p/b.CR3", "raw"), ("/p/b.xmp", "the raw's")]), "b.jpg", "beside its raw");
    // full naming
    let full = [("/p/a.jpg", "A"), ("/p/a.jpg.xmp", "mine")];
    assert_eq!(one(&[full[0], full[1], ("/p/b.jpg.xmp", "stray")]), "b-1.jpg");
}

/// Whose a stem sidecar is, asked of the two places that must say it alike: the export placer (an Overwrite export never
/// replaces a sidecar that another file's) and the rename planner (a photo is renamed to a name that another file's
/// sidecar is at only when it joins that file, as a raw's JPEG does). One folder, the files in every spelling a volume
/// that ignores letter case and Unicode form takes for one: both answer the same.
#[test]
fn the_export_placer_and_the_rename_planner_agree_whose_a_sidecar_is() {
    use crate::sidecar_owner::fold;
    // (what is in the folder, the stem the photo is exported or renamed to, another file's sidecar is at it)
    let layouts: [(&[&str], &str, bool); 9] = [
        (&["IMG_1.NEF", "IMG_1.xmp"], "IMG_1", true),
        (&["img_1.nef", "IMG_1.xmp"], "IMG_1", true),
        (&["IMG_1.NEF", "img_1.XMP"], "IMG_1", true),
        // a decomposed \u{e9} in the raw's name, a composed one in the target's
        (&["cafe\u{301}.NEF", "caf\u{e9}.xmp"], "caf\u{e9}", true),
        (&["caf\u{e9}.NEF", "cafe\u{301}.xmp"], "caf\u{e9}", true),
        (&["STRASSE.NEF", "stra\u{df}e.xmp"], "stra\u{df}e", true),
        // a sidecar nothing is beside, or only something that is not a photo
        (&["IMG_1.xmp"], "IMG_1", false),
        (&["IMG_1.XMP"], "IMG_1", false),
        (&["IMG_1.txt", "IMG_1.xmp"], "IMG_1", false),
    ];
    for (n, (files, stem, owned)) in layouts.into_iter().enumerate() {
        let dir = crate::tests_xmp::temp_dir(&format!("whose-sidecar-{n}"));
        for f in files {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        let photo = dir.join("a.jpg");
        std::fs::write(&photo, b"x").unwrap();
        let folder = dir.to_string_lossy().to_string();
        // a volume that ignores letter case and Unicode form answers for any spelling of a name that is there
        let listed: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| fold(&e.unwrap().file_name().to_string_lossy())).collect();
        let exists = |p: &str| Path::new(p).file_name().is_some_and(|f| listed.contains(&fold(&f.to_string_lossy())));
        // the export placer: the photo's file is free, its sidecar is at the name
        let main = dir.join(format!("{stem}.jpg")).to_string_lossy().to_string();
        let sidecar = dir.join(format!("{stem}.xmp")).to_string_lossy().to_string();
        let files = [main, sidecar];
        let refused = crate::export::another_files_sidecar(&files, &exists).is_some();
        // the rename planner: the photo takes the name when the sidecar is a file's it joins, and is numbered when it is not
        let plans = plan_rename_photos(&[std::sync::Arc::new(record(1, &photo.to_string_lossy(), None))], stem, 1, &exists);
        let joins = plans[0].to == format!("{stem}.jpg");
        assert_eq!(refused, owned, "{files:?} beside {folder}: the export placer");
        assert_eq!(joins, owned, "{files:?} beside {folder}: the rename planner ({})", plans[0].to);
    }
}

/// Two photos of a batch can't take different packets to one sidecar name, and a pair is numbered
/// as one when either file or a sidecar of either is in the way.
#[test]
fn the_sidecar_and_companion_names_are_claimed_together() {
    let files = [("/p/x.CR3", "x"), ("/p/x.xmp", "xs"), ("/p/y.JPG", "y"), ("/p/y.xmp", "ys")];
    let mut a = record(1, "/p/x.CR3", None);
    let mut b = record(2, "/p/y.JPG", None);
    a.rating = 3;
    b.rating = 3;
    let names: Vec<String> = planned(&files, vec![a, b], "{rating}").into_iter().map(|p| p.0).collect();
    assert_eq!(names, ["3.CR3", "3-1.JPG"]);

    let base = [("/p/a.CR3", "raw"), ("/p/a.JPG", "jpg")];
    let both = |extra: (&str, &str)| planned(&[base[0], base[1], extra], vec![record(1, "/p/a.CR3", Some("/p/a.JPG"))], "b").remove(0);
    let numbered = ("b-1.CR3".to_string(), Some("/p/b-1.JPG".to_string()));
    assert_eq!(both(("/p/z", "z")), ("b.CR3".to_string(), Some("/p/b.JPG".to_string())));
    assert_eq!(both(("/p/b.JPG", "other")), numbered, "the companion's name is taken");
    assert_eq!(both(("/p/b.CR3", "other")), numbered, "the raw's name is taken");
    assert_eq!(both(("/p/b.JPG.xmp", "stray")), numbered, "the companion's sidecar name is taken");
}

/// Spellings a volume that ignores letter case and Unicode form takes for one name, and a case-sensitive volume for two:
/// the full fold (`ß` is `ss`) and the composition of an accent, which lower-casing alone does not see.
const SPELLINGS: [(&str, &str); 3] = [("Stra\u{df}e", "STRASSE"), ("Caf\u{e9}", "CAFE\u{301}"), ("stra\u{df}e", "Strasse")];

/// Every comparison in rename decides "the same name" by the one key ([`crate::sidecar_owner::path_key`]): a respelling
/// of a file is a respelling (not "already exists"), a sidecar is the file's own through it (and its only packet is not
/// dropped as "already there"), a name claimed in a batch is taken in any spelling, a file named in its own other
/// spelling is not numbered, and a companion that is another record's file in another spelling stays with that record.
#[test]
fn every_rename_comparison_uses_the_one_name_fold() {
    for (a, b) in SPELLINGS {
        // is_respelling, already_there, needed: a respelled file and its one sidecar, both kept under the new spelling
        let fs = FakeFs::new(true, &[(&format!("/p/{a}.jpg"), "photo"), (&format!("/p/{a}.xmp"), "edits")]);
        crate::rename::move_file_with(&fs, &format!("/p/{a}.jpg"), &format!("/p/{b}.jpg")).unwrap_or_else(|e| panic!("{a} -> {b}: {e:?}"));
        assert_eq!(fs.listing(), owned(&[(&format!("/p/{b}.jpg"), "photo"), (&format!("/p/{b}.xmp"), "edits")]), "{a} -> {b}");

        // blocker, same file: planned to its own other spelling the photo keeps the name as expanded, on a volume that
        // ignores case; on one that tells names apart it is another name that is free, so also not numbered
        for ci in [true, false] {
            let fs = FakeFs::new(ci, &[(&format!("/p/{a}.jpg"), "photo")]);
            let mut photo = record(1, &format!("/p/{a}.jpg"), None);
            photo.meta.title = b.into();
            let plans = session(vec![photo]).plan_rename_with(&fs, &[PhotoId(1)], "{title}", 1);
            assert_eq!(plans[0].to, format!("{b}.jpg"), "{a} -> {b} ci={ci}");
        }

        // claimed names: the second photo of a batch is numbered when its name is the first's in another spelling
        let fs = FakeFs::new(false, &[("/p/1.jpg", "1"), ("/p/2.jpg", "2")]);
        let (mut first, mut second) = (record(1, "/p/1.jpg", None), record(2, "/p/2.jpg", None));
        (first.meta.title, second.meta.title) = (a.into(), b.into());
        let plans = session(vec![first, second]).plan_rename_with(&fs, &[PhotoId(1), PhotoId(2)], "{title}", 1);
        assert_eq!((plans[0].to.as_str(), plans[1].to.as_str()), (format!("{a}.jpg").as_str(), format!("{b}-1.jpg").as_str()), "{a} / {b}");

        // travelling_companions: a JPEG that is a photo of its own (spelled the other way) is not the raw's to take
        // (the raw is asked for by its path as the record spells it: with the host's separator)
        let raw = "/p/R.CR3".replace('/', std::path::MAIN_SEPARATOR_STR);
        let files: std::collections::HashSet<&str> = [raw.as_str()].into_iter().collect();
        let own = session(vec![record(1, "/p/R.CR3", Some(&format!("/p/{a}.JPG"))), record(2, &format!("/p/{b}.JPG"), None)]);
        assert!(crate::rename::travelling_companions(&own.catalog, &files).is_empty(), "{a} / {b}: its own photo's file");
        let alone = session(vec![record(1, "/p/R.CR3", Some(&format!("/p/{a}.JPG")))]);
        assert_eq!(crate::rename::travelling_companions(&alone.catalog, &files).len(), 1, "{a}: a companion nothing else is");

        // the companion that is the photo's own file in another spelling is no companion
        let fs = FakeFs::new(true, &[(&format!("/p/{a}.jpg"), "photo")]);
        let photo = record(1, &format!("/p/{a}.jpg"), Some(&format!("/p/{b}.jpg")));
        assert_eq!(session(vec![photo]).plan_rename_with(&fs, &[PhotoId(1)], "x", 1)[0].companion, None, "{a} / {b}");
    }
}

/// A companion JPEG recorded in another folder than its raw is planned beside the raw: a rename moves it there under
/// the new name, and undo and redo take it back and forth. The same when the raw keeps its name and only the companion
/// moves (a step with no photo file renamed).
#[test]
fn a_companion_in_another_folder_follows_its_raw_through_rename_undo_and_redo() {
    for ci in [false, true] {
        let files = &[("/p/IMG.CR3", "raw"), ("/q/IMG.JPG", "jpg")];
        let fs = FakeFs::new(ci, files);
        let mut s = session(vec![record(1, "/p/IMG.CR3", Some("/q/IMG.JPG"))]);
        let plan = s.plan_rename_with(&fs, &[PhotoId(1)], "Trip", 1).remove(0);
        let unslash = |(a, b): &(String, String)| (a.replace('\\', "/"), b.replace('\\', "/"));
        assert_eq!(plan.companion.as_ref().map(unslash), Some(("/q/IMG.JPG".into(), "/p/Trip.JPG".into())), "ci={ci}");
        rename(&mut s, &fs, &[1], "Trip").unwrap();
        let renamed = owned(&[("/p/Trip.CR3", "raw"), ("/p/Trip.JPG", "jpg")]);
        assert_eq!(fs.listing(), renamed, "ci={ci}");
        assert_eq!((source(&s, 1), companion(&s, 1)), ("/p/Trip.CR3".into(), Some("/p/Trip.JPG".into())));
        for _ in 0..2 {
            s.undo_step_with(&fs).unwrap();
            assert_eq!(fs.listing(), owned(files), "ci={ci}");
            assert_eq!((source(&s, 1), companion(&s, 1)), ("/p/IMG.CR3".into(), Some("/q/IMG.JPG".into())));
            s.redo_step_with(&fs).unwrap();
            assert_eq!(fs.listing(), renamed, "ci={ci}");
        }

        // the raw keeps its name: only the companion moves, beside it; the step is still one renamed photo
        let fs = FakeFs::new(ci, files);
        let mut s = session(vec![record(1, "/p/IMG.CR3", Some("/q/IMG.JPG"))]);
        assert_eq!(rename(&mut s, &fs, &[1], "{name}").unwrap(), 1, "ci={ci}");
        let beside = owned(&[("/p/IMG.CR3", "raw"), ("/p/IMG.JPG", "jpg")]);
        assert_eq!(fs.listing(), beside, "ci={ci}");
        assert_eq!((source(&s, 1), companion(&s, 1)), ("/p/IMG.CR3".into(), Some("/p/IMG.JPG".into())));
        assert_eq!(s.undo.last().map(|e| e.label.as_str()), Some("Rename 1 Photo"));
        for _ in 0..2 {
            s.undo_step_with(&fs).unwrap();
            assert_eq!(fs.listing(), owned(files), "undo of a companion-only step moves the file back, ci={ci}");
            assert_eq!(companion(&s, 1), Some("/q/IMG.JPG".into()));
            s.redo_step_with(&fs).unwrap();
            assert_eq!(fs.listing(), beside, "redo moves it again, ci={ci}");
            assert_eq!(companion(&s, 1), Some("/p/IMG.JPG".into()));
        }
    }
}

/// A companion keeps its own extension, in the case the file has (`.jpg`, `.Jpeg`), beside a raw whose extension is in
/// another case, through rename, undo and redo.
#[test]
fn a_companions_own_extension_case_is_kept() {
    for (jpeg, renamed) in [("IMG.jpg", "Trip.jpg"), ("IMG.Jpeg", "Trip.Jpeg"), ("IMG.JPG", "Trip.JPG")] {
        for ci in [false, true] {
            let before = [("/p/IMG.cr3", "raw"), (&format!("/p/{jpeg}") as &str, "jpg")];
            let after = owned(&[("/p/Trip.cr3", "raw"), (&format!("/p/{renamed}") as &str, "jpg")]);
            let fs = FakeFs::new(ci, &before);
            let mut s = session(vec![record(1, "/p/IMG.cr3", Some(&format!("/p/{jpeg}")))]);
            rename(&mut s, &fs, &[1], "Trip").unwrap();
            assert_eq!(fs.listing(), after, "{jpeg} ci={ci}");
            assert_eq!(companion(&s, 1), Some(format!("/p/{renamed}")));
            s.undo_step_with(&fs).unwrap();
            assert_eq!(fs.listing(), owned(&before), "{jpeg} ci={ci}");
            assert_eq!(companion(&s, 1), Some(format!("/p/{jpeg}")));
            s.redo_step_with(&fs).unwrap();
            assert_eq!(fs.listing(), after, "{jpeg} ci={ci}");
        }
    }
}

/// A rename whose destination already held the very same packet drops the source sidecar. That packet may be another
/// file's (the raw's, or one of a file that is not listed), so undo must not take it away from there: undo, redo and
/// undo again put the world back as it was, each time, whichever way the sidecar is named.
#[test]
fn undo_and_redo_of_a_rename_that_dropped_a_sidecar_put_the_world_back() {
    // (what is on the disk, what it holds after renaming a.jpg to b.jpg)
    type Layout = (&'static str, &'static [(&'static str, &'static str)], &'static [(&'static str, &'static str)]);
    let layouts: [Layout; 4] = [
        ("a packet nobody owns, stem named", &[("/p/a.jpg", "A"), ("/p/a.xmp", "E"), ("/p/b.xmp", "E")], &[("/p/b.jpg", "A"), ("/p/b.xmp", "E")]),
        (
            "a packet nobody owns, named after the file",
            &[("/p/a.jpg", "A"), ("/p/a.jpg.xmp", "E"), ("/p/b.jpg.xmp", "E")],
            &[("/p/b.jpg", "A"), ("/p/b.jpg.xmp", "E")],
        ),
        (
            "the raw's packet",
            &[("/p/a.jpg", "A"), ("/p/a.xmp", "E"), ("/p/b.CR3", "raw"), ("/p/b.xmp", "E")],
            &[("/p/b.CR3", "raw"), ("/p/b.jpg", "A"), ("/p/b.xmp", "E")],
        ),
        (
            "both namings at once",
            &[("/p/a.jpg", "A"), ("/p/a.xmp", "E"), ("/p/a.jpg.xmp", "F"), ("/p/b.xmp", "E"), ("/p/b.jpg.xmp", "F")],
            &[("/p/b.jpg", "A"), ("/p/b.xmp", "E"), ("/p/b.jpg.xmp", "F")],
        ),
    ];
    for (what, before, after) in layouts {
        for ci in [false, true] {
            let fs = FakeFs::new(ci, before);
            let mut s = session(vec![record(1, "/p/a.jpg", None)]);
            rename(&mut s, &fs, &[1], "b").unwrap();
            assert_eq!(fs.listing(), owned(after), "{what} ci={ci}: renamed");
            for round in 0..2 {
                s.undo_step_with(&fs).unwrap();
                assert_eq!(fs.listing(), owned(before), "{what} ci={ci}: undone (round {round})");
                assert_eq!(source(&s, 1), "/p/a.jpg");
                s.redo_step_with(&fs).unwrap();
                assert_eq!(fs.listing(), owned(after), "{what} ci={ci}: redone (round {round})");
            }
        }
    }
}

/// What undo copies back is what the step it reverses dropped, nothing older: when the packet that was at the
/// destination is gone before Redo, Redo drops nothing, and its Undo moves the sidecar back like any other.
#[test]
fn what_undo_copies_back_is_only_what_the_step_it_reverses_dropped() {
    let fs = FakeFs::new(false, &[("/p/a.jpg", "A"), ("/p/a.xmp", "E"), ("/p/b.xmp", "E")]);
    let mut s = session(vec![record(1, "/p/a.jpg", None)]);
    rename(&mut s, &fs, &[1], "b").unwrap();
    s.undo_step_with(&fs).unwrap();
    assert_eq!(fs.listing(), owned(&[("/p/a.jpg", "A"), ("/p/a.xmp", "E"), ("/p/b.xmp", "E")]));
    // the stray packet at the new name is deleted before the rename is redone
    fs.remove_file(Path::new("/p/b.xmp")).unwrap();
    s.redo_step_with(&fs).unwrap();
    assert_eq!(fs.listing(), owned(&[("/p/b.jpg", "A"), ("/p/b.xmp", "E")]), "nothing was dropped: the packet moved");
    s.undo_step_with(&fs).unwrap();
    assert_eq!(fs.listing(), owned(&[("/p/a.jpg", "A"), ("/p/a.xmp", "E")]), "so undo moves it back and leaves no copy");
}

/// A batch that fails after one of its moves dropped a source sidecar puts every file back, the dropped sidecar and the
/// packet that was at the destination included.
#[test]
fn a_failed_batch_puts_back_the_sidecar_an_earlier_move_dropped() {
    let before = &[("/p/a.jpg", "A"), ("/p/a.xmp", "E"), ("/p/b.xmp", "E"), ("/p/c.jpg", "C")];
    let fs = FakeFs::new(false, before);
    fs.fail.borrow_mut().push("c.jpg".into());
    let moves = [("/p/a.jpg".to_string(), "/p/b.jpg".to_string()), ("/p/c.jpg".to_string(), "/p/d.jpg".to_string())];
    assert!(move_all(&fs, &moves).is_err());
    assert_eq!(fs.listing(), owned(before));
}

/// The same on a real disk, through the commands: Rename Photos onto a name whose sidecar holds the same packet, then
/// Undo, Redo and Undo.
#[test]
fn a_dropped_sidecar_comes_back_on_undo_on_a_real_disk() {
    let dir = temp("retired-undo");
    write(&dir, &[("a.CR3", "raw"), ("a.xmp", "edits"), ("b.xmp", "edits")]);
    let mut s = session(vec![disk_record(1, &dir.join("a.CR3"), None)]);
    run(&mut s, "photo.rename", json!({"ids": [1], "template": "b"})).unwrap();
    let names = |d: &Path| {
        let mut v: Vec<String> = std::fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        v.sort();
        v
    };
    assert_eq!(names(&dir), ["b.CR3", "b.xmp"]);
    for _ in 0..2 {
        step(&mut s, "edit.undo");
        assert_eq!(names(&dir), ["a.CR3", "a.xmp", "b.xmp"]);
        assert_eq!(std::fs::read_to_string(dir.join("b.xmp")).unwrap(), "edits");
        step(&mut s, "edit.redo");
        assert_eq!(names(&dir), ["b.CR3", "b.xmp"]);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// The one pair planner a rename and a move to a folder both call claims a photo and its companion together, with the
/// sidecar names each brings, so a caller cannot take the companion's names out of the account: a second pair is
/// blocked on the first pair's companion name and on a sidecar name the first pair claimed, and the block says whether
/// the photo's or the companion's names met it.
#[test]
fn the_pair_planner_claims_the_companion_and_its_sidecar_names() {
    use crate::rename::{Blocked, Claims, ListedSources};
    let fs = FakeFs::new(
        false,
        &[("/p/a.CR3", "a"), ("/p/a.JPG", "aj"), ("/q/b.CR3", "b"), ("/q/a.JPG", "bj"), ("/r/z.CR3", "z"), ("/r/z.png", "zp"), ("/r/z.xmp", "zs")],
    );
    let disk = ListedSources::new(&fs, &[]);
    let exists = |p: &Path| fs.exists(p);
    let mut claims = Claims::default();
    let first = ("/p/a.CR3", "/t/a.CR3");
    let first_companion = Some(("/p/a.JPG", "/t/a.JPG"));
    assert_eq!(claims.pair_blocker(&disk, &exists, first, first_companion), None, "nothing is claimed yet");
    claims.claim_pair(&disk, first, first_companion);
    let blocked = |photo, companion| claims.pair_blocker(&disk, &exists, photo, companion);
    // a second pair whose raw is free but whose companion would take the first companion's name
    assert_eq!(
        blocked(("/q/b.CR3", "/t/b.CR3"), Some(("/q/a.JPG", "/t/a.JPG"))),
        Some(Blocked::Companion(PathBuf::from("/t/a.JPG"))),
        "the companion's name was claimed with the pair"
    );
    // a raw on the first raw's name: the photo's block, whatever its companion does
    assert_eq!(blocked(("/q/b.CR3", "/t/a.CR3"), None), Some(Blocked::Photo(PathBuf::from("/t/a.CR3"))));
    // a companion with a sidecar of its own, on a name that is free but whose stem sidecar name is claimed
    assert_eq!(
        blocked(("/r/z.CR3", "/t/z.CR3"), Some(("/r/z.png", "/t/a.png"))),
        Some(Blocked::Companion(PathBuf::from("/t/a.xmp"))),
        "the sidecar name a claimed pair brings is taken"
    );
    // names nothing claimed: free
    assert_eq!(blocked(("/r/z.CR3", "/t/z.CR3"), Some(("/r/z.png", "/t/z.png"))), None);
}

/// A sidecar copy that a rollback can't remove is named.
#[test]
fn a_copy_left_by_a_rollback_is_reported() {
    struct KeepsCopies(FakeFs);
    impl MoveFs for KeepsCopies {
        fn exists(&self, p: &Path) -> bool {
            self.0.exists(p)
        }
        fn is_file(&self, p: &Path) -> bool {
            self.0.is_file(p)
        }
        fn same_file(&self, a: &Path, b: &Path) -> bool {
            self.0.same_file(a, b)
        }
        fn rename_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
            self.0.rename_no_replace(a, b)
        }
        fn copy_no_replace(&self, a: &Path, b: &Path) -> std::io::Result<()> {
            self.0.copy_no_replace(a, b)
        }
        fn remove_file(&self, _: &Path) -> std::io::Result<()> {
            Err(std::io::Error::other("share went away"))
        }
        fn stem_sibling(&self, sidecar: &Path) -> Option<String> {
            self.0.stem_sibling(sidecar)
        }
        fn listed(&self, p: &Path) -> bool {
            self.0.listed(p)
        }
    }
    let fs = KeepsCopies(FakeFs::new(false, &[("/p/A.CR3", "raw"), ("/p/A.JPG", "jpg"), ("/p/A.xmp", "shared"), ("/p/A.CR3.xmp", "own")]));
    fs.0.fail.borrow_mut().push("A.CR3.xmp".into());
    let e = crate::rename::move_file_with(&fs, "/p/A.CR3", "/p/B.CR3").unwrap_err();
    let message = e.message.replace('\\', "/");
    assert!(message.contains("the sidecar copy /p/B.xmp could not be removed (share went away)"), "{message}");
    assert!(fs.exists(Path::new("/p/B.xmp")));
}

// ---- on the disk, through the commands

fn temp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-rename-pairs-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn write(dir: &Path, files: &[(&str, &str)]) {
    std::fs::create_dir_all(dir).unwrap();
    for (name, contents) in files {
        std::fs::write(dir.join(name), contents).unwrap();
    }
}

fn disk_record(id: u64, raw: &Path, companion: Option<&Path>) -> Photo {
    let name = raw.file_name().unwrap().to_string_lossy().to_string();
    let mut p = Photo::new(PhotoId(id), Source::File { path: raw.to_string_lossy().into() }, &name, "CR3", 1, 1, "2026-01-01T00:00:00");
    p.companion_jpeg = companion.map(|c| c.to_string_lossy().into());
    p
}

fn run(s: &mut Session, command: &str, params: serde_json::Value) -> crate::Result<serde_json::Value> {
    s.execute("library.select", &json!({"ids": [1], "active": 1})).unwrap();
    s.execute(command, &params)
}

fn step(s: &mut Session, command: &str) {
    s.execute(command, &json!({})).unwrap();
}

fn holds(s: &Session, dir: &Path, raw: &str, jpeg: &str) {
    let p = s.catalog.photo(PhotoId(1)).unwrap();
    assert_eq!(p.source, Source::File { path: dir.join(raw).to_string_lossy().into() });
    assert_eq!(p.companion_jpeg.as_deref().map(PathBuf::from), Some(dir.join(jpeg)));
    assert!(dir.join(raw).is_file() && dir.join(jpeg).is_file(), "{raw} and {jpeg} in {}", dir.display());
}

/// Renaming or moving a folder takes the companions' records along, so a later rename takes the
/// JPEG too.
#[test]
fn folder_changes_re_point_the_companions() {
    let root = temp("folders");
    let (from, renamed, archive) = (root.join("Trip"), root.join("Holiday"), root.join("Archive"));
    write(&from, &[("IMG.CR3", "raw"), ("IMG.JPG", "jpg")]);
    std::fs::create_dir_all(&archive).unwrap();
    let mut s = session(vec![disk_record(1, &from.join("IMG.CR3"), Some(&from.join("IMG.JPG")))]);
    for (command, params, before, to) in [
        ("folder.rename", json!({"path": from, "name": "Holiday"}), from.clone(), renamed.clone()),
        ("folder.move", json!({"path": renamed, "into": archive}), renamed.clone(), archive.join("Holiday")),
    ] {
        s.execute(command, &params).unwrap();
        holds(&s, &to, "IMG.CR3", "IMG.JPG");
        step(&mut s, "edit.undo");
        holds(&s, &before, "IMG.CR3", "IMG.JPG");
        step(&mut s, "edit.redo");
        holds(&s, &to, "IMG.CR3", "IMG.JPG");
    }
    // moved outside the app, then relinked: only the records change, both ways
    let (at, moved) = (archive.join("Holiday"), root.join("Elsewhere"));
    std::fs::rename(&at, &moved).unwrap();
    s.execute("folder.relocate", &json!({"path": at, "to": moved})).unwrap();
    holds(&s, &moved, "IMG.CR3", "IMG.JPG");
    step(&mut s, "edit.undo");
    assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().companion_jpeg.as_deref().map(PathBuf::from), Some(at.join("IMG.JPG")));
    assert!(moved.join("IMG.JPG").is_file() && !at.exists(), "undoing a relink moves no file");
    step(&mut s, "edit.redo");
    run(&mut s, "photo.rename", json!({"ids": [1], "template": "New"})).unwrap();
    holds(&s, &moved, "New.CR3", "New.JPG");
    std::fs::remove_dir_all(root).unwrap();
}

/// Move to Folder: a companion that is gone, one that only a virtual copy has, and sidecar names
/// that are taken.
#[test]
fn move_to_folder_minds_companions_and_sidecar_names() {
    let root = temp("move");
    let (from, to) = (root.join("from"), root.join("to"));
    std::fs::create_dir_all(&to).unwrap();
    write(&from, &[("IMG.CR3", "raw"), ("IMG.xmp", "mine")]);
    let mut s = session(vec![disk_record(1, &from.join("IMG.CR3"), Some(&from.join("IMG.JPG")))]);
    // another file's packet under the sidecar name: refused, naming it, and nothing moves
    write(&to, &[("IMG.xmp", "theirs")]);
    let err = run(&mut s, "photo.moveToFolder", json!({"ids": [1], "folder": to})).unwrap_err().to_string();
    assert!(err.contains("IMG.xmp (a sidecar name of IMG.CR3)"), "{err}");
    assert!(from.join("IMG.CR3").is_file() && !to.join("IMG.CR3").exists());
    // the same packet is no other file's; the companion that is gone has nothing to move
    write(&to, &[("IMG.xmp", "mine")]);
    run(&mut s, "photo.moveToFolder", json!({"ids": [1], "folder": to})).unwrap();
    assert!(to.join("IMG.CR3").is_file() && !from.join("IMG.xmp").exists());
    std::fs::remove_dir_all(&root).unwrap();

    std::fs::create_dir_all(&to).unwrap();
    write(&from, &[("IMG.CR3", "raw"), ("IMG.JPG", "jpg")]);
    let raw = from.join("IMG.CR3");
    let mut s = session(vec![disk_record(1, &raw, None), disk_record(2, &raw, Some(&from.join("IMG.JPG")))]);
    run(&mut s, "photo.moveToFolder", json!({"ids": [1], "folder": to})).unwrap();
    assert!(to.join("IMG.JPG").is_file() && !from.join("IMG.JPG").exists());
    assert_eq!(s.catalog.photo(PhotoId(2)).unwrap().companion_jpeg.as_deref().map(PathBuf::from), Some(to.join("IMG.JPG")));
    assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().companion_jpeg, None);
    std::fs::remove_dir_all(root).unwrap();
}

/// Move to Folder claims each photo's companion with it, as a rename does: two raws from two folders whose companion
/// JPEGs have one name are refused (the second's companion is named), and nothing moves. Photos whose companions have
/// different names move together.
#[test]
fn move_to_folder_refuses_two_companions_of_one_name() {
    let root = temp("move-companions");
    let (a, b, to) = (root.join("a"), root.join("b"), root.join("to"));
    std::fs::create_dir_all(&to).unwrap();
    write(&a, &[("X.CR3", "1"), ("X.JPG", "1j")]);
    write(&b, &[("Y.CR3", "2"), ("X.JPG", "2j")]);
    let mut s = session(vec![disk_record(1, &a.join("X.CR3"), Some(&a.join("X.JPG"))), disk_record(2, &b.join("Y.CR3"), Some(&b.join("X.JPG")))]);
    s.execute("library.select", &json!({"ids": [1, 2], "active": 1})).unwrap();
    let err = s.execute("photo.moveToFolder", &json!({"ids": [1, 2], "folder": to})).unwrap_err().to_string();
    assert!(err.contains("X.JPG (the companion JPEG of Y.CR3, or its sidecar)") && err.contains("nothing was moved"), "{err}");
    assert!(a.join("X.JPG").is_file() && b.join("X.JPG").is_file() && b.join("Y.CR3").is_file());
    assert_eq!(std::fs::read_dir(&to).unwrap().count(), 0, "nothing moved");
    // another name for the second companion: both pairs move, and undo takes them back
    std::fs::rename(b.join("X.JPG"), b.join("Y.JPG")).unwrap();
    let mut s = session(vec![disk_record(1, &a.join("X.CR3"), Some(&a.join("X.JPG"))), disk_record(2, &b.join("Y.CR3"), Some(&b.join("Y.JPG")))]);
    s.execute("library.select", &json!({"ids": [1, 2], "active": 1})).unwrap();
    s.execute("photo.moveToFolder", &json!({"ids": [1, 2], "folder": to})).unwrap();
    assert_eq!(std::fs::read_dir(&to).unwrap().count(), 4);
    step(&mut s, "edit.undo");
    assert!(a.join("X.JPG").is_file() && b.join("Y.JPG").is_file() && std::fs::read_dir(&to).unwrap().count() == 0);
    std::fs::remove_dir_all(root).unwrap();
}

/// Move to Folder refuses two files of one batch whose names are one to the volume.
#[test]
fn move_to_folder_refuses_names_that_differ_only_in_composition() {
    let root = temp("compose");
    let (a, b, to) = (root.join("a"), root.join("b"), root.join("to"));
    std::fs::create_dir_all(&to).unwrap();
    write(&a, &[("Caf\u{e9}.jpg", "1")]);
    write(&b, &[("Cafe\u{301}.jpg", "2")]);
    let mut s = session(vec![disk_record(1, &a.join("Caf\u{e9}.jpg"), None), disk_record(2, &b.join("Cafe\u{301}.jpg"), None)]);
    s.execute("library.select", &json!({"ids": [1, 2], "active": 1})).unwrap();
    let err = s.execute("photo.moveToFolder", &json!({"ids": [1, 2], "folder": to})).unwrap_err().to_string();
    assert!(err.contains("nothing was moved"), "{err}");
    std::fs::remove_dir_all(root).unwrap();
}

/// A packet's bytes: `len` of `fill`, optionally changed after the first 16 KiB read buffer (`tail`).
fn packet_bytes(len: usize, fill: u8, tail: Option<u8>) -> Vec<u8> {
    let mut v = vec![fill; len];
    if let (Some(t), Some(last)) = (tail, v.last_mut()) {
        *last = t;
    }
    v
}

/// What decides that a destination sidecar is "the same packet" (so the source one may be dropped) is the content as
/// the real disk reads it: all of it, however long, and the empty packet too. Same length but another byte, equal in
/// the first read buffer and different after it, and a file that can't be read are all "not the same".
#[test]
fn a_real_disks_packets_are_told_apart_by_their_whole_content() {
    use crate::rename::RealFs;
    let dir = temp("packet-version");
    let buffer = 16 * 1024;
    // (name, bytes)
    let files: Vec<(&str, Vec<u8>)> = vec![
        ("short1", b"edits-A".to_vec()),
        ("short2", b"edits-B".to_vec()),
        ("short1-again", b"edits-A".to_vec()),
        ("first-buffer-1", packet_bytes(buffer + 100, b'x', Some(b'1'))),
        ("first-buffer-2", packet_bytes(buffer + 100, b'x', Some(b'2'))),
        ("first-buffer-3", packet_bytes(buffer + 100, b'x', Some(b'1'))),
        ("prefix-only", packet_bytes(buffer, b'x', None)),
        ("longer", packet_bytes(buffer + 1, b'x', None)),
        ("empty1", Vec::new()),
        ("empty2", Vec::new()),
    ];
    for (name, bytes) in &files {
        std::fs::write(dir.join(name), bytes).unwrap();
    }
    let version = |n: &str| RealFs.packet_version(&dir.join(n)).unwrap_or_else(|e| panic!("{n}: {e}"));
    assert_ne!(version("short1"), version("short2"), "same length, one different byte");
    assert_eq!(version("short1"), version("short1-again"), "identical");
    assert_ne!(version("first-buffer-1"), version("first-buffer-2"), "equal in the first read buffer, different after it");
    assert_eq!(version("first-buffer-1"), version("first-buffer-3"), "identical, longer than a read buffer");
    assert_ne!(version("prefix-only"), version("longer"), "the same start, one byte longer");
    assert_eq!(version("empty1"), version("empty2"), "two empty packets");
    assert_ne!(version("empty1"), version("short1"), "an empty packet is not a short one");
    // a version of every file differs from every other of another content (the model of the above, whole)
    for (a, x) in &files {
        for (b, y) in &files {
            assert_eq!(version(a) == version(b), x == y, "{a} vs {b}");
        }
    }
    // nothing readable there: a missing file, a folder
    assert!(RealFs.packet_version(&dir.join("missing")).is_err());
    std::fs::create_dir(dir.join("folder.xmp")).unwrap();
    assert!(RealFs.packet_version(&dir.join("folder.xmp")).is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

/// Whether this process reads a file whose permissions are all off (running as root does).
#[cfg(unix)]
fn can_read_a_file_without_permission() -> bool {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp("no-permission-probe");
    let f = dir.join("f");
    std::fs::write(&f, b"x").unwrap();
    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o000)).unwrap();
    let readable = std::fs::read(&f).is_ok();
    std::fs::remove_dir_all(dir).unwrap();
    readable
}

/// Moving `a.jpg` to `b.jpg` with `source` beside it and `there` already at `b.xmp`: whether `a.xmp` was dropped.
fn source_sidecar_dropped(tag: &str, source: &[u8], there: &[u8], unreadable: Option<&str>) -> bool {
    let dir = temp(tag);
    std::fs::write(dir.join("a.jpg"), b"A").unwrap();
    std::fs::write(dir.join("a.xmp"), source).unwrap();
    std::fs::write(dir.join("b.xmp"), there).unwrap();
    #[cfg(unix)]
    if let Some(name) = unreadable {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(0o000)).unwrap();
    }
    #[cfg(not(unix))]
    let _ = unreadable;
    crate::rename::move_file(&dir.join("a.jpg").to_string_lossy(), &dir.join("b.jpg").to_string_lossy()).unwrap();
    assert!(dir.join("b.jpg").is_file() && !dir.join("a.jpg").exists(), "the photo moved");
    #[cfg(unix)]
    if let Some(name) = unreadable {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    // the destination's packet is never changed
    assert_eq!(std::fs::read(dir.join("b.xmp")).unwrap(), there, "{tag}: the packet that was at the destination");
    let dropped = !dir.join("a.xmp").exists();
    std::fs::remove_dir_all(dir).unwrap();
    dropped
}

/// On a real disk a source sidecar is dropped only when the destination holds the very same packet, whole; any other
/// content, and a packet that can't be read, leave it where it was (never delete someone's edited sidecar).
#[test]
fn a_source_sidecar_is_dropped_only_for_the_identical_packet_on_a_real_disk() {
    let buffer = 16 * 1024;
    let long = |tail| packet_bytes(buffer + 100, b'x', Some(tail));
    assert!(source_sidecar_dropped("drop-same", b"edits-A", b"edits-A", None), "identical");
    assert!(!source_sidecar_dropped("drop-len", b"edits-A", b"edits-B", None), "same length, different bytes");
    assert!(!source_sidecar_dropped("drop-shorter", b"edits-A", b"edits-AB", None), "another length");
    assert!(source_sidecar_dropped("drop-long", &long(b'1'), &long(b'1'), None), "identical, longer than a read buffer");
    assert!(!source_sidecar_dropped("drop-buffer", &long(b'1'), &long(b'2'), None), "equal in the first read buffer, different after");
    assert!(source_sidecar_dropped("drop-empty", b"", b"", None), "two empty packets are the same packet");
    assert!(!source_sidecar_dropped("drop-empty-one", b"", b"edits-A", None), "an empty source is not the destination's packet");
    assert!(!source_sidecar_dropped("drop-empty-there", b"edits-A", b"", None), "an empty destination is not the source's packet");
    // a packet that can't be read can't be compared: nothing is dropped, either side
    #[cfg(unix)]
    if !can_read_a_file_without_permission() {
        assert!(!source_sidecar_dropped("drop-unreadable-there", b"edits-A", b"edits-A", Some("b.xmp")), "unreadable destination");
        assert!(!source_sidecar_dropped("drop-unreadable-source", b"edits-A", b"edits-A", Some("a.xmp")), "unreadable source");
    }
}
