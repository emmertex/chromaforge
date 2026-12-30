//! Dedicated log-writer thread: async appends, durable acks, crash/write-failure recovery, shutdown flush.

#![cfg(not(target_arch = "wasm32"))]

use std::path::{Path, PathBuf};

use crate::journal::LOG;
use crate::log_writer::{FAIL_REPLACES, FAIL_SYNCS, FAIL_WRITES};
use crate::*;

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("lc-log-thread-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        FAIL_WRITES.lock().unwrap().retain(|p| !p.starts_with(&self.0));
        FAIL_REPLACES.lock().unwrap().retain(|p| !p.starts_with(&self.0));
        FAIL_SYNCS.lock().unwrap().retain(|p| !p.starts_with(&self.0));
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn open(dir: &Path) -> (Journal, Catalog, LoadReport) {
    Journal::open(Box::new(FsStore::open(dir).unwrap())).unwrap()
}

fn crash_copy(from: &Path, to: &Path) {
    let _ = std::fs::remove_dir_all(to);
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_file() {
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
}

fn add_photo(c: &mut Catalog) -> Vec<Op> {
    let id = c.alloc_photo_id();
    let op = Op::AddPhoto { photo: Box::new(Photo::new(id, Source::File { path: format!("/p/{}.jpg", id.0) }, "p.jpg", "JPEG", 4, 3, "2026-01-01")) };
    c.apply(op.clone()).unwrap();
    vec![op]
}

fn rate(c: &mut Catalog, id: PhotoId, rating: u8) -> Vec<Op> {
    let op = Op::SetRating { id, rating };
    c.apply(op.clone()).unwrap();
    vec![op]
}

fn rating(c: &Catalog, id: PhotoId) -> u8 {
    c.photo(id).unwrap().rating
}

#[test]
fn a_store_writes_the_log_on_its_own_thread_in_order() {
    let d = Dir::new("order");
    let mut store = FsStore::open(&d.0).unwrap();
    let mut want = Vec::new();
    for i in 0..200u32 {
        let line = format!("{i}\n");
        store.append(LOG, line.as_bytes()).unwrap();
        want.extend_from_slice(line.as_bytes());
        if i % 50 == 0 {
            assert_eq!(store.read(LOG).unwrap().unwrap(), want, "all of it, through the store");
        }
    }
    assert!(store.log_progress(LOG).is_some(), "a thread writes the log");
    store.flush(LOG).unwrap();
    assert_eq!(store.log_progress(LOG).unwrap().durable_len, want.len() as u64, "all of it acknowledged");
    store.truncate(LOG, 4).unwrap();
    assert_eq!(std::fs::read(d.0.join(LOG)).unwrap(), b"0\n1\n");
    // never longer than it is
    store.truncate(LOG, 400).unwrap();
    assert_eq!(std::fs::read(d.0.join(LOG)).unwrap(), b"0\n1\n");
    store.append(LOG, b"x\n").unwrap();
    store.write_atomic(LOG, b"tail\n").unwrap();
    assert_eq!(std::fs::read(d.0.join(LOG)).unwrap(), b"tail\n", "a replace comes after the appends before it");
    store.append(LOG, b"more\n").unwrap();
    drop(store);
    assert_eq!(std::fs::read(d.0.join(LOG)).unwrap(), b"tail\nmore\n", "dropping the store writes what it was handed");
}

#[test]
fn flushed_appends_are_acknowledged_and_survive_a_crash() {
    let d = Dir::new("flush");
    let copy = Dir::new("flush-copy");
    let (mut j, mut c, _) = open(&d.0);
    {
        let ops = add_photo(&mut c);
        j.append(&c, &ops).unwrap();
    }
    let id = c.photos().next().unwrap().id;
    for r in 0..40u8 {
        {
            let ops = rate(&mut c, id, r % 6);
            j.append(&c, &ops).unwrap();
        }
    }
    j.flush().unwrap();
    assert_eq!(j.durable_seq(), j.seq(), "every op acknowledged after a flush");
    let want = rating(&c, id);
    // the process dies here: no drop, no close
    crash_copy(&d.0, &copy.0);
    let (j2, c2, report) = open(&copy.0);
    assert!(report.damaged.is_none());
    assert_eq!(j2.seq(), j.seq());
    assert_eq!(rating(&c2, id), want);
}

#[test]
fn a_crash_mid_write_loses_at_most_the_unacknowledged_tail() {
    let d = Dir::new("crash");
    let copy = Dir::new("crash-copy");
    let (mut j, mut c, _) = open(&d.0);
    {
        let ops = add_photo(&mut c);
        j.append(&c, &ops).unwrap();
    }
    let id = c.photos().next().unwrap().id;
    {
        let ops = rate(&mut c, id, 2);
        j.append(&c, &ops).unwrap();
    }
    j.flush().unwrap();
    let acked = j.durable_seq();
    for r in 0..30u8 {
        {
            let ops = rate(&mut c, id, 3 + r % 3);
            j.append(&c, &ops).unwrap();
        }
    }
    crash_copy(&d.0, &copy.0);
    // the crash tore the last record in half
    let log = copy.0.join(LOG);
    let mut bytes = std::fs::read(&log).unwrap();
    bytes.extend_from_slice(b"{\"seq\":99999,\"op\":{\"SetRat");
    std::fs::write(&log, &bytes).unwrap();
    let (j2, c2, report) = open(&copy.0);
    assert!(report.damaged.is_none(), "a torn tail is not damage");
    assert!(j2.seq() >= acked, "acknowledged ops are back: {} < {acked}", j2.seq());
    assert!(j2.seq() <= j.seq());
    // the rating is the one the recovered op count says: 2 at the acknowledged op, then 3, 4, 5, 3, ... one per op
    let after_ack = j2.seq() - acked;
    let want = if after_ack == 0 { 2 } else { 3 + ((after_ack - 1) % 3) as u8 };
    assert_eq!(rating(&c2, id), want, "{after_ack} ops past the acknowledged one");
}

/// The central promise: an append is acknowledged ([`LogProgress::durable_len`]) only once its fsync has succeeded.
/// The crash tests above copy the folder while the page cache is warm, so they pass whether or not anything is ever
/// synced; a drive that takes the bytes and then fails the flush tells the difference. Verified to fail when the sync is
/// left out (the bytes would be acknowledged all the same) or acknowledged before it.
#[test]
fn an_append_is_acknowledged_only_once_its_fsync_has_succeeded() {
    let d = Dir::new("fsync-ack");
    let mut store = FsStore::open(&d.0).unwrap();
    store.append(LOG, b"one\n").unwrap();
    store.flush(LOG).unwrap();
    let ok = store.log_progress(LOG).unwrap();
    assert_eq!((ok.durable_len, ok.failed), (4, None), "synced and acknowledged");
    FAIL_SYNCS.lock().unwrap().push(d.0.join(LOG));
    store.append(LOG, b"two\n").unwrap();
    store.flush(LOG).unwrap();
    let p = store.log_progress(LOG).unwrap();
    assert_eq!(p.durable_len, 4, "the bytes reached the file but were never flushed: not acknowledged");
    assert!(p.failed.as_ref().is_some_and(|f| f.why.contains("flush")), "{p:?}");
    // nothing after a failed flush is acknowledged either (no gap), until the log is cut back
    store.append(LOG, b"three\n").unwrap();
    store.flush(LOG).unwrap();
    assert_eq!(store.log_progress(LOG).unwrap().durable_len, 4);
    FAIL_SYNCS.lock().unwrap().retain(|p| !p.starts_with(&d.0));
    store.truncate(LOG, 4).unwrap();
    store.append(LOG, b"four\n").unwrap();
    store.flush(LOG).unwrap();
    let after = store.log_progress(LOG).unwrap();
    assert_eq!((after.durable_len, after.failed), (9, None), "acknowledged again once it can be flushed");
    assert_eq!(std::fs::read(d.0.join(LOG)).unwrap(), b"one\nfour\n");
}

#[test]
fn a_failed_write_loses_nothing_once_a_snapshot_saves_it() {
    let d = Dir::new("fail");
    let (mut j, mut c, _) = open(&d.0);
    {
        let ops = add_photo(&mut c);
        j.append(&c, &ops).unwrap();
    }
    let id = c.photos().next().unwrap().id;
    {
        let ops = rate(&mut c, id, 1);
        j.append(&c, &ops).unwrap();
    }
    j.flush().unwrap();
    let acked = j.durable_seq();
    FAIL_WRITES.lock().unwrap().push(d.0.join(LOG));
    {
        let ops = rate(&mut c, id, 4);
        j.append(&c, &ops).unwrap();
    } // handed over: not acknowledged
    assert!(j.flush().is_err(), "the failed write is reported");
    assert_eq!(j.durable_seq(), acked);
    assert_eq!(j.lost(), 1);
    assert!(j.wants_snapshot());
    FAIL_WRITES.lock().unwrap().retain(|p| !p.starts_with(&d.0)); // scoped to this test's dir
    let more = rate(&mut c, id, 5);
    assert!(j.append(&c, &more).is_err());
    j.snapshot_with_unlogged(&c, 1).unwrap();
    assert_eq!(j.lost(), 0);
    {
        let ops = rate(&mut c, id, 3);
        j.append(&c, &ops).unwrap();
    }
    j.flush().unwrap();
    let seq = j.seq();
    drop(j);
    let (j2, c2, report) = open(&d.0);
    assert!(report.damaged.is_none());
    assert_eq!(j2.seq(), seq);
    assert_eq!(rating(&c2, id), 3);
}

/// Contract for `Session::persist` / `close_library`: durable snapshot advances `seq` over lost/queued ops even if log reset fails.
#[test]
fn a_durable_snapshot_counts_the_queued_ops_even_when_the_log_reset_fails() {
    let d = Dir::new("reset-fails");
    let (mut j, mut c, _) = open(&d.0);
    {
        let ops = add_photo(&mut c);
        j.append(&c, &ops).unwrap();
    }
    let id = c.photos().next().unwrap().id;
    {
        let ops = rate(&mut c, id, 1);
        j.append(&c, &ops).unwrap();
    }
    j.flush().unwrap();
    FAIL_WRITES.lock().unwrap().push(d.0.join(LOG));
    {
        let ops = rate(&mut c, id, 4);
        j.append(&c, &ops).unwrap();
    } // handed over, then lost
    assert!(j.flush().is_err());
    FAIL_WRITES.lock().unwrap().retain(|p| !p.starts_with(&d.0));
    let queued = rate(&mut c, id, 5); // its append is refused (it would follow a hole)
    assert!(j.append(&c, &queued).is_err());
    let before = j.seq() + j.lost();
    FAIL_REPLACES.lock().unwrap().push(d.0.join(LOG));
    let e = j.snapshot_with_unlogged(&c, queued.len() as u64).unwrap_err();
    assert!(e.to_string().contains("stopped answering"), "{e}");
    assert_eq!(j.seq(), before + queued.len() as u64, "the durable snapshot holds the lost and the queued ops");
    assert_eq!(j.lost(), 0);
    FAIL_REPLACES.lock().unwrap().retain(|p| !p.starts_with(&d.0));
    {
        let ops = rate(&mut c, id, 3);
        j.append(&c, &ops).unwrap();
    }
    j.flush().unwrap();
    let seq = j.seq();
    drop(j);
    let (j2, c2, report) = open(&d.0);
    assert!(report.damaged.is_none(), "{report:?}");
    assert_eq!((j2.seq(), report.replayed), (seq, 1), "the old records are skipped, the later one replays once");
    assert_eq!(rating(&c2, id), 3);
}

/// Regression: log truncated before trailing `\n` must be mended synchronously on open, not queued to log thread.
#[test]
fn a_log_cut_before_a_newline_is_mended_before_anything_is_appended() {
    let d = Dir::new("newline");
    let (seq, id) = {
        let (mut j, mut c, _) = open(&d.0);
        {
            let ops = add_photo(&mut c);
            j.append(&c, &ops).unwrap();
        }
        let id = c.photos().next().unwrap().id;
        {
            let ops = rate(&mut c, id, 2);
            j.append(&c, &ops).unwrap();
        }
        j.flush().unwrap();
        (j.seq(), id)
    };
    // a crash after the last record's bytes, before its newline
    let path = d.0.join(LOG);
    let mut log = std::fs::read(&path).unwrap();
    assert_eq!(log.pop(), Some(b'\n'));
    std::fs::write(&path, &log).unwrap();

    FAIL_WRITES.lock().unwrap().push(path.clone());
    let refused = Journal::open(Box::new(FsStore::open(&d.0).unwrap()));
    if let Ok((mut j, mut c, _)) = refused {
        // (what happened before: the failed newline went unnoticed, no change counted as lost, and the next record
        // was glued to the last)
        let _ = j.flush();
        FAIL_WRITES.lock().unwrap().retain(|p| !p.starts_with(&d.0));
        {
            let ops = rate(&mut c, id, 4);
            j.append(&c, &ops).unwrap();
        }
        j.flush().unwrap();
        drop(j);
        let (j2, c2, report) = open(&d.0);
        panic!("the open went on without the newline: reopened at seq {} (rating {}, {report:?})", j2.seq(), rating(&c2, id));
    }
    FAIL_WRITES.lock().unwrap().retain(|p| !p.starts_with(&d.0));
    assert_eq!(std::fs::read(&path).unwrap(), log, "the log is left as it was");
    // once the disk takes writes again, the open mends it and nothing is lost
    let (mut j, mut c, _) = open(&d.0);
    assert_eq!((j.seq(), rating(&c, id)), (seq, 2));
    {
        let ops = rate(&mut c, id, 4);
        j.append(&c, &ops).unwrap();
    }
    j.flush().unwrap();
    drop(j);
    let (j2, c2, report) = open(&d.0);
    assert!(report.damaged.is_none() && report.torn_bytes == 0, "{report:?}");
    assert_eq!((j2.seq(), rating(&c2, id)), (seq + 1, 4));
}

#[test]
fn shutdown_flushes_the_log() {
    let d = Dir::new("shutdown");
    let (mut j, mut c, _) = open(&d.0);
    {
        let ops = add_photo(&mut c);
        j.append(&c, &ops).unwrap();
    }
    let id = c.photos().next().unwrap().id;
    for r in 0..50u8 {
        {
            let ops = rate(&mut c, id, r % 6);
            j.append(&c, &ops).unwrap();
        }
    }
    let (seq, want) = (j.seq(), rating(&c, id));
    drop(j);
    let (j2, c2, _) = open(&d.0);
    assert_eq!(j2.seq(), seq);
    assert_eq!(rating(&c2, id), want);
}
