//! The baseline of what a backup holds once the library has its caches.
//!
//! `tests_library_state_files` covers the files the commands write beside the catalog (presets, people, publish, ...).
//! This test fills the **caches** and makes a backup through `catalog.backup`, and records three things in the lists
//! below:
//!
//! 1. `POPULATED`: the caches this test really leaves in the library folder. Semantic search, face embeddings, previews
//!    and smart previews are filled by their commands with the synthetic models and pictures the repo has; the two
//!    "scanned" records are filled by the store call the background pumps make (a detector model is not available here).
//! 2. `NOT_POPULATED`: the caches nothing in a test can fill, each with the reason, so a gap in coverage is a line in the
//!    source and in the skip log, not a silent absence.
//! 3. what a backup holds: the catalog, the kept names, and the caches in `HELD` (those that take hours to make
//!    again), and none of the others. The two scanned sets, which a backup took none of until BK-2.2, are kept too:
//!    `tests_backup_quiesce` is their test. The denoised pictures and Subject selections are kept as well; nothing
//!    here can make one, so `lcc_catalog`'s restore tests cover their folders.
//!
//! It is a baseline, not a statement of what should be: when a cache starts being backed up, its line changes here, and
//! that change is the point of the commit that makes it. Every name the table leaves out (`not_kept`) must be in exactly one of
//! `POPULATED`, `NOT_POPULATED` and `NOT_CACHES`, so a store added to the registry has to be placed here too.

use std::path::PathBuf;

use lcc_catalog::library_files::{LibraryEntry, library_entry, name_matches, not_kept};
use serde_json::json;

use crate::Session;
use crate::tests_face_recognize::{region, set_regions, two_photos};
use crate::tests_library_state_files::{names, used_library};

/// Caches this test leaves in the library folder. A name, a folder, or a glob (`*` stands for the model id).
const POPULATED: [&str; 3] = ["background-skipped.json", "Smart Previews", "thumbs"];

/// Caches this test leaves in the library folder that a backup holds.
const HELD: [&str; 2] = ["ml-embeddings-*.bin", "face-embeddings-*.bin"];

/// Caches nothing in a test fills, and why.
const NOT_POPULATED: [(&str, &str); 4] = [
    (
        "fills",
        "a solved spot fill goes to a process-wide folder setting (`FILL_DISK` in `lcc_pipeline::spots`), so a test that fills it races every other test in the binary",
    ),
    ("sync", "the replica file is written by a device-sync session between two devices"),
    ("Interop", "archives written by importing from another program's catalog"),
    ("Immich", "files downloaded from an Immich server"),
];

/// Names the table leaves out that are not caches or are filled by what `used_library` already does.
const NOT_CACHES: [&str; 20] = [
    "backup.json",
    "restore.journal",
    ".restore-*.staged",
    "before-restore *",
    "restore-abandoned-*",
    "view.json",
    "import-finishing.json",
    "Originals",
    "Synced",
    "Backups",
    "backups",
    "catalog.lock",
    "catalog.lock.owner",
    "*.tmp",
    "*.new",
    "*.rewrite",
    "*.migrating",
    "*.partial",
    "*.corrupt-*",
    "catalog.log.damaged-*",
];

fn hits(pattern: &str, names: &[String]) -> Vec<String> {
    names.iter().filter(|n| name_matches(pattern, n)).cloned().collect()
}

/// A library with the kept files of `used_library` plus the caches this test can fill, closed so every store has saved.
fn library_with_caches(tag: &str) -> (lcc_testkit::TempDir, lcc_testkit::TempDir, Session) {
    let (src, lib, mut s) = used_library(tag);
    let models = src.join("models");
    // semantic search: the synthetic CLIP directory, installed and indexed through the commands
    s.ml_models_dir = Some(models.join("ml"));
    let clip = src.join("clip-src");
    crate::ml::write_synthetic_clip_dir(&clip, "test-clip").unwrap();
    s.execute("ml.models.install", &json!({"path": clip.to_string_lossy(), "acknowledged": true})).unwrap();
    s.execute("ml.index", &json!({"wait": true})).unwrap();
    // faces: the tiny embedder, with regions drawn by the test (embedding a region needs no detector model)
    s.face_models_dir = Some(models.join("faces"));
    let model = src.join("tiny64.onnx");
    std::fs::write(&model, lcc_faces::synthetic::tiny_embedder_model(64)).unwrap();
    let r = s.execute("faces.models.install", &json!({"path": model.to_string_lossy(), "acknowledged": true, "enable": true})).unwrap();
    let id = r["installed"]["id"].as_str().unwrap().to_string();
    s.execute("faces.models.select", &json!({"id": id})).unwrap();
    let (a, b) = two_photos(&s);
    set_regions(&mut s, a, vec![region(0.1, Some("Ann")), region(0.5, None)]);
    set_regions(&mut s, b, vec![region(0.3, None)]);
    s.execute("faces.index", &json!({"budgetMs": 60_000})).unwrap();
    // the records the background pumps write: the same store calls, since no detector model runs here
    for id in [a, b] {
        s.faces.scanned.insert(id.0);
        let photo = s.catalog.photo(id).unwrap().clone();
        s.skips.remember(crate::skip_record::Work::Faces, &photo, false);
    }
    s.faces.scanned.save().unwrap();
    // previews and smart previews through their commands
    let ids: Vec<u64> = s.catalog.photos().map(|p| p.id.0).collect();
    s.execute("library.buildPreviews", &json!({"ids": ids, "size": "standard", "edge": 256, "wait": true})).unwrap();
    s.execute("library.smartPreviews", &json!({})).unwrap();
    s.close_library().unwrap();
    (src, lib, s)
}

#[test]
fn every_registered_cache_is_filled_or_explained_here() {
    let all: Vec<&str> = POPULATED.iter().copied().chain(NOT_POPULATED.iter().map(|(n, _)| *n)).chain(NOT_CACHES).collect();
    for (name, _) in not_kept() {
        assert_eq!(all.iter().filter(|a| **a == name).count(), 1, "{name} must be in exactly one of POPULATED, NOT_POPULATED, NOT_CACHES");
    }
    for name in &all {
        assert!(not_kept().any(|(n, _)| n == *name), "{name} is listed here but the table does not leave it out");
    }
    for (name, why) in NOT_POPULATED {
        lcc_testkit::skip!(Feature, "backup baseline: {name} is not filled by this test: {why}");
    }
}

#[test]
fn a_backup_of_a_library_with_caches_holds_the_ones_slow_to_make_again() {
    let (src, lib, mut s) = library_with_caches("baseline");
    let in_lib = names(&lib);

    // the caches this test fills are really on disk, and the registry leaves each out of copies
    for pattern in POPULATED {
        let found = hits(pattern, &in_lib);
        assert!(!found.is_empty(), "{pattern} was not written by what writes it: {in_lib:?}");
        for name in found {
            assert!(matches!(library_entry(&name), LibraryEntry::NotKept(_)), "{name} is a cache and must be listed as left out");
        }
    }

    for pattern in HELD {
        assert!(!hits(pattern, &in_lib).is_empty(), "{pattern} was not written by what writes it: {in_lib:?}");
    }

    // the backup holds the catalog, the kept names and the held caches, none of the others, and nothing the library lacks
    let root = src.join("my-backups");
    let r = s.execute("catalog.backup", &json!({"dir": root.to_string_lossy()})).unwrap();
    let made = PathBuf::from(r["backup"].as_str().unwrap());
    assert!(r.get("cachesLeftOut").is_some_and(serde_json::Value::is_null), "a backup that holds every cache says null: {r}");
    let held = names(&made);
    for name in &in_lib {
        match library_entry(name) {
            LibraryEntry::Kept => assert!(held.contains(name), "{name} is kept but not in the backup: {held:?}"),
            LibraryEntry::NotKept(_) => assert!(!held.contains(name), "{name} is left out but is in the backup: {held:?}"),
            LibraryEntry::Unknown => panic!("{name} is unclassified"),
        }
    }
    for pattern in POPULATED {
        assert!(hits(pattern, &held).is_empty(), "{pattern} is in the backup: {held:?}");
    }
    for pattern in HELD {
        assert_eq!(hits(pattern, &held), hits(pattern, &in_lib), "{pattern} is in the backup as the library has it");
    }
    // (the backup makes two files of its own: the manifest, which lives in the backup, and the lineage, which it mints in
    // the library when it has none and copies)
    let in_lib_now = names(&lib);
    for name in &held {
        assert!(name == "backup.json" || in_lib_now.contains(name), "{name} is in the backup but not in the library: {in_lib_now:?}");
    }
    assert!(held.iter().any(|n| n == "backup.json") && held.iter().any(|n| n == "lineage.json"), "{held:?}");
    assert!(!in_lib_now.iter().any(|n| n == "backup.json"), "the manifest is not written into the library");
    s.close_library().unwrap();
}
