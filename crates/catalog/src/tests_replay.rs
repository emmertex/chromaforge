//! Every reader that follows a catalog log reads the same log the same way: the open, the import from a catalog, the
//! copy of a library with its log, and the older library's import.

use std::path::{Path, PathBuf};

use crate::journal::{Follow, Journal, LOG, LogEnd, SNAPSHOT, VERSION, decode_line, encode_record};
use crate::store::MemStore;
use crate::{Catalog, Op, Photo, PhotoId, Source};

/// The number of the last change the stored state holds.
const HELD: u64 = 6;

fn base() -> Catalog {
    let mut c = Catalog::new();
    for scene in 1..=3 {
        let id = c.alloc_photo_id();
        let p = Photo::new(id, Source::Demo { scene }, "a.jpg", "JPEG", 10, 10, "2026-12-30T00:00:00Z");
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    c
}

fn rating(seq: u64, id: u64, rating: u8) -> String {
    format!("{}\n", encode_record(seq, &Op::SetRating { id: PhotoId(id), rating }).trim_end())
}

fn ratings(c: &Catalog) -> [u8; 3] {
    [1, 2, 3].map(|i| c.photo(PhotoId(i)).map_or(99, |p| p.rating))
}

fn folder(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lcc-replay-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn snapshot(format: &str, version: u32) -> Vec<u8> {
    format!("{{\"format\":\"{format}\",\"version\":{version},\"seq\":{HELD},\"catalog\":{}}}\n", base().to_snapshot()).into_bytes()
}

fn by_open(log: &[u8]) -> [u8; 3] {
    let m = MemStore::new();
    m.set(SNAPSHOT, snapshot(crate::journal::FORMAT, VERSION));
    m.set(LOG, log.to_vec());
    ratings(&Journal::open_json(Box::new(m), false).unwrap().1)
}

fn store_at(dir: &Path) -> crate::db::CatalogDb {
    let mut db = crate::db::CatalogDb::create(&dir.join(crate::db::DB_FILE)).unwrap();
    db.checkpoint(&base(), HELD).unwrap();
    db
}

fn by_import(dir: &Path, log: &[u8]) -> ([u8; 3], bool) {
    drop(store_at(dir));
    std::fs::write(dir.join(LOG), log).unwrap();
    let (cat, report) = crate::transfer::load_readonly_with_report(dir).unwrap();
    (ratings(&cat), report.any_loss())
}

fn by_copy(dir: &Path, log: &[u8]) -> [u8; 3] {
    ratings(&store_at(dir).load_with_log(log).unwrap().0)
}

fn by_older_library(dir: &Path, log: &[u8]) -> [u8; 3] {
    std::fs::write(dir.join(SNAPSHOT), snapshot(crate::legacy::FORMAT, crate::legacy::NEWEST)).unwrap();
    std::fs::write(dir.join(LOG), log).unwrap();
    ratings(&crate::legacy::load(dir).unwrap().0)
}

#[test]
fn every_reader_of_a_log_follows_it_the_same_way() {
    let (seven, eight) = (rating(HELD + 1, 1, 1), rating(HELD + 2, 2, 2));
    let torn_start = &seven[..12];
    // (the log, the ratings it leaves, whether the import says something was left out)
    let cases: [(&str, String, [u8; 3], bool); 13] = [
        ("in order", format!("{seven}{eight}"), [1, 2, 0], false),
        ("blank lines", format!("\n{seven}  \r\n{eight}\n"), [1, 2, 0], false),
        ("no newline at the end", format!("{seven}{}", eight.trim_end()), [1, 2, 0], false),
        ("already held", format!("{}{}{seven}", rating(HELD - 1, 1, 5), rating(HELD, 1, 5)), [1, 0, 0], false),
        ("a number twice", format!("{seven}{}{eight}", rating(HELD + 1, 3, 5)), [1, 2, 0], false),
        ("a torn start and its retry", format!("{torn_start}{seven}{eight}"), [1, 2, 0], false),
        ("a torn end", format!("{seven}{torn_start}"), [1, 0, 0], false),
        ("two lines that don't read at the end", format!("{seven}garbage\n{torn_start}"), [1, 0, 0], false),
        ("damage before a retried record", format!("{seven}garbage\n{torn_start}{eight}"), [1, 0, 0], true),
        ("damage before a record", format!("{seven}garbage\n{eight}"), [1, 0, 0], true),
        ("a number skipped", format!("{seven}{}", rating(HELD + 3, 2, 2)), [1, 0, 0], true),
        ("a change that doesn't apply", format!("{}{eight}", rating(HELD + 1, 99, 1)), [0, 2, 0], true),
        ("a retry past the next number", format!("{torn_start}{}", rating(HELD + 2, 2, 2)), [0, 0, 0], false),
    ];
    let mut differ = Vec::new();
    for (what, log, want, lost) in cases {
        let log = log.as_bytes();
        let (import, import_lost) = by_import(&folder("import"), log);
        for (reader, got) in
            [("open", by_open(log)), ("import", import), ("copy", by_copy(&folder("copy"), log)), ("older", by_older_library(&folder("older"), log))]
        {
            if got != want {
                differ.push(format!("{what}: {reader} read {got:?}, not {want:?}"));
            }
        }
        if import_lost != lost {
            differ.push(format!("{what}: the import says loss = {import_lost}"));
        }
    }
    for tag in ["import", "copy", "older"] {
        let _ = std::fs::remove_dir_all(folder(tag));
    }
    assert!(differ.is_empty(), "{differ:#?}");
}

/// A record with a valid checksum whose change this version doesn't know.
fn unknown(seq: u64) -> String {
    let body = "{\"op\":\"fromALaterVersion\"}";
    format!("{{\"seq\":{seq},\"crc\":{},\"op\":{body}}}\n", crc32fast::hash(body.as_bytes()))
}

/// (the numbers yielded, where it ended)
fn follow(log: &str, held: u64) -> (Vec<u64>, LogEnd) {
    let mut f = Follow::new(log.as_bytes(), held, decode_line);
    let seqs = f.by_ref().map(|(n, _)| n).collect();
    (seqs, f.end)
}

#[test]
fn the_follower_takes_the_next_number_only() {
    let r = |n| rating(n, 1, 1);
    assert_eq!(follow("", 6), (vec![], LogEnd::Clean));
    assert_eq!(follow("\n \r\n", 6), (vec![], LogEnd::Clean));
    // at, one past and two past the last number held
    assert_eq!(follow(&r(6), 6), (vec![], LogEnd::Clean));
    assert_eq!(follow(&r(7), 6), (vec![7], LogEnd::Clean));
    assert_eq!(follow(&r(8), 6), (vec![], LogEnd::Damaged { at: 0, unread: 1 }));
    // the largest number: nothing wraps
    assert_eq!(follow(&r(u64::MAX), u64::MAX - 1), (vec![u64::MAX], LogEnd::Clean));
    assert_eq!(follow(&r(u64::MAX), u64::MAX), (vec![], LogEnd::Clean));
    assert_eq!(follow(&r(1), u64::MAX), (vec![], LogEnd::Clean));
}

#[test]
fn the_follower_tells_a_torn_end_from_damage() {
    let (seven, eight) = (rating(7, 1, 1), rating(8, 2, 2));
    let at = seven.len();
    assert_eq!(follow(&format!("{seven}{{\"seq\":"), 6), (vec![7], LogEnd::Torn));
    assert_eq!(follow(&format!("{seven}x\ny\n"), 6), (vec![7], LogEnd::Torn));
    assert_eq!(follow(&format!("{seven}x\n\n{eight}y\n"), 6), (vec![7], LogEnd::Damaged { at, unread: 3 }));
    // bytes that are no text are a bad line like any other
    let mut f = Follow::new(b"\xff\xfe\n\xff", 6, decode_line);
    assert_eq!((f.next().map(|(n, _)| n), f.end), (None, LogEnd::Torn));
    // a later version's record refuses the log wherever it stands: next, past a gap, after damage
    assert_eq!(follow(&unknown(7), 6), (vec![], LogEnd::Newer(7)));
    assert_eq!(follow(&format!("{seven}x\n{}", unknown(9)), 6), (vec![7], LogEnd::Newer(9)));
    assert_eq!(follow(&format!("{}{}", rating(9, 1, 1), unknown(10)), 6), (vec![], LogEnd::Newer(10)));
}

#[test]
fn the_follower_counts_what_it_passed() {
    let (held, seven) = (rating(6, 1, 1), rating(7, 1, 1));
    let log = format!("{held}{}{}", &seven[..12], seven.trim_end());
    let mut f = Follow::new(log.as_bytes(), 6, decode_line);
    assert_eq!(f.by_ref().count(), 1);
    assert_eq!((f.records, f.stale, f.torn_fragments, f.good_end, f.needs_newline, f.seq), (2, 1, 1, log.len(), true, 7));
    assert!(f.next().is_none() && f.end == LogEnd::Clean, "asking again changes nothing");
}

/// The older library's report: a torn end is one record left out however many lines it is; damage counts the lines
/// after it.
#[test]
fn an_older_librarys_report_counts_what_its_log_left_out() {
    let (seven, eight) = (rating(7, 1, 1), rating(8, 2, 2));
    for (log, want) in [(format!("{seven}x\ny\n"), (1, 0)), (format!("{seven}x\n{eight}"), (1, 1)), (format!("{seven}{eight}"), (0, 0))] {
        let dir = folder("older-report");
        std::fs::write(dir.join(SNAPSHOT), snapshot(crate::legacy::FORMAT, crate::legacy::NEWEST)).unwrap();
        std::fs::write(dir.join(LOG), &log).unwrap();
        let report = crate::legacy::load(&dir).unwrap().1;
        assert_eq!((report.skipped_records, report.records_after_damage), want, "{log}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
