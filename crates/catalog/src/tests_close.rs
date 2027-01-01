//! Closing a library (the engine's `close_library`): a close with no edit changes no file, a close with a short log leaves
//! the store alone and the next open replays the log to exactly the state at close, and a long log or a change the log
//! doesn't hold is still checkpointed. Backup media copy every file that changed, so each of these is bytes they don't copy.

use std::path::Path;

use crate::db::DB_FILE;
use crate::journal::LOG;
use crate::tests_open_writes_nothing::{assert_untouched, sound_library, state};
use crate::tests_v4::Scratch;
use crate::*;

fn open(dir: &Path) -> (Journal, Catalog, LoadReport) {
    Journal::open(Box::new(FsStore::open(dir).unwrap())).unwrap()
}

/// Close as the engine does: make the log durable, then the closing step.
fn close(mut j: Journal, c: &Catalog, unlogged: u64) {
    j.flush().unwrap();
    j.close_with_unlogged(c, unlogged).unwrap();
}

#[cfg(unix)]
fn inode(p: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(p).unwrap().ino()
}

fn pause() {
    std::thread::sleep(std::time::Duration::from_millis(30));
}

/// Apply `ops` and append them, as a session does.
fn edit(j: &mut Journal, c: &mut Catalog, ops: Vec<Op>) {
    for op in &ops {
        c.apply(op.clone()).unwrap();
    }
    j.append(c, &ops).unwrap();
}

#[test]
fn a_close_with_no_edit_changes_no_file() {
    // the log is empty (a library closed by the old behaviour, or after a compaction)
    let s = Scratch::new("close-none");
    {
        let (mut j, mut c, _) = open(s.path());
        crate::tests_v4::fill(&mut j, &mut c, 12);
        j.snapshot(&c).unwrap();
    }
    let before = state(s.path());
    #[cfg(unix)]
    let log_inode = inode(&s.path().join(LOG));
    pause();
    let (j, c, _) = open(s.path());
    close(j, &c, 0);
    assert_untouched(&before, s.path(), "a close with no edit");
    #[cfg(unix)]
    assert_eq!(inode(&s.path().join(LOG)), log_inode, "the log is not replaced by another empty file");
    // the same with a log that holds a few records, opened and closed without an edit
    let t = Scratch::new("close-none-tail");
    sound_library(&t);
    let before = state(t.path());
    pause();
    let (j, c, _) = open(t.path());
    close(j, &c, 0);
    assert_untouched(&before, t.path(), "a close with no edit after a log tail");
}

#[test]
fn a_close_after_small_edits_appends_to_the_log_and_leaves_the_store_alone() {
    let s = Scratch::new("close-small");
    {
        let (mut j, mut c, _) = open(s.path());
        crate::tests_v4::fill(&mut j, &mut c, 30);
        j.snapshot(&c).unwrap();
    }
    let redb_before = state(s.path())[DB_FILE].clone();
    let log_before = std::fs::metadata(s.path().join(LOG)).unwrap().len();
    pause();
    let (mut j, mut c, _) = open(s.path());
    let ids: Vec<PhotoId> = c.photos().map(|p| p.id).collect();
    // 200 edits of several kinds: ratings, keywords, the keyword list, a folder label, albums and a stack
    let mut ops = Vec::new();
    for i in 0..140 {
        ops.push(Op::SetRating { id: ids[i % ids.len()], rating: (i % 6) as u8 });
    }
    for i in 0..40 {
        let mut meta = c.photo(ids[i % ids.len()]).unwrap().meta.clone();
        meta.keywords.push(format!("travel|place{i}"));
        ops.push(Op::SetMeta { id: ids[i % ids.len()], meta: Box::new(meta) });
    }
    for i in 0..10 {
        ops.push(Op::SetKeyword { path: format!("listed|kw{i}"), info: Some(Default::default()) });
    }
    ops.push(c.folder_label_op("/pics/2020", Some(ColorLabel::Green)));
    ops.push(Op::SetLabelName { label: ColorLabel::Red, name: Some("Keepers".into()) });
    edit(&mut j, &mut c, ops);
    for i in 0..10 {
        let id = c.alloc_album_id();
        edit(
            &mut j,
            &mut c,
            vec![Op::AddAlbum { album: Album::new(id, format!("Album {i}")) }, Op::SetAlbumPhotos { id, photos: ids[..3].to_vec() }],
        );
    }
    let stack = c.alloc_stack_id();
    edit(&mut j, &mut c, vec![Op::AddStack { stack: Stack { id: stack, photos: vec![ids[10], ids[11]], collapsed: false } }]);
    let want = c.to_snapshot();
    assert!(j.log_records() >= 200, "{}", j.log_records());
    close(j, &c, 0);
    let after = state(s.path());
    assert_eq!(after[DB_FILE], redb_before, "the store's bytes and modification time are unchanged by the close");
    let log_after = std::fs::metadata(s.path().join(LOG)).unwrap().len();
    assert!(log_after > log_before, "the log holds the edits: {log_before} -> {log_after}");
    // the next open replays them to exactly the state at close
    let (j, again, report) = open(s.path());
    assert_eq!((report.replayed as u64 >= 200, report.failed), (true, 0), "{report:?}");
    assert_eq!(again.to_snapshot(), want, "the full catalog state");
    drop(j);
    // and a crash after the close (nothing more written) is the same: the files are as the close left them
    let (_, third, _) = open(s.path());
    assert_eq!(third.to_snapshot(), want);
}

#[test]
fn a_log_that_has_grown_to_the_compaction_size_is_checkpointed_by_the_close() {
    let s = Scratch::new("close-long");
    {
        let (mut j, mut c, _) = open(s.path());
        crate::tests_v4::fill(&mut j, &mut c, 12);
        j.snapshot(&c).unwrap();
    }
    let redb_before = state(s.path())[DB_FILE].clone();
    pause();
    let (mut j, mut c, _) = open(s.path());
    j.policy = SnapshotPolicy { max_records: 50, max_bytes: u64::MAX };
    let ids: Vec<PhotoId> = c.photos().map(|p| p.id).collect();
    edit(&mut j, &mut c, (0..60).map(|i| Op::SetRating { id: ids[i % ids.len()], rating: (i % 6) as u8 }).collect());
    let want = c.to_snapshot();
    close(j, &c, 0);
    assert_ne!(state(s.path())[DB_FILE].1, redb_before.1, "the store was written");
    assert_eq!(std::fs::metadata(s.path().join(LOG)).unwrap().len(), 0, "and the log reset");
    let (_, again, report) = open(s.path());
    assert_eq!(report.replayed, 0);
    assert_eq!(again.to_snapshot(), want);
}

/// A change the log does not hold is still saved by the close: queued ops that couldn't be logged, and a change to the
/// head record (the label names, the keyword list) with no log record behind it.
#[test]
fn a_change_the_log_does_not_hold_is_still_saved_by_the_close() {
    let s = Scratch::new("close-unlogged");
    {
        let (mut j, mut c, _) = open(s.path());
        crate::tests_v4::fill(&mut j, &mut c, 6);
        j.snapshot(&c).unwrap();
    }
    pause();
    // queued, never appended: the closing snapshot holds it (the engine's `unlogged`)
    let (j, mut c, _) = open(s.path());
    c.apply(Op::SetLabelName { label: ColorLabel::Blue, name: Some("Queued".into()) }).unwrap();
    close(j, &c, 1);
    let (_, a, _) = open(s.path());
    assert_eq!(a.label_name(ColorLabel::Blue), "Queued");
    // applied with nothing queued and nothing logged (only the head record differs from the store): the close writes it
    let (j, mut c, _) = open(s.path());
    c.apply(Op::SetLabelName { label: ColorLabel::Red, name: Some("Head only".into()) }).unwrap();
    close(j, &c, 0);
    let (_, b, _) = open(s.path());
    assert_eq!(b.label_name(ColorLabel::Red), "Head only", "a settings-only change is saved, as before");
    assert_eq!(b.label_name(ColorLabel::Blue), "Queued");
}

/// A head-only edit that is logged is in the log until the store catches up, and then in the store.
#[test]
fn a_settings_only_edit_reaches_the_next_open_through_the_log_and_the_store() {
    let s = Scratch::new("close-settings");
    {
        let (mut j, mut c, _) = open(s.path());
        crate::tests_v4::fill(&mut j, &mut c, 6);
        j.snapshot(&c).unwrap();
    }
    let (mut j, mut c, _) = open(s.path());
    edit(
        &mut j,
        &mut c,
        vec![
            Op::SetLabelName { label: ColorLabel::Green, name: Some("Done".into()) },
            Op::SetKeyword { path: "x|y".into(), info: Some(Default::default()) },
        ],
    );
    close(j, &c, 0);
    let (mut j, c, r) = open(s.path());
    assert_eq!(r.replayed, 2);
    assert_eq!(c.label_name(ColorLabel::Green), "Done");
    // a later checkpoint (a compaction, a backup) writes it to the store, and the log is empty
    j.snapshot(&c).unwrap();
    drop(j);
    let (_, c2, r2) = open(s.path());
    assert_eq!((r2.replayed, c2.label_name(ColorLabel::Green)), (0, "Done".to_string()));
}

/// Everything that reads the store without the log checkpoints first or reads the log too: the edits that sit only in the log
/// after a close are in the backup (and restore from it), in the integrity test and optimise, and in a catalog read for an
/// import.
#[test]
fn what_reads_the_store_sees_the_edits_that_are_only_in_the_log() {
    let s = Scratch::new("close-consumers");
    {
        let (mut j, mut c, _) = open(s.path());
        crate::tests_v4::fill(&mut j, &mut c, 20);
        j.snapshot(&c).unwrap();
    }
    let (mut j, mut c, _) = open(s.path());
    let ids: Vec<PhotoId> = c.photos().map(|p| p.id).collect();
    edit(&mut j, &mut c, vec![Op::SetRating { id: ids[2], rating: 5 }, Op::SetLabelName { label: ColorLabel::Red, name: Some("R".into()) }]);
    let want = c.to_snapshot();
    close(j, &c, 0);
    assert!(std::fs::metadata(s.path().join(LOG)).unwrap().len() > 0, "setup: the edits are only in the log");

    // an import reads the other catalog with its log
    let other = transfer::load_readonly(s.path()).unwrap();
    assert_eq!(other.photo(ids[2]).unwrap().rating, 5);
    assert_eq!(other.label_name(ColorLabel::Red), "R");

    // a backup checkpoints first and copies the log too: opening the copy gives the state at close
    let (mut j, c, _) = open(s.path());
    let root = Scratch::new("close-consumers-backups");
    let dest = j.backup(&c, root.path(), 3).unwrap();
    drop(j);
    let (_, restored, _) = open(&dest);
    assert_eq!(restored.to_snapshot(), want, "the backup holds every edit");

    // the integrity test and optimise checkpoint first as well
    let t = Scratch::new("close-consumers-optimise");
    {
        let (mut j, mut c, _) = open(t.path());
        crate::tests_v4::fill(&mut j, &mut c, 20);
        j.snapshot(&c).unwrap();
        edit(&mut j, &mut c, vec![Op::SetRating { id: ids[3], rating: 4 }]);
        let report = j.check_integrity(&c).unwrap();
        assert!(report.ok(), "{report:?}");
        edit(&mut j, &mut c, vec![Op::SetRating { id: ids[4], rating: 3 }]);
        j.optimize(&c).unwrap();
        close(j, &c, 0);
    }
    let (_, c, r) = open(t.path());
    assert_eq!((r.replayed, c.photo(ids[3]).unwrap().rating, c.photo(ids[4]).unwrap().rating), (0, 4, 3));
}

/// A checkpoint of a catalog the store already holds writes nothing (the integrity test and a backup, which open the store
/// for writing to read it back, are the user's own requests).
#[test]
fn a_checkpoint_that_changes_nothing_writes_nothing() {
    let s = Scratch::new("close-noop-checkpoint");
    {
        let (mut j, mut c, _) = open(s.path());
        crate::tests_v4::fill(&mut j, &mut c, 12);
        j.snapshot(&c).unwrap();
    }
    let (mut j, c, _) = open(s.path());
    let before = state(s.path());
    pause();
    j.snapshot(&c).unwrap();
    j.snapshot(&c).unwrap();
    drop(j);
    assert_untouched(&before, s.path(), "checkpoints of a catalog the store holds");
}

// ---- the close leaves the store alone only when the log carries every change

use std::collections::BTreeMap;

fn base_library(tag: &str, n: u64) -> Scratch {
    let s = Scratch::new(tag);
    let (mut j, mut c, _) = open(s.path());
    crate::tests_v4::fill(&mut j, &mut c, n);
    j.snapshot(&c).unwrap();
    s
}

fn vignetting_op() -> Op {
    use lcc_develop::{EmbeddedVignettingMap, VignettingMapId, VignettingMapOrigin};
    let source = VignettingMapOrigin {
        sha1: Some("a9993e364706816aba3e25717850c26c9cd0d89d".into()),
        file_name: Some("REF.NEF".into()),
        ..Default::default()
    };
    let m = EmbeddedVignettingMap::from_ev([40, 30], [4, 3], None, source, &(0..12).map(|i| f64::from(i) / 11.0).collect::<Vec<_>>()).unwrap();
    Op::AddVignettingMap {
        id: VignettingMapId::of(&m),
        record: Box::new(VignettingMapRecord { map: m, photo: None, added: "2026-11-11T00:00:00".into(), withdrawn: false }),
    }
}

/// One change of each kind of persisted state, as an op the test applies to the live catalog WITHOUT logging it.
fn unlogged_changes(c: &mut Catalog, ids: &[PhotoId]) -> BTreeMap<&'static str, Op> {
    // (ids made up, not allocated: an allocation would move the head's counters and make every kind look like a head change)
    let (album, stack) = (AlbumId(900), StackId(900));
    let mut meta = c.photo(ids[0]).unwrap().meta.clone();
    meta.keywords.push("added|unlogged".into());
    let mut kinds: BTreeMap<&'static str, Op> = BTreeMap::new();
    kinds.insert("photo rating", Op::SetRating { id: ids[1], rating: 4 });
    kinds.insert("photo metadata", Op::SetMeta { id: ids[0], meta: Box::new(meta) });
    kinds.insert("collection", Op::AddAlbum { album: Album::new(album, "Unlogged") });
    kinds.insert("stack", Op::AddStack { stack: Stack { id: stack, photos: vec![ids[6], ids[7]], collapsed: false } });
    // existing collections and stacks changed without moving a counter
    let (existing_album, existing_stack) = (c.albums().next().map(|a| a.id), c.stacks().next().map(|s| s.id));
    if let Some(id) = existing_album {
        kinds.insert("collection photos", Op::SetAlbumPhotos { id, photos: ids[4..8].to_vec() });
    }
    if let Some(id) = existing_stack {
        kinds.insert("stack members", Op::SetStack { id, photos: vec![ids[4], ids[3], ids[9]], collapsed: true });
    }
    kinds.insert("label name", Op::SetLabelName { label: ColorLabel::Yellow, name: Some("Unlogged".into()) });
    kinds.insert("keyword list", Op::SetKeyword { path: "listed|unlogged".into(), info: Some(Default::default()) });
    kinds.insert("browsed", Op::SetBrowsed { folder: "/pics/new".into(), at: Some("2026-01-01T00:00:00".into()) });
    kinds.insert("folder record", c.folder_label_op("/pics/2021", Some(ColorLabel::Blue)));
    kinds.insert(
        "saved location",
        Op::SetSavedLocation { name: "Work".into(), location: Some(lcc_geo::SavedLocation::new("Work", 1.0, 2.0, 100.0, false).unwrap()) },
    );
    kinds.insert(
        "preview entry",
        Op::SetPreview {
            id: ids[2],
            entry: Some(PreviewEntry { size: 1024, one_to_one: true, settings_hash: 9, built_at: "2026-02-01T00:00:00".into() }),
        },
    );
    kinds.insert(
        "remote link",
        Catalog::link_remote_op(RemoteIdentity {
            photo_id: ids[3],
            service: "immich".into(),
            account_id: "acct".into(),
            remote_id: "r-unlogged".into(),
            remote_checksum: None,
            remote_updated_at: None,
            last_synced_at: None,
            sync_state: SyncState::Synced,
        }),
    );
    kinds.insert("flat-field map", vignetting_op());
    kinds
}

/// The store is left alone at close only when the log carries every change since the last checkpoint. A change applied to the
/// catalog with no log record (nothing in the engine does this today; every persisted change is an op, and this is what makes
/// that invariant safe to rely on) is saved by the close even when the session also logged a record, for each kind of persisted
/// state.
#[test]
fn a_change_with_no_log_record_is_saved_even_beside_a_logged_one_for_every_kind_of_state() {
    let probe = base_library("close-kinds-probe", 12);
    let ids: Vec<PhotoId> = {
        let (_, c, _) = open(probe.path());
        c.photos().map(|p| p.id).collect()
    };
    let kinds: Vec<&'static str> = {
        let (_, mut c, _) = open(probe.path());
        unlogged_changes(&mut c, &ids).into_keys().collect()
    };
    assert!(kinds.len() >= 12, "{kinds:?}");
    for kind in kinds {
        let s = base_library("close-kinds", 12);
        let (mut j, mut c, _) = open(s.path());
        edit(&mut j, &mut c, vec![Op::SetRating { id: ids[5], rating: 2 }]);
        let op = unlogged_changes(&mut c, &ids).remove(kind).unwrap();
        c.apply(op).unwrap();
        let want = c.to_snapshot();
        close(j, &c, 0);
        let (_, again, report) = open(s.path());
        assert_eq!(report.failed, 0, "{kind}: {report:?}");
        assert_eq!(again.to_snapshot(), want, "{kind}: a change with no log record is saved by the close");
    }
}

/// An id handed out and never used by an op is a change the log doesn't hold: the close saves the counters, so the next
/// session doesn't hand the same id out again.
#[test]
fn an_id_allocated_and_never_used_is_not_handed_out_again_after_the_close() {
    let s = base_library("close-burned", 12);
    let (mut j, mut c, _) = open(s.path());
    let ids: Vec<PhotoId> = c.photos().map(|p| p.id).collect();
    edit(&mut j, &mut c, vec![Op::SetRating { id: ids[0], rating: 3 }]);
    let burned: Vec<PhotoId> = (0..5).map(|_| c.alloc_photo_id()).collect();
    let (album, stack) = (c.alloc_album_id(), c.alloc_stack_id());
    close(j, &c, 0);
    let (_, mut again, _) = open(s.path());
    let next = again.alloc_photo_id();
    assert!(next.0 > burned.last().unwrap().0, "photo id {} was handed out before", next.0);
    assert!(again.alloc_album_id().0 > album.0 && again.alloc_stack_id().0 > stack.0);
}

/// A log write that failed after the last command's record was queued is rescued by the closing checkpoint, as before the
/// close learned to leave the store alone: the edit is on disk, whatever the log thread did.
#[test]
fn a_failed_log_write_at_close_is_saved_by_the_checkpoint() {
    use crate::log_writer::FAIL_WRITES;
    for round in 0..20 {
        let s = base_library("close-failed-write", 8);
        let (mut j, mut c, _) = open(s.path());
        let id = c.photos().next().unwrap().id;
        edit(&mut j, &mut c, vec![Op::SetRating { id, rating: 1 }]);
        j.flush().unwrap();
        FAIL_WRITES.lock().unwrap().push(s.path().join(LOG));
        // handed to the writer, which fails it; the engine's close doesn't flush first
        edit(&mut j, &mut c, vec![Op::SetRating { id, rating: 5 }]);
        let result = j.close_with_unlogged(&c, 0);
        FAIL_WRITES.lock().unwrap().retain(|p| !p.starts_with(s.path()));
        drop(j);
        let (_, again, _) = open(s.path());
        assert_eq!(again.photo(id).unwrap().rating, 5, "round {round}: the edit is on disk (the close returned {result:?})");
    }
}

/// The checkpoint is made at the policy's limits and not below them: 2,000 records or 16 MiB in the session's own terms,
/// here the same comparison with small limits (`<`, not `<=`, so the limit itself checkpoints).
#[test]
fn the_close_checkpoints_at_the_records_limit_and_not_below_it() {
    for (n, written) in [(49usize, false), (50, true), (51, true)] {
        let s = base_library("close-limit-records", 12);
        let before = state(s.path())[DB_FILE].clone();
        pause();
        let (mut j, mut c, _) = open(s.path());
        j.policy = SnapshotPolicy { max_records: 50, max_bytes: u64::MAX };
        let id = c.photos().next().unwrap().id;
        edit(&mut j, &mut c, (0..n).map(|i| Op::SetRating { id, rating: (i % 6) as u8 }).collect());
        close(j, &c, 0);
        assert_eq!(state(s.path())[DB_FILE] != before, written, "{n} records");
    }
}

#[test]
fn the_close_checkpoints_at_the_bytes_limit_and_not_below_it() {
    for (slack, written) in [(1i64, false), (0, true), (-1, true)] {
        let s = base_library("close-limit-bytes", 12);
        let before = state(s.path())[DB_FILE].clone();
        pause();
        let (mut j, mut c, _) = open(s.path());
        let id = c.photos().next().unwrap().id;
        edit(&mut j, &mut c, vec![Op::SetRating { id, rating: 4 }]);
        let bytes = j.log_bytes() as i64;
        j.policy = SnapshotPolicy { max_records: u64::MAX, max_bytes: (bytes + slack) as u64 };
        close(j, &c, 0);
        assert_eq!(state(s.path())[DB_FILE] != before, written, "limit {slack:+} bytes from the log's {bytes}");
    }
}

/// Queued changes that never reached the log (`unlogged`, after a failed persist) are saved by the closing checkpoint also
/// when the session logged records: the log doesn't hold them.
#[test]
fn queued_changes_are_saved_by_the_close_beside_logged_records() {
    let s = base_library("close-queued", 12);
    let (mut j, mut c, _) = open(s.path());
    let ids: Vec<PhotoId> = c.photos().map(|p| p.id).collect();
    edit(&mut j, &mut c, vec![Op::SetRating { id: ids[0], rating: 2 }]);
    // applied and queued, never appended (the engine's `pending_log` after a failed log write)
    c.apply(Op::SetRating { id: ids[1], rating: 5 }).unwrap();
    let want = c.to_snapshot();
    close(j, &c, 1);
    let (_, again, report) = open(s.path());
    assert_eq!(report.failed, 0, "{report:?}");
    assert_eq!(again.to_snapshot(), want);
}

/// The checkpoint of an unchanged catalog is skipped only when the store holds that very `seq`: a logged op that changes
/// nothing (the same rating again) still moves `seq`, and the next records must follow it.
#[test]
fn a_logged_op_that_changes_nothing_still_moves_the_stored_seq() {
    let s = base_library("close-seq", 12);
    let (mut j, mut c, _) = open(s.path());
    let id = c.photos().next().unwrap().id;
    let same = c.photo(id).unwrap().rating;
    edit(&mut j, &mut c, vec![Op::SetRating { id, rating: same }]);
    j.snapshot(&c).unwrap();
    edit(&mut j, &mut c, vec![Op::SetRating { id, rating: 4 }]);
    let want = c.to_snapshot();
    close(j, &c, 0);
    let (_, again, report) = open(s.path());
    assert_eq!((report.damaged, report.failed), (None, 0), "the log follows the store");
    assert_eq!(again.to_snapshot(), want);
}

/// A checkpoint that wrote the store remembers it: the next checkpoint of the same catalog writes nothing.
#[test]
fn a_checkpoint_after_a_checkpoint_writes_nothing() {
    let s = base_library("close-twice", 12);
    let (mut j, mut c, _) = open(s.path());
    let id = c.photos().next().unwrap().id;
    edit(&mut j, &mut c, vec![Op::SetRating { id, rating: 4 }]);
    j.snapshot(&c).unwrap();
    let before = state(s.path());
    pause();
    j.snapshot(&c).unwrap();
    drop(j);
    assert_untouched(&before, s.path(), "a second checkpoint of the same catalog");
}

/// A checkpoint writes a change of any kind of state even when `seq` didn't move (every term of the no-op test counts).
#[test]
fn a_checkpoint_writes_a_change_of_every_kind_of_state_that_moved_no_seq() {
    let probe = base_library("close-noop-probe", 12);
    let ids: Vec<PhotoId> = {
        let (_, c, _) = open(probe.path());
        c.photos().map(|p| p.id).collect()
    };
    let kinds: Vec<&'static str> = {
        let (_, mut c, _) = open(probe.path());
        unlogged_changes(&mut c, &ids).into_keys().collect()
    };
    for kind in kinds {
        let s = base_library("close-noop", 12);
        let (mut j, mut c, _) = open(s.path());
        let op = unlogged_changes(&mut c, &ids).remove(kind).unwrap();
        c.apply(op).unwrap();
        let want = c.to_snapshot();
        j.snapshot(&c).unwrap();
        drop(j);
        let (_, again, _) = open(s.path());
        assert_eq!(again.to_snapshot(), want, "{kind}");
    }
}

/// A log that holds bytes is reset by a checkpoint even when the journal thinks it is empty (something else wrote to it).
#[test]
fn a_checkpoint_empties_a_log_that_holds_bytes_the_journal_did_not_write() {
    let s = base_library("close-log-bytes", 6);
    let (mut j, c, _) = open(s.path());
    std::fs::write(s.path().join(LOG), b"not a record\n").unwrap();
    j.snapshot_with_unlogged(&c, 0).unwrap();
    assert_eq!(std::fs::metadata(s.path().join(LOG)).unwrap().len(), 0);
}

/// A store restored from an older copy over the log of a later state doesn't silently lose that log: it is kept as a damaged
/// copy (the records can't follow the restored store).
#[test]
fn an_old_store_restored_over_a_pending_log_keeps_a_copy_of_the_log() {
    let s = base_library("close-restore", 12);
    let old_store = std::fs::read(s.path().join(DB_FILE)).unwrap();
    let (mut j, mut c, _) = open(s.path());
    let id = c.photos().next().unwrap().id;
    edit(&mut j, &mut c, vec![Op::SetRating { id, rating: 2 }]);
    j.snapshot(&c).unwrap();
    edit(&mut j, &mut c, vec![Op::SetRating { id, rating: 5 }]);
    close(j, &c, 0);
    assert!(std::fs::metadata(s.path().join(LOG)).unwrap().len() > 0, "setup: a record is pending");
    // the user restores catalog.redb alone from the older copy
    std::fs::write(s.path().join(DB_FILE), old_store).unwrap();
    let (_, again, report) = open(s.path());
    let kept = report.damaged.expect("the log is kept as a damaged copy");
    assert!(s.path().join(&kept).exists(), "{kept}");
    assert_ne!(again.photo(id).unwrap().rating, 5, "the restored store is what was restored");
}

/// The plug-in field index the engine builds after the open is in memory only (not stored): it doesn't make the close
/// rewrite the photos, and setting the same index again changes nothing.
#[test]
fn a_plugin_field_index_built_after_the_open_does_not_defeat_the_no_op_close() {
    let s = base_library("close-plugin-fields", 12);
    let before = state(s.path());
    pause();
    let (j, mut c, _) = open(s.path());
    for p in c.photos().map(|p| p.id).collect::<Vec<_>>() {
        let fields = std::collections::BTreeMap::from([("plugin.field".to_string(), serde_json::json!(p.0))]);
        c.set_plugin_fields(p, fields.clone()).unwrap();
        let revision = c.revision;
        c.set_plugin_fields(p, fields).unwrap();
        assert_eq!(c.revision, revision, "the same index again is no change");
    }
    close(j, &c, 0);
    assert_untouched(&before, s.path(), "a close after building the plug-in field index");
}

/// A catalog read for an import follows the log as an open does: it stops at a record that doesn't follow, and counts what it
/// left out.
#[test]
fn a_catalog_read_for_an_import_stops_at_a_gap_in_its_log() {
    let s = base_library("close-import-gap", 8);
    let (j, c, _) = open(s.path());
    let id = c.photos().next().unwrap().id;
    let seq = j.seq();
    drop(j);
    let log = [
        crate::journal::encode_record(seq + 1, &Op::SetRating { id, rating: 2 }),
        crate::journal::encode_record(seq + 3, &Op::SetRating { id, rating: 5 }),
        crate::journal::encode_record(seq + 4, &Op::SetRating { id, rating: 4 }),
    ]
    .map(|l| l + "\n")
    .concat();
    std::fs::write(s.path().join(LOG), log).unwrap();
    let (other, report) = transfer::load_readonly_with_report(s.path()).unwrap();
    assert_eq!(other.photo(id).unwrap().rating, 2, "the records before the gap are applied");
    assert_eq!(report.log_records_failed, 2, "the one that doesn't follow and the one after it: {report:?}");
}

/// A record a newer build wrote is an edit this version can't apply: the import is refused, as opening is, wherever the
/// record stands, and the library is left as it was.
#[test]
fn an_import_is_refused_while_a_program_has_the_other_library_open() {
    let s = Scratch::new("import-held");
    {
        let (mut j, mut c, _) = open(s.path());
        crate::tests_v4::fill(&mut j, &mut c, 2);
        j.snapshot(&c).unwrap();
    }
    // no lock file: read, and none made
    assert_eq!(crate::transfer::load_readonly(s.path()).unwrap().photos().count(), 2);
    assert!(!s.path().join(crate::lock::LOCK).exists(), "reading makes no lock file");
    let held = crate::lock::LibraryLock::acquire(s.path(), "test").unwrap();
    if !held.held() {
        lcc_testkit::skip!(System, "this file system takes no lock");
        return;
    }
    let e = crate::transfer::load_readonly(s.path()).expect_err("open elsewhere");
    assert!(e.to_string().contains("already open"), "{e}");
    drop(held);
    assert_eq!(crate::transfer::load_readonly(s.path()).unwrap().photos().count(), 2);
}

#[test]
fn a_catalog_with_a_newer_versions_records_is_refused_for_an_import() {
    let s = base_library("close-import-newer", 8);
    let (j, c, _) = open(s.path());
    let id = c.photos().next().unwrap().id;
    let seq = j.seq();
    drop(j);
    let newer = |seq: u64| {
        let body = "{\"SetSomethingNew\":{\"id\":1}}";
        format!("{{\"seq\":{seq},\"crc\":{},\"op\":{body}}}", crc32fast::hash(body.as_bytes()))
    };
    let log = [crate::journal::encode_record(seq + 1, &Op::SetRating { id, rating: 2 }), newer(seq + 2), newer(seq + 3)].map(|l| l + "\n").concat();
    std::fs::write(s.path().join(LOG), &log).unwrap();
    let e = transfer::load_readonly_with_report(s.path()).unwrap_err();
    assert!(matches!(e, CatalogError::Newer(_)), "{e}");
    assert_eq!(std::fs::read_to_string(s.path().join(LOG)).unwrap(), log, "left as it was");
}

// ---- the review's remaining cases

/// The store file is not what the session loaded (replaced by an older copy, a restore or a sync tool): the close doesn't
/// leave it to the log, whose records can't follow it, but writes the catalog whole, as a checkpoint always did.
#[test]
fn a_store_replaced_while_the_library_is_open_is_rewritten_by_the_close_and_the_last_edit_survives() {
    let s = base_library("close-replaced", 12);
    let old_store = std::fs::read(s.path().join(DB_FILE)).unwrap();
    let (mut j, mut c, _) = open(s.path());
    let id = c.photos().next().unwrap().id;
    edit(&mut j, &mut c, vec![Op::SetRating { id, rating: 2 }]);
    j.snapshot(&c).unwrap();
    edit(&mut j, &mut c, vec![Op::SetRating { id, rating: 5 }]);
    // an older copy of catalog.redb put in place while the app is open
    std::fs::write(s.path().join(DB_FILE), old_store).unwrap();
    close(j, &c, 0);
    let (_, again, report) = open(s.path());
    assert_eq!(report.damaged, None, "nothing was set aside");
    assert_eq!(again.photo(id).unwrap().rating, 5, "the last edit survives");
}

/// A queued change that changes nothing leaves `seq` where it was; the close still advances it by `unlogged`, which is how
/// the engine knows its queue is saved.
#[test]
fn a_queued_change_that_changes_nothing_still_advances_seq_at_close() {
    let s = base_library("close-queued-noop", 12);
    let (mut j, mut c, _) = open(s.path());
    let id = c.photos().next().unwrap().id;
    edit(&mut j, &mut c, vec![Op::SetRating { id, rating: 3 }]);
    // the same rating set again, applied and queued but never appended
    c.apply(Op::SetRating { id, rating: 3 }).unwrap();
    let before = j.seq().saturating_add(j.lost());
    j.flush().unwrap();
    j.close_with_unlogged(&c, 1).unwrap();
    assert_eq!(j.seq(), before + 1, "the closing checkpoint holds the queued change");
}

/// A log whose records stop short of the journal's `seq` (the last record is not in the file) is not enough, even when the
/// missing record changed nothing.
#[test]
fn a_log_that_ends_before_the_last_appended_record_is_not_enough_for_the_close() {
    let s = base_library("close-short-log", 12);
    let (mut j, mut c, _) = open(s.path());
    let id = c.photos().next().unwrap().id;
    let same = c.photo(id).unwrap().rating;
    edit(&mut j, &mut c, vec![Op::SetRating { id, rating: 3 }]);
    edit(&mut j, &mut c, vec![Op::SetRating { id, rating: 3 }]);
    j.flush().unwrap();
    let _ = same;
    // the file loses its last record
    let log = std::fs::read(s.path().join(LOG)).unwrap();
    let lines: Vec<&[u8]> = log.split_inclusive(|b| *b == b'\n').collect();
    std::fs::write(s.path().join(LOG), lines[..lines.len() - 1].concat()).unwrap();
    let before = state(s.path())[DB_FILE].clone();
    pause();
    j.close_with_unlogged(&c, 0).unwrap();
    assert_ne!(state(s.path())[DB_FILE], before, "the store was checkpointed: the log was not enough");
}

/// A hole in the log, with a repeated record that makes the count come out, is not followed either (each record must be the
/// next one).
#[test]
fn a_log_with_a_hole_is_not_enough_for_the_close() {
    let s = base_library("close-hole", 12);
    let (mut j, mut c, _) = open(s.path());
    let id = c.photos().next().unwrap().id;
    for r in [3, 3, 3] {
        edit(&mut j, &mut c, vec![Op::SetRating { id, rating: r }]);
    }
    j.flush().unwrap();
    // records n+1, n+2, n+3 become n+1, n+3, n+3
    let log = std::fs::read(s.path().join(LOG)).unwrap();
    let lines: Vec<&[u8]> = log.split_inclusive(|b| *b == b'\n').collect();
    std::fs::write(s.path().join(LOG), [lines[0], lines[2], lines[2]].concat()).unwrap();
    let before = state(s.path())[DB_FILE].clone();
    pause();
    j.close_with_unlogged(&c, 0).unwrap();
    assert_ne!(state(s.path())[DB_FILE], before, "the store was checkpointed: the log has a hole");
}

/// Records at or below the store's `seq` (what a crash between a checkpoint and the log's reset leaves) are skipped by the
/// proof as they are by the open: they don't make a session's close checkpoint.
#[test]
fn a_stale_tail_in_the_log_does_not_make_the_close_checkpoint() {
    let s = base_library("close-stale", 12);
    let (mut j, mut c, _) = open(s.path());
    let id = c.alloc_album_id();
    edit(&mut j, &mut c, vec![Op::AddAlbum { album: Album::new(id, "Stale") }]);
    j.flush().unwrap();
    let stale_log = std::fs::read(s.path().join(LOG)).unwrap();
    j.snapshot(&c).unwrap();
    drop(j);
    // the crash: the checkpoint is done, the log was not reset
    std::fs::write(s.path().join(LOG), stale_log).unwrap();
    let (mut j, mut c, report) = open(s.path());
    assert_eq!(report.stale, 1, "{report:?}");
    let photo = c.photos().next().unwrap().id;
    edit(&mut j, &mut c, vec![Op::SetRating { id: photo, rating: 4 }]);
    let want = c.to_snapshot();
    let before = state(s.path())[DB_FILE].clone();
    pause();
    close(j, &c, 0);
    assert_eq!(state(s.path())[DB_FILE], before, "the stale record is skipped by the proof: the store is left alone");
    let (_, again, report) = open(s.path());
    assert_eq!((report.failed, report.damaged), (0, None));
    assert_eq!(again.to_snapshot(), want);
}

/// A catalog read for an import follows the log as an open does, a line that holds a torn fragment and the record that
/// retried it included.
#[test]
fn a_catalog_read_for_an_import_follows_a_retried_record_after_a_torn_fragment() {
    let s = base_library("close-import-resync", 8);
    let (j, c, _) = open(s.path());
    let id = c.photos().next().unwrap().id;
    let seq = j.seq();
    drop(j);
    let rate = |n: u64, rating: u8| crate::journal::encode_record(n, &Op::SetRating { id, rating });
    let log = format!("{}\n{}{}\n{}\n", rate(seq + 1, 2), "{\"seq\":99,\"crc\":123,\"op\":{\"op\":\"setRat", rate(seq + 2, 3), rate(seq + 3, 4));
    std::fs::write(s.path().join(LOG), log).unwrap();
    let (other, report) = transfer::load_readonly_with_report(s.path()).unwrap();
    assert_eq!(other.photo(id).unwrap().rating, 4, "all three records are applied");
    assert_eq!(report.log_records_failed, 0, "{report:?}");
    // and the library itself opens the same log to the same state
    let (_, opened, r) = open(s.path());
    assert_eq!((opened.photo(id).unwrap().rating, r.torn_fragments), (4, 1));
}

// ---- review round 4

const META: redb::TableDefinition<&str, &[u8]> = redb::TableDefinition::new("meta");

/// Raw access to the head record, as a store written by something that did not keep the id counters has it.
fn set_head_counter(dir: &Path, field: &str, value: u64) {
    use redb::ReadableTable;
    let db = redb::Database::open(dir.join(DB_FILE)).unwrap();
    let txn = db.begin_write().unwrap();
    {
        let mut meta = txn.open_table(META).unwrap();
        let head = meta.get("head").unwrap().unwrap().value().to_vec();
        let mut v: serde_json::Value = serde_json::from_slice(crate::sealed::json_of(&head)).unwrap();
        v[field] = serde_json::json!(value);
        meta.insert("head", crate::sealed::seal("meta", b"head", &serde_json::to_vec(&v).unwrap()).as_slice()).unwrap();
    }
    txn.commit().unwrap();
}

/// The store's head record behind the ids in it (the damage the load's lift of the counters exists for): the first
/// checkpoint that happens anyway writes the lifted head, so the id of a photo removed meanwhile is not handed out again.
/// Opening and closing without an edit, and a checkpoint that has nothing to write, still touch no file.
#[test]
fn a_stale_head_is_written_by_the_first_checkpoint_so_a_removed_id_is_not_reused() {
    let s = base_library("close-stale-head", 6);
    set_head_counter(s.path(), "next_photo", 1);
    // what a restore asks: the head record says one thing, the load counts past the ids in the store
    #[cfg(not(target_arch = "wasm32"))]
    {
        assert_eq!(crate::restore_apply::standing_of(s.path()).next_photo, Some(1));
        let loaded = crate::restore_apply::next_photo_of(s.path()).unwrap();
        assert!(loaded > 6, "{loaded}");
    }
    let before = state(s.path());
    pause();
    // a session with no edit: the store and the log are left alone, the head stays as it is
    let (j, c, report) = open(s.path());
    assert_eq!(c.photos().count(), 6, "{report:?}");
    close(j, &c, 0);
    assert_untouched(&before, s.path(), "opening and closing a store with a stale head");
    // the top photo is removed and the catalog checkpointed (a backup, a compaction, a long log)
    let (mut j, mut c, _) = open(s.path());
    let top = c.photos().map(|p| p.id).max().unwrap();
    edit(&mut j, &mut c, vec![Op::RemovePhoto { id: top }]);
    j.snapshot(&c).unwrap();
    drop(j);
    let (_, mut again, _) = open(s.path());
    assert_eq!(again.alloc_photo_id().0, top.0 + 1, "the removed photo's id is not handed out again");
}

/// Same, for a checkpoint with nothing to write: it stays a no-op even beside a stale head (the head waits for a checkpoint
/// that writes something).
#[test]
fn a_checkpoint_that_has_nothing_to_write_does_not_write_a_stale_head() {
    let s = base_library("close-stale-head-noop", 6);
    set_head_counter(s.path(), "next_photo", 1);
    let before = state(s.path());
    pause();
    let (mut j, c, _) = open(s.path());
    j.snapshot(&c).unwrap();
    drop(j);
    assert_untouched(&before, s.path(), "a checkpoint of a catalog the store already holds");
}

/// The store file is gone while the library is open: the close fails, saying so, and the edit is still in the log; nothing
/// is claimed saved and no store is created from memory.
#[test]
fn a_store_that_cannot_be_read_at_close_is_an_error_and_the_edit_stays_in_the_log() {
    let s = base_library("close-store-gone", 12);
    let (mut j, mut c, _) = open(s.path());
    let id = c.photos().next().unwrap().id;
    edit(&mut j, &mut c, vec![Op::SetRating { id, rating: 5 }]);
    j.flush().unwrap();
    std::fs::remove_file(s.path().join(DB_FILE)).unwrap();
    let err = j.close_with_unlogged(&c, 0).expect_err("a close that could not save says so");
    assert!(err.to_string().contains(DB_FILE), "{err}");
    assert!(!s.path().join(DB_FILE).exists(), "no store is made from memory");
    let log = std::fs::read_to_string(s.path().join(LOG)).unwrap();
    assert!(log.contains("setRating"), "the edit is in the log: {log}");
}

/// A torn final record (the app was killed while appending it) was never committed: reading the library for an import
/// leaves nothing out because of it, as the open drops it without calling it damage. A bad record with a good one after
/// it is damage, and is counted.
#[test]
fn an_import_does_not_count_a_torn_final_record_as_left_out() {
    let torn = |tag: &str, tail: &dyn Fn(&str, u64) -> String| {
        let s = base_library(tag, 8);
        let (j, c, _) = open(s.path());
        let id = c.photos().next().unwrap().id;
        let seq = j.seq();
        drop(j);
        let rate = |n: u64, rating: u8| crate::journal::encode_record(n, &Op::SetRating { id, rating });
        let log = format!("{}\n{}\n{}", rate(seq + 1, 2), rate(seq + 2, 3), tail(&rate(seq + 3, 4), seq + 3));
        std::fs::write(s.path().join(LOG), log).unwrap();
        let (other, report) = transfer::load_readonly_with_report(s.path()).unwrap();
        let (_, _, opened) = open(s.path());
        (other.photo(id).unwrap().rating, report, opened, s)
    };
    // cut in half, no newline
    let (rating, report, opened, _s) = torn("close-torn-half", &|r, _| r[..r.len() / 2].to_string());
    assert_eq!(rating, 3, "the committed records are applied");
    assert!(!report.any_loss(), "{report:?}");
    assert!(opened.torn_bytes > 0 && opened.damaged.is_none(), "the open calls it torn: {opened:?}");
    // a whole bad line ending in a newline, nothing after it: torn as well
    let (rating, report, opened, _s) = torn("close-torn-line", &|r, _| format!("{}\n", r.replacen("crc\":", "crc\":9", 1)));
    assert_eq!(rating, 3);
    assert!(!report.any_loss(), "{report:?}");
    assert!(opened.torn_bytes > 0 && opened.damaged.is_none(), "{opened:?}");
    // a bad record with a good one after it: damage, counted, as the open keeps the log as damaged
    let (rating, report, opened, _s) = torn("close-damaged", &|r, seq| {
        let id = PhotoId(1);
        format!("{}\n{}", r.replacen("crc\":", "crc\":9", 1), crate::journal::encode_record(seq + 1, &Op::SetRating { id, rating: 1 }))
    });
    assert_eq!(rating, 3, "nothing past the damage is applied");
    assert!(report.any_loss() && report.log_records_failed >= 1, "{report:?}");
    assert!(opened.damaged.is_some(), "{opened:?}");
}

/// One damaged record in the middle of a long log: the replay ends there, every record after it (a good record each,
/// but none can follow a missing one) is kept whole in `catalog.log.damaged-<seq>`, and the library carries on from the
/// last good record. (The engine says so at open: `a_library_whose_log_is_damaged_part_way_tells_the_user_at_open`.)
#[test]
fn a_damaged_record_mid_log_keeps_the_records_after_it_in_the_named_file() {
    let s = base_library("close-damaged-mid", 30);
    let (_, mut reference, _) = open(s.path());
    let ids: Vec<PhotoId> = reference.photos().map(|p| p.id).collect();
    let mut all = Vec::new();
    // three sessions of 20 edits, each closed cleanly: the log keeps them all
    for session in 0..3u8 {
        let (mut j, mut c, _) = open(s.path());
        let ops: Vec<Op> = (0..20).map(|i| Op::SetRating { id: ids[(i + session as usize * 20) % ids.len()], rating: session + 1 }).collect();
        all.extend(ops.iter().cloned());
        edit(&mut j, &mut c, ops);
        close(j, &c, 0);
    }
    let log_path = s.path().join(LOG);
    let mut bytes = std::fs::read(&log_path).unwrap();
    let ends: Vec<usize> = bytes.iter().enumerate().filter(|(_, b)| **b == b'\n').map(|(i, _)| i).collect();
    assert_eq!(ends.len(), 60, "three closed sessions of 20 records are all in the log");
    bytes[ends[23] + 20] ^= 0x01; // the 25th record
    std::fs::write(&log_path, &bytes).unwrap();
    let (_, c, report) = open(s.path());
    assert_eq!(report.replayed, 24, "{report:?}");
    let name = report.damaged.clone().expect("the log was kept as damaged");
    assert!(name.starts_with("catalog.log.damaged-"), "{name}");
    assert_eq!(std::fs::read(s.path().join(&name)).unwrap(), bytes, "the damaged log is kept whole, the records after the damage included");
    // the library is the state before the damage
    for op in all.into_iter().take(24) {
        reference.apply(op).unwrap();
    }
    assert_eq!(c.to_snapshot(), reference.to_snapshot());
}
