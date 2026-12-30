//! `crate::restore`: plan, stage, apply, finish, roll back and undo, against a library and a backup of it that differ in
//! every kind of file a restore treats differently, with a crash injected at every file-system operation.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use lcc_testkit::crash::Crash;

use crate::library::{BACKUPS_DIR, CatalogSettings};
use crate::lineage;
use crate::lock::LibraryLock;
use crate::manifest::{self, MANIFEST_FILE};
use crate::restore::{self, Action, RestoreError, plan_and_stage};
use crate::restore_apply::{self, apply, finish, pending_restore, roll_back, undo, undo_refusal};
use crate::restore_caches::{CacheFate, CacheJob, CacheOps, CachePolicy, CacheResult, ReworkOptions};
use crate::restore_journal::{self as rj, Direction, JOURNAL_FILE, JournalState, Restored};
use crate::restore_lineage;
use crate::tests_v4::{Scratch, photo};
use crate::upgrade_backup::CopyControl;
use crate::*;

fn write(dir: &Path, name: &str, bytes: &[u8]) {
    let at = dir.join(name);
    if let Some(parent) = at.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(at, bytes).unwrap();
}

fn read(dir: &Path, name: &str) -> Vec<u8> {
    std::fs::read(dir.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

struct World {
    s: Scratch,
    lib: PathBuf,
    backup: PathBuf,
}

impl World {
    /// The library with a restore of it killed at its `at`th file operation.
    fn stop_at(self, at: u64) -> World {
        apply_and_stop(&self, at);
        self
    }

    fn fresh_copy(&self, tag: &str) -> World {
        let s = Scratch::new(tag);
        let lib = s.path().join("lib");
        copy_tree(&self.lib, &lib);
        let backup = lib.join(BACKUPS_DIR).join(self.backup.file_name().unwrap());
        World { s, lib, backup }
    }
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let (a, b) = (e.path(), to.join(e.file_name()));
        if e.file_type().unwrap().is_dir() {
            copy_tree(&a, &b);
        } else {
            std::fs::copy(&a, &b).unwrap();
        }
    }
}

/// A library that holds, at the backup, every kind of file a restore treats differently, and a backup of it; then the library
/// moves on, so that every one of them differs between the library and the backup.
fn world(tag: &str) -> World {
    world_with(tag, &[])
}

/// [`world`], with `extra` files written into the library before the backup is made.
fn world_with(tag: &str, extra: &[(&str, &[u8])]) -> World {
    let s = Scratch::new(tag);
    let lib = s.path().join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    let (mut j, mut c, _) = Journal::open(Box::new(FsStore::open(&lib).unwrap())).unwrap();
    for i in 0..3 {
        let p = photo(&mut c, i);
        let op = Op::AddPhoto { photo: Box::new(p) };
        c.apply(op.clone()).unwrap();
        j.append(&c, &[op]).unwrap();
    }
    write(&lib, "people.json", b"people at the backup");
    write(&lib, "prefs.json", b"prefs at the backup");
    write(&lib, "face-scanned.bin", b"scanned at the backup");
    write(&lib, "folder-stamps.json", b"stamps at the backup");
    write(&lib, "genfill/7/a.lcpatch", b"patch at the backup");
    write(&lib, "Profiles/look.cube", b"look at the backup");
    write(&lib, "Interop/lightroom-index.json", b"index at the backup");
    write(&lib, "Interop/archive.json", b"an archive of an import");
    write(&lib, "ml-embeddings-a.bin", b"embeddings at the backup");
    write(&lib, "face-embeddings-m.bin", b"faces at the backup");
    write(&lib, "background-skipped.json", b"skipped at the backup");
    write(&lib, "Immich/link/acct.json", b"cursor at the backup");
    write(&lib, "Immich/downloads/x.jpg", b"a photo from the server");
    write(&lib, "sync/replica.json", b"replica at the backup");
    write(&lib, "thumbs/a.jpg", b"a thumbnail");
    write(&lib, "Originals/IMG_1.nef", b"a photograph");
    for (name, bytes) in extra {
        write(&lib, name, bytes);
    }
    let made = j.backup(&c, &lib.join(BACKUPS_DIR), 0).unwrap();
    // the library moves on
    for i in 3..5 {
        let p = photo(&mut c, i);
        let op = Op::AddPhoto { photo: Box::new(p) };
        c.apply(op.clone()).unwrap();
        j.append(&c, &[op]).unwrap();
    }
    write(&lib, "people.json", b"people after the backup");
    write(&lib, "face-scanned.bin", b"scanned after the backup");
    write(&lib, "folder-stamps.json", b"stamps after the backup");
    write(&lib, "genfill/9/b.lcpatch", b"patch made after the backup");
    write(&lib, "Interop/lightroom-index.json", b"index after the backup");
    write(&lib, "ml-embeddings-a.bin", b"embeddings after the backup");
    write(&lib, "ml-embeddings-b.bin", b"a second model's embeddings");
    write(&lib, "face-embeddings-m.bin", b"faces after the backup");
    write(&lib, "background-skipped.json", b"skipped after the backup");
    write(&lib, "Immich/link/acct.json", b"cursor after the backup");
    write(&lib, "Immich/link/other.json", b"another account's cursor");
    write(&lib, "sync/replica.json", b"replica after the backup");
    let mut settings = CatalogSettings::load(&lib);
    settings.backup_dir = Some(PathBuf::from("/this/machine/backups"));
    settings.last_backup = Some(1_700_000_000);
    settings.backup_mark = Some("a mark".into());
    settings.keep_backups = 3;
    settings.panels = Some(serde_json::json!({"library": 240}));
    settings.save(&lib).unwrap();
    drop(j);
    drop(c);
    World { s, lib, backup: made }
}

fn lock(dir: &Path) -> LibraryLock {
    LibraryLock::acquire(dir, "test").expect("the library is not locked")
}

/// Every file under `dir` with its bytes, by path. The stamp is taken out of the names of the restore's folders, so that two
/// runs compare; the lineage (random ids) and the lock are kept as a mark that they are there.
fn tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn go(base: &Path, at: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for e in std::fs::read_dir(at).unwrap() {
            let e = e.unwrap();
            let path = e.path();
            let rel = path.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
            let rel = normalise(&rel);
            if e.file_type().unwrap().is_dir() {
                go(base, &path, out);
            } else if rel.starts_with("catalog.lock") {
                continue;
            } else if rel == "lineage.json" || rel.ends_with("/lineage.json") {
                out.insert(rel, b"<lineage>".to_vec());
            } else if rel == JOURNAL_FILE || rel.ends_with("/restore.journal") {
                out.insert(rel, b"<journal>".to_vec());
            } else {
                out.insert(rel, std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    go(dir, dir, &mut out);
    out
}

fn normalise(rel: &str) -> String {
    let mut out = String::new();
    for (i, part) in rel.split('/').enumerate() {
        if i > 0 {
            out.push('/');
        }
        let part = if let Some(rest) = part.strip_prefix("before-restore ") {
            let _ = rest;
            "before-restore".to_string()
        } else if part.starts_with("restore-abandoned-") {
            "restore-abandoned".to_string()
        } else if part.starts_with(".restore-") {
            ".restore-staging".to_string()
        } else {
            part.to_string()
        };
        out.push_str(&part);
    }
    out
}

fn without_staging(mut t: BTreeMap<String, Vec<u8>>) -> BTreeMap<String, Vec<u8>> {
    t.retain(|k, _| !k.starts_with(".restore-staging"));
    t
}

/// Nothing is deleted: every file the library held is still in it, or in what the restore set aside, with its bytes. (A
/// restore only ever renames.)
fn every_original_survives(before: &BTreeMap<String, Vec<u8>>, after: &BTreeMap<String, Vec<u8>>) {
    for (name, bytes) in before {
        if name.ends_with("lineage.json") {
            continue;
        }
        let kept = after.get(name) == Some(bytes) || after.get(&format!("before-restore/{name}")) == Some(bytes);
        assert!(kept, "{name} is neither in the library nor set aside");
    }
}

thread_local! {
    /// Plans made by [`plan`] have their caches reworked by [`LineOps`] as well.
    static REWORK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn plan(w: &World) -> restore::Plan {
    let mut p = plan_and_stage(&w.lib, &w.backup, Some(lock(&w.lib)), &CopyControl::NONE).expect("a plan");
    if REWORK.with(std::cell::Cell::get) {
        p.rework_caches(&LineOps, &ReworkOptions::default()).expect("reworked");
    }
    p
}

/// Caches that are one photo id a line (`ml-embeddings-*.bin`, `face-scanned.bin`): kept when the photo is in the restored
/// catalog and below the trim point; a file's lines that are not ids are dropped; a backup's own lines are added whole.
struct LineOps;

impl LineOps {
    fn ids(path: &Path) -> std::result::Result<Vec<u64>, String> {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        text.lines().map(|l| l.trim().parse::<u64>().map_err(|_| format!("{l:?} is not an id"))).collect()
    }
}

impl CacheOps for LineOps {
    fn handles(&self, name: &str) -> bool {
        name.starts_with("ml-embeddings-") || name == "face-scanned.bin"
    }

    fn fingerprint(&self, p: &crate::db::PhotoFacts) -> u64 {
        p.id.0
    }

    fn rework(&self, job: &CacheJob<'_>) -> std::result::Result<CacheResult, String> {
        let mine = LineOps::ids(job.inplace)?;
        let kept: Vec<u64> = mine.iter().copied().filter(|id| job.facts.has(*id) && job.limit.is_none_or(|t| *id < t)).collect();
        let theirs = job.backup.map(LineOps::ids).transpose()?.unwrap_or_default();
        let mut all: std::collections::BTreeSet<u64> = kept.iter().copied().collect();
        all.extend(theirs.iter().copied());
        let dropped = (mine.len() - kept.len()) as u64;
        let unchanged = dropped == 0 && all.len() == mine.len() && all.iter().all(|id| mine.contains(id));
        if unchanged {
            return Ok(CacheResult::Unchanged);
        }
        let text: String = all.iter().map(|id| format!("{id}\n")).collect();
        std::fs::write(job.out, text).map_err(|e| e.to_string())?;
        Ok(CacheResult::Rewritten { kept: kept.len() as u64, dropped, from_backup: theirs.len() as u64, rescan: Some(dropped) })
    }
}

fn the_restored_files_are_the_backups(w: &World) {
    let names = ["people.json", "prefs.json", "face-scanned.bin", "folder-stamps.json", "Interop/lightroom-index.json", "catalog.redb"];
    for name in names.into_iter().chain(["ml-embeddings-a.bin", "face-embeddings-m.bin"]) {
        assert_eq!(read(&w.lib, name), read(&w.backup, name), "{name} is the backup's");
    }
    assert_eq!(read(&w.lib, "genfill/7/a.lcpatch"), b"patch at the backup");
    assert!(!w.lib.join("genfill/9").exists(), "the whole of genfill is the backup's: the fill made since is set aside with the folder");
    assert_eq!(read(&w.lib, "Profiles/look.cube"), b"look at the backup");
}

#[test]
fn a_restore_puts_the_backup_in_place_and_sets_the_libraries_own_aside() {
    let w = world("rs-basic");
    let before = tree(&w.lib);
    let p = plan(&w);
    let stamp = p.stamp().to_string();
    let report = p.report().clone();
    let applied = apply(p).unwrap();
    assert_eq!(applied.stamp, stamp);
    assert!(applied.lock.is_some(), "the lock comes back, so the library reopens with it in hand");

    the_restored_files_are_the_backups(&w);
    let after = tree(&w.lib);
    every_original_survives(&before, &after);
    // a name the backup does not have stays where it is
    for stays in ["thumbs/a.jpg", "Originals/IMG_1.nef", "Interop/archive.json", "Immich/downloads/x.jpg"] {
        assert_eq!(after.get(stays), before.get(stays), "{stays} stays");
        assert!(!after.contains_key(&format!("before-restore/{stays}")), "{stays} is not set aside");
    }
    // the embeddings the backup holds came in over the library's, which are aside
    for replaced in ["ml-embeddings-a.bin", "face-embeddings-m.bin"] {
        assert_eq!(after.get(&format!("before-restore/{replaced}")), before.get(replaced), "{replaced} is set aside as it was");
    }
    // the caches tied to the photo ids the catalog was lowered under are set aside, the ones the backup lacks
    for aside in ["ml-embeddings-b.bin", "background-skipped.json", "sync/replica.json", "Immich/link/acct.json", "Immich/link/other.json"] {
        assert!(!after.contains_key(aside), "{aside} is out of the library");
        assert_eq!(after.get(&format!("before-restore/{aside}")), before.get(aside), "{aside} is set aside as it was");
    }
    // the backup's own copies came in over the library's, whose originals are aside
    assert_eq!(after.get("before-restore/people.json").map(Vec::as_slice), Some(&b"people after the backup"[..]));
    assert_eq!(after.get("before-restore/genfill/9/b.lcpatch").map(Vec::as_slice), Some(&b"patch made after the backup"[..]));
    // the journal says committed, and the staging is gone
    assert_eq!(rj::state(&w.lib), JournalState::Present(Direction::Committed));
    assert!(
        after.keys().all(|k| !k.starts_with(".restore-staging")),
        "nothing is left in the staging folder: {:?}",
        after.keys().collect::<Vec<_>>()
    );
    assert!(report.items.iter().any(|i| i.path == "people.json" && i.action == Action::Replace));
    assert!(report.items.iter().any(|i| i.path == "sync" && i.action == Action::SetAside));
}

#[test]
fn the_restored_library_opens_as_the_backups_catalog() {
    let w = world("rs-opens");
    let p = plan(&w);
    let restored = p.restored();
    apply(p).unwrap();
    let (_, c, _) = library::open(&w.lib).unwrap();
    assert_eq!(c.len(), 3, "the three photos the backup holds, not the five the library had");
    assert_eq!(restored.next_photo, Some(c.next_photo_id()));
    assert!(restored.next_photo_exact);
}

#[test]
fn the_settings_are_merged_not_copied() {
    let w = world("rs-settings");
    let backed_up = CatalogSettings::load(&w.backup);
    apply(plan(&w)).unwrap();
    let now = CatalogSettings::load(&w.lib);
    assert_eq!(now.backup_dir, Some(PathBuf::from("/this/machine/backups")), "this machine's backup folder stays");
    assert_eq!(now.last_backup, Some(1_700_000_000), "a restore is not a backup");
    assert_eq!(now.backup_mark, None, "the exit mark is cleared, so the next exit sees a library changed since its last backup");
    assert_eq!(now.library_id, backed_up.library_id, "the same library keeps its id");
    assert_eq!(now.keep_backups, backed_up.keep_backups, "the other settings are the backup's");
    assert_ne!(now.keep_backups, 3);
    assert_eq!(now.panels, Some(serde_json::json!({"library": 240})), "the widths of this machine's side columns stay");
}

#[test]
fn the_lineage_closes_the_backups_epoch_at_its_next_photo_and_opens_a_new_one() {
    let w = world("rs-lineage");
    let theirs = lineage::read(&w.backup).unwrap().expect("the backup has a chain");
    let manifest = manifest::read(&w.backup).unwrap().unwrap();
    apply(plan(&w)).unwrap();
    let now = lineage::read(&w.lib).unwrap().expect("a chain");
    assert_eq!(now.epochs.len(), theirs.epochs.len() + 1);
    assert_eq!(now.epochs[..theirs.epochs.len() - 1], theirs.epochs[..theirs.epochs.len() - 1]);
    let closed = &now.epochs[theirs.epochs.len() - 1];
    assert_eq!(closed.id, theirs.epochs.last().unwrap().id);
    assert_eq!(closed.fork_at, manifest.next_photo, "closed at the backup's counter");
    assert_eq!(now.current().unwrap().fork_at, None);
    assert_ne!(now.current().unwrap().id, closed.id, "and a fresh epoch");
    now.check().unwrap();
}

#[test]
fn a_chain_is_made_where_the_backup_has_none_and_where_neither_has() {
    let own = lineage::Lineage { epochs: vec![lineage::Epoch { id: "a".repeat(32), fork_at: None }], high_water: 7 };
    // the backup has none: the library's current epoch is closed
    let l = restore::restored_lineage(None, Some(&own), Some(40)).unwrap();
    assert_eq!((l.epochs.len(), l.epochs[0].fork_at, l.high_water), (2, Some(40), 40));
    // neither has: two epochs, the first closed
    let l = restore::restored_lineage(None, None, Some(40)).unwrap();
    assert_eq!((l.epochs.len(), l.epochs[0].fork_at), (2, Some(40)));
    // a counter that is not known closes at the lowest value the chain allows, never below the one before
    let two = lineage::Lineage {
        epochs: vec![lineage::Epoch { id: "a".repeat(32), fork_at: Some(30) }, lineage::Epoch { id: "b".repeat(32), fork_at: None }],
        high_water: 50,
    };
    let l = restore::restored_lineage(Some(&two), None, None).unwrap();
    assert_eq!(l.epochs[1].fork_at, Some(30), "clamped to be monotone");
    l.check().unwrap();
    // a backup at a counter below the epoch before it brings that one down: its ids from 10 on are issued again
    let l = restore::restored_lineage(Some(&two), None, Some(10)).unwrap();
    assert_eq!((l.epochs[0].fork_at, l.epochs[1].fork_at), (Some(10), Some(10)));
    l.check().unwrap();
    // at the epoch before it, and one past it, the earlier fork stands
    for (at, first) in [(30, 30), (31, 30)] {
        let l = restore::restored_lineage(Some(&two), None, Some(at)).unwrap();
        assert_eq!((l.epochs[0].fork_at, l.epochs[1].fork_at), (Some(first), Some(at)), "at {at}");
    }
    // a chain that is as long as a chain may be is refused
    let full = lineage::Lineage {
        epochs: (0..lineage::MAX_EPOCHS)
            .map(|i| lineage::Epoch { id: format!("{i:032x}"), fork_at: (i + 1 < lineage::MAX_EPOCHS).then_some(i as u64) })
            .collect(),
        high_water: 0,
    };
    full.check().unwrap();
    assert!(restore::restored_lineage(Some(&full), None, Some(5_000)).is_err());
}

/// A v3 copy holds no `catalog.redb`: the library's is set aside with the rest of the catalog's files, or the reopen would
/// replay the restored log against it and overwrite the restored snapshot.
#[test]
fn a_v3_copy_sets_the_libraries_redb_aside_and_the_restored_library_migrates() {
    let w = world("rs-v3");
    let v3 = w.s.path().join("v3copy");
    std::fs::create_dir_all(&v3).unwrap();
    let mut c = Catalog::new();
    for i in 0..10 {
        let p = photo(&mut c, i);
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let snap = format!("{{\"format\":\"lcc-catalog\",\"version\":3,\"seq\":10,\"catalog\":{}}}\n", c.to_snapshot());
    write(&v3, "catalog.snap", snap.as_bytes());
    write(&v3, "prefs.json", b"prefs of the v3 copy");
    let before = tree(&w.lib);
    let p = plan_and_stage(&w.lib, &v3, Some(lock(&w.lib)), &CopyControl::NONE).unwrap();
    assert!(p.report().items.iter().any(|i| i.path == "catalog.redb" && i.action == Action::SetAside));
    assert_eq!(p.restored(), Restored::default(), "a v3 copy says nothing of where its catalog stood");
    apply(p).unwrap();
    let after = tree(&w.lib);
    assert!(!w.lib.join("catalog.redb").exists(), "the library's store is out of the way");
    assert_eq!(after.get("before-restore/catalog.redb"), before.get("catalog.redb"));
    assert_eq!(read(&w.lib, "catalog.snap"), snap.as_bytes(), "the restored snapshot is the v3 one");
    every_original_survives(&before, &after);
    assert!(library::needs_migration(&w.lib) || w.lib.join("catalog.snap").exists());
    let (_, migrated, _) = library::open(&w.lib).unwrap();
    assert_eq!(migrated.len(), 10, "the library opened is the v3 copy's, migrated; its snapshot was not overwritten by the stub of the old store");
}

#[test]
fn a_restore_while_one_is_unfinished_is_refused_and_one_that_is_done_is_replaced() {
    let w = world("rs-twice");
    drop(apply(plan(&w)).unwrap());
    // committed: another may be made, and the leftover journal is replaced
    let again = plan_and_stage(&w.lib, &w.backup, Some(lock(&w.lib)), &CopyControl::NONE);
    assert!(again.is_ok(), "{:?}", again.err());
    drop(again);

    let w = world("rs-twice-fwd");
    // killed in the middle of the moves: the journal says forward
    apply_and_stop(&w, 4);
    assert_eq!(rj::state(&w.lib), JournalState::Present(Direction::Forward));
    let refused = plan_and_stage(&w.lib, &w.backup, Some(lock(&w.lib)), &CopyControl::NONE).err().expect("refused");
    assert!(refused.to_string().contains("did not finish"), "{refused}");
}

// ---- crashes --------------------------------------------------------------------------------------------------------

/// The restore of `w` run whole, counting its operations: the state at the end, and how many operations it took.
fn reference(w: &World) -> (BTreeMap<String, Vec<u8>>, u64) {
    let _count = restore_apply::count_ops();
    apply(plan(w)).unwrap();
    let n = restore_apply::ops_so_far();
    (tree(&w.lib), n)
}

/// Kill the restore at the `n`th operation: `Err` for the library as the crash left it, `Ok(())` when the restore had finished
/// by then.
fn crash_at(w: &World, n: u64) -> bool {
    let p = plan(w);
    let guard = restore_apply::kill_at_op(n);
    let r = apply(p);
    drop(guard);
    r.is_err()
}

fn sweep(tag: &str, template: &World, recover_nested: bool) {
    let before = tree(&template.lib);
    let end = template.fresh_copy(&format!("{tag}-ref"));
    let (end_state, total) = reference(&end);
    assert!(total > 20, "{total} operations is too few for a restore of a library like this");
    let mut crashed = 0;
    for n in 1..=total + 1 {
        let w = template.fresh_copy(&format!("{tag}-{n}"));
        if !crash_at(&w, n) {
            assert!(n > total, "the restore finished at operation {n} of {total}");
            continue;
        }
        crashed += 1;
        let at_crash = tree(&w.lib);
        every_original_survives(&before, &at_crash);
        let state = rj::state(&w.lib);

        // a restore that stopped before its journal left the library as it was: nothing changed, in place
        if state == JournalState::Absent {
            assert_eq!(without_staging(at_crash.clone()), without_staging(before.clone()), "op {n}: no journal, so nothing moved");
            continue;
        }
        assert!(matches!(state, JournalState::Present(Direction::Forward | Direction::Committed)), "op {n}: {state:?}");
        let pending = pending_restore(&w.lib).unwrap();
        assert_eq!(pending.is_some(), state == JournalState::Present(Direction::Forward), "op {n}: the library opens only when committed");

        // finish: the end state is the uninterrupted one
        // (the copy is of the crashed folder, journal and all)
        let fin = copy_of_crashed(&w, &format!("{tag}-{n}-f"));
        finish(&fin.lib, &lock(&fin.lib)).unwrap_or_else(|e| panic!("op {n}: finish: {e}"));
        let done = without_staging(tree(&fin.lib));
        assert_eq!(
            done.keys().collect::<Vec<_>>(),
            without_staging(end_state.clone()).keys().collect::<Vec<_>>(),
            "op {n}: the files after a finish"
        );
        for (name, bytes) in &done {
            assert_eq!(Some(bytes), end_state.get(name), "op {n}: {name} after a finish");
        }
        assert_eq!(rj::state(&fin.lib), JournalState::Present(Direction::Committed));
        // and finishing again is the same
        let again = finish(&fin.lib, &lock(&fin.lib)).unwrap();
        assert!(again.already, "op {n}: finish is idempotent");

        // roll back: the library as it was, what the restore had put in place taken out of the way
        let rb = copy_of_crashed(&w, &format!("{tag}-{n}-r"));
        if state == JournalState::Present(Direction::Forward) {
            roll_back(&rb.lib, &lock(&rb.lib)).unwrap_or_else(|e| panic!("op {n}: roll back: {e}"));
            let mut back = tree(&rb.lib);
            back.retain(|k, _| !k.starts_with("restore-abandoned/") && !k.starts_with(".restore-staging"));
            let mut want = before.clone();
            want.retain(|k, _| !k.starts_with(".restore-staging"));
            assert_eq!(back.keys().collect::<Vec<_>>(), want.keys().collect::<Vec<_>>(), "op {n}: the files after a roll back");
            for (name, bytes) in &want {
                assert_eq!(back.get(name), Some(bytes), "op {n}: {name} after a roll back");
            }
            assert_eq!(rj::state(&rb.lib), JournalState::Absent, "op {n}: the journal is retired");
            // a second roll back finds nothing to do
            assert!(roll_back(&rb.lib, &lock(&rb.lib)).is_err());
            // a roll back is refused to be finished
        }

        if recover_nested && n % 11 == 0 {
            nested(&w, tag, n, &end_state, &before);
        }
    }
    assert!(crashed > 10, "{crashed} crash points");
}

fn copy_of_crashed(w: &World, tag: &str) -> World {
    let s = Scratch::new(tag);
    let lib = s.path().join("lib");
    copy_tree(&w.lib, &lib);
    World { s, lib, backup: w.backup.clone() }
}

/// A crash inside a finish and inside a roll back: the next finish, or the next roll back, ends as the uninterrupted one does.
fn nested(w: &World, tag: &str, n: u64, end_state: &BTreeMap<String, Vec<u8>>, before: &BTreeMap<String, Vec<u8>>) {
    if rj::state(&w.lib) != JournalState::Present(Direction::Forward) {
        return;
    }
    // how many operations a finish takes from here
    let probe = copy_of_crashed(w, &format!("{tag}-{n}-p"));
    let ops = {
        let _c = restore_apply::count_ops();
        finish(&probe.lib, &lock(&probe.lib)).unwrap();
        restore_apply::ops_so_far()
    };
    for m in (1..=ops).step_by(5) {
        let x = copy_of_crashed(w, &format!("{tag}-{n}-x{m}"));
        let g = restore_apply::kill_at_op(m);
        let first = finish(&x.lib, &lock(&x.lib));
        drop(g);
        if first.is_ok() {
            continue;
        }
        every_original_survives(before, &tree(&x.lib));
        finish(&x.lib, &lock(&x.lib)).unwrap_or_else(|e| panic!("op {n}/{m}: the second finish: {e}"));
        let done = without_staging(tree(&x.lib));
        assert_eq!(
            done.keys().collect::<Vec<_>>(),
            without_staging(end_state.clone()).keys().collect::<Vec<_>>(),
            "op {n}/{m}: finish after a crashed finish"
        );

        let y = copy_of_crashed(w, &format!("{tag}-{n}-y{m}"));
        let g = restore_apply::kill_at_op(m);
        let first = roll_back(&y.lib, &lock(&y.lib));
        drop(g);
        if first.is_ok() {
            continue;
        }
        every_original_survives(before, &tree(&y.lib));
        if rj::state(&y.lib) == JournalState::Present(Direction::RollingBack) {
            assert!(finish(&y.lib, &lock(&y.lib)).is_err(), "op {n}/{m}: a roll back that began is not finished");
        }
        // (a crash after the record was retired is a roll back that is done)
        if rj::state(&y.lib) != JournalState::Absent {
            roll_back(&y.lib, &lock(&y.lib)).unwrap_or_else(|e| panic!("op {n}/{m}: the second roll back: {e}"));
        }
        let mut back = tree(&y.lib);
        back.retain(|k, _| !k.starts_with("restore-abandoned/") && !k.starts_with(".restore-staging"));
        let mut want = before.clone();
        want.retain(|k, _| !k.starts_with(".restore-staging"));
        assert_eq!(back.keys().collect::<Vec<_>>(), want.keys().collect::<Vec<_>>(), "op {n}/{m}: roll back after a crashed roll back");
    }
}

/// A restore killed at each of its file-system operations, in turn: the library is the old one or the restored one, never a
/// mixture nobody can account for; every original byte is in the library or set aside; a finish ends as the whole restore
/// would have, and a roll back ends as before it.
#[test]
fn a_restore_killed_at_every_operation_can_be_finished_and_rolled_back() {
    let w = world("rs-sweep");
    sweep("rs-sweep", &w, true);
}

/// The same, for a v3 copy: the library's `catalog.redb` is a path that is only set aside (there is no staged one), which a
/// state rule that read "in the library" as "restored" would have taken for done and moved the library's own store away.
#[test]
fn a_v3_restore_killed_at_every_operation_can_be_finished_and_rolled_back() {
    let mut w = world("rs-sweep-v3");
    let v3 = w.s.path().join("v3copy");
    std::fs::create_dir_all(&v3).unwrap();
    write(&v3, "catalog.snap", b"{\"format\":\"lcc-catalog\",\"version\":3,\"seq\":0}\n");
    write(&v3, "catalog.log", b"");
    write(&v3, "prefs.json", b"prefs of the v3 copy");
    // (the v3 copy lives inside the library's backups folder, as a backup does, so that a copied library has it too)
    let inside = w.lib.join(BACKUPS_DIR).join("v3copy");
    copy_tree(&v3, &inside);
    w.backup = inside;
    sweep("rs-sweep-v3", &w, true);
}

/// What came in is checked against what was staged before the restore is called done: a file that lost its bytes (a rename a
/// power cut lost, a staged copy that was cut short) is no restore, and the library stays one that can be finished or rolled
/// back, never committed.
#[test]
fn a_file_that_is_not_the_size_it_was_staged_at_stops_the_restore_before_its_commit() {
    let w = world("rs-size");
    let before = tree(&w.lib);
    let p = plan(&w);
    let staged = w.lib.join(format!(".restore-{} .staged", p.stamp()).replace(" .staged", ".staged"));
    std::fs::write(staged.join("people.json"), b"cut").unwrap();
    let e = apply(p).expect_err("not committed");
    assert!(matches!(e, RestoreError::Incomplete { .. }) && e.to_string().contains("people.json isn't what was staged"), "{e}");
    assert_eq!(rj::state(&w.lib), JournalState::Present(Direction::Forward));
    let rb = restore_apply::roll_back(&w.lib, &lock(&w.lib)).unwrap();
    assert!(!rb.already);
    let mut back = tree(&w.lib);
    back.retain(|k, _| !k.starts_with("restore-abandoned/") && !k.starts_with(".restore-staging"));
    let mut want = before;
    want.retain(|k, _| !k.starts_with(".restore-staging"));
    assert_eq!(back, want, "rolled back, the library is as it was");
}

#[test]
fn a_roll_back_that_stopped_is_continued_and_a_finish_is_refused_after_it_began() {
    let w = world("rs-rollback-first");
    apply_and_stop(&w, 30);
    assert_eq!(rj::state(&w.lib), JournalState::Present(Direction::Forward));
    let g = restore_apply::kill_at_op(3);
    assert!(roll_back(&w.lib, &lock(&w.lib)).is_err());
    drop(g);
    assert_eq!(rj::state(&w.lib), JournalState::Present(Direction::RollingBack), "recorded before the first move back");
    let e = finish(&w.lib, &lock(&w.lib)).expect_err("refused");
    assert!(e.to_string().contains("rolled back"), "{e}");
    roll_back(&w.lib, &lock(&w.lib)).unwrap();
    assert_eq!(rj::state(&w.lib), JournalState::Absent);
}

fn apply_and_stop(w: &World, at: u64) {
    let p = plan(w);
    let g = restore_apply::kill_at_op(at);
    let _ = apply(p);
    drop(g);
}

// ---- undo -----------------------------------------------------------------------------------------------------------

#[test]
fn a_restore_is_undone_while_the_library_stands_where_it_left_it() {
    let w = world("rs-undo");
    let before = tree(&w.lib);
    let p = plan(&w);
    let restored = p.restored();
    let stamp = p.stamp().to_string();
    let lock_back = apply(p).unwrap().lock.unwrap();
    // refused once the library moved: a photo made since, or a counter that is higher
    let moved = Restored { seq: restored.seq.map(|s| s + 1), ..restored };
    let e = undo(&w.lib, &lock_back, &stamp, &moved).expect_err("refused");
    assert!(e.to_string().contains("changed since"), "{e}");
    let counter = Restored { next_photo: restored.next_photo.map(|n| n + 1), ..restored };
    assert!(undo(&w.lib, &lock_back, &stamp, &counter).is_err());
    // refused where either is not known
    assert!(undo(&w.lib, &lock_back, &stamp, &Restored::default()).is_err());
    assert_eq!(rj::state(&w.lib), JournalState::Present(Direction::Committed), "a refused undo changes nothing");

    // the library reopened, its journal filed with what it set aside
    restore_apply::retire_committed(&w.lib, &lock_back).unwrap();
    assert_eq!(rj::state(&w.lib), JournalState::Absent);
    assert!(w.lib.join(format!("before-restore {stamp}")).join(JOURNAL_FILE).is_file());

    let out = undo(&w.lib, &lock_back, &stamp, &restored).unwrap();
    assert!(!out.already);
    let mut back = tree(&w.lib);
    back.retain(|k, _| !k.starts_with("restore-abandoned/"));
    for (name, bytes) in &before {
        if !name.ends_with("lineage.json") {
            assert_eq!(back.get(name), Some(bytes), "{name} is back");
        }
    }
    assert_eq!(rj::state(&w.lib), JournalState::Absent);
    let again = undo(&w.lib, &lock_back, &stamp, &restored).expect_err("nothing left to undo");
    assert!(again.to_string().contains("no record") || again.to_string().contains("There is no"), "{again}");
}

#[test]
fn what_an_undo_is_refused_for_is_checked_at_the_edges() {
    let at = Restored { seq: Some(10), next_photo: Some(20), next_photo_exact: true };
    assert_eq!(undo_refusal(&at, &at), None, "the library where the restore left it");
    assert!(undo_refusal(&at, &Restored { seq: Some(11), ..at }).is_some(), "one edit past");
    assert_eq!(undo_refusal(&at, &Restored { seq: Some(9), ..at }), None, "(a lower seq is not past it)");
    assert!(undo_refusal(&at, &Restored { next_photo: Some(21), ..at }).is_some(), "one photo past");
    assert_eq!(undo_refusal(&at, &Restored { next_photo: Some(20), ..at }), None);
    assert!(undo_refusal(&at, &Restored { next_photo: None, ..at }).is_some(), "an exact counter that can't be read now");
    assert!(undo_refusal(&Restored { seq: None, ..at }, &at).is_some(), "a restored catalog that did not say where it stood");
    // a counter that is only a lower bound is not compared: the seq is
    let lower = Restored { next_photo_exact: false, ..at };
    assert_eq!(undo_refusal(&lower, &Restored { next_photo: Some(99), ..lower }), None);
}

// ---- hostile backups ------------------------------------------------------------------------------------------------

fn refused(w: &World, why: &str) {
    let e = plan_and_stage(&w.lib, &w.backup, Some(lock(&w.lib)), &CopyControl::NONE).err().unwrap_or_else(|| panic!("refused: {why}"));
    assert!(matches!(e, RestoreError::Refused(_) | RestoreError::Newer(_)), "{why}: {e}");
    // refusing leaves the library as it was, with no staging folder behind
    assert!(
        std::fs::read_dir(&w.lib).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().starts_with(".restore-")),
        "{why}: staging left behind"
    );
}

#[test]
fn a_backup_that_is_not_what_its_manifest_says_is_refused() {
    let w = world("rs-hostile-changed");
    let mut bytes = read(&w.backup, "people.json");
    bytes[0] ^= 1;
    std::fs::write(w.backup.join("people.json"), bytes).unwrap();
    refused(&w, "a changed byte");
    assert!(!rj::partial_dir(&w.lib, "x").exists());

    let w = world("rs-hostile-short");
    let f = std::fs::OpenOptions::new().write(true).open(w.backup.join("catalog.redb")).unwrap();
    f.set_len(1000).unwrap();
    refused(&w, "a truncated catalog");

    let w = world("rs-hostile-extra");
    write(&w.backup, "people.json.bak", b"x");
    // an unknown name is ignored, not refused
    let p = plan(&w);
    assert!(p.report().ignored.iter().any(|i| i.starts_with("people.json.bak")));
}

#[test]
fn a_manifest_that_is_cut_short_too_big_or_newer_is_refused() {
    let w = world("rs-hostile-manifest");
    let good = std::fs::read(w.backup.join(MANIFEST_FILE)).unwrap();
    std::fs::write(w.backup.join(MANIFEST_FILE), &good[..good.len() / 2]).unwrap();
    refused(&w, "a truncated manifest");
    std::fs::write(w.backup.join(MANIFEST_FILE), vec![b' '; (16 << 20) + 1]).unwrap();
    refused(&w, "a manifest over the cap");

    let newer = String::from_utf8(good.clone()).unwrap().replacen("\"format\": 1", "\"format\": 99", 1);
    std::fs::write(w.backup.join(MANIFEST_FILE), newer).unwrap();
    let e = plan_and_stage(&w.lib, &w.backup, Some(lock(&w.lib)), &CopyControl::NONE).err().expect("refused");
    assert!(matches!(e, RestoreError::Newer(_)), "{e}");
    assert!(e.to_string().contains("newer version"), "{e}");

    // a manifest that lists names that are not names: they are looked up, never used as paths
    let hostile = String::from_utf8(good).unwrap().replacen("\"name\": \"people.json\"", "\"name\": \"../../people.json\"", 1);
    std::fs::write(w.backup.join(MANIFEST_FILE), hostile).unwrap();
    refused(&w, "a manifest that does not list what the backup holds");
}

#[test]
fn a_link_in_the_backup_a_folder_for_a_file_and_the_backup_itself_are_refused() {
    #[cfg(unix)]
    {
        let w = world("rs-hostile-link");
        std::fs::remove_file(w.backup.join("people.json")).unwrap();
        std::os::unix::fs::symlink(w.lib.join("prefs.json"), w.backup.join("people.json")).unwrap();
        refused(&w, "a link where a file is kept");
        // a link under a name a restore does not take is ignored, never followed
        let w = world("rs-hostile-link2");
        std::os::unix::fs::symlink("/etc/hosts", w.backup.join("notes.txt")).unwrap();
        let p = plan(&w);
        assert!(p.report().ignored.iter().any(|i| i.starts_with("notes.txt")));
        // and a link inside a folder taken whole
        let w = world("rs-hostile-link3");
        std::os::unix::fs::symlink("/etc/hosts", w.backup.join("Profiles/escape.cube")).unwrap();
        refused(&w, "a link inside a folder store");
        let w = world("rs-hostile-link4");
        std::os::unix::fs::symlink("/etc", w.backup.join("genfill/7/etc")).unwrap();
        refused(&w, "a link inside a tree");
    }
    let w = world("rs-hostile-shape");
    std::fs::remove_file(w.backup.join("prefs.json")).unwrap();
    std::fs::create_dir(w.backup.join("prefs.json")).unwrap();
    refused(&w, "a folder where a file is kept");

    let w = world("rs-hostile-notabackup");
    let empty = w.s.path().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let e = plan_and_stage(&w.lib, &empty, Some(lock(&w.lib)), &CopyControl::NONE).err().expect("refused");
    assert!(e.to_string().contains("holds no catalog"), "{e}");
    let missing = w.s.path().join("missing");
    assert!(plan_and_stage(&w.lib, &missing, Some(lock(&w.lib)), &CopyControl::NONE).is_err());
    assert!(plan_and_stage(&w.lib, &w.lib, Some(lock(&w.lib)), &CopyControl::NONE).is_err(), "a library is not restored from itself");
}

#[test]
fn a_library_that_holds_a_link_where_a_file_is_replaced_is_refused() {
    #[cfg(unix)]
    {
        let w = world("rs-lib-link");
        let real = w.s.path().join("elsewhere.json");
        std::fs::write(&real, b"somewhere else").unwrap();
        std::fs::remove_file(w.lib.join("people.json")).unwrap();
        std::os::unix::fs::symlink(&real, w.lib.join("people.json")).unwrap();
        let e = plan_and_stage(&w.lib, &w.backup, Some(lock(&w.lib)), &CopyControl::NONE).err().expect("refused");
        assert!(e.to_string().contains("is a link"), "{e}");
        assert_eq!(std::fs::read(&real).unwrap(), b"somewhere else", "the file the link names is untouched");
    }
}

#[test]
fn a_backup_with_a_damaged_catalog_or_a_newer_one_is_refused() {
    let w = world("rs-hostile-catalog");
    // damaged, with no manifest to catch it first: the catalog's own check does
    std::fs::remove_file(w.backup.join(MANIFEST_FILE)).unwrap();
    let mut bytes = read(&w.backup, "catalog.redb");
    for b in &mut bytes[..512] {
        *b = 0x5a;
    }
    std::fs::write(w.backup.join("catalog.redb"), bytes).unwrap();
    refused(&w, "a damaged catalog");
}

#[test]
fn a_cancelled_plan_leaves_the_library_as_it_was() {
    let w = world("rs-cancel");
    let before = tree(&w.lib);
    let stop = std::sync::atomic::AtomicBool::new(true);
    let ctl = CopyControl { cancel: Some(&stop), progress: None };
    let e = plan_and_stage(&w.lib, &w.backup, Some(lock(&w.lib)), &ctl).err().expect("cancelled");
    assert!(matches!(e, RestoreError::Cancelled), "{e}");
    assert_eq!(tree(&w.lib), before);
}

#[test]
fn a_plan_that_is_dropped_removes_its_staging_and_changes_nothing() {
    let w = world("rs-drop");
    let before = tree(&w.lib);
    let p = plan(&w);
    assert!(
        std::fs::read_dir(&w.lib).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().ends_with(".staged")),
        "the staging is there while the plan is"
    );
    drop(p);
    assert_eq!(tree(&w.lib), before);
    assert!(std::fs::read_dir(&w.lib).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().starts_with(".restore-")));
}

#[test]
fn a_plan_without_the_lock_is_not_applied_unless_the_user_said_to_go_on() {
    let w = world("rs-nolock");
    let p = plan_and_stage(&w.lib, &w.backup, None, &CopyControl::NONE).unwrap();
    let e = apply(p).expect_err("refused");
    assert!(e.to_string().contains("lock"), "{e}");
    let mut p = plan_and_stage(&w.lib, &w.backup, None, &CopyControl::NONE).unwrap();
    p.allow_unlocked();
    apply(p).unwrap();
    let mut p = plan_and_stage(&w.lib, &w.backup, None, &CopyControl::NONE).unwrap();
    // the lock of an open library is handed to the plan at the close
    p.hold_lock(lock(&w.lib));
    assert!(p.lock_held());
    let _ = p.take_lock();
    assert!(!p.lock_held());
}

#[test]
fn the_plan_is_made_again_when_the_library_changed_while_it_waited() {
    let w = world("rs-recompute");
    let mut p = plan(&w);
    assert!(!p.recompute().unwrap(), "nothing changed");
    // the interface saves its windows in the settings as it runs: that re-merges, it is no new plan
    let mut s = CatalogSettings::load(&w.lib);
    s.windows = Some(serde_json::json!({"main": [1, 2, 3]}));
    s.save(&w.lib).unwrap();
    assert!(!p.recompute().unwrap());
    // a cache the library made meanwhile is a path the plan did not have
    write(&w.lib, "ml-embeddings-c.bin", b"made while the plan waited");
    assert!(p.recompute().unwrap());
    assert!(p.targets().iter().any(|t| t.path == "ml-embeddings-c.bin"));
    apply(p).unwrap();
    let merged = CatalogSettings::load(&w.lib);
    assert_eq!(merged.windows, Some(serde_json::json!({"main": [1, 2, 3]})), "the window layout saved after the plan is the one that stays");
}

#[test]
fn stale_staging_is_found_and_removed_but_not_a_live_plans_or_an_unfinished_restores() {
    let w = world("rs-stale");
    let stale = w.lib.join(".restore-2026-01-01 000000.partial");
    let stale2 = w.lib.join(".restore-2026-01-01 000001.staged");
    for d in [&stale, &stale2] {
        write(d, "x/y.bin", b"bytes");
    }
    // not a stamp, not ours
    write(&w.lib, ".restore-notastamp.partial/x", b"x");
    let p = plan_and_stage(&w.lib, &w.backup, None, &CopyControl::NONE).unwrap();
    let live = p.stamp().to_string();
    let found = restore_apply::stale_staging(&w.lib, Some(&live)).unwrap();
    assert_eq!(found, vec![stale.clone(), stale2.clone()]);
    assert_eq!(restore_apply::remove_stale_staging(&w.lib, &lock(&w.lib), Some(&live)).unwrap(), 2);
    assert!(!stale.exists() && !stale2.exists());
    assert!(w.lib.join(".restore-notastamp.partial").exists(), "a name that is not a stamp is not the restore's");
    // while a restore's journal is unfinished, the journal honours its own staging
    drop(p);
    let mut p = plan_and_stage(&w.lib, &w.backup, None, &CopyControl::NONE).unwrap();
    p.allow_unlocked();
    let g = restore_apply::kill_at_op(20);
    let _ = apply(p);
    drop(g);
    assert_eq!(rj::state(&w.lib), JournalState::Present(Direction::Forward));
    write(&w.lib, ".restore-2026-01-01 000002.staged/x", b"x");
    assert!(restore_apply::stale_staging(&w.lib, None).unwrap().is_empty());
}

#[test]
fn pending_restore_reports_a_restore_that_is_unfinished_and_a_journal_that_cannot_be_used() {
    let w = world("rs-pending");
    assert_eq!(pending_restore(&w.lib), Ok(None));
    apply_and_stop(&w, 25);
    let pending = pending_restore(&w.lib).unwrap().expect("unfinished");
    assert_eq!(pending.direction, Direction::Forward);
    assert!(pending.targets > 5);
    finish(&w.lib, &lock(&w.lib)).unwrap();
    assert_eq!(pending_restore(&w.lib), Ok(None), "committed opens");
    std::fs::write(w.lib.join(JOURNAL_FILE), b"garbage").unwrap();
    assert!(pending_restore(&w.lib).is_err(), "a journal that can't be read is not 'no restore'");
}

#[test]
fn a_probe_of_a_rename_puts_the_name_back() {
    let s = Scratch::new("rs-probe");
    write(s.path(), "catalog.redb", b"store");
    restore::probe_rename(&s.path().join("catalog.redb")).unwrap();
    assert_eq!(read(s.path(), "catalog.redb"), b"store");
    assert!(restore::probe_rename(&s.path().join("missing")).is_err());

    // a file that has the probe's name is not replaced, and nothing moves when every name is taken
    write(s.path(), "catalog.redb.probe.tmp", b"old");
    restore::probe_rename(&s.path().join("catalog.redb")).unwrap();
    assert_eq!(read(s.path(), "catalog.redb"), b"store");
    assert_eq!(read(s.path(), "catalog.redb.probe.tmp"), b"old");
    for number in 2..=9 {
        write(s.path(), &format!("catalog.redb.probe{number}.tmp"), b"old");
    }
    assert!(restore::probe_rename(&s.path().join("catalog.redb")).is_err());
    assert_eq!(read(s.path(), "catalog.redb"), b"store");

    // a probe that was stopped between its two renames is put right by the next restore
    let w = world("rs-probe-stranded");
    let store = read(&w.lib, "catalog.redb");
    std::fs::rename(w.lib.join("catalog.redb"), w.lib.join("catalog.redb.probe.tmp")).unwrap();
    write(&w.lib, "Immich/link/stranded.json.probe.tmp", b"stranded");
    // the import index is probed where it is, in a folder of its own
    std::fs::rename(w.lib.join("Interop/lightroom-index.json"), w.lib.join("Interop/lightroom-index.json.probe.tmp")).unwrap();
    // (one whose name is taken again is left alone)
    write(&w.lib, "people.json.probe.tmp", b"old");
    // (of two stopped probes of one name, the numbered one is the newer)
    write(&w.lib, "Immich/link/twice.json.probe.tmp", b"older");
    write(&w.lib, "Immich/link/twice.json.probe2.tmp", b"newer");
    let p = plan(&w);
    assert_eq!(read(&w.lib, "catalog.redb"), store);
    assert_eq!(read(&w.lib, "Immich/link/stranded.json"), b"stranded");
    assert_eq!(read(&w.lib, "Interop/lightroom-index.json"), b"index after the backup");
    assert_eq!(read(&w.lib, "Immich/link/twice.json"), b"newer");
    assert_eq!(read(&w.lib, "people.json.probe.tmp"), b"old");
    assert_eq!(read(&w.lib, "people.json"), b"people after the backup");
    assert!(p.targets().iter().any(|t| t.path == "catalog.redb" && t.original));
}

// ---- the guard at the places that open a library ---------------------------------------------------------------------

/// A library whose restore did not finish is not opened, migrated, upgraded, read or taken for a v3 library: it holds files of
/// two catalogs, and each of these would take one of them for the library.
#[test]
fn a_library_whose_restore_did_not_finish_is_not_opened_migrated_or_read_and_a_committed_one_is() {
    let w = world("rs-guard");
    apply_and_stop(&w, 6);
    assert_eq!(rj::state(&w.lib), JournalState::Present(Direction::Forward));
    let before = tree(&w.lib);
    let pending = |e: CatalogError| matches!(e, CatalogError::RestorePending(ref m) if m.contains("did not finish"));
    assert!(pending(library::open(&w.lib).err().expect("refused")));
    assert!(pending(library::migrate(&w.lib).expect_err("refused")));
    assert!(pending(library::prepare_upgrade(&w.lib).expect_err("refused")));
    assert!(pending(transfer::load_readonly(&w.lib).expect_err("refused")));
    assert!(!library::needs_migration(&w.lib), "a folder with no store and a log that a restore left half done is not a v3 library");
    assert_eq!(tree(&w.lib), before, "refusing wrote nothing");

    // finished: the committed library opens
    finish(&w.lib, &lock(&w.lib)).unwrap();
    assert_eq!(rj::state(&w.lib), JournalState::Present(Direction::Committed));
    let (_, c, _) = library::open(&w.lib).unwrap();
    assert_eq!(c.len(), 3);
}

#[test]
fn a_journal_that_can_not_be_read_is_not_a_library_that_opens_and_says_so() {
    let w = world("rs-guard-garbage");
    std::fs::write(w.lib.join(JOURNAL_FILE), b"garbage").unwrap();
    let e = library::open(&w.lib).err().expect("refused");
    let CatalogError::RestorePending(why) = e else { panic!("{e}") };
    assert!(why.contains("can't be used") && why.contains("before-restore"), "{why}");
    assert!(rj::unfinished(&w.lib));
    assert!(rj::exists(&w.lib));
}

#[test]
fn only_one_plan_is_staged_for_a_library_and_a_stale_staging_folder_goes_with_the_next_locked_plan() {
    let w = world("rs-one-plan");
    // a crash between the rename of a staging folder and the journal left one that no plan owns
    write(&w.lib, ".restore-2026-01-01 000000.staged/x.bin", b"left by a crash");
    let first = plan(&w);
    assert!(!w.lib.join(".restore-2026-01-01 000000.staged").exists(), "removed by the next restore, under its lock");
    // (the first plan holds the lock, so the second has none to offer, and it is the live plan that refuses it)
    let again = plan_and_stage(&w.lib, &w.backup, None, &CopyControl::NONE).err().expect("refused");
    assert!(again.to_string().contains("already staged") && again.to_string().contains(first.stamp()), "{again}");
    drop(first);
    // dropped, it is no longer one: another can be staged
    plan_and_stage(&w.lib, &w.backup, None, &CopyControl::NONE).unwrap();

    // a second library is a second place
    let other = world("rs-one-plan-b");
    let a = plan(&w);
    let b = plan(&other);
    drop((a, b));
}

// ---- what the cold review found --------------------------------------------------------------------------------------

/// A path the restore set aside that the app made again (a cache written afresh): the new file goes out of the way and the
/// original comes back (roll back, undo), or stays aside (finish). It used to stop every one of them with "unclear".
#[test]
fn a_file_made_at_a_set_aside_path_does_not_stop_a_finish_a_roll_back_or_an_undo() {
    // undo, after the library was reopened and wrote its caches again
    let w = world("rs-recreated-undo");
    let p = plan(&w);
    let restored = p.restored();
    let stamp = p.stamp().to_string();
    let lock_back = apply(p).unwrap().lock.unwrap();
    restore_apply::retire_committed(&w.lib, &lock_back).unwrap();
    write(&w.lib, "background-skipped.json", b"written again after the restore");
    write(&w.lib, "sync/replica.json", b"written again too");
    undo(&w.lib, &lock_back, &stamp, &restored).unwrap();
    assert_eq!(read(&w.lib, "background-skipped.json"), b"skipped after the backup", "the original is back");
    assert_eq!(read(&w.lib, "sync/replica.json"), b"replica after the backup");
    let kept = tree(&w.lib);
    assert_eq!(
        kept.get("restore-abandoned/background-skipped.json").map(Vec::as_slice),
        Some(&b"written again after the restore"[..]),
        "and the new file is not lost"
    );
    assert_eq!(rj::state(&w.lib), JournalState::Absent);

    // finish, when a stray writer made one while the restore was moving
    let w = world("rs-recreated-finish");
    apply_and_stop(&w, 40);
    let j = rj::read(&w.lib).unwrap().expect("a journal");
    let mut made = 0;
    for t in j.targets.iter().filter(|t| t.kind == rj::Kind::SetAside) {
        if w.lib.join(format!("before-restore {}", j.stamp)).join(&t.path).exists() && !w.lib.join(&t.path).exists() {
            write(&w.lib, &t.path, b"made by a stray writer");
            made += 1;
        }
    }
    assert!(made > 0, "the restore had set something aside by then");
    finish(&w.lib, &lock(&w.lib)).unwrap();
    assert_eq!(rj::state(&w.lib), JournalState::Present(Direction::Committed));
    assert!(tree(&w.lib).keys().any(|k| k.starts_with("restore-abandoned/")), "the stray file is kept, out of the way");
}

/// A `before-restore` folder deleted while a restore is half way: a roll back has nothing to put back and says so without
/// writing anything, and a finish ends the restore once a file of it is in.
#[test]
fn a_roll_back_without_what_was_set_aside_is_refused_and_a_finish_completes() {
    let template = world("rs-aside-gone");
    let mut finished = 0;
    for at in 1..200 {
        let w = template.fresh_copy(&format!("rs-aside-gone-{at}"));
        if !crash_at(&w, at) {
            break;
        }
        if rj::state(&w.lib) != JournalState::Present(Direction::Forward) {
            continue;
        }
        let j = rj::read(&w.lib).unwrap().expect("a journal");
        let aside = w.lib.join(format!("before-restore {}", j.stamp));
        // (the originals are lost only once one of them has been moved)
        if !j.targets.iter().any(|t| t.original && aside.join(&t.path).exists()) {
            continue;
        }
        std::fs::remove_dir_all(&aside).unwrap();
        let before = tree(&w.lib);
        let e = roll_back(&w.lib, &lock(&w.lib)).expect_err("refused");
        assert!(e.to_string().contains("can't be rolled back. Finish it instead"), "op {at}: {e}");
        assert_eq!(tree(&w.lib), before, "op {at}: nothing moved, nothing recorded");
        finish(&w.lib, &lock(&w.lib)).unwrap_or_else(|e| panic!("op {at}: finish: {e}"));
        assert_eq!(rj::state(&w.lib), JournalState::Present(Direction::Committed), "op {at}");
        the_restored_files_are_the_backups(&w);
        finished += 1;
    }
    assert!(finished > 5, "{finished} crash points had something set aside");
}

#[test]
fn a_path_that_cannot_be_placed_stops_a_finish_before_it_moves_anything() {
    let w = world("rs-prevalidate");
    apply_and_stop(&w, 6);
    let before = tree(&w.lib);
    // a staged copy and a set-aside copy and a library file at a replaced path: no point of a restore
    let j = rj::read(&w.lib).unwrap().unwrap();
    let replaced = j.targets.iter().find(|t| t.kind == rj::Kind::Replace && !t.folder && t.original).unwrap();
    let aside = w.lib.join(format!("before-restore {}", j.stamp)).join(&replaced.path);
    write(aside.parent().unwrap(), aside.file_name().unwrap().to_str().unwrap(), b"a stray copy");
    let e = finish(&w.lib, &lock(&w.lib)).expect_err("unclear");
    assert!(e.to_string().contains("can't tell which is the original"), "{e}");
    let mut after = tree(&w.lib);
    let mut want = before;
    want.insert(format!("before-restore/{}", replaced.path), b"a stray copy".to_vec());
    after.remove("restore.journal");
    want.remove("restore.journal");
    assert_eq!(after, want, "nothing else moved");
}

#[test]
fn a_refused_plan_gives_the_lock_back_and_so_does_a_restore_that_stopped_before_its_record() {
    let w = world("rs-lent");
    let mut held = Some(lock(&w.lib));
    let empty = w.s.path().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    assert!(restore::plan_and_stage_lent(&w.lib, &empty, &mut held, &CopyControl::NONE).is_err());
    assert!(held.as_ref().is_some_and(LibraryLock::held), "refused: the caller still holds the lock");
    let stop = std::sync::atomic::AtomicBool::new(true);
    let ctl = CopyControl { cancel: Some(&stop), progress: None };
    assert!(matches!(restore::plan_and_stage_lent(&w.lib, &w.backup, &mut held, &ctl), Err(RestoreError::Cancelled)));
    assert!(held.is_some(), "cancelled: still held");
    let mut p = restore::plan_and_stage_lent(&w.lib, &w.backup, &mut held, &CopyControl::NONE).unwrap();
    assert!(held.is_none() && p.lock_held(), "made: the plan holds it");
    // killed before the record is written: the plan keeps its lock for the caller to open the library with
    let g = restore_apply::kill_at_op(1);
    let e = restore_apply::apply_keeping_lock(&mut p).expect_err("killed");
    drop(g);
    assert!(matches!(e, RestoreError::Refused(_)));
    assert!(p.take_lock().is_some_and(|l| l.held()), "the library was not touched and its lock was not lost");
}

#[test]
fn a_folder_that_is_a_link_in_the_library_is_not_moved_through() {
    #[cfg(unix)]
    {
        let w = world("rs-parent-link");
        let outside = w.s.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("lightroom-index.json"), b"outside the library").unwrap();
        std::fs::remove_dir_all(w.lib.join("Interop")).unwrap();
        std::os::unix::fs::symlink(&outside, w.lib.join("Interop")).unwrap();
        let e = plan_and_stage(&w.lib, &w.backup, Some(lock(&w.lib)), &CopyControl::NONE).err().expect("refused");
        assert!(e.to_string().contains("a link or not a folder"), "{e}");
        assert_eq!(std::fs::read(outside.join("lightroom-index.json")).unwrap(), b"outside the library");
    }
}

#[test]
fn an_older_restore_is_not_undone_once_a_later_one_was_made() {
    let w = world("rs-undo-latest");
    let p = plan(&w);
    let (restored, first) = (p.restored(), p.stamp().to_string());
    let l = apply(p).unwrap().lock.unwrap();
    restore_apply::retire_committed(&w.lib, &l).unwrap();
    let p2 = plan_and_stage(&w.lib, &w.backup, Some(l), &CopyControl::NONE).unwrap();
    let l = apply(p2).unwrap().lock.unwrap();
    // (with the later one's record in the folder it is the one in the way; filed, it is the later restore that is named)
    restore_apply::retire_committed(&w.lib, &l).unwrap();
    let e = undo(&w.lib, &l, &first, &restored).expect_err("refused");
    assert!(e.to_string().contains("later restore"), "{e}");
}

/// A v3 copy is checked as far as it can be: a snapshot that is no catalog, the stub of a v4 library with no store, or nothing
/// at all is refused before anything of the library moves.
#[test]
fn a_v3_copy_that_is_not_a_catalog_is_refused() {
    let w = world("rs-v3-checked");
    let try_copy = |name: &str, files: &[(&str, &[u8])]| {
        let dir = w.lib.join(BACKUPS_DIR).join(name);
        for (f, b) in files {
            write(&dir, f, b);
        }
        plan_and_stage(&w.lib, &dir, Some(lock(&w.lib)), &CopyControl::NONE).map(|_| ())
    };
    assert!(try_copy("garbage", &[("catalog.snap", b"this is not a catalog at all")]).is_err());
    let stub = b"{\"format\":\"lcc-catalog-db\",\"version\":4,\"store\":\"catalog.redb\"}\n";
    assert!(try_copy("stub", &[("catalog.snap", stub)]).is_err(), "a v4 stub and no store");
    assert!(try_copy("foreign", &[("catalog.snap", b"{\"format\":\"someone-elses\",\"version\":3}")]).is_err());
    assert!(try_copy("empty-log", &[("catalog.log", b"")]).is_err(), "nothing in it");
    assert!(try_copy("log-only", &[("catalog.log", b"{\"seq\":1}\n")]).is_err(), "a backup always holds a snapshot or a store");
}

// ---- the lineage outcome in a plan -----------------------------------------------------------------------------------

#[test]
fn a_backup_of_the_same_library_is_consistent_and_one_of_another_is_contradicted_and_brings_its_id() {
    let w = world("rs-outcome");
    let p = plan(&w);
    assert_eq!(p.assessment().outcome, restore_lineage::Outcome::Consistent);
    let manifest = manifest::read(&w.backup).unwrap().unwrap();
    assert_eq!(p.trim_point(Some(1_000_000)), manifest.next_photo, "the backup's counter, the library's being higher");
    assert_eq!(p.trim_point(Some(1)), Some(1), "and the library's, being lower");
    drop(p);

    // another library's backup: no epoch in common, and its own id
    let other = world("rs-outcome-other");
    let theirs = CatalogSettings::load(&other.backup).library_id.unwrap();
    let mine = CatalogSettings::load(&w.lib).library_id.unwrap();
    assert_ne!(theirs, mine);
    let foreign = w.lib.join(BACKUPS_DIR).join("another-librarys");
    copy_tree(&other.backup, &foreign);
    let p = plan_and_stage(&w.lib, &foreign, Some(lock(&w.lib)), &CopyControl::NONE).unwrap();
    assert_eq!(p.assessment().outcome, restore_lineage::Outcome::Contradicted);
    apply(p).unwrap();
    assert_eq!(CatalogSettings::load(&w.lib).library_id.unwrap(), theirs, "the restored library is the backup's, and says so");
}

// ---- trim and splice ------------------------------------------------------------------------------------------------

fn ids_world(tag: &str) -> World {
    // photos 1, 2, 3 are the backup's; 4 and 5 were made after it
    let w = world_with(tag, &[("face-scanned.bin", b"1\n2\n"), ("ml-embeddings-a.bin", b"1\n2\n3\n")]);
    write(&w.lib, "face-scanned.bin", b"1\n2\n3\n4\n5\n");
    write(&w.lib, "ml-embeddings-a.bin", b"1\n2\n3\n4\n5\n999\n");
    write(&w.lib, "ml-embeddings-b.bin", b"1\n2\n");
    write(&w.lib, "ml-embeddings-c.bin", b"not an id\n");
    write(&w.lib, "ml-embeddings-d.bin", b"1\n999\n");
    w
}

#[test]
fn a_cache_is_cut_down_to_what_the_restored_catalog_backs_spliced_with_the_backups_or_left_alone() {
    let w = ids_world("rs-rework");
    let before = tree(&w.lib);
    REWORK.with(|r| r.set(true));
    let p = plan(&w);
    REWORK.with(|r| r.set(false));
    let by = |path: &str| p.report().caches.iter().find(|c| c.path == path).unwrap_or_else(|| panic!("{path}: {:?}", p.report().caches)).clone();
    let a = by("ml-embeddings-a.bin");
    assert_eq!((a.fate, a.kept, a.dropped, a.from_backup), (CacheFate::Spliced, 3, 3, 3));
    let d = by("ml-embeddings-d.bin");
    assert_eq!((d.fate, d.kept, d.dropped, d.from_backup), (CacheFate::Trimmed, 1, 1, 0), "a file the backup has none of");
    assert_eq!(by("ml-embeddings-b.bin").fate, CacheFate::Kept, "nothing to drop: it stays where it is");
    assert_eq!(by("ml-embeddings-c.bin").fate, CacheFate::Unloadable);
    let spliced = by("face-scanned.bin");
    assert_eq!((spliced.fate, spliced.kept, spliced.dropped, spliced.from_backup), (CacheFate::Spliced, 3, 2, 2));
    assert_eq!(p.report().rescan_photos, Some(3 + 2 + 1), "what the stores dropped is what is searched again");
    assert!(p.targets().iter().any(|t| t.path == "ml-embeddings-a.bin" && t.kind == rj::Kind::Trim));
    assert!(!p.targets().iter().any(|t| t.path == "ml-embeddings-b.bin"), "left alone: not a target");

    apply(p).unwrap();
    assert_eq!(read(&w.lib, "ml-embeddings-a.bin"), b"1\n2\n3\n");
    assert_eq!(read(&w.lib, "face-scanned.bin"), b"1\n2\n3\n", "the library's marks below the point and the backup's own");
    assert_eq!(read(&w.lib, "ml-embeddings-b.bin"), b"1\n2\n", "untouched");
    assert!(!w.lib.join("ml-embeddings-c.bin").exists(), "an unreadable store is set aside whole");
    let after = tree(&w.lib);
    every_original_survives(&before, &after);
    assert_eq!(after.get("before-restore/ml-embeddings-a.bin"), before.get("ml-embeddings-a.bin"), "the whole original is set aside");
    assert!(!after.contains_key("before-restore/ml-embeddings-b.bin"));
}

#[test]
fn caches_are_set_aside_whole_by_a_policy_for_another_librarys_backup_and_for_a_copy_with_no_store() {
    let w = ids_world("rs-rework-policy");
    let mut p = plan(&w);
    p.rework_caches(&LineOps, &ReworkOptions { policy: CachePolicy::SetAside, ..Default::default() }).unwrap();
    assert!(p.report().caches.is_empty());
    assert!(p.targets().iter().any(|t| t.path == "ml-embeddings-a.bin" && t.kind == rj::Kind::Replace), "the backup's own, whole");
    assert!(p.targets().iter().any(|t| t.path == "ml-embeddings-b.bin" && t.kind == rj::Kind::SetAside));
    assert!(p.recompute().is_err(), "a plan whose caches were dealt with is not recomputed");
    drop(p);
    // a v3 copy has no store to read the facts from
    let v3 = w.lib.join(BACKUPS_DIR).join("v3");
    let mut c = Catalog::new();
    let photo0 = photo(&mut c, 0);
    c.apply(Op::AddPhoto { photo: Box::new(photo0) }).unwrap();
    write(&v3, "catalog.snap", format!("{{\"format\":\"lcc-catalog\",\"version\":3,\"seq\":1,\"catalog\":{}}}\n", c.to_snapshot()).as_bytes());
    let mut p = plan_and_stage(&w.lib, &v3, Some(lock(&w.lib)), &CopyControl::NONE).unwrap();
    p.rework_caches(&LineOps, &ReworkOptions::default()).unwrap();
    assert!(p.report().notes.iter().any(|n| n.contains("no catalog store")), "{:?}", p.report().notes);
    assert!(p.targets().iter().any(|t| t.path == "ml-embeddings-a.bin" && t.kind == rj::Kind::SetAside));
    drop(p);

    let other = world("rs-rework-other");
    let foreign = w.lib.join(BACKUPS_DIR).join("another-librarys");
    copy_tree(&other.backup, &foreign);
    let mut p = plan_and_stage(&w.lib, &foreign, Some(lock(&w.lib)), &CopyControl::NONE).unwrap();
    assert_eq!(p.assessment().outcome, restore_lineage::Outcome::Contradicted);
    p.rework_caches(&LineOps, &ReworkOptions::default()).unwrap();
    assert!(p.report().caches.is_empty() && p.report().notes.iter().any(|n| n.contains("set aside whole")));
    drop(p);
    // ... unless the user keeps them anyway
    let mut p = plan_and_stage(&w.lib, &foreign, Some(lock(&w.lib)), &CopyControl::NONE).unwrap();
    p.rework_caches(&LineOps, &ReworkOptions { policy: CachePolicy::KeepAnyway, ..Default::default() }).unwrap();
    assert!(p.report().caches.iter().any(|c| c.path == "ml-embeddings-a.bin"));
}

/// A restore that reworked caches, killed at every operation, is finished or rolled back like any other: the trimmed store is a
/// `trim` path whose original is set aside.
#[test]
fn a_restore_with_trimmed_stores_killed_at_every_operation_can_be_finished_and_rolled_back() {
    let w = ids_world("rs-sweep-trim");
    REWORK.with(|r| r.set(true));
    sweep("rs-sweep-trim", &w, false);
    REWORK.with(|r| r.set(false));
}

// ---- preview, the list of backups, and where a library stands ----------------------------------------------------

fn what_it_does(items: &[restore::Item]) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = items.iter().map(|i| (i.path.clone(), format!("{:?}", i.action))).collect();
    v.sort();
    v
}

#[test]
fn a_preview_writes_nothing_says_what_the_restore_will_do_and_its_digest_follows_what_it_would_do() {
    let w = world("rs-preview");
    let before = tree(&w.lib);
    let a = restore::preview(&w.lib, &w.backup, None).unwrap();
    let b = restore::preview(&w.lib, &w.backup, None).unwrap();
    assert_eq!(tree(&w.lib), before, "nothing is written, staged or locked");
    assert_eq!(a.digest, b.digest, "the same look gives the same digest");
    assert!(a.verified && a.bytes > 0);
    let p = plan(&w);
    assert_eq!(what_it_does(&a.items), what_it_does(&p.report().items), "it says what the plan does");
    drop(p);

    // the library moves (a file the backup has is gone): what the restore would do differs, and so does the digest
    std::fs::remove_file(w.lib.join("people.json")).unwrap();
    let c = restore::preview(&w.lib, &w.backup, None).unwrap();
    assert_ne!(c.digest, a.digest);
    assert!(c.items.iter().any(|i| i.path == "people.json" && i.action == Action::Add));
}

#[test]
fn a_preview_of_what_can_not_be_restored_is_refused_and_writes_nothing() {
    let w = world("rs-preview-refused");
    let before = tree(&w.lib);
    // the library from itself
    assert!(restore::preview(&w.lib, &w.lib, None).is_err());
    // a folder that holds no catalog, and one that is not there
    let empty = w.s.path().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    assert!(restore::preview(&w.lib, &empty, None).is_err());
    assert!(restore::preview(&w.lib, &w.s.path().join("nowhere"), None).is_err());
    assert_eq!(tree(&w.lib), before, "a refused preview wrote into the library");
    // a restore that stopped in the library: killed at the first operation after its record was written
    let stopped = (1..60)
        .map(|at| w.fresh_copy(&format!("rs-preview-stopped-{at}")).stop_at(at))
        .find(|x| rj::unfinished(&x.lib))
        .expect("a kill point that leaves a record");
    let as_stopped = tree(&stopped.lib);
    let e = restore::preview(&stopped.lib, &stopped.backup, None).expect_err("an unfinished restore is dealt with first").to_string();
    assert!(e.contains("did not finish"), "{e}");
    assert_eq!(tree(&stopped.lib), as_stopped, "a refused preview wrote into the library");
}

#[test]
fn the_backups_of_a_library_are_listed_and_a_folder_that_is_not_there_lists_none() {
    let w = world("rs-list");
    // (the world keeps its backups on "another machine": this library keeps them beside it)
    let mut settings = CatalogSettings::load(&w.lib);
    settings.backup_dir = None;
    settings.save(&w.lib).unwrap();
    let listed = crate::library::list_backups(&w.lib);
    assert!(listed.iter().any(|b| b.path == w.backup && b.has_manifest), "{listed:?}");
    assert!(listed.windows(2).all(|p| p[0].created >= p[1].created), "newest first");
    assert!(crate::library::list_backups(&w.s.path().join("nowhere")).is_empty());
}

#[test]
fn the_newest_restore_and_where_a_library_stands_are_read_without_the_library_being_open() {
    let w = world("rs-standing");
    assert_eq!(restore_apply::latest_restore(&w.lib).unwrap(), None, "no restore yet");
    let at = restore_apply::standing_of(&w.lib);
    assert!(at.seq.is_some() && at.next_photo.is_some(), "{at:?}");
    assert!(!at.next_photo_exact, "the store's head record is a lower bound, not exact");
    assert_eq!(restore_apply::standing_of(&w.s.path().join("nowhere")), Restored::default(), "unknown, never a guess");

    let p = plan(&w);
    let stamp = p.stamp().to_string();
    let lock_back = apply(p).unwrap().lock.unwrap();
    assert_eq!(restore_apply::latest_restore(&w.lib).unwrap().as_deref(), Some(stamp.as_str()), "the committed record is in the folder");
    restore_apply::retire_committed(&w.lib, &lock_back).unwrap();
    assert_eq!(restore_apply::latest_restore(&w.lib).unwrap().as_deref(), Some(stamp.as_str()), "and once filed away");
}

/// What Immich remembers is keyed to the catalog (the sync's bases, the album of a collection's id), so it goes aside with
/// it; and a backup with no manifest still has a trim point, read from its staged store.
#[test]
fn a_restore_sets_immich_memory_aside_and_reads_the_counter_of_a_backup_with_no_manifest() {
    let w = world_with("rs-immich", &[("Immich/sync/acct.json", b"bases"), ("Immich/publish/s-4.album", b"album 4")]);
    std::fs::remove_file(w.backup.join(MANIFEST_FILE)).unwrap();
    let p = plan_and_stage(&w.lib, &w.backup, Some(lock(&w.lib)), &CopyControl::NONE).unwrap();
    for path in ["Immich/sync", "Immich/publish/s-4.album"] {
        assert!(p.targets().iter().any(|t| t.path == path && t.kind == rj::Kind::SetAside), "{path}: {:?}", p.targets());
    }
    assert!(!p.targets().iter().any(|t| t.path.starts_with("Immich/downloads")), "the server's files stay");
    assert!(p.assessment().trim_point.is_some(), "the store's own counter: {:?}", p.assessment());
}

/// A second restore files the first one's record with what that one set aside, and an undone restore no longer stands
/// after the first: the two are undone one after the other, newest first.
#[test]
fn an_earlier_restore_can_be_undone_once_the_later_one_is() {
    let w = world("rs-two-restores");
    let before = tree(&w.lib);
    let p = plan(&w);
    let (first, first_restored) = (p.stamp().to_string(), p.restored());
    let lock_a = apply(p).unwrap().lock.unwrap();
    let p = plan_and_stage(&w.lib, &w.backup, Some(lock_a), &CopyControl::NONE).unwrap();
    let (second, second_restored) = (p.stamp().to_string(), p.restored());
    assert_ne!(first, second);
    let lock_b = apply(p).unwrap().lock.unwrap();
    assert!(w.lib.join(format!("before-restore {first}")).join(JOURNAL_FILE).is_file(), "the first one's record is filed");
    let e = undo(&w.lib, &lock_b, &first, &first_restored).expect_err("the later one first");
    assert!(e.to_string().contains("later restore") || e.to_string().contains("Another restore"), "{e}");
    undo(&w.lib, &lock_b, &second, &second_restored).unwrap();
    assert_eq!(restore_apply::latest_restore(&w.lib).unwrap().as_deref(), Some(first.as_str()));
    undo(&w.lib, &lock_b, &first, &first_restored).unwrap();
    let back = tree(&w.lib);
    for (name, bytes) in &before {
        if !name.ends_with("lineage.json") {
            assert_eq!(back.get(name), Some(bytes), "{name} is back");
        }
    }
}

/// What is only in the staged log is in the restored catalog too, so the caches are checked against both.
#[test]
fn the_facts_of_a_staged_catalog_include_what_only_its_log_holds() {
    let s = Scratch::new("rs-log-facts");
    let lib = s.path().join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    let (mut j, mut c, _) = Journal::open(Box::new(FsStore::open(&lib).unwrap())).unwrap();
    let add = |j: &mut Journal, c: &mut Catalog, i| {
        let p = photo(c, i);
        let id = p.id.0;
        let op = Op::AddPhoto { photo: Box::new(p) };
        c.apply(op.clone()).unwrap();
        j.append(c, &[op]).unwrap();
        id
    };
    let folded = add(&mut j, &mut c, 0);
    j.snapshot(&c).unwrap();
    let logged = add(&mut j, &mut c, 1);
    j.flush().unwrap();
    // (the store and its log as a copy of the library would hold them, before any close folds the log in)
    let copy = s.path().join("copy");
    std::fs::create_dir_all(&copy).unwrap();
    for name in ["catalog.redb", "catalog.log"] {
        std::fs::copy(lib.join(name), copy.join(name)).unwrap();
    }
    assert!(std::fs::metadata(copy.join("catalog.log")).unwrap().len() > 0, "setup: the second photo is only in the log");
    let facts = crate::restore_caches::Facts::read(&copy.join("catalog.redb"), &|_| 7).unwrap();
    assert!(facts.has(folded) && facts.has(logged), "both photos");
    assert_eq!(facts.unreadable, 0);
}

/// Generated fills are kept by photo id. With none in the backup, those of ids from the backup's counter on are set
/// aside, since the restored catalog gives those ids to other photos; the ones below stay.
#[test]
fn a_restore_without_fills_sets_aside_those_of_ids_it_will_give_out_again() {
    let w = world("rs-genfill");
    let next = manifest::read(&w.backup).unwrap().unwrap().next_photo.unwrap();
    for id in [next - 1, next, next + 1] {
        write(&w.lib, &format!("genfill/{id}/x.lcpatch"), b"a fill");
    }
    let aside = |w: &World| -> Vec<String> {
        let p = plan_and_stage(&w.lib, &w.backup, Some(lock(&w.lib)), &CopyControl::NONE).unwrap();
        p.targets().iter().filter(|t| t.path.starts_with("genfill/") && t.kind == rj::Kind::SetAside).map(|t| t.path.clone()).collect()
    };
    // the backup holds the fills: they are replaced as a whole, nothing is set aside by id
    assert_eq!(aside(&w), Vec::<String>::new());
    // it does not: by id, at the counter and above it
    std::fs::remove_dir_all(w.backup.join("genfill")).unwrap();
    std::fs::remove_file(w.backup.join(MANIFEST_FILE)).unwrap();
    let got = aside(&w);
    assert!(got.contains(&format!("genfill/{next}")) && got.contains(&format!("genfill/{}", next + 1)), "{got:?}");
    assert!(!got.contains(&format!("genfill/{}", next - 1)), "{got:?}");
}

// ---- the caches a backup holds ---------------------------------------------------------------------------------------

/// A world whose backup holds two denoised pictures, two selections and the files that are none of them.
fn caches_world(tag: &str) -> World {
    world_with(
        tag,
        &[
            ("denoise/k1.lcdn", b"picture one"),
            ("denoise/k2.lcdn", b"picture two"),
            ("denoise/k3.lcdn.tmp", b"half a picture"),
            ("subject-masks/m1.lcsm", b"selection one"),
            ("subject-masks/m2.lcsm.part", b"half a selection"),
            ("Smart Previews/s.jpg", b"a smart preview"),
            ("fills/f.bin", b"a spot fill"),
        ],
    )
}

fn added(p: &restore::Plan) -> Vec<&str> {
    p.targets().iter().map(|t| t.path.as_str()).filter(|path| path.starts_with("denoise") || path.starts_with("subject-masks")).collect()
}

#[test]
fn a_backup_takes_the_finished_caches_and_the_embeddings_but_no_previews() {
    let w = caches_world("bk-caches");
    let held = tree(&w.backup);
    for name in ["denoise/k1.lcdn", "denoise/k2.lcdn", "subject-masks/m1.lcsm", "ml-embeddings-a.bin", "face-embeddings-m.bin"] {
        assert!(held.contains_key(name), "{name} is in the backup");
    }
    for name in ["denoise/k3.lcdn.tmp", "subject-masks/m2.lcsm.part", "Smart Previews/s.jpg", "fills/f.bin", "thumbs/a.jpg"] {
        assert!(!held.contains_key(name), "{name} is not in the backup");
    }
    let manifest = manifest::read(&w.backup).unwrap().unwrap();
    let entry = |name: &str| manifest.files.iter().find(|f| f.name == name).and_then(|f| f.files);
    assert_eq!((entry("denoise"), entry("subject-masks")), (Some(2), Some(1)));
}

#[test]
fn a_restore_adds_only_the_cache_files_the_library_lacks_and_a_roll_back_takes_them_out() {
    let w = caches_world("rs-caches");
    std::fs::remove_file(w.lib.join("denoise/k2.lcdn")).unwrap();
    write(&w.lib, "denoise/k1.lcdn", b"the library's own picture one");
    write(&w.lib, "denoise/k9.lcdn", b"made since the backup");
    // a file of the backup's folder that is none of its kind, and a damaged one: neither stops the restore
    write(&w.backup, "denoise/stray.txt", b"stray");
    write(&w.backup, "subject-masks/m1.lcsm", b"damaged in the backup");
    std::fs::remove_file(w.lib.join("subject-masks/m1.lcsm")).unwrap();
    let before = tree(&w.lib);

    let p = plan(&w);
    assert_eq!(added(&p), ["denoise/k2.lcdn", "subject-masks/m1.lcsm"], "only what is missing");
    let items: Vec<_> = p.report().items.iter().filter(|i| i.path.starts_with("denoise")).map(|i| (i.path.clone(), i.action)).collect();
    assert_eq!(items, [("denoise".to_string(), Action::Add)], "one item for the folder");
    let (stamp, restored) = (p.stamp().to_string(), p.restored());
    let held = apply(p).unwrap().lock.unwrap();
    assert_eq!(read(&w.lib, "denoise/k2.lcdn"), b"picture two");
    assert_eq!(read(&w.lib, "denoise/k1.lcdn"), b"the library's own picture one");
    assert_eq!(read(&w.lib, "denoise/k9.lcdn"), b"made since the backup");
    assert!(!w.lib.join("denoise/stray.txt").exists());
    every_original_survives(&before, &tree(&w.lib));
    assert!(!tree(&w.lib).keys().any(|k| k.starts_with("before-restore/denoise")), "nothing of the folder is set aside");

    undo(&w.lib, &held, &stamp, &restored).unwrap();
    assert!(!w.lib.join("denoise/k2.lcdn").exists(), "undone, the added file is out again");
    assert_eq!(read(&w.lib, "denoise/k9.lcdn"), b"made since the backup");
}

#[test]
fn a_restore_into_a_library_without_the_cache_folders_brings_them_back_whole() {
    let w = caches_world("rs-caches-whole");
    std::fs::remove_dir_all(w.lib.join("denoise")).unwrap();
    std::fs::remove_dir_all(w.lib.join("subject-masks")).unwrap();
    let p = plan(&w);
    assert_eq!(added(&p), ["denoise", "subject-masks"]);
    apply(p).unwrap();
    assert_eq!(read(&w.lib, "denoise/k1.lcdn"), b"picture one");
    assert_eq!(read(&w.lib, "subject-masks/m1.lcsm"), b"selection one");
}

#[cfg(unix)]
#[test]
fn a_linked_cache_folder_is_left_alone_and_the_restore_goes_on() {
    let w = caches_world("rs-caches-link");
    let elsewhere = w.s.0.join("elsewhere");
    std::fs::rename(w.lib.join("denoise"), &elsewhere).unwrap();
    std::fs::remove_file(elsewhere.join("k2.lcdn")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, w.lib.join("denoise")).unwrap();
    let p = plan(&w);
    assert!(added(&p).is_empty());
    assert!(p.report().notes.iter().any(|n| n.starts_with("denoise in the library is a link")), "{:?}", p.report().notes);
    apply(p).unwrap();
    assert!(!elsewhere.join("k2.lcdn").exists(), "nothing is written through the link");
}

#[test]
fn the_preview_counts_only_what_a_restore_would_copy_of_the_cache_folders() {
    let w = caches_world("rs-caches-preview");
    let all_there = restore::preview(&w.lib, &w.backup, None).unwrap();
    assert!(!all_there.items.iter().any(|i| i.path == "denoise" || i.path == "subject-masks"), "nothing is missing");
    std::fs::remove_file(w.lib.join("denoise/k2.lcdn")).unwrap();
    let one_gone = restore::preview(&w.lib, &w.backup, None).unwrap();
    assert!(one_gone.items.iter().any(|i| i.path == "denoise" && i.action == Action::Add));
    assert_eq!(one_gone.bytes - all_there.bytes, "picture two".len() as u64);
    assert_ne!(one_gone.digest, all_there.digest, "a different plan");
}

#[test]
fn a_file_appended_to_while_it_is_copied_is_taken_as_it_was_when_opened() {
    let s = Scratch::new("bk-appended");
    let src = s.0.join("face-embeddings-m.bin");
    std::fs::write(&src, b"what was there").unwrap();
    // added once, after the first piece was read: a copy that read to the end would take it too
    let once = std::sync::atomic::AtomicBool::new(false);
    let grow = |_: crate::upgrade_backup::CopyPhase, _: u64, _: u64| {
        if !once.swap(true, std::sync::atomic::Ordering::Relaxed) {
            let mut f = std::fs::OpenOptions::new().append(true).open(&src).unwrap();
            std::io::Write::write_all(&mut f, b" and more").unwrap();
        }
    };
    let ctl = CopyControl { cancel: None, progress: Some(&grow) };
    let mut written = 0;
    let dst = s.0.join("copy");
    crate::upgrade_backup::copy_verified_prefix(&src, &dst, Some((14, &mut written)), &ctl).unwrap();
    assert_eq!(std::fs::read(&dst).unwrap(), b"what was there");
    assert_eq!(std::fs::read(&src).unwrap(), b"what was there and more");
}

/// A job the app had started before the restore writes into the cache folders after the plan was made: the restore goes
/// through, and what the job wrote is moved out of the way.
#[test]
fn a_cache_file_written_while_the_restore_is_planned_does_not_stop_it() {
    let w = caches_world("rs-caches-late");
    std::fs::remove_file(w.lib.join("denoise/k2.lcdn")).unwrap();
    std::fs::remove_dir_all(w.lib.join("subject-masks")).unwrap();
    let p = plan(&w);
    write(&w.lib, "denoise/k2.lcdn", b"written late");
    write(&w.lib, "subject-masks/m7.lcsm", b"a folder made late");
    apply(p).expect("the restore goes through");
    assert_eq!(read(&w.lib, "denoise/k2.lcdn"), b"picture two");
    assert_eq!(read(&w.lib, "subject-masks/m1.lcsm"), b"selection one");
    let after = tree(&w.lib);
    assert_eq!(after.get("restore-abandoned/denoise/k2.lcdn").map(Vec::as_slice), Some(&b"written late"[..]));
    assert_eq!(after.get("restore-abandoned/subject-masks/m7.lcsm").map(Vec::as_slice), Some(&b"a folder made late"[..]));
}

/// The same file, written after a crash, with the restore then rolled back instead: it is the app's own and stays.
#[test]
fn a_cache_file_written_after_a_crash_does_not_stop_a_roll_back() {
    let mut tried = 0;
    for n in 1..60 {
        let w = caches_world(&format!("rs-caches-late-{n}"));
        std::fs::remove_file(w.lib.join("denoise/k2.lcdn")).unwrap();
        if !crash_at(&w, n) {
            break;
        }
        if rj::state(&w.lib) != JournalState::Present(Direction::Forward) || w.lib.join("denoise/k2.lcdn").exists() {
            continue;
        }
        tried += 1;
        write(&w.lib, "denoise/k2.lcdn", b"written late");
        roll_back(&w.lib, &lock(&w.lib)).unwrap_or_else(|e| panic!("op {n}: {e}"));
        assert_eq!(read(&w.lib, "denoise/k2.lcdn"), b"written late", "op {n}");
    }
    assert!(tried > 0, "no crash point left the file to go in");
}

#[test]
fn a_restore_that_adds_cache_files_killed_at_every_operation_can_be_finished_and_rolled_back() {
    let w = caches_world("rs-sweep-caches");
    std::fs::remove_file(w.lib.join("denoise/k2.lcdn")).unwrap();
    std::fs::remove_dir_all(w.lib.join("subject-masks")).unwrap();
    sweep("rs-sweep-caches", &w, false);
}

/// A damaged or unreadable cache file of the backup is left out, and the catalog still comes back.
#[cfg(unix)]
#[test]
fn a_damaged_cache_in_the_backup_is_left_out_of_the_restore() {
    use std::os::unix::fs::PermissionsExt;
    let w = caches_world("rs-caches-damaged");
    std::fs::remove_file(w.lib.join("denoise/k2.lcdn")).unwrap();
    write(&w.backup, "ml-embeddings-a.bin", b"not what the manifest says");
    std::fs::set_permissions(w.backup.join("denoise/k2.lcdn"), std::fs::Permissions::from_mode(0o000)).unwrap();
    let p = plan(&w);
    assert!(p.report().notes.iter().any(|n| n.starts_with("2 of the backup's cached files")), "{:?}", p.report().notes);
    apply(p).unwrap();
    assert!(!w.lib.join("denoise/k2.lcdn").exists());
    assert!(!w.lib.join("ml-embeddings-a.bin").exists(), "the library's own is set aside, and the damaged one does not go in");
}

#[test]
fn a_backup_made_without_its_caches_says_so_in_the_preview_and_the_plan() {
    let w = caches_world("rs-caches-note");
    let mut m = manifest::read(&w.backup).unwrap().unwrap();
    assert_eq!(m.caches_left_out, None, "a whole backup says nothing");
    m.caches_left_out = Some(manifest::CachesLeftOut { no_room: true, failed: 0 });
    manifest::write(&w.backup, &m).unwrap();
    let said = |notes: &[String]| notes.iter().any(|n| n.starts_with("This backup was made without all of the caches"));
    let preview = restore::preview(&w.lib, &w.backup, None).unwrap();
    assert!(said(&preview.notes) && preview.caches_not_restored.backup_incomplete);
    let p = plan(&w);
    assert!(said(&p.report().notes) && p.report().caches_not_restored.backup_incomplete);
}

#[test]
fn a_journal_too_large_to_read_back_is_not_written() {
    // (the longest name a restore adds, 100 bytes, in the longer of the two folders)
    let target = |i: usize| rj::Target {
        path: format!("subject-masks/{i:0>95}.lcsm"),
        kind: rj::Kind::Replace,
        original: false,
        folder: false,
        bytes: 1_000_000,
        files: 1,
    };
    let journal = |n: usize| rj::RestoreJournal {
        format: rj::FORMAT,
        stamp: "2026-01-01 000000".into(),
        backup: "b".into(),
        direction: Direction::Forward,
        targets: (0..n).map(target).collect(),
        installing: false,
        restored: None,
    };
    assert!(rj::fits(&journal(50_000)), "as many as are added one by one fit");
    assert!(!rj::fits(&journal(90_000)));
}

/// A cache folder of the backup with a link in it, or one of the library with a file where its folder goes: said, not refused.
#[cfg(unix)]
#[test]
fn nothing_amiss_in_a_cache_folder_refuses_the_restore_and_each_is_counted() {
    let w = caches_world("rs-caches-amiss");
    std::fs::remove_file(w.lib.join("denoise/k2.lcdn")).unwrap();
    std::os::unix::fs::symlink(w.s.path(), w.backup.join("denoise/a-link.lcdn")).unwrap();
    let p = plan(&w);
    assert!(p.report().caches_not_restored.skipped >= 1, "{:?}", p.report().caches_not_restored);
    assert!(p.report().notes.iter().any(|n| n.starts_with("denoise in the backup can't be read")), "{:?}", p.report().notes);
    apply(p).unwrap();
    assert!(!w.lib.join("denoise/k2.lcdn").exists(), "nothing of the folder came back");
    // (a file where the backup's folder should be, too)
    let w = caches_world("rs-caches-amiss-3");
    std::fs::remove_dir_all(w.backup.join("denoise")).unwrap();
    write(&w.backup, "denoise", b"a file, not a folder");
    let p = plan(&w);
    assert!(p.report().ignored.iter().any(|i| i.starts_with("denoise:")), "{:?}", p.report().ignored);
    apply(p).unwrap();
    // (a name that is a link, in the backup's own folder, is ignored by name, not refused)
    let w = caches_world("rs-caches-amiss-2");
    std::fs::remove_dir_all(w.backup.join("subject-masks")).unwrap();
    std::os::unix::fs::symlink(w.s.path(), w.backup.join("subject-masks")).unwrap();
    let p = plan(&w);
    assert!(p.report().ignored.iter().any(|i| i.starts_with("subject-masks:")), "{:?}", p.report().ignored);
    apply(p).unwrap();
}

/// A merge with the backup's records is larger than what the library holds: where it cannot be written the library's own are kept.
#[test]
fn a_merge_that_cannot_be_written_is_done_without_the_backups_records() {
    struct NoRoomForTheMerge;
    impl CacheOps for NoRoomForTheMerge {
        fn handles(&self, name: &str) -> bool {
            name == "ml-embeddings-a.bin"
        }
        fn fingerprint(&self, p: &crate::db::PhotoFacts) -> u64 {
            p.id.0
        }
        fn rework(&self, job: &CacheJob<'_>) -> std::result::Result<CacheResult, String> {
            if job.backup.is_some() {
                return Ok(CacheResult::NotWritten("no room".into()));
            }
            std::fs::write(job.out, b"1\n").map_err(|e| e.to_string())?;
            Ok(CacheResult::Rewritten { kept: 1, dropped: 0, from_backup: 0, rescan: None })
        }
    }
    let w = ids_world("rs-merge-room");
    let mut p = plan_and_stage(&w.lib, &w.backup, Some(lock(&w.lib)), &CopyControl::NONE).unwrap();
    p.rework_caches(&NoRoomForTheMerge, &ReworkOptions::default()).expect("the restore goes on");
    assert_eq!(p.report().caches_not_restored.skipped, 1);
    assert!(p.report().notes.iter().any(|n| n.contains("could not be merged in")), "{:?}", p.report().notes);
    apply(p).unwrap();
    assert_eq!(read(&w.lib, "ml-embeddings-a.bin"), b"1\n");
}

/// At the limits of what is added one by one: a name 100 bytes long goes in, 101 does not, and a name the journal refuses is counted. The colon name is Unix-only: Windows file names cannot hold a colon, so the restore never meets one there.
#[test]
fn a_name_the_restore_cannot_record_is_counted_not_refused() {
    let s = Scratch::new("rs-names");
    let (library, backup) = (s.path().join("library"), s.path().join("backup"));
    std::fs::create_dir_all(library.join("denoise")).unwrap();
    std::fs::create_dir_all(backup.join("denoise")).unwrap();
    let mut names: Vec<String> = vec![format!("{}.lcdn", "a".repeat(95)), format!("{}.lcdn", "a".repeat(96)), "fine.lcdn".to_string()];
    let mut refused = 1; // the 101-byte name
    if cfg!(unix) {
        names.push("with:colon.lcdn".to_string());
        refused = 2;
    }
    for n in &names {
        std::fs::write(backup.join("denoise").join(n), n).unwrap();
    }
    let (mut room, mut notes, mut skipped) = (100usize, Vec::new(), 0u64);
    let out = restore::content_named_sources_for_test(&library, &backup, "denoise", "lcdn", &mut room, &mut notes, &mut skipped);
    let taken: Vec<String> = out.iter().map(|(s, _)| s.clone()).collect();
    assert_eq!(skipped, refused, "{notes:?}");
    assert!(taken.contains(&format!("denoise/{}", names[0])) && taken.contains(&"denoise/fine.lcdn".to_string()), "{taken:?}");
}

/// What a preview lists of the cache folders is what the plan stages, so the digest a user confirmed is the restore's.
#[test]
fn a_preview_and_the_plan_agree_on_the_cache_folders() {
    let w = caches_world("rs-caches-parity");
    std::fs::remove_file(w.lib.join("denoise/k2.lcdn")).unwrap();
    std::fs::remove_dir_all(w.lib.join("subject-masks")).unwrap();
    let preview = restore::preview(&w.lib, &w.backup, None).unwrap();
    let p = plan(&w);
    assert_eq!(what_it_does(&preview.items), what_it_does(&p.report().items));
    assert_eq!(preview.digest.len(), 16);
}

/// A drive without room for the caches: the restore brings back the rest, and says which it left out.
#[test]
fn a_restore_without_room_for_the_caches_brings_back_the_rest() {
    let w = caches_world("rs-caches-room");
    std::fs::remove_file(w.lib.join("denoise/k2.lcdn")).unwrap();
    let whole = plan(&w);
    let all = whole.report().staged_bytes;
    drop(whole);
    let catalog = std::fs::metadata(w.backup.join("catalog.redb")).unwrap().len();
    let need = restore::SPACE_MARGIN + all + catalog;
    for (free, no_room) in [(need, false), (need - 1, true)] {
        crate::upgrade_backup::FREE_SPACE.with(|f| f.set(Some(Some(free))));
        let p = plan(&w);
        crate::upgrade_backup::FREE_SPACE.with(|f| f.set(None));
        assert_eq!(p.report().caches_not_restored.no_room, no_room, "free {free}");
        assert_eq!(added(&p).is_empty(), no_room, "free {free}: {:?}", added(&p));
        assert!(p.targets().iter().any(|t| t.path == "people.json"), "the rest is restored");
        // (too little for even the catalog is refused)
    }
    crate::upgrade_backup::FREE_SPACE.with(|f| f.set(Some(Some(restore::SPACE_MARGIN))));
    assert!(plan_and_stage(&w.lib, &w.backup, Some(lock(&w.lib)), &CopyControl::NONE).is_err());
    crate::upgrade_backup::FREE_SPACE.with(|f| f.set(None));
}

/// A disk that fills while the caches are staged: they are left out and the restore goes on.
#[test]
fn a_disk_that_fills_while_the_caches_are_staged_does_not_stop_the_restore() {
    let w = caches_world("rs-caches-fills");
    std::fs::remove_file(w.lib.join("denoise/k2.lcdn")).unwrap();
    let plain = plan(&w);
    let all = plain.report().staged_bytes;
    drop(plain);
    // (what the plan stages of the caches: the file the library lacks, and the two embedding files it replaces)
    let caches: u64 = ["denoise/k2.lcdn", "ml-embeddings-a.bin", "face-embeddings-m.bin"]
        .iter()
        .map(|n| std::fs::metadata(w.backup.join(n)).map(|m| m.len()).unwrap_or(0))
        .sum();
    crate::upgrade_backup::FAULT.with(|f| f.set(Some(crate::upgrade_backup::Fault::DiskFull { after: all - caches + 1 })));
    let p = plan_and_stage(&w.lib, &w.backup, Some(lock(&w.lib)), &CopyControl::NONE);
    crate::upgrade_backup::FAULT.with(|f| f.set(None));
    let p = p.expect("the catalog still comes back");
    assert!(p.report().caches_not_restored.no_room, "{:?}", p.report());
    apply(p).unwrap();
    assert!(!w.lib.join("denoise/k2.lcdn").exists());
}

// ---- what is tied to the catalog, and the backup against its manifest -------------------------------------------------

fn set_aside(p: &restore::Plan) -> Vec<String> {
    p.targets().iter().filter(|t| t.kind == rj::Kind::SetAside).map(|t| t.path.clone()).collect()
}

fn forget_in_manifest(backup: &Path, name: &str) {
    let mut m = manifest::read(backup).unwrap().unwrap();
    m.files.retain(|f| f.name != name);
    manifest::write(backup, &m).unwrap();
}

/// Everything the one list names is set aside when the backup lacks it, and the restore can record and do it.
#[test]
fn everything_tied_to_the_catalog_is_set_aside() {
    let w = world("rs-tied");
    // (what a Lightroom import remembers names albums by id, and this backup was taken before there was such an import)
    std::fs::remove_dir_all(w.backup.join("Interop")).unwrap();
    forget_in_manifest(&w.backup, "Interop");
    let index = "Interop/lightroom-index.json";
    let tied = ["sync", "Immich/sync", "Immich/publish/c.album", "Immich/link/acct.json", "publish.json", "import-finishing.json", index];
    for name in ["Immich/sync/a.json", "Immich/publish/c.album", "publish.json", "import-finishing.json"] {
        write(&w.lib, name, b"of the catalog being replaced");
    }
    write(&w.lib, "Immich/publish/notes.txt", b"not the app's");
    for name in tied {
        assert!(crate::library_files::is_catalog_tied(name), "{name}");
        rj::valid_path(name).unwrap_or_else(|e| panic!("{name}: {e}"));
    }
    for name in ["Immich", "Immich/link", "Immich/link/a/b.json", "Immich/publish/notes.txt", "Immich/downloads/x.jpg", "sync2"] {
        assert!(!crate::library_files::is_catalog_tied(name), "{name}");
    }
    let previewed = restore::preview(&w.lib, &w.backup, None).unwrap();
    let p = plan(&w);
    for name in tied {
        assert!(set_aside(&p).contains(&name.to_string()), "{name}: {:?}", set_aside(&p));
        assert!(previewed.items.iter().any(|i| i.path == name && i.action == Action::SetAside), "{name} in the preview");
    }
    let stamp = p.stamp().to_string();
    apply(p).unwrap();
    for name in tied {
        assert!(!w.lib.join(name).exists(), "{name}");
        assert!(w.lib.join(format!("before-restore {stamp}")).join(name).exists(), "{name} is kept aside");
    }
    assert!(w.lib.join("Immich/publish/notes.txt").is_file() && w.lib.join("Immich/downloads/x.jpg").is_file());
}

/// A publish list the backup holds replaces the library's, as any other file of the user's.
#[test]
fn a_publish_list_in_the_backup_replaces_the_librarys() {
    let w = world_with("rs-publish", &[("publish.json", b"services at the backup")]);
    write(&w.lib, "publish.json", b"services after the backup");
    apply(plan(&w)).unwrap();
    assert_eq!(read(&w.lib, "publish.json"), b"services at the backup");
}

/// What is tied to the catalog and only reached through a link can't be set aside, so nothing is restored.
#[cfg(unix)]
#[test]
fn tied_state_behind_a_link_refuses_the_restore() {
    for linked in ["Immich", "Immich/sync", "Immich/link", "Immich/publish"] {
        let w = world("rs-linked-tied");
        write(&w.lib, "Immich/sync/a.json", b"bases");
        write(&w.lib, "Immich/publish/c.album", b"album");
        let elsewhere = w.s.path().join("elsewhere");
        std::fs::rename(w.lib.join(linked), &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, w.lib.join(linked)).unwrap();
        refused(&w, linked);
        assert!(restore::preview(&w.lib, &w.backup, None).is_err(), "{linked}: the preview says so too");
    }
    // a linked folder with nothing of the app's in it is no obstacle
    let w = world("rs-linked-empty");
    let elsewhere = w.s.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("notes.txt"), b"not the app's").unwrap();
    std::os::unix::fs::symlink(&elsewhere, w.lib.join("Immich/publish")).unwrap();
    plan(&w);
}

/// Linked fills of ids the restored catalog gives out again refuse a restore whose backup holds no fills; fills of ids it
/// already has do not.
#[cfg(unix)]
#[test]
fn linked_fills_of_reissued_ids_refuse_the_restore() {
    for (id, stops) in [(3u64, false), (4, true), (9, true)] {
        let w = world("rs-linked-fills");
        std::fs::remove_dir_all(w.backup.join("genfill")).unwrap();
        forget_in_manifest(&w.backup, "genfill");
        let next = manifest::read(&w.backup).unwrap().unwrap().next_photo.unwrap();
        assert_eq!(next, 4, "three photos at the backup");
        std::fs::remove_dir_all(w.lib.join("genfill")).unwrap();
        let elsewhere = w.s.path().join("elsewhere");
        write(&elsewhere, &format!("{id}/a.lcpatch"), b"fill");
        std::os::unix::fs::symlink(&elsewhere, w.lib.join("genfill")).unwrap();
        if stops {
            refused(&w, "fills behind a link");
        } else {
            plan(&w);
        }
    }
}

/// A file the manifest lists and the backup has lost stops the restore; a lost cache is only said.
#[test]
fn a_backup_that_lost_a_listed_file_is_refused() {
    for name in ["people.json", "genfill", "Profiles", "Interop/lightroom-index.json", "catalog-settings.json"] {
        let w = world("rs-lost");
        assert!(w.backup.join(name).exists(), "{name} was in the backup");
        let at = w.backup.join(name);
        if at.is_dir() { std::fs::remove_dir_all(at) } else { std::fs::remove_file(at) }.unwrap();
        refused(&w, name);
        let e = restore::preview(&w.lib, &w.backup, None).err().unwrap_or_else(|| panic!("{name}: previewed"));
        assert!(e.to_string().contains("listed in the backup's manifest"), "{name}: {e}");
    }
    let w = world("rs-lost-cache");
    std::fs::remove_file(w.backup.join("ml-embeddings-a.bin")).unwrap();
    for notes in [restore::preview(&w.lib, &w.backup, None).unwrap().notes, plan(&w).report().notes.clone()] {
        assert!(notes.iter().any(|n| n.contains("ml-embeddings-a.bin")), "{notes:?}");
    }
}

/// A copy tool that drops empty folders does not make a backup refused: a folder listed with no files holds nothing.
/// The library's folder of that name stays as it is. One listed with a file is still refused when it is gone.
#[test]
fn an_empty_folder_a_copy_dropped_does_not_stop_the_restore() {
    for files in [0u64, 1] {
        let w = world("rs-dropped-empty");
        std::fs::remove_dir_all(w.backup.join("Profiles")).unwrap();
        let mut m = manifest::read(&w.backup).unwrap().unwrap();
        m.files.iter_mut().find(|f| f.name == "Profiles").unwrap().files = Some(files);
        manifest::write(&w.backup, &m).unwrap();
        write(&w.lib, "Profiles/look.cube", b"look since");
        if files > 0 {
            refused(&w, "one file listed");
            continue;
        }
        let applied = apply(plan(&w)).unwrap();
        drop(applied);
        assert_eq!(read(&w.lib, "Profiles/look.cube"), b"look since");
    }
}

/// A backup that says it holds `catalog.log` no longer is still a set: the library's log is not left beside the store.
#[test]
fn a_backup_with_no_log_takes_the_librarys_log_out_of_the_way() {
    let w = world("rs-nolog");
    let _ = std::fs::remove_file(w.backup.join("catalog.log"));
    forget_in_manifest(&w.backup, "catalog.log");
    write(&w.lib, "catalog.log", b"");
    let p = plan(&w);
    assert!(set_aside(&p).contains(&"catalog.log".to_string()), "{:?}", set_aside(&p));
}

/// The files a restore reads and does not stage are checked against the manifest too.
#[test]
fn a_changed_settings_lineage_or_index_is_refused() {
    for name in ["catalog-settings.json", "lineage.json", "Interop/lightroom-index.json"] {
        let w = world("rs-changed-unstaged");
        let mut bytes = read(&w.backup, name);
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        std::fs::write(w.backup.join(name), bytes).unwrap();
        refused(&w, name);
        assert!(restore::preview(&w.lib, &w.backup, None).is_err(), "{name}: the preview says so too");
    }
}

/// The preview shows what the restore would do: no plan for a file cut short, and no settings it would not use.
#[test]
fn the_preview_refuses_and_lists_as_the_restore_does() {
    let w = world("rs-preview-cut");
    let bytes = read(&w.backup, "people.json");
    std::fs::write(w.backup.join("people.json"), &bytes[..bytes.len() - 1]).unwrap();
    assert!(restore::preview(&w.lib, &w.backup, None).is_err());

    // (with no manifest, a settings file that can't be used is found by reading it)
    let w = world("rs-preview-settings");
    std::fs::remove_file(w.backup.join(MANIFEST_FILE)).unwrap();
    write(&w.backup, "catalog-settings.json", b"not settings");
    let previewed = restore::preview(&w.lib, &w.backup, None).unwrap();
    let p = plan(&w);
    let listed = |items: &[restore::Item]| items.iter().any(|i| i.path == "catalog-settings.json");
    assert!(!listed(&previewed.items) && !listed(&p.report().items));
    for notes in [&previewed.notes, &p.report().notes] {
        assert!(notes.iter().any(|n| n.contains("can't be used, so the library's own settings stay")), "{notes:?}");
    }
    // and its counter is the backup store's, so the fills made since show in the preview as they do in the plan
    let aside = |items: &[restore::Item]| items.iter().filter(|i| i.action == Action::SetAside).map(|i| i.path.clone()).collect::<Vec<_>>();
    assert_eq!(aside(&previewed.items), aside(&p.report().items));
}

#[test]
fn settings_of_the_library_that_cannot_be_read_are_said_to_be_lost() {
    let w = world("rs-settings-lost");
    write(&w.lib, "catalog-settings.json", b"damaged");
    let p = plan(&w);
    assert!(p.report().notes.iter().any(|n| n.contains("go back to their defaults")), "{:?}", p.report().notes);
}

#[test]
fn the_lock_of_another_folder_is_refused() {
    let w = world("rs-wrong-lock");
    let other = w.s.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    let e = plan_and_stage(&w.lib, &w.backup, Some(lock(&other)), &CopyControl::NONE).err().expect("refused");
    assert!(e.to_string().contains("another folder"), "{e}");
}

#[test]
fn a_catalog_that_fails_its_own_check_is_not_installed() {
    let w = world("rs-check-false");
    restore::FAIL_THE_CHECK.with(|f| f.set(true));
    refused(&w, "the store's own check");
    restore::FAIL_THE_CHECK.with(|f| f.set(false));
    plan(&w);
}

/// The import index of a backup that is a link, a folder or behind a link is not followed, nor passed over.
#[cfg(unix)]
#[test]
fn a_linked_or_folder_import_index_in_a_backup_is_refused() {
    for what in ["link", "folder", "linked folder"] {
        let w = world("rs-hostile-index");
        std::fs::remove_file(w.backup.join(MANIFEST_FILE)).unwrap();
        let index = w.backup.join("Interop/lightroom-index.json");
        match what {
            "link" => {
                std::fs::remove_file(&index).unwrap();
                std::os::unix::fs::symlink(w.lib.join("people.json"), &index).unwrap();
            }
            "folder" => {
                std::fs::remove_file(&index).unwrap();
                std::fs::create_dir(&index).unwrap();
            }
            _ => {
                let elsewhere = w.s.path().join("elsewhere");
                std::fs::rename(w.backup.join("Interop"), &elsewhere).unwrap();
                std::os::unix::fs::symlink(&elsewhere, w.backup.join("Interop")).unwrap();
            }
        }
        refused(&w, what);
    }
}

/// The drive filling while the caches are staged leaves all of them out, as the note says.
#[test]
fn a_drive_that_fills_during_the_caches_restores_none_of_them() {
    use crate::upgrade_backup::{FAULT, Fault};
    let w = world("rs-full-caches");
    let previewed = restore::preview(&w.lib, &w.backup, None).unwrap();
    let settings = std::fs::metadata(w.backup.join("catalog-settings.json")).unwrap().len();
    FAULT.with(|f| f.set(Some(Fault::DiskFull { after: previewed.bytes - settings - 1 })));
    let p = plan_and_stage(&w.lib, &w.backup, Some(lock(&w.lib)), &CopyControl::NONE);
    FAULT.with(|f| f.set(None));
    let p = p.expect("the catalog and the user's files fit");
    assert!(p.report().caches_not_restored.no_room);
    for cache in ["face-embeddings-m.bin", "ml-embeddings-a.bin"] {
        assert!(!p.targets().iter().any(|t| t.path == cache && t.kind == rj::Kind::Replace), "{cache}: {:?}", p.targets());
    }
}

#[test]
fn a_store_of_the_library_that_cannot_be_read_is_said() {
    let w = world("rs-store-unread");
    write(&w.lib, "catalog.redb", b"not a store");
    let p = plan(&w);
    assert!(p.report().notes.iter().any(|n| n.contains("can't be read to see how far it got")), "{:?}", p.report().notes);
}

/// The staged folders are flushed before anything may move on their strength: where that fails, nothing is planned.
#[test]
fn a_staging_folder_that_cannot_be_flushed_stops_the_restore() {
    let w = world("rs-flush");
    let fault = crate::safe_file::fail_dir_syncs();
    let e = plan_and_stage(&w.lib, &w.backup, Some(lock(&w.lib)), &CopyControl::NONE).err().expect("refused");
    drop(fault);
    assert!(e.to_string().contains("staging folder can't be flushed"), "{e}");
    plan(&w);
}

/// One folder under two names (a case-insensitive drive) is still itself.
#[test]
fn a_library_is_not_restored_from_itself_under_another_name() {
    let w = world("rs-itself");
    let other = w.s.path().join("LIB");
    if !other.exists() {
        return;
    }
    let e = restore::preview(&w.lib, &other, None).expect_err("refused");
    assert!(e.to_string().contains("from itself"), "{e}");
}

// ---- replaying a journal --------------------------------------------------------------------------------------------

/// Stop a restore of `w` once `ready` holds, trying each operation in turn on a fresh copy.
fn stopped_when(w: &World, tag: &str, ready: impl Fn(&World, &rj::RestoreJournal) -> bool) -> World {
    for at in 1..300 {
        let x = w.fresh_copy(&format!("{tag}-{at}"));
        if !crash_at(&x, at) {
            break;
        }
        if let Ok(Some(j)) = rj::read(&x.lib)
            && ready(&x, &j)
        {
            return x;
        }
    }
    panic!("{tag}: no operation leaves that state");
}

fn aside_of(w: &World, j: &rj::RestoreJournal) -> PathBuf {
    w.lib.join(format!("before-restore {}", j.stamp))
}

fn staged_of(w: &World, j: &rj::RestoreJournal) -> PathBuf {
    w.lib.join(format!(".restore-{}.staged", j.stamp))
}

#[test]
fn a_folder_with_the_right_size_and_the_wrong_number_of_files_is_not_committed() {
    let w = world("rs-count");
    let p = plan(&w);
    let staged = w.lib.join(format!(".restore-{}.staged", p.stamp()));
    std::fs::write(staged.join("genfill/7/extra.lcpatch"), b"").unwrap();
    let e = apply(p).expect_err("not committed");
    assert!(e.to_string().contains("genfill isn't what was staged"), "{e}");
    assert_eq!(rj::state(&w.lib), JournalState::Present(Direction::Forward));
}

#[test]
fn a_restore_that_is_done_is_not_rolled_back() {
    let w = world("rs-done-rb");
    apply(plan(&w)).unwrap();
    let before = tree(&w.lib);
    let e = roll_back(&w.lib, &lock(&w.lib)).expect_err("refused");
    assert!(e.to_string().contains("Undo it instead"), "{e}");
    assert_eq!(tree(&w.lib), before);
    assert_eq!(rj::state(&w.lib), JournalState::Present(Direction::Committed));
}

/// With the set-aside copy gone, a file of the staged size is a restored one only while the staging says the restore was
/// at that point.
#[test]
fn a_file_of_the_right_size_is_not_taken_for_restored_without_the_staging() {
    let w = world("rs-nostaging");
    apply(plan(&w)).unwrap();
    let mut j = rj::read(&w.lib).unwrap().unwrap();
    assert!(j.installing, "recorded");
    j.direction = Direction::Forward;
    rj::write(&w.lib, &j).unwrap();
    std::fs::remove_dir_all(aside_of(&w, &j)).unwrap();
    assert!(finish(&w.lib, &lock(&w.lib)).is_err());
    std::fs::create_dir(staged_of(&w, &j)).unwrap();
    finish(&w.lib, &lock(&w.lib)).unwrap();
}

/// Before the restore has recorded that files are going in, an original that lost its staged copy is never taken for a
/// restored file, whatever its size.
#[test]
fn an_original_that_never_moved_is_not_taken_for_restored() {
    let w = world("rs-never-moved");
    let x = stopped_when(&w, "rs-never-moved", |x, j| !j.installing && x.lib.join("people.json").exists());
    let j = rj::read(&x.lib).unwrap().unwrap();
    let staged = staged_of(&x, &j).join("people.json");
    let size = std::fs::metadata(&staged).unwrap().len() as usize;
    std::fs::write(x.lib.join("people.json"), vec![b'z'; size]).unwrap();
    std::fs::remove_file(staged).unwrap();
    assert!(finish(&x.lib, &lock(&x.lib)).is_err());
    assert_eq!(rj::state(&x.lib), JournalState::Present(Direction::Forward));
}

/// A roll back that stopped and then lost what was set aside is not called done.
#[test]
fn a_roll_back_that_stopped_is_not_completed_without_the_originals() {
    let w = world("rs-rb-lost");
    let x = stopped_when(&w, "rs-rb-lost", |_, j| j.installing && j.direction == Direction::Forward);
    let mut refused = 0;
    for m in 2..200 {
        let y = copy_of_crashed(&x, &format!("rs-rb-lost-y{m}"));
        let g = restore_apply::kill_at_op(m);
        let done = roll_back(&y.lib, &lock(&y.lib)).is_ok();
        drop(g);
        if done {
            break;
        }
        let Ok(Some(j)) = rj::read(&y.lib) else { continue };
        let aside = aside_of(&y, &j);
        if j.direction != Direction::RollingBack || !j.targets.iter().any(|t| t.original && aside.join(&t.path).exists()) {
            continue;
        }
        std::fs::remove_dir_all(&aside).unwrap();
        let before = tree(&y.lib);
        let e = roll_back(&y.lib, &lock(&y.lib)).expect_err("refused");
        assert!(e.to_string().contains("can't be completed"), "op {m}: {e}");
        assert_eq!(tree(&y.lib), before, "op {m}");
        refused += 1;
    }
    assert!(refused > 3, "{refused}");
}

/// Something else wrote where a restore was about to put a file: Finish says to roll back, and a roll back keeps both.
#[test]
fn a_file_written_by_something_else_mid_restore_can_be_rolled_back() {
    let w = world("rs-outsider");
    let x = stopped_when(&w, "rs-outsider", |x, j| {
        !x.lib.join("people.json").exists() && aside_of(x, j).join("people.json").exists() && staged_of(x, j).join("people.json").exists()
    });
    write(&x.lib, "people.json", b"written by something else");
    let e = finish(&x.lib, &lock(&x.lib)).expect_err("refused");
    assert!(e.to_string().contains("Roll the restore back instead"), "{e}");
    let stamp = rj::read(&x.lib).unwrap().unwrap().stamp;
    roll_back(&x.lib, &lock(&x.lib)).unwrap();
    assert_eq!(read(&x.lib, "people.json"), b"people after the backup");
    assert_eq!(read(&x.lib, &format!("restore-abandoned-{stamp}/people.json")), b"written by something else");

    // one where the library had nothing: it is left where it is
    let w = world("rs-outsider-new");
    std::fs::remove_file(w.lib.join("people.json")).unwrap();
    let x = stopped_when(&w, "rs-outsider-new", |x, j| !x.lib.join("people.json").exists() && staged_of(x, j).join("people.json").exists());
    write(&x.lib, "people.json", b"written by something else");
    roll_back(&x.lib, &lock(&x.lib)).unwrap();
    assert_eq!(read(&x.lib, "people.json"), b"written by something else");
}

#[test]
fn every_nested_folder_a_file_moves_in_or_out_of_is_flushed() {
    let w = world("rs-synced");
    let p = plan(&w);
    let aside = w.lib.join(format!("before-restore {}", p.stamp()));
    let abandoned = w.lib.join(format!("restore-abandoned-{}", p.stamp()));
    let synced = || restore_apply::SYNCED.with(|s| s.take());
    synced();
    {
        let _count = restore_apply::count_ops();
        apply(p).unwrap();
    }
    let seen = synced();
    for folder in [aside.join("Interop"), aside.join("Immich/link"), aside.join("Immich"), w.lib.join("Immich/link"), w.lib.join("Interop")] {
        assert!(seen.contains(&folder), "{}: {seen:?}", folder.display());
    }
    let x =
        stopped_when(&world("rs-synced-rb"), "rs-synced-rb", |x, j| j.installing && !staged_of(x, j).join("Interop/lightroom-index.json").exists());
    let j = rj::read(&x.lib).unwrap().unwrap();
    synced();
    roll_back(&x.lib, &lock(&x.lib)).unwrap();
    let seen = synced();
    let abandoned = x.lib.join(abandoned.file_name().unwrap()).with_file_name(format!("restore-abandoned-{}", j.stamp));
    for folder in [x.lib.join("Immich/link"), x.lib.join("Interop"), abandoned.join("Interop"), aside_of(&x, &j).join("Interop")] {
        assert!(seen.contains(&folder), "{}: {seen:?}", folder.display());
    }
}

/// A journal replayed in a folder whose insides have been swapped for links moves nothing through them.
#[cfg(unix)]
#[test]
fn a_replayed_journal_moves_nothing_through_a_link() {
    for linked in ["Immich", "before-restore", "staged", "restore-abandoned"] {
        let w = world("rs-replay-link");
        let x = stopped_when(&w, &format!("rs-replay-{linked}"), |_, j| j.installing);
        let j = rj::read(&x.lib).unwrap().unwrap();
        let at = match linked {
            "before-restore" => aside_of(&x, &j),
            "staged" => staged_of(&x, &j),
            "restore-abandoned" => x.lib.join(format!("restore-abandoned-{}", j.stamp)),
            _ => x.lib.join(linked),
        };
        let elsewhere = x.s.path().join("elsewhere");
        if at.exists() {
            std::fs::rename(&at, &elsewhere).unwrap();
        } else {
            std::fs::create_dir(&elsewhere).unwrap();
        }
        std::os::unix::fs::symlink(&elsewhere, &at).unwrap();
        let (before, outside) = (journal_bytes(&x), tree(&elsewhere));
        assert!(finish(&x.lib, &lock(&x.lib)).is_err(), "{linked}: finish");
        assert!(roll_back(&x.lib, &lock(&x.lib)).is_err(), "{linked}: roll back");
        assert_eq!(tree(&elsewhere), outside, "{linked}: nothing outside moved");
        assert_eq!(journal_bytes(&x), before, "{linked}: nothing recorded");
    }
}

#[cfg(unix)]
fn journal_bytes(w: &World) -> Vec<u8> {
    read(&w.lib, JOURNAL_FILE)
}

#[test]
fn an_undo_takes_only_the_record_of_that_restore() {
    let w = world("rs-wrong-record");
    let p = plan(&w);
    let (restored, stamp) = (p.restored(), p.stamp().to_string());
    let lock = apply(p).unwrap().lock.unwrap();
    restore_apply::retire_committed(&w.lib, &lock).unwrap();
    let other = "2026-01-01 000000";
    std::fs::rename(w.lib.join(format!("before-restore {stamp}")), w.lib.join(format!("before-restore {other}"))).unwrap();
    let before = tree(&w.lib);
    let e = undo(&w.lib, &lock, other, &restored).expect_err("refused");
    assert!(e.to_string().contains("another restore"), "{e}");
    assert_eq!(tree(&w.lib), before);
    assert!(undo(&w.lib, &lock, "../elsewhere", &restored).is_err());
}

#[test]
fn a_journal_that_appeared_since_the_plan_is_not_written_over() {
    let w = world("rs-late-journal");
    let p = plan(&w);
    let other = rj::RestoreJournal {
        format: rj::FORMAT,
        stamp: "2026-01-01 000000".into(),
        backup: "b".into(),
        direction: Direction::Forward,
        targets: Vec::new(),
        installing: false,
        restored: None,
    };
    rj::write(&w.lib, &other).unwrap();
    assert!(matches!(apply(p), Err(RestoreError::Refused(_))));
    assert_eq!(rj::read(&w.lib).unwrap(), Some(other));

    let w = world("rs-late-garbage");
    let p = plan(&w);
    std::fs::write(w.lib.join(JOURNAL_FILE), b"garbage").unwrap();
    let e = apply(p).expect_err("refused");
    assert!(e.to_string().contains("isn't a restore's journal"), "it says why: {e}");
    assert_eq!(read(&w.lib, JOURNAL_FILE), b"garbage");
}

#[test]
fn a_restore_that_did_not_finish_is_not_filed_away_and_an_unreadable_one_keeps_its_staging() {
    let w = world("rs-unfiled").stop_at(4);
    assert_eq!(rj::state(&w.lib), JournalState::Present(Direction::Forward));
    restore_apply::retire_committed(&w.lib, &lock(&w.lib)).unwrap();
    assert_eq!(rj::state(&w.lib), JournalState::Present(Direction::Forward));

    let j = rj::read(&w.lib).unwrap().unwrap();
    assert!(restore_apply::stale_staging(&w.lib, None).unwrap().is_empty());
    std::fs::write(w.lib.join(JOURNAL_FILE), b"garbage").unwrap();
    assert!(restore_apply::stale_staging(&w.lib, None).unwrap().is_empty());
    std::fs::remove_file(w.lib.join(JOURNAL_FILE)).unwrap();
    assert_eq!(restore_apply::stale_staging(&w.lib, None).unwrap(), vec![staged_of(&w, &j)]);
}

/// One leftover that can't be removed does not keep the others.
#[cfg(unix)]
#[test]
fn one_leftover_staging_folder_that_cannot_be_removed_does_not_keep_the_others() {
    use std::os::unix::fs::PermissionsExt;
    let w = world("rs-leftovers");
    let (stuck, next) = (w.lib.join(".restore-2026-01-01 000000.staged"), w.lib.join(".restore-2026-01-02 000000.staged"));
    write(&stuck, "held/a", b"x");
    write(&next, "a", b"x");
    std::fs::set_permissions(stuck.join("held"), std::fs::Permissions::from_mode(0o500)).unwrap();
    let removed = restore_apply::remove_stale_staging(&w.lib, &lock(&w.lib), None);
    std::fs::set_permissions(stuck.join("held"), std::fs::Permissions::from_mode(0o700)).unwrap();
    // (as root the permission does not bind and both go)
    assert!(!next.exists(), "{removed:?}");
    assert_eq!(removed.is_err(), stuck.exists(), "{removed:?}");
}

#[test]
fn the_lock_of_another_folder_finishes_nothing() {
    let w = world("rs-finish-lock").stop_at(6);
    let other = w.s.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    let wrong = lock(&other);
    let before = tree(&w.lib);
    assert!(finish(&w.lib, &wrong).is_err());
    assert!(roll_back(&w.lib, &wrong).is_err());
    assert!(restore_apply::retire_committed(&w.lib, &wrong).is_err());
    assert!(restore_apply::remove_stale_staging(&w.lib, &wrong, None).is_err());
    assert_eq!(tree(&w.lib), before);
}

/// An empty `before-restore` folder (a restore stopped before its record, or one taken back) does not stand in the way of
/// undoing an earlier one; one that holds a file does.
#[test]
fn an_empty_set_aside_folder_is_not_a_later_restore() {
    for (held, undone) in [(None, true), (Some("Interop/x"), false)] {
        let w = world("rs-phantom");
        let p = plan(&w);
        let (restored, stamp) = (p.restored(), p.stamp().to_string());
        let lock = apply(p).unwrap().lock.unwrap();
        let later = w.lib.join("before-restore 2099-01-01 000000");
        std::fs::create_dir_all(later.join("Interop")).unwrap();
        if let Some(name) = held {
            write(&later, name, b"x");
        }
        assert_eq!(undo(&w.lib, &lock, &stamp, &restored).is_ok(), undone, "{held:?}");
    }
}

/// A rolled-back restore whose record was never retired is retired by the next one, not written over.
#[test]
fn a_record_of_a_roll_back_is_retired_before_the_next_restore() {
    let w = world("rs-unretired").stop_at(8);
    let mut j = rj::read(&w.lib).unwrap().unwrap();
    roll_back(&w.lib, &lock(&w.lib)).unwrap();
    let abandoned = w.lib.join(format!("restore-abandoned-{}", j.stamp));
    std::fs::remove_dir_all(&abandoned).unwrap();
    j.direction = Direction::RolledBack;
    rj::write(&w.lib, &j).unwrap();
    apply(plan(&w)).unwrap();
    assert!(abandoned.join(JOURNAL_FILE).is_file());
}

// ---- operations that fail -------------------------------------------------------------------------------------------

/// What a library holds that a restore must never lose: each file of `before` is in place, or set aside, or (once a roll
/// back ran) back.
fn whole_again(before: &BTreeMap<String, Vec<u8>>, w: &World, what: &str) {
    let mut now = tree(&w.lib);
    now.retain(|k, _| !k.starts_with("restore-abandoned/") && !k.starts_with(".restore-staging"));
    let mut want = before.clone();
    want.retain(|k, _| !k.starts_with(".restore-staging"));
    assert_eq!(now.keys().collect::<Vec<_>>(), want.keys().collect::<Vec<_>>(), "{what}");
    for (name, bytes) in &want {
        assert_eq!(now.get(name), Some(bytes), "{what}: {name}");
    }
}

/// Any one operation failing as a full or failing drive would, the restore goes on to a whole library one way: it is
/// refused with nothing changed, done, or left to be finished or rolled back, and both work.
#[test]
fn a_restore_survives_any_one_operation_failing() {
    let template = world("rs-io");
    let before = tree(&template.lib);
    let total = reference(&template.fresh_copy("rs-io-ref")).1;
    for flush_only in [false, true] {
        let (mut refused, mut stopped) = (0, 0);
        for n in 1..=total {
            let w = template.fresh_copy(&format!("rs-io-{n}-{flush_only}"));
            let p = plan(&w);
            let g = restore_apply::fail_at_op(n, flush_only);
            let r = apply(p);
            drop(g);
            every_original_survives(&before, &tree(&w.lib));
            match r {
                Ok(_) => assert_eq!(rj::state(&w.lib), JournalState::Present(Direction::Committed), "op {n}"),
                Err(RestoreError::Incomplete { .. }) => {
                    stopped += 1;
                    let rb = copy_of_crashed(&w, &format!("rs-io-{n}-{flush_only}-r"));
                    finish(&w.lib, &lock(&w.lib)).unwrap_or_else(|e| panic!("op {n}: finish: {e}"));
                    roll_back(&rb.lib, &lock(&rb.lib)).unwrap_or_else(|e| panic!("op {n}: roll back: {e}"));
                    whole_again(&before, &rb, &format!("op {n}: rolled back"));
                }
                Err(e) => {
                    refused += 1;
                    assert_eq!(rj::state(&w.lib), JournalState::Absent, "op {n}: {e}");
                    whole_again(&before, &w, &format!("op {n}: refused"));
                }
            }
        }
        // (nothing moves until the record is on disk and flushed)
        assert!(refused >= 3 && stopped > 10, "{refused} refused, {stopped} stopped");
    }
}

#[test]
fn a_roll_back_survives_any_one_operation_failing() {
    let template = world("rs-io-rb");
    let before = tree(&template.lib);
    let x = stopped_when(&template, "rs-io-rb", |_, j| j.installing);
    for flush_only in [false, true] {
        for n in 1..200 {
            let y = copy_of_crashed(&x, &format!("rs-io-rb-{n}-{flush_only}"));
            let g = restore_apply::fail_at_op(n, flush_only);
            let ran = restore_apply::ops_so_far();
            let r = roll_back(&y.lib, &lock(&y.lib));
            let ran = restore_apply::ops_so_far() - ran;
            drop(g);
            if rj::state(&y.lib) != JournalState::Absent {
                assert!(r.is_err(), "op {n}");
                roll_back(&y.lib, &lock(&y.lib)).unwrap_or_else(|e| panic!("op {n}: roll back again: {e}"));
            }
            whole_again(&before, &y, &format!("op {n} {flush_only}"));
            if ran < n {
                break;
            }
        }
    }
}

/// An undo killed at any of its operations, and a filing of the record killed, are carried on by the same calls.
#[test]
fn an_undo_killed_at_every_operation_can_be_carried_on() {
    let template = world("rs-undo-kill");
    let before = tree(&template.lib);
    let p = plan(&template);
    let (restored, stamp) = (p.restored(), p.stamp().to_string());
    apply(p).unwrap();
    for filed in [false, true] {
        for n in 1..200 {
            let w = template.fresh_copy(&format!("rs-undo-kill-{n}-{filed}"));
            let held = lock(&w.lib);
            if filed {
                let g = restore_apply::kill_at_op(n);
                let cut = restore_apply::retire_committed(&w.lib, &held).is_err();
                drop(g);
                if !cut && n > 3 {
                    break;
                }
                restore_apply::retire_committed(&w.lib, &held).unwrap();
            }
            let g = restore_apply::kill_at_op(n);
            let done = undo(&w.lib, &held, &stamp, &restored).is_ok();
            drop(g);
            if rj::state(&w.lib) == JournalState::Present(Direction::RollingBack) {
                roll_back(&w.lib, &held).unwrap_or_else(|e| panic!("op {n}: roll back: {e}"));
            } else if !done && w.lib.join(format!("before-restore {stamp}")).join("catalog.redb").exists() {
                undo(&w.lib, &held, &stamp, &restored).unwrap_or_else(|e| panic!("op {n}: undo again: {e}"));
            }
            let mut back = tree(&w.lib);
            back.retain(|k, _| !k.starts_with("restore-abandoned/") && !k.starts_with("before-restore/"));
            for (name, bytes) in &before {
                if !name.ends_with("lineage.json") && !name.starts_with("before-restore/") {
                    assert_eq!(back.get(name), Some(bytes), "op {n} {filed}: {name} is back");
                }
            }
            if done {
                break;
            }
        }
    }
}

/// A restore that goes on without a lock says so in its report, once; one that holds the lock says nothing.
#[test]
fn a_restore_without_a_lock_says_so_in_its_report() {
    for held in [false, true] {
        let w = world("rs-unlocked");
        if !held {
            // (a lock file that can't be opened as a file, as on a drive that does not lock)
            let _ = std::fs::remove_file(w.lib.join("catalog.lock"));
            std::fs::create_dir(w.lib.join("catalog.lock")).unwrap();
        }
        let mut p = plan_and_stage(&w.lib, &w.backup, Some(lock(&w.lib)), &CopyControl::NONE).unwrap();
        assert_eq!(p.lock_unsupported(), !held);
        p.allow_unlocked();
        p.allow_unlocked();
        let said = p.report().notes.iter().filter(|n| n.contains("without the lock")).count();
        assert_eq!(said, usize::from(!held), "{held}");
        p.rework_caches(&LineOps, &ReworkOptions::default()).unwrap();
        assert_eq!(p.report().notes.iter().filter(|n| n.contains("without the lock")).count(), usize::from(!held), "kept");
    }
}

// ---- crashes outside the moves --------------------------------------------------------------------------------------

/// The `.restore-…` folders in `dir`.
fn staging_folders(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir() && p.file_name().unwrap().to_string_lossy().starts_with(".restore-"))
        .collect();
    found.sort();
    found
}

/// The library's own files, without the staging: a probe's name is read as the name it was moved from.
fn own_files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    without_staging(tree(dir)).into_iter().map(|(k, v)| (k.strip_suffix(".probe.tmp").map_or_else(|| k.clone(), str::to_string), v)).collect()
}

/// A library whose staging was cut off by a crash: its staged folder is left, and no restore owns it.
fn with_stale_staging(tag: &str) -> World {
    let count = world(&format!("{tag}-count"));
    let watch = Crash::at(&count.lib, 0);
    drop(plan(&count));
    let steps = watch.steps();
    drop(watch);
    let w = world(tag);
    let watch = Crash::at(&w.lib, steps);
    drop(plan(&w));
    assert!(watch.strike().unwrap());
    assert_eq!(staging_folders(&w.lib).len(), 1);
    w
}

/// Staging killed before each of its file operations, in turn (with an earlier crash's staging folder and a stopped
/// probe's file to clear on the way): no restore is pending, the library's own files are as they were, what is left over
/// is named as stale staging, and the next restore clears it and ends as one that was never cut off.
#[test]
fn staging_killed_at_every_operation_leaves_the_library_and_the_next_restore_clears_it() {
    let template = with_stale_staging("rs-stage-kill");
    std::fs::rename(template.lib.join("prefs.json"), template.lib.join("prefs.json.probe.tmp")).unwrap();
    let before = own_files(&template.lib);
    let end = template.fresh_copy("rs-stage-kill-end");
    apply(plan(&end)).unwrap();
    let end_state = without_staging(tree(&end.lib));
    let mut n = 1;
    loop {
        let w = template.fresh_copy(&format!("rs-stage-kill-{n}"));
        let watch = Crash::at(&w.lib, n);
        drop(plan(&w));
        if !watch.strike().unwrap() {
            break;
        }
        assert_eq!(rj::state(&w.lib), JournalState::Absent, "op {n}");
        restore_apply::guard(&w.lib).unwrap_or_else(|e| panic!("op {n}: the library doesn't open: {e}"));
        assert_eq!(own_files(&w.lib), before, "op {n}: nothing of the library changed");
        assert_eq!(restore_apply::stale_staging(&w.lib, None).unwrap(), staging_folders(&w.lib), "op {n}: what is left is named");

        apply(plan(&w)).unwrap_or_else(|e| panic!("op {n}: the next restore: {e}"));
        assert_eq!(staging_folders(&w.lib), Vec::<PathBuf>::new(), "op {n}: nothing is left staged");
        assert_eq!(without_staging(tree(&w.lib)), end_state, "op {n}: the next restore ends as an undisturbed one");
        assert!(!tree(&w.lib).keys().any(|k| k.ends_with(".probe.tmp")), "op {n}: the probe's file has its name back");
        n += 1;
    }
    assert!(n > 40, "{n} crash points is too few for staging a library like this");
}

/// Removing stale staging, killed between folders and part way through one: the library's own files are untouched, and
/// the folder is still named and still removed afterwards.
#[test]
fn removing_stale_staging_killed_part_way_can_be_done_again() {
    let template = with_stale_staging("rs-stale-kill");
    let staged = staging_folders(&template.lib).remove(0);
    // (a second one, as an older crash left it)
    copy_tree(&staged, &template.lib.join(".restore-2020-01-01 000000.partial"));
    let before = own_files(&template.lib);

    // between the folders
    for n in 1..=3 {
        let w = template.fresh_copy(&format!("rs-stale-kill-between-{n}"));
        let held = lock(&w.lib);
        let watch = Crash::at(&w.lib, n);
        assert_eq!(restore_apply::remove_stale_staging(&w.lib, &held, None).unwrap(), 2);
        drop(held);
        assert_eq!(watch.strike().unwrap(), n <= 2, "op {n}: one crash point before each folder");
        assert_eq!(own_files(&w.lib), before, "op {n}");
        let left = if n <= 2 { 3 - n as usize } else { 0 };
        assert_eq!(restore_apply::stale_staging(&w.lib, None).unwrap().len(), left, "op {n}");
        assert_eq!(restore_apply::remove_stale_staging(&w.lib, &lock(&w.lib), None).unwrap(), left, "op {n}");
        assert_eq!(staging_folders(&w.lib), Vec::<PathBuf>::new(), "op {n}");
    }

    // part way through a folder: its files go one at a time, in whatever order; here each prefix of them has gone
    let files: Vec<String> = tree(&staged).into_keys().collect();
    assert!(files.len() > 5 && files.iter().any(|f| f == "lineage.json"), "{files:?}");
    for gone in 1..=files.len() {
        let w = template.fresh_copy(&format!("rs-stale-kill-in-{gone}"));
        let folder = w.lib.join(staged.file_name().unwrap());
        for name in &files[..gone] {
            std::fs::remove_file(folder.join(name)).unwrap();
        }
        assert_eq!(restore_apply::stale_staging(&w.lib, None).unwrap().len(), 2, "{gone} files gone");
        apply(plan(&w)).unwrap_or_else(|e| panic!("{gone} files gone: the next restore: {e}"));
        assert_eq!(staging_folders(&w.lib), Vec::<PathBuf>::new(), "{gone} files gone");
    }
}

/// Recording where the restored library stands, killed at each operation: the record stays whole (the old standing or the
/// new), an undo checked against a standing it lags is refused with nothing moved, and recording again makes it possible.
/// (The app records once, right after the restore or finish: after a kill there, an undo can stay refused, with the
/// set-aside files kept.)
#[test]
fn recording_the_standing_killed_at_every_operation_leaves_a_whole_record() {
    let template = world("rs-standing-kill");
    let before = tree(&template.lib);
    let p = plan(&template);
    let (restored, stamp) = (p.restored(), p.stamp().to_string());
    apply(p).unwrap();
    let now = Restored { seq: restored.seq.map(|s| s + 3), next_photo: restored.next_photo.map(|n| n + 3), ..restored };
    let (seq, next) = (now.seq.unwrap(), now.next_photo.unwrap());
    let record = |dir: &Path| restore_apply::record_standing(dir, &stamp, seq, next);
    let mut n = 1;
    loop {
        let w = template.fresh_copy(&format!("rs-standing-kill-{n}"));
        let watch = Crash::at(&w.lib, n);
        record(&w.lib).unwrap();
        let cut = watch.strike().unwrap();
        let journal = rj::read(&w.lib).unwrap().expect("a record");
        assert_eq!(journal.direction, Direction::Committed, "op {n}");
        assert_eq!(journal.restored, Some(if cut { restored } else { now }), "op {n}: the standing is one or the other");
        let held = lock(&w.lib);
        if cut {
            let at_crash = tree(&w.lib);
            let refused = undo(&w.lib, &held, &stamp, &now).expect_err("the library stands past the record");
            assert!(refused.to_string().contains("has changed since"), "op {n}: {refused}");
            assert_eq!(tree(&w.lib), at_crash, "op {n}: nothing moved");
            record(&w.lib).unwrap();
        }
        undo(&w.lib, &held, &stamp, &now).unwrap_or_else(|e| panic!("op {n}: undo: {e}"));
        let back = tree(&w.lib);
        for (name, bytes) in &before {
            if !name.ends_with("lineage.json") {
                assert_eq!(back.get(name), Some(bytes), "op {n}: {name} is back");
            }
        }
        if !cut {
            break;
        }
        n += 1;
    }
    assert!(n > 2, "{n}: the write of the record has points before and after its temporary file");
}
