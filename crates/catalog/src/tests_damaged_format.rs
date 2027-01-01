//! A store whose pages fail their checksums is damaged, whatever it says about itself: a flipped bit in the format or
//! version value used to read as "made by another app" or "made by a newer version", which sends the user away from the
//! backup that would help. A store that really is another app's, or newer, keeps its own message. Nothing here changes
//! the store, and the private copy the check makes is gone afterwards (shown where the test names the folder: tests run
//! in parallel, so the shared temporary folder can't be counted).

use std::path::{Path, PathBuf};

use redb::Database;

use crate::db::{CatalogDb, DB_FILE, FORMAT, META, damage_behind};
use crate::journal::VERSION;
use crate::tests_open_writes_nothing::state;
use crate::tests_v4::Scratch;
use crate::*;

fn store(s: &Scratch) -> PathBuf {
    let p = s.path().join(DB_FILE);
    drop(CatalogDb::create(&p).unwrap());
    p
}

/// A value in the store's meta table, written the way the store writes it (a valid commit: checksums included).
fn set_meta(path: &Path, key: &str, value: &str) {
    let db = Database::open(path).unwrap();
    let w = db.begin_write().unwrap();
    {
        let mut m = w.open_table(META).unwrap();
        m.insert(key, value.as_bytes()).unwrap();
    }
    w.commit().unwrap();
}

/// Flip one bit in the first byte of every copy of `needle` in the file (what a flip in flight does to the page that
/// holds it, with the page's checksum, kept in its parent, no longer matching). Returns how many copies.
fn flip_every(path: &Path, needle: &[u8]) -> usize {
    let mut b = std::fs::read(path).unwrap();
    let at: Vec<usize> = (0..b.len().saturating_sub(needle.len())).filter(|&i| b[i..i + needle.len()] == *needle).collect();
    for &i in &at {
        b[i] ^= 1;
    }
    std::fs::write(path, b).unwrap();
    at.len()
}

fn open_error(path: &Path) -> CatalogError {
    match CatalogDb::open(path) {
        Err(e) => e,
        Ok(_) => panic!("the store opened"),
    }
}

/// The reported case: one flipped bit in this app's own format value reads as another app's catalog.
#[test]
fn a_flipped_bit_in_the_format_is_damage_not_another_app() {
    let s = Scratch::new("flip-format");
    let p = store(&s);
    assert!(flip_every(&p, FORMAT.as_bytes()) >= 1, "the format value is in the file");
    let before = state(s.path());
    let e = open_error(&p);
    assert!(matches!(e, CatalogError::Corrupt(_)), "{e}");
    assert!(e.to_string().contains("restore it from a backup"), "{e}");
    assert!(!e.to_string().contains("another app"), "{e}");
    assert_eq!(state(s.path()), before, "the store is as it was, bytes and modification time");
}

/// The same for a flipped bit in a version that read as newer than this build.
#[test]
fn a_flipped_bit_in_a_newer_version_is_damage_not_a_newer_app() {
    let s = Scratch::new("flip-version");
    let p = store(&s);
    set_meta(&p, "version", "7777");
    assert!(matches!(open_error(&p), CatalogError::Newer(_)), "a valid store of a newer format is refused as newer");
    assert_eq!(flip_every(&p, b"7777"), 1, "one copy of the value");
    let e = open_error(&p);
    assert!(matches!(e, CatalogError::Corrupt(_)), "{e}");
}

/// An undamaged store of another app, or of a newer format, keeps its own refusal, and is left exactly as it was.
#[test]
fn a_sound_foreign_or_newer_store_keeps_its_own_refusal() {
    let s = Scratch::new("sound");
    let p = store(&s);
    set_meta(&p, "format", "zz-another-app-db");
    let before = state(s.path());
    let e = open_error(&p);
    assert!(matches!(e, CatalogError::Foreign(_)), "{e}");
    assert!(e.to_string().contains("zz-another-app-db"), "{e}");
    assert_eq!(state(s.path()), before);
    set_meta(&p, "format", FORMAT);
    set_meta(&p, "version", &(VERSION + 1).to_string());
    let before = state(s.path());
    let e = open_error(&p);
    assert!(matches!(e, CatalogError::Newer(_)), "{e}");
    assert_eq!(state(s.path()), before);
}

/// The copy's limits: a store above the size limit, and a folder the copy can't go to, are not checked and keep what
/// the store said; at the limit it is checked. The temporary folder is empty afterwards in every case.
#[test]
fn the_check_has_a_size_limit_and_gives_way_when_it_cannot_copy() {
    let s = Scratch::new("limits");
    let p = store(&s);
    assert!(flip_every(&p, FORMAT.as_bytes()) >= 1);
    let len = std::fs::metadata(&p).unwrap().len();
    let tmp = Scratch::new("limits-tmp");
    let said = || CatalogError::Foreign("said".into());
    let verdict = |max: u64, folder: &Path| damage_behind(&p, said(), folder, max);
    assert!(matches!(verdict(len, tmp.path()), CatalogError::Corrupt(_)), "at the limit it is checked");
    assert!(matches!(verdict(len + 1, tmp.path()), CatalogError::Corrupt(_)), "below the limit it is checked");
    assert!(matches!(verdict(len - 1, tmp.path()), CatalogError::Foreign(_)), "one byte over the limit it is not");
    assert!(matches!(verdict(len, &tmp.path().join("no-such-folder")), CatalogError::Foreign(_)), "no folder to copy to");
    assert!(matches!(damage_behind(&s.path().join("gone.redb"), said(), tmp.path(), len), CatalogError::Foreign(_)), "no store to copy");
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
}

/// The check copy leaves room on the drive it is made on: without it the store is not checked.
#[test]
fn the_check_copy_is_not_made_where_it_would_fill_the_drive() {
    use crate::db::CHECK_COPY_LEAVES_FREE;
    use crate::upgrade_backup::FREE_SPACE;
    let s = Scratch::new("room");
    let p = store(&s);
    assert!(flip_every(&p, FORMAT.as_bytes()) >= 1);
    let enough = std::fs::metadata(&p).unwrap().len() + CHECK_COPY_LEAVES_FREE;
    let tmp = Scratch::new("room-tmp");
    let with_free = |free: Option<u64>| {
        FREE_SPACE.with(|c| c.set(Some(free)));
        let e = damage_behind(&p, CatalogError::Foreign("said".into()), tmp.path(), u64::MAX);
        FREE_SPACE.with(|c| c.set(None));
        e
    };
    assert!(matches!(with_free(Some(enough - 1)), CatalogError::Foreign(_)), "one byte short");
    assert!(matches!(with_free(Some(enough)), CatalogError::Corrupt(_)), "just enough");
    assert!(matches!(with_free(None), CatalogError::Corrupt(_)), "a drive that can't say is tried");
}

/// A copy a killed process left behind is removed by the next check; a recent one, which may be in use, and any other
/// file are left alone.
#[test]
fn an_old_check_copy_is_swept_and_nothing_else() {
    use crate::db::CHECK_COPY_PREFIX;
    let s = Scratch::new("sweep");
    let p = store(&s);
    let tmp = Scratch::new("sweep-tmp");
    let now = chrono::Utc::now().timestamp();
    let old = format!("{CHECK_COPY_PREFIX}{}-1-0.redb", now - 2 * 24 * 60 * 60);
    let kept = [
        format!("{CHECK_COPY_PREFIX}{}-1-0.redb", now - 60),
        format!("{CHECK_COPY_PREFIX}12-0.redb"),
        format!("{CHECK_COPY_PREFIX}notatime-1-0.redb"),
        format!("{CHECK_COPY_PREFIX}1-1-0.other"),
        "catalog.redb".to_string(),
    ];
    for name in kept.iter().chain([&old]) {
        std::fs::write(tmp.path().join(name), b"x").unwrap();
    }
    let _ = damage_behind(&p, CatalogError::Foreign("said".into()), tmp.path(), u64::MAX);
    assert!(!tmp.path().join(&old).exists(), "the old copy is removed");
    for name in &kept {
        assert!(tmp.path().join(name).exists(), "{name} is left");
    }
}

/// An intact store that says something odd about itself is not made out to be damaged by the check.
#[test]
fn an_intact_copy_is_not_called_damaged() {
    let s = Scratch::new("intact");
    let p = store(&s);
    let tmp = Scratch::new("intact-tmp");
    let e = damage_behind(&p, CatalogError::Newer("v9".into()), tmp.path(), u64::MAX);
    assert!(matches!(e, CatalogError::Newer(_)), "{e}");
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
}
