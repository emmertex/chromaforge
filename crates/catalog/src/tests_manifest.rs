//! `crate::manifest` and `crate::lineage`: what a backup and a copy kept before an upgrade say about themselves.

use std::path::Path;

use crate::db::DB_FILE;
use crate::journal::VERSION;
use crate::library::{BACKUPS_DIR, CatalogSettings};
use crate::lineage::{self, Epoch, LINEAGE_FILE, Lineage, MAX_EPOCHS};
use crate::manifest::{self, MANIFEST_FILE, Manifest, Reason};
use crate::tests_v4::{Scratch, older_store, photo};
use crate::*;

fn library(tag: &str, photos: u64) -> (Scratch, std::path::PathBuf, Journal, Catalog) {
    let s = Scratch::new(tag);
    let dir = s.path().join("lib");
    std::fs::create_dir_all(&dir).unwrap();
    let (mut j, mut c, _) = Journal::open(Box::new(FsStore::open(&dir).unwrap())).unwrap();
    for i in 0..photos {
        let p = photo(&mut c, i);
        let op = Op::AddPhoto { photo: Box::new(p) };
        c.apply(op.clone()).unwrap();
        j.append(&c, &[op]).unwrap();
    }
    (s, dir, j, c)
}

fn epoch(id: char, fork_at: Option<u64>) -> Epoch {
    Epoch { id: id.to_string().repeat(32), fork_at }
}

#[test]
fn a_backup_holds_a_manifest_that_says_what_it_is_and_is_whole() {
    let (_s, dir, mut j, c) = library("bk2-manifest", 5);
    std::fs::write(dir.join("people.json"), b"{\"people\":[]}").unwrap();
    let made = j.backup(&c, &dir.join(BACKUPS_DIR), 0).unwrap();
    let m = manifest::read(&made).unwrap().expect("a manifest");
    assert_eq!((m.format, m.reason, m.catalog_format), (manifest::FORMAT, Reason::Manual, VERSION));
    assert_eq!(m.next_photo, Some(c.next_photo_id()));
    assert!(m.next_photo_exact);
    assert_eq!(m.seq, Some(j.seq()), "the catalog the copy holds");
    assert_eq!(m.library_id, CatalogSettings::load(&dir).library_id);
    assert!(m.library_id.is_some(), "a backup gives the library an id");
    let by_name = |n: &str| m.files.iter().find(|f| f.name == n).unwrap_or_else(|| panic!("{n} is not in {:?}", m.files));
    assert_eq!(by_name("people.json").class, "userMade");
    assert_eq!(by_name("people.json").bytes, 13);
    assert_eq!(by_name(DB_FILE).class, "catalog");
    assert_eq!(by_name(LINEAGE_FILE).class, "catalog");
    assert!(m.files.iter().all(|f| f.name != MANIFEST_FILE), "the manifest does not list itself");
    assert!(manifest::verify(&made, &m).is_empty());
    assert_eq!(m.lineage, lineage::read(&dir).unwrap(), "the chain in the manifest is the folder's");
    assert_eq!(lineage::read(&made).unwrap(), m.lineage, "and the copy holds the file");
}

/// The manifest is checked against what is there: a changed byte, a missing file, an extra one, a folder that became a file.
#[test]
fn a_changed_missing_or_extra_file_is_found_by_the_manifest() {
    let (_s, dir, mut j, c) = library("bk2-verify", 2);
    std::fs::create_dir_all(dir.join("genfill/7")).unwrap();
    std::fs::write(dir.join("genfill/7/a.lcpatch"), b"patch a").unwrap();
    std::fs::write(dir.join("people.json"), b"{\"people\":[]}").unwrap();
    let made = j.backup(&c, &dir.join(BACKUPS_DIR), 0).unwrap();
    let m = manifest::read(&made).unwrap().unwrap();
    let fills = m.files.iter().find(|f| f.name == "genfill").unwrap();
    assert!(fills.folder);
    assert_eq!((fills.files, fills.bytes), (Some(1), 7), "a folder store is one entry, with its count and bytes");

    // same size, one byte different: the checksum, not the size, finds it
    std::fs::write(made.join("people.json"), &b"{\"people\":[ ]}"[..13]).unwrap();
    let problems = manifest::verify(&made, &m);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("people.json") && problems[0].contains("checksum"), "{problems:?}");
    std::fs::write(made.join("people.json"), b"{\"people\":[]}").unwrap();
    assert!(manifest::verify(&made, &m).is_empty(), "put back, it matches again");

    // a file inside a folder store
    std::fs::write(made.join("genfill/7/a.lcpatch"), b"patch b").unwrap();
    assert!(manifest::verify(&made, &m).iter().any(|p| p.contains("genfill")));
    std::fs::write(made.join("genfill/7/a.lcpatch"), b"patch a").unwrap();
    std::fs::write(made.join("genfill/7/extra.lcpatch"), b"x").unwrap();
    assert!(manifest::verify(&made, &m).iter().any(|p| p.contains("genfill")), "a file added inside a folder store");
    std::fs::remove_file(made.join("genfill/7/extra.lcpatch")).unwrap();

    std::fs::remove_file(made.join("people.json")).unwrap();
    assert!(manifest::verify(&made, &m).iter().any(|p| p.contains("people.json") && p.contains("not in the copy")));
    std::fs::write(made.join("people.json"), b"{\"people\":[]}").unwrap();
    std::fs::write(made.join("stray.json"), b"x").unwrap();
    assert!(manifest::verify(&made, &m).iter().any(|p| p.contains("stray.json") && p.contains("not in the manifest")));
}

/// The manifest goes in last, after the integrity test: a backup that fails it is not published and has no manifest.
#[test]
fn the_manifest_is_written_after_the_copy_is_checked_and_a_folder_without_it_is_legacy() {
    let (_s, dir, mut j, c) = library("bk2-legacy", 2);
    let made = j.backup(&c, &dir.join(BACKUPS_DIR), 0).unwrap();
    assert!(made.join(MANIFEST_FILE).is_file());
    std::fs::remove_file(made.join(MANIFEST_FILE)).unwrap();
    assert_eq!(manifest::read(&made).unwrap(), None, "a backup from before manifests: no manifest, not an error");
    assert!(library::latest_backup(&dir).is_some(), "and it is still a backup to restore");
    // (the manifest's own file is left out of every copy of a library, so a restore of one never brings it back)
    assert!(!library_files::files_to_keep().contains(&MANIFEST_FILE));
}

#[test]
fn a_manifest_that_cannot_be_used_says_why_and_is_never_taken_for_none() {
    let s = Scratch::new("bk2-bad-manifest");
    let at = |body: &[u8]| {
        std::fs::write(s.path().join(MANIFEST_FILE), body).unwrap();
        manifest::read(s.path())
    };
    assert!(at(b"{ not json").unwrap_err().contains("isn't a backup's manifest"));
    assert!(at(b"").is_err(), "an empty file is damage, not a legacy backup");
    let (_s2, dir, mut j, c) = library("bk2-newer-manifest", 1);
    let made = j.backup(&c, &dir.join(BACKUPS_DIR), 0).unwrap();
    let mut m = manifest::read(&made).unwrap().unwrap();
    m.format = manifest::FORMAT + 1;
    manifest::write(&made, &m).unwrap();
    assert!(manifest::read(&made).unwrap_err().contains("this version reads"), "a newer build's manifest is refused, not guessed at");
    m.format = manifest::FORMAT;
    m.lineage = Some(Lineage { epochs: vec![], high_water: 0 });
    manifest::write(&made, &m).unwrap();
    assert!(manifest::read(&made).unwrap_err().contains("lineage"));
    // a link where the manifest should be is not followed
    #[cfg(unix)]
    {
        let elsewhere = s.path().join("elsewhere.json");
        std::fs::write(&elsewhere, b"{}").unwrap();
        let folder = s.path().join("linked");
        std::fs::create_dir_all(&folder).unwrap();
        std::os::unix::fs::symlink(&elsewhere, folder.join(MANIFEST_FILE)).unwrap();
        assert!(manifest::read(&folder).is_err(), "a manifest that is a link is refused");
    }
}

#[test]
fn a_lineage_is_checked_on_both_sides_of_its_limits() {
    let ok = Lineage { epochs: vec![epoch('a', Some(10)), epoch('b', Some(10)), epoch('c', None)], high_water: 0 };
    assert_eq!(ok.check(), Ok(()), "a fork at the same id twice is allowed: monotone, not strictly");
    let backwards = Lineage { epochs: vec![epoch('a', Some(10)), epoch('b', Some(9)), epoch('c', None)], high_water: 0 };
    assert!(backwards.check().unwrap_err().contains("before"));
    let open_in_the_middle = Lineage { epochs: vec![epoch('a', None), epoch('b', None)], high_water: 0 };
    assert!(open_in_the_middle.check().is_err());
    let closed_at_the_end = Lineage { epochs: vec![epoch('a', Some(1))], high_water: 0 };
    assert!(closed_at_the_end.check().is_err());
    let twice = Lineage { epochs: vec![epoch('a', Some(1)), epoch('a', None)], high_water: 0 };
    assert!(twice.check().unwrap_err().contains("repeats"));
    assert!(Lineage { epochs: vec![], high_water: 0 }.check().is_err(), "an empty chain is not a lineage");
    let short_id = Lineage { epochs: vec![Epoch { id: "abc".into(), fork_at: None }], high_water: 0 };
    assert!(short_id.check().is_err());
    let upper = Lineage { epochs: vec![Epoch { id: "A".repeat(32), fork_at: None }], high_water: 0 };
    assert!(upper.check().is_err(), "ids are lower-case hex, as minted");
    // the cap: at it is allowed, one over is not (and never cut)
    let chain = |n: usize| {
        let mut epochs: Vec<Epoch> = (0..n).map(|i| Epoch { id: format!("{i:032x}"), fork_at: Some(i as u64) }).collect();
        if let Some(last) = epochs.last_mut() {
            last.fork_at = None;
        }
        Lineage { epochs, high_water: 0 }
    };
    assert_eq!(chain(MAX_EPOCHS).check(), Ok(()));
    assert!(chain(MAX_EPOCHS + 1).check().unwrap_err().contains("more than"));
}

#[test]
fn a_minted_lineage_is_random_and_a_damaged_file_is_never_overwritten() {
    let s = Scratch::new("bk2-lineage-file");
    let a = Lineage::minted(5).unwrap();
    let b = Lineage::minted(5).unwrap();
    assert_ne!(a.epochs[0].id, b.epochs[0].id, "128 random bits");
    assert_eq!(a.check(), Ok(()));
    assert_eq!(lineage::read(s.path()).unwrap(), None, "no file: none");
    let made = lineage::ensure(s.path(), 7).unwrap();
    assert_eq!((made.epochs.len(), made.high_water), (1, 7));
    assert_eq!(lineage::read(s.path()).unwrap(), Some(made.clone()));
    // the chain stays; the high water only rises
    assert_eq!(lineage::ensure(s.path(), 3).unwrap(), made, "lower: nothing changes");
    let before = std::fs::metadata(s.path().join(LINEAGE_FILE)).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    lineage::ensure(s.path(), 7).unwrap();
    assert_eq!(std::fs::metadata(s.path().join(LINEAGE_FILE)).unwrap().modified().unwrap(), before, "equal: not written at all");
    let raised = lineage::ensure(s.path(), 9).unwrap();
    assert_eq!((raised.high_water, &raised.epochs), (9, &made.epochs));
    // a file that is there and cannot be used is left as it is, with the reason
    std::fs::write(s.path().join(LINEAGE_FILE), b"[1, 2").unwrap();
    assert!(lineage::ensure(s.path(), 9).is_err());
    assert_eq!(std::fs::read(s.path().join(LINEAGE_FILE)).unwrap(), b"[1, 2", "not overwritten: the proof it held may be what a person wants");
}

/// A backup of a library whose lineage file is damaged is still made (without the chain), and says so.
#[test]
fn a_backup_is_still_made_when_the_lineage_cannot_be_used() {
    let (_s, dir, mut j, c) = library("bk2-damaged-lineage", 2);
    std::fs::write(dir.join(LINEAGE_FILE), b"nonsense").unwrap();
    let made = j.backup(&c, &dir.join(BACKUPS_DIR), 0).unwrap();
    let m = manifest::read(&made).unwrap().unwrap();
    assert_eq!(m.lineage, None, "no chain is claimed");
    assert_eq!(std::fs::read(made.join(LINEAGE_FILE)).unwrap(), b"nonsense", "the file is copied as it is");
}

/// The chain is the library's, not the backup's: two backups of one library carry one chain, and the high water follows
/// the id counter without a rewrite when nothing was imported.
#[test]
fn two_backups_of_one_library_share_a_chain_and_the_high_water_follows_the_counter() {
    let (_s, dir, mut j, mut c) = library("bk2-two-backups", 3);
    let first = j.backup(&c, &dir.join(BACKUPS_DIR), 0).unwrap();
    let chain = lineage::read(&dir).unwrap().unwrap();
    let before = std::fs::metadata(dir.join(LINEAGE_FILE)).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let second = j.backup(&c, &dir.join(BACKUPS_DIR), 0).unwrap();
    assert_eq!(std::fs::metadata(dir.join(LINEAGE_FILE)).unwrap().modified().unwrap(), before, "nothing imported: not rewritten");
    let p = photo(&mut c, 99);
    let op = Op::AddPhoto { photo: Box::new(p) };
    c.apply(op.clone()).unwrap();
    j.append(&c, &[op]).unwrap();
    let third = j.backup(&c, &dir.join(BACKUPS_DIR), 0).unwrap();
    let after = lineage::read(&dir).unwrap().unwrap();
    assert_eq!(after.epochs, chain.epochs);
    assert_eq!(after.high_water, c.next_photo_id());
    assert!(after.high_water > chain.high_water);
    for made in [first, second, third] {
        assert_eq!(lineage::read(&made).unwrap().unwrap().epochs, chain.epochs);
    }
}

fn the_manifest_of(copy: &Path) -> Manifest {
    manifest::read(copy).unwrap().expect("the copy has a manifest")
}

/// The pre-upgrade copy: the manifest says it is that, from which format, and that the id counter is a lower bound.
#[test]
fn the_copy_kept_before_an_upgrade_has_a_manifest_and_mints_the_lineage() {
    let s = older_store("bk2-upgrade", Some("11"));
    assert!(!s.path().join(LINEAGE_FILE).exists());
    let (j, _c, r) = Journal::open(Box::new(FsStore::open(s.path()).unwrap())).unwrap();
    drop(j);
    let copy = r.upgrade_backup.expect("a copy was kept");
    let m = the_manifest_of(&copy);
    assert_eq!((m.reason, m.catalog_format), (Reason::BeforeUpgrade, 11));
    assert!(m.seq.is_some());
    assert!(manifest::verify(&copy, &m).is_empty());
    let chain = lineage::read(s.path()).unwrap().expect("the upgrade minted a lineage in the folder");
    assert_eq!(lineage::read(&copy).unwrap(), Some(chain.clone()), "the copy holds the same one: a later rollback is not unproven");
    assert_eq!(m.lineage, Some(chain));
    let readme = m.files.iter().find(|f| f.name == "README.txt").expect("the note is listed");
    assert_eq!(readme.class, "note");
}

/// The v3 migration copies before it reads anything: the manifest says the counter is not known, and never says 0.
#[test]
fn the_copy_kept_before_a_v3_migration_says_the_counter_is_not_known() {
    let s = Scratch::new("bk2-v3");
    let mut c = Catalog::new();
    for i in 0..4 {
        let p = photo(&mut c, i);
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let snap = format!("{{\"format\":\"lcc-catalog\",\"version\":3,\"seq\":4,\"catalog\":{}}}\n", c.to_snapshot());
    std::fs::write(s.path().join(crate::journal::SNAPSHOT), snap).unwrap();
    let (_j, _c, r) = Journal::open(Box::new(FsStore::open(s.path()).unwrap())).unwrap();
    let m = the_manifest_of(&r.upgrade_backup.expect("a copy"));
    assert_eq!((m.reason, m.catalog_format), (Reason::BeforeUpgrade, 3));
    assert_eq!(m.next_photo, None, "unknown, not 0: a 0 would trim everything");
    assert!(!m.next_photo_exact);
    assert_eq!(m.generation, None);
}

/// Where the store is read first (the first call site of the three), the head's counter is a lower bound, and says so.
#[test]
fn a_copy_made_before_the_store_is_loaded_records_the_head_counter_as_a_lower_bound() {
    let s = older_store("bk2-prepare", Some("11"));
    assert!(library::prepare_upgrade(s.path()).unwrap(), "the prepare step upgraded it");
    let copy = std::fs::read_dir(s.path().join(BACKUPS_DIR))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("before-v")))
        .expect("a copy");
    let m = the_manifest_of(&copy);
    assert!(!m.next_photo_exact, "the head record can lag the log");
    assert!(m.seq.is_some());
    assert!(manifest::verify(&copy, &m).is_empty());
}

/// The standing of a store is read without writing it: no byte or time of the file changes.
#[test]
fn reading_where_a_store_stands_writes_nothing() {
    let (_s, dir, mut j, c) = library("bk2-standing", 3);
    j.snapshot(&c).unwrap();
    drop(j);
    let path = dir.join(DB_FILE);
    let (bytes, modified) = (std::fs::read(&path).unwrap(), std::fs::metadata(&path).unwrap().modified().unwrap());
    std::thread::sleep(std::time::Duration::from_millis(20));
    let db = crate::db::CatalogDb::open(&path).unwrap();
    let s = db.standing().unwrap();
    assert_eq!(s.version, VERSION);
    assert!(s.head_next_photo.is_some_and(|n| n <= c.next_photo_id()), "a lower bound of the counter, never above it");
    drop(db);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), modified);
}

// ---- the backup in three parts: prepared on the library's thread, built on any thread, finished on the library's thread

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::library::BackupStop;
use crate::upgrade_backup::{CopyControl, CopyPhase};

/// A library with a few megabytes in a folder store, so a copy reports several times before it is over.
fn library_with_weight(tag: &str) -> (Scratch, std::path::PathBuf, Journal, Catalog) {
    let (s, dir, j, c) = library(tag, 3);
    std::fs::create_dir_all(dir.join("genfill/9")).unwrap();
    for n in 0..3 {
        std::fs::write(dir.join(format!("genfill/9/{n}.lcpatch")), vec![n as u8 + 1; 3 << 20]).unwrap();
    }
    (s, dir, j, c)
}

fn backups_in(dir: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir.join(BACKUPS_DIR)) else { return Vec::new() };
    let mut v: Vec<String> = rd.map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

#[test]
fn a_backup_in_three_parts_reports_each_phase_in_order_to_its_total() {
    let (_s, dir, mut j, c) = library_with_weight("bk23-progress");
    let job = j.backup_prepare(&c, &dir.join(BACKUPS_DIR), 0, Reason::Manual).unwrap();
    assert!(job.staging().is_dir(), "prepared: the hidden folder is made");
    assert!(!job.dest().exists(), "and the backup is not there yet");
    let seen = Mutex::new(Vec::new());
    let report = |p: CopyPhase, d: u64, t: u64| seen.lock().unwrap().push((p, d, t));
    job.run(&CopyControl { cancel: None, progress: Some(&report) }).unwrap();
    assert!(job.dest().is_dir() && !job.staging().exists(), "built: published under its own name");
    assert_eq!(CatalogSettings::load(&dir).last_backup, None, "but the library does not say it was backed up until the third part");
    let made = j.backup_finish(&job).unwrap();
    assert_eq!(made, job.dest());
    assert!(CatalogSettings::load(&dir).last_backup.is_some());

    let seen = seen.into_inner().unwrap();
    let copying: Vec<_> = seen.iter().filter(|r| r.0 == CopyPhase::Copying).collect();
    let checking: Vec<_> = seen.iter().filter(|r| r.0 == CopyPhase::Checking).collect();
    assert!(copying.len() > 3 && checking.len() > 3, "several reports of each: {} and {}", copying.len(), checking.len());
    let first_check = seen.iter().position(|r| r.0 == CopyPhase::Checking).unwrap();
    assert!(seen[..first_check].iter().all(|r| r.0 == CopyPhase::Copying) && seen[first_check..].iter().all(|r| r.0 == CopyPhase::Checking));
    for phase in [&copying, &checking] {
        assert!(phase.windows(2).all(|w| w[0].1 <= w[1].1), "never goes backwards");
        assert!(phase.iter().all(|r| r.1 <= r.2), "never past its total");
        let last = phase.last().unwrap();
        assert_eq!(last.1, last.2, "ends at its total");
    }
    assert!(copying.last().unwrap().2 >= 9 << 20, "the folder store's bytes are in the total");
    assert!(manifest::verify(&made, &manifest::read(&made).unwrap().unwrap()).is_empty());
}

/// The flag is read before every file and every chunk of the copy and of the check: set before the run it stops it before
/// anything is made, set at a report it stops there, with no further report. Whichever, no backup is published, none is
/// left hidden, the library is not marked as backed up and the next backup is made as if none had been tried.
#[test]
fn a_cancelled_backup_stops_at_once_leaves_nothing_and_the_next_one_is_made() {
    for stop_at in [None, Some(CopyPhase::Copying), Some(CopyPhase::Checking)] {
        let (_s, dir, mut j, c) = library_with_weight("bk23-cancel");
        let job = j.backup_prepare(&c, &dir.join(BACKUPS_DIR), 0, Reason::Exit).unwrap();
        let cancel = AtomicBool::new(stop_at.is_none());
        // (how many reports came after the one that set the flag)
        let after = Mutex::new(0usize);
        // (in the middle of a file of the folder store, not at the end of a small one: the flag must stop a chunk, not only
        // the next file)
        let report = |p: CopyPhase, d: u64, _t: u64| {
            if cancel.load(Ordering::Relaxed) {
                *after.lock().unwrap() += 1;
            } else if stop_at == Some(p) && d > (4 << 20) {
                cancel.store(true, Ordering::Relaxed);
            }
        };
        let r = job.run(&CopyControl { cancel: Some(&cancel), progress: Some(&report) });
        assert!(matches!(r, Err(BackupStop::Cancelled)), "stopping at {stop_at:?}: {r:?}");
        assert_eq!(*after.lock().unwrap(), 0, "stopping at {stop_at:?}: not another chunk is read once the flag is set");
        assert!(!job.dest().exists() && !job.staging().exists(), "nothing published, nothing hidden left");
        assert!(backups_in(&dir).iter().all(|n| !n.contains("partial")), "{:?}", backups_in(&dir));
        assert_eq!(CatalogSettings::load(&dir).last_backup, None, "the library was not marked as backed up");
        let made = j.backup(&c, &dir.join(BACKUPS_DIR), 0).unwrap();
        assert!(manifest::read(&made).unwrap().is_some(), "the next backup is made whole");
    }
}
