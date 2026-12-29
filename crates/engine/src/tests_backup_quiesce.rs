//! What a backup takes from the engine's own stores: the scanned sets, written first so the copy holds what a scan holds.

use std::path::Path;

use lcc_catalog::library_files::{FACE_SCANNED, LibraryEntry, library_entry};
use serde_json::json;

use crate::tests_library_state_files::used_library;

/// The photo ids in a scanned-set file: a header (magic, version, tag), then 8 bytes each.
fn ids_in(file: &Path, header_len: usize) -> Vec<u64> {
    let bytes = std::fs::read(file).unwrap();
    let (ids, torn) = bytes[header_len..].as_chunks::<8>();
    assert!(torn.is_empty(), "no half-written id");
    ids.iter().map(|c| u64::from_le_bytes(*c)).collect()
}

/// A scan holds ids it has not written yet. A backup is of what the scan holds, not of the file as it last was.
#[test]
fn a_backup_holds_the_scanned_sets_including_what_the_scans_had_not_written_yet() {
    let (src, lib, mut s) = used_library("bk22-scanned");
    let ids: Vec<u64> = s.catalog.photos().map(|p| p.id.0).collect();
    assert!(ids.len() >= 2);
    let face_path = lib.join(FACE_SCANNED);
    s.faces.scanned.reset(Some(face_path.clone()));
    s.faces.scanned.insert(ids[0]);
    s.faces.scanned.insert(ids[1]);
    crate::focus_scan::record_for_test(&mut s, &ids[..1]);
    assert!(s.faces.scanned.has_unsaved(), "the test starts with ids the file does not hold");
    assert!(!face_path.exists());

    let root = src.join("my-backups");
    let r = s.execute("catalog.backup", &json!({"dir": root.to_string_lossy()})).unwrap();
    let made = std::path::PathBuf::from(r["backup"].as_str().unwrap());

    assert!(matches!(library_entry(FACE_SCANNED), LibraryEntry::Kept));
    assert!(matches!(library_entry("focus-scanned.bin"), LibraryEntry::Kept));
    let header = std::fs::read(&face_path).unwrap().len() - 8 * ids.len().min(2);
    let mut face = ids_in(&made.join(FACE_SCANNED), header);
    face.sort_unstable();
    let mut want = vec![ids[0], ids[1]];
    want.sort_unstable();
    assert_eq!(face, want, "the face scan's ids, written before the copy");
    assert_eq!(std::fs::read(made.join(FACE_SCANNED)).unwrap(), std::fs::read(&face_path).unwrap(), "byte for byte what the library holds");
    assert_eq!(std::fs::read(made.join("focus-scanned.bin")).unwrap(), std::fs::read(lib.join("focus-scanned.bin")).unwrap(), "and the focus scan's");
    let manifest = lcc_catalog::manifest::read(&made).unwrap().unwrap();
    assert!(manifest.files.iter().any(|f| f.name == FACE_SCANNED && f.class == "paired"));
    assert!(lcc_catalog::manifest::verify(&made, &manifest).is_empty());
    s.close_library().unwrap();
}

/// No scan has run: a library with no scanned set is backed up without one, and no empty file is made for it.
#[test]
fn a_library_no_scan_has_run_in_has_no_scanned_sets_in_its_backup() {
    let (src, lib, mut s) = used_library("bk22-none");
    assert!(!lib.join(FACE_SCANNED).exists() && !lib.join("focus-scanned.bin").exists());
    let r = s.execute("catalog.backup", &json!({"dir": src.join("b").to_string_lossy()})).unwrap();
    let made = std::path::PathBuf::from(r["backup"].as_str().unwrap());
    assert!(!made.join(FACE_SCANNED).exists() && !made.join("focus-scanned.bin").exists());
    assert!(!lib.join(FACE_SCANNED).exists(), "the backup did not make one in the library either");
    s.close_library().unwrap();
}

/// A scan appending changes the file's size, and so the backup mark: a library a scan has worked on is due a backup.
/// The same file rewritten with the same bytes at the same time does not (the mark does not read the file).
#[test]
fn a_scan_marks_the_library_as_changed_since_its_backup() {
    let (src, lib, mut s) = used_library("bk22-mark");
    let ids: Vec<u64> = s.catalog.photos().map(|p| p.id.0).collect();
    s.faces.scanned.reset(Some(lib.join(FACE_SCANNED)));
    s.faces.scanned.insert(ids[0]);
    s.faces.scanned.save().unwrap();
    s.execute("catalog.backup", &json!({"dir": src.join("b").to_string_lossy()})).unwrap();
    s.close_library().unwrap();
    s.open_library(&lib, false).unwrap();
    let mark = |s: &crate::Session| s.library.as_ref().unwrap().journal().backup_mark().unwrap();
    let before = mark(&s);
    assert_eq!(mark(&s), before, "asked twice, the same");
    // (the face scan follows the library the next time it runs: here the record is pointed at the file by hand)
    s.faces.scanned.reset(Some(lib.join(FACE_SCANNED)));
    s.faces.scanned.insert(ids[1]);
    s.faces.scanned.save().unwrap();
    assert_ne!(mark(&s), before, "a scan that finished a photo");
    s.close_library().unwrap();
}
