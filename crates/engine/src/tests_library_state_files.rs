//! What the engine writes into a library's folder: every name is either kept by the copies of the library (scheduled
//! backup, pre-upgrade copy, v3 migration copy) or left out for a stated reason, in `lcc_catalog::library`.
//!
//! The list is the catalog crate's and the writers are the engine's, so nothing but a test over both can notice a name
//! that appears in one and not the other (people.json, concepts.json and a `Profiles/` folder once did not).

use std::path::{Path, PathBuf};

use lcc_catalog::library::{LibraryEntry, library_entry};
use serde_json::json;

use crate::Session;

pub(crate) fn temp_dir(tag: &str) -> lcc_testkit::TempDir {
    lcc_testkit::TempDir::new(&format!("lc-statefiles-{tag}"))
}

pub(crate) fn write_png(path: &Path, seed: u8) {
    let (w, h) = (16usize, 12usize);
    let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i % w * 9) as u8, (i / w * 13) as u8, seed, 255]).collect();
    let img = lcc_raster::Rgba8 { width: w, height: h, data };
    let bytes = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// The names directly in `dir`, sorted.
pub(crate) fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

/// The names in the library folder `dir` that nobody classified.
fn unclassified(dir: &Path) -> Vec<String> {
    names(dir).into_iter().filter(|n| library_entry(n) == LibraryEntry::Unknown).collect()
}

/// A library on disk that has been used for what writes files beside the catalog: import, prefs, presets, watched
/// folders, a publish service, a taught object, a person's role, an imported profile, an unfinished import and the
/// view. Returns the sources folder (the library's backups are kept in it), the library folder and the session.
pub(crate) fn used_library(tag: &str) -> (lcc_testkit::TempDir, lcc_testkit::TempDir, Session) {
    let src = temp_dir(&format!("{tag}-src"));
    let lib = temp_dir(&format!("{tag}-lib"));
    let paths: Vec<String> = (0..2)
        .map(|i| {
            let p = src.join(format!("p{i}.png"));
            write_png(&p, i * 40);
            p.to_string_lossy().into_owned()
        })
        .collect();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let r = s.execute("library.import", &json!({"paths": paths})).unwrap();
    let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().filter_map(|v| v.as_u64()).collect();
    s.save_prefs().unwrap();
    s.save_folder_stamps().unwrap();
    s.execute("preset.create", &json!({"name": "Warm", "groups": ["light"]})).unwrap();
    s.persist_if_dirty();
    assert!(s.flush_presets());
    let out = src.join("published");
    s.execute("publish.createService", &json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "jpeg", "longEdge": 20}})).unwrap();
    s.with_concepts(|st| st.teach("Dress", 1, json!(null))).unwrap().unwrap();
    s.execute("people.setRole", &json!({"role": "Bride", "person": "Sam"})).unwrap();
    let cube = "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
    std::fs::write(src.join("warm.cube"), cube).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [src.join("warm.cube").to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
    s.finishing_started(crate::finishing::FinishPlan { ids, previews: "none".into() }, None);
    s.save_view();
    (src, lib, s)
}

/// The library folder after the commands that write beside the catalog has nothing nobody classified, and the
/// writers this test drives did write what the catalog crate says is kept: a command that stopped writing its file, or
/// a file renamed, is noticed here and not silently dropped from every backup.
#[test]
fn every_file_the_engine_writes_into_a_library_folder_is_classified() {
    let (_src, lib, mut s) = used_library("classified");
    let written = names(&lib);
    for kept in ["prefs.json", "presets.json", "folder-stamps.json", "people.json", "concepts.json", "publish.json", "Profiles"] {
        assert!(written.iter().any(|n| n == kept), "{kept} was not written by the commands that write it: {written:?}");
        assert_eq!(library_entry(kept), LibraryEntry::Kept, "{kept}");
    }
    for left_out in ["view.json", "import-finishing.json"] {
        assert!(written.iter().any(|n| n == left_out), "{left_out} was not written: {written:?}");
        assert!(matches!(library_entry(left_out), LibraryEntry::NotKept(_)), "{left_out}");
    }
    assert_eq!(unclassified(&lib), Vec::<String>::new(), "files the engine writes that no copy of the library knows about");
    s.close_library().unwrap();
    assert_eq!(unclassified(&lib), Vec::<String>::new(), "after the library is closed");
}

/// A backup made through the command holds every kept name the engine wrote, and none of what is left out.
#[test]
fn a_backup_holds_what_the_engine_wrote_and_is_kept_and_nothing_else() {
    let (src, lib, mut s) = used_library("backup");
    let root = src.join("my-backups");
    let r = s.execute("catalog.backup", &json!({"dir": root.to_string_lossy()})).unwrap();
    let made = PathBuf::from(r["backup"].as_str().unwrap());
    let held = names(&made);
    for name in names(&lib) {
        match library_entry(&name) {
            LibraryEntry::Kept => assert!(held.contains(&name), "{name} is kept but not in the backup: {held:?}"),
            LibraryEntry::NotKept(_) => assert!(!held.contains(&name), "{name} is left out but is in the backup"),
            LibraryEntry::Unknown => panic!("{name} is unclassified"),
        }
    }
    assert!(made.join("Profiles").read_dir().unwrap().next().is_some(), "the imported profile's file is in the backup's Profiles folder");
    assert_eq!(std::fs::read(made.join("people.json")).unwrap(), std::fs::read(lib.join("people.json")).unwrap());
    s.close_library().unwrap();
}

/// The names the engine's own modules declare for the files and folders they keep in a library, each classified. These
/// are the writers that need a model, a scan or a background job to run, which a test of commands doesn't start.
#[test]
fn the_names_the_engine_declares_for_a_library_folder_are_classified() {
    for kept in [
        crate::people_store::FILE,
        crate::concepts_store::FILE,
        lcc_publish::FILE,
        crate::app_store::PRESETS,
        crate::app_store::PROFILES_DIR,
        "face-prototypes-model.json",
        lcc_catalog::library_files::LIGHTROOM_INDEX,
        crate::genfill::DIR,
        crate::focus_scan::RECORD_FILE,
        lcc_catalog::library_files::FACE_SCANNED,
        "face-embeddings-model.bin",
        "ml-embeddings-model.bin",
        crate::subject_store::DIR,
        crate::denoise::DIR,
    ] {
        assert_eq!(library_entry(kept), LibraryEntry::Kept, "{kept}");
    }
    let left_out = [
        crate::finishing::FILE,
        crate::skip_record::FILE_NAME,
        "thumbs",
        "Smart Previews",
        "fills",
        "Originals",
        "Synced",
        "Immich",
        "Interop",
        "sync",
        "backups",
        "catalog.lock",
        "catalog.lock.owner",
    ];
    for name in left_out {
        assert!(matches!(library_entry(name), LibraryEntry::NotKept(_)), "{name}");
    }
}

/// A backup takes only the finished files of the two content-named folders, by the extension the table gives: it has to
/// be the one the folder's writer uses, or backups and restores would pass the folder by without a word.
#[test]
fn the_extensions_a_backup_takes_are_the_ones_the_caches_are_written_with() {
    use lcc_catalog::library_files::content_named_extension;
    assert_eq!(content_named_extension(crate::denoise::DIR), Some(crate::denoise::EXT));
    assert_eq!(content_named_extension(crate::subject_store::DIR), Some(crate::subject_store::EXT));
}

/// The check can fail: a file nobody classified is reported, whatever it is called.
#[test]
fn a_file_nobody_classified_is_reported() {
    let lib = temp_dir("unclassified");
    std::fs::write(lib.join("people.json"), b"{}").unwrap();
    std::fs::write(lib.join("new-feature.json"), b"{}").unwrap();
    std::fs::create_dir(lib.join("new-cache")).unwrap();
    assert_eq!(unclassified(&lib), vec!["new-cache".to_string(), "new-feature.json".to_string()]);
}

/// The generative fills are in a backup whole, every level, and leave it when the user switches them off; the library
/// says what they take, to show beside that switch.
#[test]
fn a_backup_holds_the_generative_fills_until_the_user_switches_them_off() {
    let (src, lib, mut s) = used_library("genfill-backup");
    let fills = lib.join(crate::genfill::DIR);
    std::fs::create_dir_all(fills.join("3").join("edge")).unwrap();
    std::fs::write(fills.join("3").join("ab12-0.lcpatch"), vec![5u8; 2048]).unwrap();
    std::fs::write(fills.join("3").join("ab12.json"), b"{}").unwrap();
    std::fs::write(fills.join("3").join("edge").join("cd34-0.lcpatch"), vec![6u8; 1024]).unwrap();
    let info = s.execute("catalog.info", &json!({})).unwrap();
    assert_eq!(info["settings"]["genfillBytes"], 2048 + 2 + 1024, "{info}");
    assert_eq!(info["settings"]["backupGenfill"], true, "{info}");

    let made = |s: &mut Session, root: &str| {
        let r = s.execute("catalog.backup", &json!({"dir": src.join(root).to_string_lossy()})).unwrap();
        PathBuf::from(r["backup"].as_str().unwrap())
    };
    let on = made(&mut s, "on");
    assert_eq!(std::fs::read(on.join("genfill/3/ab12-0.lcpatch")).unwrap(), vec![5u8; 2048]);
    assert_eq!(std::fs::read(on.join("genfill/3/edge/cd34-0.lcpatch")).unwrap(), vec![6u8; 1024]);

    s.execute("catalog.settings", &json!({"backupGenfill": false})).unwrap();
    let off = made(&mut s, "off");
    assert!(!off.join("genfill").exists(), "switched off");
    assert!(off.join("people.json").is_file(), "the rest is still there");
    s.close_library().unwrap();
}

/// The names the engine declares as constants for its own settings folder are classified as the app's, and none of
/// them is a library's. (Names the engine writes as literals, `ui.json` and the credential files among them, are not
/// checked here.)
#[test]
fn the_names_the_engine_declares_for_the_app_folder_are_classified() {
    use lcc_catalog::library_files::app_entry;
    for name in [crate::instance::FILE, crate::app_store::DIR_NAME].into_iter().chain(crate::genfill::GENFILL_FILES) {
        assert!(matches!(app_entry(name), LibraryEntry::NotKept(_)), "{name} is the app's");
        assert_eq!(library_entry(name), LibraryEntry::Unknown, "{name} is not a name in a library's folder");
    }
}
