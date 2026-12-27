//! `crate::restore_journal`: a journal is read as the hostile input it can be, and what it names is only ever a path of the
//! library's own table.

use crate::restore_journal::{self as rj, Direction, FORMAT, JOURNAL_FILE, JournalState, Kind, RestoreJournal, Restored, Target};
use crate::tests_v4::Scratch;

fn target(path: &str, kind: Kind) -> Target {
    Target { path: path.to_string(), kind, original: true, folder: false, bytes: 3, files: 1 }
}

fn aside(path: &str) -> Target {
    Target { bytes: 0, files: 0, ..target(path, Kind::SetAside) }
}

fn journal(targets: Vec<Target>) -> RestoreJournal {
    RestoreJournal {
        format: FORMAT,
        stamp: "2026-12-15 120000".to_string(),
        backup: "/somewhere/backups/2026-12-14 100000".to_string(),
        direction: Direction::Forward,
        targets,
        installing: false,
        restored: Some(Restored { seq: Some(5), next_photo: Some(9), next_photo_exact: true }),
    }
}

fn refuses(j: &RestoreJournal) -> String {
    j.validate().expect_err("a journal that must be refused")
}

#[test]
fn a_journal_of_real_paths_validates_and_survives_a_round_trip() {
    let s = Scratch::new("rj-roundtrip");
    let j = journal(vec![
        target("catalog.redb", Kind::Replace),
        target("Interop/lightroom-index.json", Kind::Replace),
        Target { folder: true, bytes: 0, files: 0, ..target("genfill", Kind::Replace) },
        Target { bytes: 0, files: 0, ..target("Immich/link/acct.json", Kind::SetAside) },
        target("face-scanned.bin", Kind::Trim),
    ]);
    j.validate().unwrap();
    rj::write(s.path(), &j).unwrap();
    assert_eq!(rj::read(s.path()).unwrap(), Some(j.clone()));
    assert_eq!(rj::state(s.path()), JournalState::Present(Direction::Forward));
    assert_eq!(rj::restore_journal_present(s.path()), Some(Direction::Forward));
    assert!(std::fs::read_to_string(s.path().join(JOURNAL_FILE)).unwrap().contains("\"direction\": \"forward\""));
}

#[test]
fn no_journal_is_absent_and_not_an_error() {
    let s = Scratch::new("rj-absent");
    assert_eq!(rj::state(s.path()), JournalState::Absent);
    assert_eq!(rj::restore_journal_present(s.path()), None);
    assert_eq!(rj::read(s.path()).unwrap(), None);
}

/// Each direction says what may be done: only the two that are mid-way keep the library from opening.
#[test]
fn only_a_restore_that_is_under_way_blocks_the_open() {
    let blocks: Vec<_> =
        [Direction::Forward, Direction::RollingBack, Direction::Committed, Direction::RolledBack].map(Direction::blocks_open).to_vec();
    assert_eq!(blocks, vec![true, true, false, false]);
}

#[test]
fn a_path_out_of_the_folder_or_not_a_name_is_refused() {
    for bad in [
        "",
        "/etc/passwd",
        "../catalog.redb",
        "genfill/../../x",
        "genfill/./a",
        "genfill//a",
        "genfill/",
        "C:/Windows/x",
        "genfill\\a",
        "catalog.redb:stream",
        "a\u{0}b",
        "catalog\n.redb",
    ] {
        let j = journal(vec![target(bad, Kind::Replace)]);
        refuses(&j);
        assert!(rj::valid_path(bad).is_err(), "{bad:?}");
    }
    let long = format!("genfill/{}", "a".repeat(300));
    refuses(&journal(vec![target(&long, Kind::Replace)]));
    refuses(&journal(vec![target("genfill/a/b/c/d/e/f/g/h/i", Kind::Replace)]));
    assert!(rj::valid_path(&"x".repeat(2_000)).is_err());
}

/// The table decides what a restore may move: not a name it never classified, not the photos, the backups, a secret or a
/// lock, and not the restore's own folders.
#[test]
fn only_a_name_of_the_libraries_table_can_be_moved() {
    for bad in [
        "Originals",
        "Originals/IMG_0001.nef",
        "Synced/a.jpg",
        "backups",
        "backups/2026-12-14 100000",
        "Backups/x",
        "catalog.lock",
        "catalog.lock.owner",
        "restore.journal",
        ".restore-2026-12-15 120000.staged",
        "before-restore 2026-12-15 120000/catalog.redb",
        "restore-abandoned-2026-12-15 120000",
        "a-photo.nef",
        "Immich",
        "Interop",
        "Immich/downloads/photo.jpg",
        "Immich/link/sub/x.json",
        "Immich/link/a.txt",
        "Immich/publish",
        "Immich/publish/a.txt",
        "Immich/publish/sub/a.album",
        "Immich/sync/a.json",
        "Immich/thumbs",
        "Interop/archive.json",
        "somefile.tmp",
    ] {
        assert!(rj::valid_path(bad).is_err(), "{bad:?} must not be a target");
    }
    for good in [
        "catalog.redb",
        "catalog.log",
        "catalog.snap",
        "lineage.json",
        "people.json",
        "face-embeddings-clip.bin",
        "ml-embeddings-a.bin",
        "sync",
        "thumbs",
        "Immich/link/a.json",
        "Immich/sync",
        "Immich/publish/s-4.album",
        "Interop/lightroom-index.json",
        "genfill",
    ] {
        assert!(rj::valid_path(good).is_ok(), "{good:?}: {:?}", rj::valid_path(good));
    }
    let entry = format!("Library.{}", lcc_brand::CATALOG_EXT);
    assert!(rj::valid_path(&entry).is_ok(), "the library's entry file");
}

#[test]
fn a_path_twice_or_inside_another_is_refused() {
    let twice = refuses(&journal(vec![target("people.json", Kind::Replace), aside("people.json")]));
    assert!(twice.contains("twice"), "{twice}");
    let inside = refuses(&journal(vec![target("genfill", Kind::Replace), aside("genfill/7")]));
    assert!(inside.contains("inside"), "{inside}");
    // a path between the two, in the list, does not hide the nesting
    let between = refuses(&journal(vec![target("genfill", Kind::Replace), target("people.json", Kind::Replace), aside("genfill/7")]));
    assert!(between.contains("inside"), "{between}");
}

#[test]
fn a_set_aside_that_has_nothing_to_set_aside_or_a_staged_copy_is_refused() {
    refuses(&journal(vec![Target { original: false, ..target("sync", Kind::SetAside) }]));
    refuses(&journal(vec![target("sync", Kind::SetAside)]));
    refuses(&journal(vec![Target { bytes: 0, files: 0, folder: true, ..target("sync", Kind::SetAside) }]));
}

#[test]
fn a_stamp_that_is_not_one_a_newer_format_and_a_committed_journal_that_says_nothing_are_refused() {
    refuses(&RestoreJournal { stamp: "../../elsewhere".into(), ..journal(vec![]) });
    refuses(&RestoreJournal { stamp: String::new(), ..journal(vec![]) });
    let newer = refuses(&RestoreJournal { format: FORMAT + 1, ..journal(vec![]) });
    assert!(newer.contains("format"), "{newer}");
    refuses(&RestoreJournal { direction: Direction::Committed, restored: None, ..journal(vec![]) });
    RestoreJournal { direction: Direction::Committed, ..journal(vec![]) }.validate().unwrap();
    refuses(&RestoreJournal { backup: "x".repeat(5_000), ..journal(vec![]) });
}

/// Over the cap of targets: refused, not read into a huge list.
#[test]
fn a_journal_of_too_many_paths_is_refused() {
    let many = (0..rj::MAX_TARGETS + 1).map(|i| target(&format!("genfill/{i}"), Kind::Replace)).collect();
    assert!(refuses(&journal(many)).contains("more than"));
}

/// What is on disk is untrusted: nothing that is not a journal, too large, a link or truncated is acted on, and the state says
/// it is there and can't be used (so the folder is not taken for a library with no restore in it).
#[test]
fn a_journal_on_disk_that_is_hostile_is_unreadable_and_never_absent() {
    let s = Scratch::new("rj-hostile");
    let file = s.path().join(JOURNAL_FILE);
    let good = serde_json::to_vec_pretty(&journal(vec![target("people.json", Kind::Replace)])).unwrap();

    std::fs::write(&file, &good[..good.len() / 2]).unwrap();
    assert!(matches!(rj::state(s.path()), JournalState::Unreadable(_)), "truncated");
    assert_eq!(rj::restore_journal_present(s.path()), None);

    std::fs::write(&file, b"not json").unwrap();
    assert!(matches!(rj::state(s.path()), JournalState::Unreadable(_)), "not a journal");

    let hostile = serde_json::to_string(&journal(vec![target("../x", Kind::Replace)])).unwrap();
    std::fs::write(&file, hostile).unwrap();
    assert!(matches!(rj::state(s.path()), JournalState::Unreadable(_)), "a path out of the folder");

    // (a good journal padded with space, which is still one: only the cap refuses it)
    let mut padded = good.clone();
    padded.resize(16 << 20, b' ');
    std::fs::write(&file, &padded).unwrap();
    assert_eq!(rj::state(s.path()), JournalState::Present(Direction::Forward), "at the cap");
    padded.push(b' ');
    std::fs::write(&file, &padded).unwrap();
    assert!(matches!(rj::state(s.path()), JournalState::Unreadable(_)), "over the cap");

    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    assert!(matches!(rj::state(s.path()), JournalState::Unreadable(_)), "a folder");
    std::fs::remove_dir(&file).unwrap();

    #[cfg(unix)]
    {
        let elsewhere = s.path().join("elsewhere.json");
        std::fs::write(&elsewhere, &good).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &file).unwrap();
        assert!(matches!(rj::state(s.path()), JournalState::Unreadable(_)), "a link, even to a good journal");
        std::fs::remove_file(&file).unwrap();
    }
    std::fs::write(&file, &good).unwrap();
    assert_eq!(rj::state(s.path()), JournalState::Present(Direction::Forward), "and the good one reads again");
}

#[test]
fn a_journal_names_only_paths_so_there_is_no_from_and_to_to_point_out_of_the_folder() {
    // the places a path stands in are worked out from the stamp and the path
    let j = journal(vec![target("Interop/lightroom-index.json", Kind::Replace)]);
    let lib = std::path::Path::new("/lib");
    assert_eq!(j.staged_dir(lib), lib.join(".restore-2026-12-15 120000.staged"));
    assert_eq!(j.aside_dir(lib), lib.join("before-restore 2026-12-15 120000"));
    assert_eq!(j.abandoned_dir(lib), lib.join("restore-abandoned-2026-12-15 120000"));
}

/// Each limit at its edge: the last that passes and the first that does not.
#[test]
fn each_limit_of_a_journal_holds_at_its_edge() {
    let passes = |path: String| rj::valid_path(&path).is_ok();
    // depth: eight parts
    assert!(passes(format!("genfill{}", "/a".repeat(7))));
    assert!(!passes(format!("genfill{}", "/a".repeat(8))));
    // a part: 255 bytes
    assert!(passes(format!("genfill/{}", "a".repeat(255))));
    assert!(!passes(format!("genfill/{}", "a".repeat(256))));
    // the whole: 1024 bytes, in parts each short enough
    let long = |last: usize| format!("genfill/{0}/{0}/{0}/{0}/{1}", "a".repeat(200), "b".repeat(last));
    assert_eq!(long(212).len(), 1024);
    assert!(passes(long(212)));
    assert!(!passes(long(213)));
    // the backup's path
    let backup = |n: usize| RestoreJournal { backup: "x".repeat(n), ..journal(vec![]) }.validate().is_ok();
    assert!(backup(4096) && !backup(4097));
    // the number of paths
    let many = |n: usize| journal((0..n).map(|i| target(&format!("genfill/{i}"), Kind::Replace)).collect()).validate().is_ok();
    assert!(many(rj::MAX_TARGETS));
    // the format: this one and the ones before it (pinned: there is none before 1)
    let format = |f: u32| RestoreJournal { format: f, ..journal(vec![]) }.validate().is_ok();
    assert!(format(0) && format(FORMAT) && !format(FORMAT + 1));
    // written and read back: a journal that fits is one the reader takes
    let sized = |backup: usize| RestoreJournal { backup: "x".repeat(backup), ..journal(vec![]) };
    assert!(rj::fits(&sized(10)));
}

/// A field this build always writes is not guessed when it is missing, and a name of the evidence or secrets of a library
/// is never moved.
#[test]
fn a_journal_that_leaves_a_field_out_is_refused_and_evidence_is_not_moved() {
    let s = Scratch::new("rj-fields");
    let good = serde_json::to_value(journal(vec![target("people.json", Kind::Replace)])).unwrap();
    for field in ["folder", "bytes", "files", "original", "kind", "path"] {
        let mut cut = good.clone();
        cut["targets"][0].as_object_mut().unwrap().remove(field);
        std::fs::write(s.path().join(JOURNAL_FILE), cut.to_string()).unwrap();
        assert!(matches!(rj::state(s.path()), JournalState::Unreadable(_)), "{field}");
    }
    assert!(rj::valid_path("prefs.json.corrupt-1").is_err());
}

/// A record of a restore that is over does not keep the library shut, whatever else this version makes of it; a newer
/// format is named as that.
#[test]
fn a_finished_record_this_version_cannot_act_on_does_not_block_and_a_newer_one_is_named() {
    let s = Scratch::new("rj-newer");
    let file = s.path().join(JOURNAL_FILE);
    let edit = |direction: Direction, change: &dyn Fn(&mut serde_json::Value)| {
        let mut j = serde_json::to_value(RestoreJournal { direction, ..journal(vec![target("people.json", Kind::Replace)]) }).unwrap();
        change(&mut j);
        std::fs::write(&file, j.to_string()).unwrap();
    };
    for direction in [Direction::Committed, Direction::RolledBack, Direction::Forward, Direction::RollingBack] {
        edit(direction, &|j| j["targets"][0]["path"] = "a-name-of-a-later-version".into());
        assert!(rj::read(s.path()).is_err(), "never acted on");
        assert_eq!(rj::unfinished(s.path()), direction.blocks_open(), "{direction:?}");
        assert_eq!(crate::restore_apply::pending_restore(s.path()).is_err(), direction.blocks_open(), "{direction:?}");
    }
    edit(Direction::Forward, &|j| {
        j["format"] = 2.into();
        j["direction"] = "sideways".into();
    });
    let why = rj::read(s.path()).unwrap_err();
    assert!(why.contains("journal format 2"), "{why}");
}
