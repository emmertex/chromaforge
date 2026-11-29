//! Loss guards of the catalog's writers, pinned: the newer-record check's line cap at, below and above its limit;
//! the folder flush after the store's atomic replace; and the atomic-replace writers side by side on the same inputs,
//! with where they agree (the shared contract) and where they differ (each difference stated, so a change to one is a
//! decision rather than drift).
//!
//! The writers compared are the general ones: the store's `write_atomic` and `write_atomic_with`, the log thread's
//! replace (the store's `write_atomic` of the log while its thread runs), and `safe_file`'s `write_atomic` and
//! `write_atomic_with`. The v4 store's rewrite and the library's migration renames act on their own files only and
//! are not callable on an arbitrary name, so they are not in the table. Unix only: the table plants symbolic links.

use std::io::BufReader;
#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::path::Path;

use crate::journal::{MAX_CHECKED_LINE, encode_record, refuse_newer_records_in};
use crate::safe_file;
use crate::store::{FsStore, Store};
use crate::tests_v4::Scratch;

/// A CRC-valid log line of exactly `len` bytes holding an op this version doesn't know (what a newer build writes).
fn newer_record_of_len(len: usize) -> Vec<u8> {
    let mut pad = len.saturating_sub(64);
    for _ in 0..16 {
        let body = format!("{{\"FutureOp\":{{\"pad\":\"{}\"}}}}", "x".repeat(pad));
        let line = format!("{{\"seq\":7,\"crc\":{},\"op\":{body}}}", crc32fast::hash(body.as_bytes()));
        match line.len().cmp(&len) {
            std::cmp::Ordering::Equal => return line.into_bytes(),
            std::cmp::Ordering::Less => pad += len - line.len(),
            std::cmp::Ordering::Greater => pad -= line.len() - len,
        }
    }
    panic!("no record of {len} bytes");
}

/// The check holds a line of up to `MAX_CHECKED_LINE` bytes and refuses a newer record in it; one byte longer, the
/// line is skipped (the replay judges it). At, just below and just above the cap, as the last line and followed by
/// another, read in small and large chunks.
#[test]
fn the_newer_record_check_holds_lines_up_to_its_cap() {
    let good = encode_record(1, &crate::Op::Batch { ops: Vec::new() });
    for (len, refused) in [(MAX_CHECKED_LINE - 1, true), (MAX_CHECKED_LINE, true), (MAX_CHECKED_LINE + 1, false)] {
        let line = newer_record_of_len(len);
        assert_eq!(line.len(), len);
        let mut then_more = line.clone();
        then_more.push(b'\n');
        then_more.extend_from_slice(good.as_bytes());
        for (what, log) in [("last line", &line), ("followed by another", &then_more)] {
            for chunk in [8192, 1 << 20] {
                let r = refuse_newer_records_in(BufReader::with_capacity(chunk, log.as_slice()));
                assert_eq!(r.is_err(), refused, "a newer record of {len} bytes (cap {MAX_CHECKED_LINE}), {what}, read {chunk} at a time: {r:?}");
            }
        }
    }
}

/// The store's own atomic replace (no log thread for the name) flushes the new file and then its folder, so the
/// rename is on disk: under a volume without a full flush (an SMB share on macOS), both take the plain `fsync`
/// fallback on the calling thread.
#[test]
fn the_stores_atomic_replace_flushes_the_file_and_its_folder() {
    let s = Scratch::new("writer-guards-sync");
    let mut store = FsStore::open(s.path()).unwrap();
    let _share = safe_file::full_sync_unsupported();
    // Unix only for the folder: on Windows a directory cannot be opened, so `sync_dir` has nothing to flush
    // (NTFS journals the rename itself) and only the file's flush is heard.
    let file_and_folder = if cfg!(unix) { 2 } else { 1 };
    let before = safe_file::plain_fsyncs_on_this_thread();
    store.write_atomic("catalog.snap", b"{}").unwrap();
    assert_eq!(safe_file::plain_fsyncs_on_this_thread() - before, file_and_folder, "write_atomic: the file and its folder");
    let before = safe_file::plain_fsyncs_on_this_thread();
    store.write_atomic_with("catalog.snap", &mut |w| w.write_all(b"{\"a\":1}")).unwrap();
    assert_eq!(safe_file::plain_fsyncs_on_this_thread() - before, file_and_folder, "write_atomic_with: the file and its folder");
    // safe_file's writer, for parity
    let before = safe_file::plain_fsyncs_on_this_thread();
    safe_file::write_atomic(&s.path().join("prefs.json"), b"{}").unwrap();
    assert_eq!(safe_file::plain_fsyncs_on_this_thread() - before, file_and_folder, "safe_file::write_atomic: the file and its folder");
}

// the writers side by side: their test checks Unix modes and links, so these are Unix only
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Writer {
    StoreData,
    StoreWith,
    LogThread,
    SafeData,
    SafeWith,
}

#[cfg(unix)]
const WRITERS: [Writer; 5] = [Writer::StoreData, Writer::StoreWith, Writer::LogThread, Writer::SafeData, Writer::SafeWith];
#[cfg(unix)]
const NAME: &str = "catalog.log";

/// Runs `w` writing `data` as `dir/NAME`; `fail` makes a filling writer fail after its first bytes. The store (and
/// its log thread) is dropped before returning, so nothing is still being written.
#[cfg(unix)]
fn write(w: Writer, dir: &Path, data: &[u8], fail: bool) -> std::io::Result<()> {
    let mut fill = |out: &mut dyn Write| {
        out.write_all(data.get(..2).unwrap_or(data))?;
        if fail {
            return Err(std::io::Error::other("filling failed (test)"));
        }
        out.write_all(data.get(2..).unwrap_or_default())
    };
    match w {
        Writer::StoreData => FsStore::open(dir)?.write_atomic(NAME, data),
        Writer::StoreWith => FsStore::open(dir)?.write_atomic_with(NAME, &mut fill).map(|_| ()),
        Writer::LogThread => {
            let mut store = FsStore::open(dir)?;
            // the thread starts with the first append to a regular file; then the target is set up as the case says
            let (target, aside) = (dir.join(NAME), dir.join("set-aside"));
            let existed = std::fs::symlink_metadata(&target).is_ok();
            if existed {
                std::fs::rename(&target, &aside)?;
            }
            store.append(NAME, b"")?;
            store.flush(NAME)?;
            std::fs::remove_file(&target)?;
            if existed {
                std::fs::rename(&aside, &target)?;
            }
            store.write_atomic(NAME, data)
        }
        Writer::SafeData => safe_file::write_atomic(&dir.join(NAME), data),
        Writer::SafeWith => safe_file::write_atomic_with(&dir.join(NAME), &mut fill).map(|_| ()),
    }
}

/// The names in `dir`, sorted.
#[cfg(unix)]
fn listing(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

/// The atomic-replace writers on the same inputs.
///
/// Shared contract, every writer: a missing or regular target ends up holding exactly the new bytes, and no temp file
/// is left beside it; a filling writer that fails leaves the old bytes and no temp file.
///
/// Where they differ, pinned as they are today:
/// - **A symbolic link at the target:** the store and its log thread replace the link with the new file (what it
///   pointed to keeps its bytes); `safe_file` writes through it (the link stays, what it points to gets the bytes).
/// - **A leftover `<name>.tmp`** (a crash mid-save): the store and the log thread stage at that fixed name, so the
///   leftover is consumed; `safe_file` stages at a unique name and leaves it.
/// - **A target the rename can't replace** (a folder): `safe_file` refuses before writing; the log thread writes,
///   fails at the rename and removes its temp file; the store fails at the rename too but leaves `<name>.tmp`.
#[cfg(unix)]
#[test]
fn the_atomic_writers_agree_on_the_contract_and_differ_only_where_stated() {
    let store_like = |w: Writer| matches!(w, Writer::StoreData | Writer::StoreWith | Writer::LogThread);
    for w in WRITERS {
        // missing, then regular
        let s = Scratch::new("writer-parity");
        let dir = s.path();
        write(w, dir, b"new one", false).unwrap_or_else(|e| panic!("{w:?}, missing: {e}"));
        assert_eq!(std::fs::read(dir.join(NAME)).unwrap(), b"new one", "{w:?}, missing");
        assert_eq!(listing(dir), [NAME], "{w:?}, missing: no temp file left");
        write(w, dir, b"newer", false).unwrap_or_else(|e| panic!("{w:?}, regular: {e}"));
        assert_eq!(std::fs::read(dir.join(NAME)).unwrap(), b"newer", "{w:?}, regular");
        assert_eq!(listing(dir), [NAME], "{w:?}, regular: no temp file left");

        // a failing fill (the filling writers)
        if matches!(w, Writer::StoreWith | Writer::SafeWith) {
            assert!(write(w, dir, b"half-written", true).is_err(), "{w:?}");
            assert_eq!(std::fs::read(dir.join(NAME)).unwrap(), b"newer", "{w:?}, failed fill: the old bytes");
            assert_eq!(listing(dir), [NAME], "{w:?}, failed fill: no temp file left");
        }

        // a leftover staging file
        let leftover = format!("{NAME}.tmp");
        std::fs::write(dir.join(&leftover), b"crash").unwrap();
        write(w, dir, b"after a crash", false).unwrap_or_else(|e| panic!("{w:?}, leftover: {e}"));
        assert_eq!(std::fs::read(dir.join(NAME)).unwrap(), b"after a crash", "{w:?}, leftover");
        if store_like(w) {
            assert_eq!(listing(dir), [NAME], "{w:?}: the leftover is consumed");
        } else {
            assert_eq!(listing(dir), [NAME.to_string(), leftover.clone()], "{w:?}: the leftover is left");
            std::fs::remove_file(dir.join(&leftover)).unwrap();
        }

        // a symbolic link at the target
        let other = dir.join("elsewhere");
        std::fs::write(&other, b"theirs").unwrap();
        std::fs::remove_file(dir.join(NAME)).unwrap();
        std::os::unix::fs::symlink(&other, dir.join(NAME)).unwrap();
        write(w, dir, b"through?", false).unwrap_or_else(|e| panic!("{w:?}, link: {e}"));
        let is_link = std::fs::symlink_metadata(dir.join(NAME)).unwrap().file_type().is_symlink();
        if store_like(w) {
            assert!(!is_link, "{w:?}: the link is replaced");
            assert_eq!(std::fs::read(&other).unwrap(), b"theirs", "{w:?}: what it pointed to keeps its bytes");
            assert_eq!(std::fs::read(dir.join(NAME)).unwrap(), b"through?", "{w:?}");
        } else {
            assert!(is_link, "{w:?}: the link stays");
            assert_eq!(std::fs::read(&other).unwrap(), b"through?", "{w:?}: written through the link");
        }
        assert_eq!(listing(dir), [NAME, "elsewhere"], "{w:?}, link: no temp file left");
        std::fs::remove_file(dir.join(NAME)).unwrap();

        // a folder at the target (the log thread can't start on one: it starts on a regular file, swapped for the
        // folder before the replace)
        std::fs::create_dir(dir.join(NAME)).unwrap();
        std::fs::write(dir.join(NAME).join("inside"), b"x").unwrap();
        assert!(write(w, dir, b"no", false).is_err(), "{w:?}, folder");
        assert_eq!(std::fs::read(dir.join(NAME).join("inside")).unwrap(), b"x", "{w:?}, folder: untouched");
        let left = listing(dir);
        if matches!(w, Writer::StoreData | Writer::StoreWith) {
            assert_eq!(left, [NAME.to_string(), leftover.clone(), "elsewhere".to_string()], "{w:?}, folder: the store leaves its temp file");
        } else {
            assert_eq!(left, [NAME, "elsewhere"], "{w:?}, folder: no temp file left");
        }
    }
}
