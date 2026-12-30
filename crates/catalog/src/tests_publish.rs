//! How the catalog's own files are replaced: through one routine, keeping their permissions, a linked database written
//! through, the folder flushed after the rename and a failure of that said.

use std::path::{Path, PathBuf};

use crate::journal::LOG;
use crate::safe_file::trace::{self, Step};
use crate::store::{FsStore, Store, published_not_durable};

fn folder(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lcc-publish-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The renames and folder flushes under `dir`, from the last rename on.
fn after_last_rename(dir: &Path) -> Vec<Step> {
    let steps = trace::under(dir);
    let at = steps.iter().rposition(|s| *s == Step::Rename).unwrap_or(steps.len());
    steps.get(at..).unwrap_or_default().to_vec()
}

#[cfg(unix)]
#[test]
fn a_replaced_catalog_file_keeps_its_permissions() {
    use crate::journal::SNAPSHOT;
    use std::os::unix::fs::PermissionsExt;
    let dir = folder("mode");
    let mode = |name: &str| std::fs::metadata(dir.join(name)).unwrap().permissions().mode() & 0o777;
    let shared = |name: &str| {
        std::fs::write(dir.join(name), b"old").unwrap();
        std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(0o660)).unwrap();
    };
    let mut store = FsStore::open(&dir).unwrap();
    shared(SNAPSHOT);
    store.write_atomic(SNAPSHOT, b"new").unwrap();
    assert_eq!(mode(SNAPSHOT), 0o660, "write_atomic");
    shared(SNAPSHOT);
    store.write_atomic_with(SNAPSHOT, &mut |w| w.write_all(b"newer")).unwrap();
    assert_eq!(mode(SNAPSHOT), 0o660, "write_atomic_with");
    // the log, rewritten by its writer's thread
    shared(LOG);
    store.append(LOG, b"x").unwrap();
    store.write_atomic(LOG, b"").unwrap();
    assert_eq!(mode(LOG), 0o660, "the log thread");
    // the database, rewritten by Optimise
    let path = dir.join(crate::db::DB_FILE);
    let mut db = crate::db::CatalogDb::create(&path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o660)).unwrap();
    db.rewrite(&crate::Catalog::new(), 1).unwrap();
    assert_eq!(mode(crate::db::DB_FILE), 0o660, "Optimise");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Optimise writes through a link at the database, which is followed when it is read, rather than replacing it.
#[cfg(unix)]
#[test]
fn optimise_keeps_a_link_at_the_database() {
    let (dir, elsewhere) = (folder("linked"), folder("linked-target"));
    let (link, target) = (dir.join(crate::db::DB_FILE), elsewhere.join(crate::db::DB_FILE));
    drop(crate::db::CatalogDb::create(&target).unwrap());
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let mut db = crate::db::CatalogDb::open(&link).unwrap();
    db.load().unwrap();
    db.rewrite(&crate::Catalog::new(), 9).unwrap();
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "the link stays");
    assert_eq!(crate::db::CatalogDb::open(&target).unwrap().load().unwrap().1, 9, "what it points to holds the rewrite");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&elsewhere);
}

#[test]
fn optimise_and_a_new_library_flush_the_folder_after_the_rename() {
    let dir = folder("optimise");
    let mut db = crate::db::CatalogDb::create(&dir.join(crate::db::DB_FILE)).unwrap();
    db.rewrite(&crate::Catalog::new(), 1).unwrap();
    assert_eq!(after_last_rename(&dir), [Step::Rename, Step::SyncDir]);
    // and says so when it can't, with the new file in place and usable
    let guard = crate::safe_file::fail_dir_syncs();
    let e = db.rewrite(&crate::Catalog::new(), 2).unwrap_err();
    drop(guard);
    assert!(e.to_string().contains("could not be flushed"), "{e}");
    assert_eq!(db.load().unwrap().1, 2);
    let _ = std::fs::remove_dir_all(&dir);

    let dir = folder("new");
    crate::library::create(&dir, "c").unwrap();
    let steps = trace::under(&dir);
    let renamed = steps.iter().position(|s| *s == Step::Rename).unwrap();
    assert_eq!(steps.get(renamed + 1), Some(&Step::SyncDir), "{steps:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The log's writer says that it could not flush the folder, rather than leaving it to a second flush that may find
/// nothing left to report.
#[test]
fn the_log_writers_failed_folder_flush_is_said() {
    let dir = folder("thread");
    let mut store = FsStore::open(&dir).unwrap();
    store.append(LOG, b"old\n").unwrap();
    crate::log_writer::FAIL_DIR_SYNCS.lock().unwrap().push(dir.join(LOG));
    let e = store.write_atomic(LOG, b"new\n").unwrap_err();
    crate::log_writer::FAIL_DIR_SYNCS.lock().unwrap().retain(|p| *p != dir.join(LOG));
    assert!(published_not_durable(&e), "{e}");
    assert_eq!(store.read(LOG).unwrap().unwrap(), b"new\n", "the new log is in place");
    store.append(LOG, b"more\n").unwrap();
    assert_eq!(store.read(LOG).unwrap().unwrap(), b"new\nmore\n");
    let _ = std::fs::remove_dir_all(&dir);
}
