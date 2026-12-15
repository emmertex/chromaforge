//! `crate::upgrade_backup`: copy-before-upgrade; disk-full/crash/corrupt-catalog leaves older store intact.

use std::path::{Path, PathBuf};

use crate::db::DB_FILE;
use crate::journal::{LOG, SNAPSHOT, VERSION};
use crate::tests_v4::{Scratch, older_store, photo, stored_meta};
use crate::upgrade_backup::{FAULT, Fault, README};
use crate::*;

fn open(dir: &Path) -> Result<(Journal, Catalog, LoadReport)> {
    Journal::open(Box::new(FsStore::open(dir).unwrap()))
}

fn with_fault<T>(f: Fault, run: impl FnOnce() -> T) -> T {
    FAULT.with(|c| c.set(Some(f)));
    let out = run();
    FAULT.with(|c| c.set(None));
    out
}

fn kept(dir: &Path, prefix: &str) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir.join("backups")) else { return Vec::new() };
    rd.map(|e| e.unwrap().path()).filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(prefix)).collect()
}

fn v3_library(s: &Scratch) -> String {
    let mut c = Catalog::new();
    for i in 0..10 {
        let p = photo(&mut c, i);
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let snap = format!("{{\"format\":\"lcc-catalog\",\"version\":3,\"seq\":10,\"catalog\":{}}}\n", c.to_snapshot());
    std::fs::write(s.path().join(SNAPSHOT), &snap).unwrap();
    snap
}

#[test]
fn an_upgrade_keeps_a_verified_copy_the_older_version_opens() {
    let s = older_store("keep-copy", Some("11"));
    let log_before = std::fs::read(s.path().join(LOG)).unwrap_or_default();
    let (j, c, r) = open(s.path()).unwrap();
    drop(j);
    assert_eq!(r.upgraded_from, Some(11));
    let copy = r.upgrade_backup.clone().expect("the open names the copy it kept");
    assert_eq!(kept(s.path(), "before-v"), vec![copy.clone()]);
    assert_eq!(stored_meta(&copy, "version").as_deref(), Some("11"), "the copy is still in the older format");
    assert_eq!(stored_meta(s.path(), "version"), Some(VERSION.to_string()), "the library is upgraded");
    assert_eq!(std::fs::read(copy.join(LOG)).unwrap_or_default(), log_before);
    assert!(std::fs::read_to_string(copy.join(README)).unwrap().contains("To go back"));
    assert_eq!(library::latest_backup(s.path()), Some(copy.clone()), "offered as the backup to restore");
    let (_, from_copy, _) = open(&copy).unwrap();
    assert_eq!(from_copy.len(), c.len());
    assert!(!kept(s.path(), "before-v").is_empty());
}

#[test]
fn a_full_disk_while_copying_leaves_the_older_store_and_says_what_to_do() {
    let s = older_store("keep-full", Some("11"));
    let e = with_fault(Fault::DiskFull { after: 4096 }, || open(s.path())).err().expect("refused");
    let msg = e.to_string();
    assert!(matches!(e, CatalogError::Io(_)), "{e:?}");
    assert!(msg.contains("left unchanged") && msg.contains("free some disk space"), "{msg}");
    assert_eq!(stored_meta(s.path(), "version").as_deref(), Some("11"), "not upgraded");
    assert!(kept(s.path(), "before-v").is_empty() && kept(s.path(), ".before-v").is_empty(), "no partial copy left");
    let (_, _, r) = open(s.path()).unwrap();
    assert_eq!(r.upgraded_from, Some(11));
}

/// Issue #1588 (entry 11): a copy that doesn't read back as the original (a failing drive) is no
/// backup: the upgrade is refused, nothing is left of the copy, and the library stays as it was.
#[test]
fn a_copy_that_reads_back_different_refuses_the_upgrade() {
    let s = older_store("keep-spoiled", Some("11"));
    let e = with_fault(Fault::Spoiled, || open(s.path())).err().expect("refused");
    assert!(e.to_string().contains("doesn't match") && e.to_string().contains("left unchanged"), "{e}");
    assert_eq!(stored_meta(s.path(), "version").as_deref(), Some("11"), "not upgraded");
    assert!(kept(s.path(), "before-v").is_empty() && kept(s.path(), ".before-v").is_empty(), "no copy left");
}

#[test]
fn a_crash_while_copying_leaves_the_older_store_and_the_next_open_finishes() {
    let s = older_store("keep-crash", Some("11"));
    assert!(with_fault(Fault::Crash, || open(s.path())).is_err());
    assert_eq!(stored_meta(s.path(), "version").as_deref(), Some("11"), "the library is as the older build left it");
    assert_eq!(kept(s.path(), ".before-v").len(), 1, "the crash left its partial copy");
    assert!(kept(s.path(), "before-v").is_empty(), "never taken for a finished copy");
    let (_, _, r) = open(s.path()).unwrap();
    assert_eq!(r.upgraded_from, Some(11));
    assert!(kept(s.path(), ".before-v").is_empty(), "the partial copy is cleared");
    assert_eq!(kept(s.path(), "before-v").len(), 1);
}

#[test]
fn a_v3_migration_copies_first_and_a_full_disk_leaves_the_v3_files() {
    let s = Scratch::new("keep-v3-full");
    let snap = v3_library(&s);
    let e = with_fault(Fault::DiskFull { after: 100 }, || open(s.path())).err().expect("refused");
    assert!(e.to_string().contains("left unchanged"), "{e}");
    assert_eq!(std::fs::read_to_string(s.path().join(SNAPSHOT)).unwrap(), snap, "the v3 snapshot is untouched");
    assert!(!s.path().join(DB_FILE).exists(), "no store was written");
    assert!(library::needs_migration(s.path()), "still a v3 library");
    let (_, c, r) = open(s.path()).unwrap();
    assert_eq!((r.upgraded_from, c.len()), (Some(3), 10));
    let copy = r.upgrade_backup.expect("a copy");
    assert_eq!(std::fs::read_to_string(copy.join(SNAPSHOT)).unwrap(), snap);
}

#[test]
fn a_damaged_older_catalog_is_refused_before_anything_is_written() {
    let s = older_store("keep-corrupt", Some("11"));
    std::fs::write(s.path().join(DB_FILE), b"not a redb file at all").unwrap();
    let e = open(s.path()).err().expect("refused");
    assert!(matches!(e, CatalogError::Corrupt(_) | CatalogError::Io(_)), "{e:?}");
    assert_eq!(std::fs::read(s.path().join(DB_FILE)).unwrap(), b"not a redb file at all");
    assert!(kept(s.path(), "before-v").is_empty() && kept(s.path(), ".before-v").is_empty());
    let s = Scratch::new("keep-v3-corrupt");
    let snap = v3_library(&s);
    let cut = &snap[..snap.len() / 2];
    std::fs::write(s.path().join(SNAPSHOT), cut).unwrap();
    let r = open(s.path());
    assert_eq!(std::fs::read_to_string(s.path().join(SNAPSHOT)).unwrap(), cut, "the snapshot is left as it was");
    if r.is_err() {
        assert!(!s.path().join(DB_FILE).exists(), "a refused migration writes no store");
    }
}

/// `library::prepare_upgrade` upgrades off-thread with monotonic byte-level progress.
#[test]
fn an_older_store_is_bumped_with_progress_before_the_open() {
    let s = older_store("prepare-bump", Some("17"));
    // pad entry file with spaces (valid JSON) so copy spans multiple chunks for progress observation
    if let Some(entry) = library::find_entry(s.path()) {
        let mut body = std::fs::read_to_string(&entry).unwrap_or_default();
        body.push_str(&" ".repeat(8 << 20));
        std::fs::write(&entry, body).unwrap();
    }
    let ours = s.path().display().to_string();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watcher = {
        let (stop, ours) = (stop.clone(), ours.clone());
        std::thread::spawn(move || {
            let (mut seen, mut furthest) = (Vec::new(), -1.0f32);
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                if let Some(p) = crate::progress::migration().filter(|p| p.library == ours) {
                    assert!((0.0..=1.0).contains(&p.fraction()), "{p:?}");
                    assert!(p.fraction() >= furthest, "progress went backwards: {p:?}");
                    furthest = p.fraction();
                    assert!(!p.describe().is_empty());
                    if seen.last() != Some(&p.phase) {
                        seen.push(p.phase);
                    }
                }
                std::thread::yield_now();
            }
            seen
        })
    };
    assert!(library::prepare_upgrade(s.path()).unwrap());
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let seen = watcher.join().unwrap();
    assert_eq!(stored_meta(s.path(), "version"), Some(VERSION.to_string()), "the store is upgraded");
    assert_eq!(kept(s.path(), "before-v").len(), 1, "the older build's files are kept");
    assert_eq!(seen.first(), Some(&crate::progress::MigrationPhase::Backup), "no progress reported: {seen:?}");
    assert!(crate::progress::migration().is_none_or(|p| p.library != ours), "progress left behind");
    // again: nothing to do, and the open that follows is a plain one in the current format
    assert!(!library::prepare_upgrade(s.path()).unwrap());
    assert_eq!(kept(s.path(), "before-v").len(), 1, "no second copy");
    let (j, c, r) = open(s.path()).unwrap();
    drop(j);
    assert_eq!((r.upgraded_from, c.len()), (None, 3));
}

#[test]
fn a_damaged_store_is_refused_by_the_prepare_step() {
    let s = older_store("prepare-damaged", Some("17"));
    let ours = s.path().display().to_string();
    std::fs::write(s.path().join(DB_FILE), b"not a redb file at all").unwrap();
    let e = library::prepare_upgrade(s.path()).unwrap_err();
    assert!(matches!(e, CatalogError::Corrupt(_) | CatalogError::Io(_)), "{e:?}");
    assert_eq!(std::fs::read(s.path().join(DB_FILE)).unwrap(), b"not a redb file at all");
    assert!(kept(s.path(), "before-v").is_empty() && kept(s.path(), ".before-v").is_empty(), "nothing written");
    assert!(crate::progress::migration().is_none_or(|p| p.library != ours), "progress left behind");
}

/// An `Interrupted` error is an ordinary failure of the copy, not the test-only "simulated crash": the upgrade is
/// refused, the library is left as it was, and the half-made copy is removed (it used to be left behind, as a crash
/// leaves it). A real crash still leaves its partial copy (`a_crash_while_copying_...`).
#[test]
fn an_interrupted_copy_is_refused_and_cleaned_up_like_any_other_failure() {
    let s = older_store("keep-interrupted", Some("11"));
    let e = with_fault(Fault::Interrupted, || open(s.path())).err().expect("refused");
    assert!(e.to_string().contains("left unchanged"), "{e}");
    assert_eq!(stored_meta(s.path(), "version").as_deref(), Some("11"), "not upgraded");
    assert!(kept(s.path(), "before-v").is_empty() && kept(s.path(), ".before-v").is_empty(), "no partial copy left");
    let (_, _, r) = open(s.path()).unwrap();
    assert_eq!(r.upgraded_from, Some(11), "the next open upgrades");
}

/// Progress counts each byte once: the running total over the files so far, out of the total of all of them (the
/// second file used to report the first one's bytes twice, so the bar passed 100 %).
#[test]
fn backup_progress_never_counts_a_byte_twice() {
    let s = Scratch::new("backup-progress");
    let (from, to) = (s.path().join("from"), s.path().join("to"));
    std::fs::create_dir_all(&from).unwrap();
    std::fs::create_dir_all(&to).unwrap();
    let names: Vec<String> = ["a", "b", "c"].iter().map(|n| (*n).to_string()).collect();
    for (n, len) in names.iter().zip([10usize, 20, 30]) {
        std::fs::write(from.join(n), vec![7u8; len]).unwrap();
    }
    crate::upgrade_backup::REPORTED.with(|r| r.borrow_mut().clear());
    crate::upgrade_backup::copy_synced(&from, &to, &names).unwrap();
    let reported = crate::upgrade_backup::REPORTED.with(|r| r.borrow().clone());
    assert_eq!(reported, vec![(10, 60), (30, 60), (60, 60)], "one report per file, each the running total out of the whole");
}

/// A file already in the backup folder is never overwritten by a copy (it used to be truncated): the copy refuses.
#[test]
fn a_backup_never_overwrites_a_file_that_is_already_there() {
    let s = Scratch::new("backup-no-overwrite");
    let (from, to) = (s.path().join("from"), s.path().join("to"));
    std::fs::create_dir_all(&from).unwrap();
    std::fs::create_dir_all(&to).unwrap();
    std::fs::write(from.join("a"), b"new").unwrap();
    std::fs::write(to.join("a"), b"kept").unwrap();
    let e = crate::upgrade_backup::copy_synced(&from, &to, &["a".to_string()]).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists, "{e}");
    assert_eq!(std::fs::read(to.join("a")).unwrap(), b"kept");
}

/// A live state file (presets, folder stamps) that the app rewrites by renaming a new file over it while it is being
/// copied is no mismatch: the copy is checked against the file that was read, not against whatever is at its path later.
#[test]
fn a_file_rewritten_while_it_is_backed_up_is_checked_against_what_was_read() {
    let s = Scratch::new("backup-rewritten");
    let (from, to) = (s.path().join("from"), s.path().join("to"));
    std::fs::create_dir_all(&from).unwrap();
    std::fs::create_dir_all(&to).unwrap();
    std::fs::write(from.join("presets.json"), b"the presets as they were").unwrap();
    with_fault(Fault::SourceRewritten, || crate::upgrade_backup::copy_synced(&from, &to, &["presets.json".to_string()])).unwrap();
    assert_eq!(std::fs::read(to.join("presets.json")).unwrap(), b"the presets as they were");
    assert_ne!(std::fs::read(from.join("presets.json")).unwrap(), b"the presets as they were", "the app's new file is at the path");
}

/// A copy that reads back different is refused by the shared copy whatever the file is: the file that was read still
/// decides (the rewritten-source test above must not make every copy pass).
#[test]
fn a_backup_copy_that_reads_back_different_is_refused() {
    let s = Scratch::new("backup-spoiled-file");
    let (from, to) = (s.path().join("from"), s.path().join("to"));
    std::fs::create_dir_all(&from).unwrap();
    std::fs::create_dir_all(&to).unwrap();
    std::fs::write(from.join("a"), b"bytes").unwrap();
    let e = with_fault(Fault::Spoiled, || crate::upgrade_backup::copy_synced(&from, &to, &["a".to_string()])).unwrap_err();
    assert!(e.to_string().contains("backup of a") && e.to_string().contains("doesn't match"), "{e}");
}

/// A signal that interrupts a read of a file being backed up is retried, not a failed backup.
#[test]
fn an_interrupted_read_does_not_fail_a_backup() {
    let s = Scratch::new("backup-eintr");
    let (from, to) = (s.path().join("from"), s.path().join("to"));
    std::fs::create_dir_all(&from).unwrap();
    std::fs::create_dir_all(&to).unwrap();
    std::fs::write(from.join("a"), vec![9u8; (1 << 20) + 3]).unwrap();
    with_fault(Fault::InterruptedReads, || crate::upgrade_backup::copy_synced(&from, &to, &["a".to_string()])).unwrap();
    assert_eq!(std::fs::read(to.join("a")).unwrap(), vec![9u8; (1 << 20) + 3]);
}

/// The names a backup holds: the files given, then the library's entry file and its settings file.
#[test]
fn a_backup_holds_the_given_files_then_the_entry_file_and_the_settings_file() {
    let s = older_store("backup-names", Some("11"));
    let names = crate::upgrade_backup::with_entry_and_settings(s.path(), &["a", "b"]);
    let entry = library::find_entry(s.path()).and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).expect("an entry file");
    assert_eq!(names, ["a".to_string(), "b".to_string(), entry, library::SETTINGS_FILE.to_string()]);
    assert_eq!(
        crate::upgrade_backup::with_entry_and_settings(&s.path().join("none"), &[] as &[&str]),
        [library::SETTINGS_FILE.to_string()],
        "no entry file: none named"
    );
}
