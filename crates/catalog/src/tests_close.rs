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
    j.append(&ops).unwrap();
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
