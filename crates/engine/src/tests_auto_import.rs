//! Auto Import's settings: subfolders, file naming, presets and keywords for what arrives.
//!
//! Scenarios:
//! - Given a watched folder with photos in subfolders, hidden folders and a loop, when Include
//!   Subfolders is on, then the subfolder photos are listed, hidden and library folders are not,
//!   the walk ends, and off lists only the top level.
//! - Given settings, when a scan finds a new file, then the import gets the naming (copies only),
//!   presets and keywords; a preset that vanished is left out, not a failed scan.
//! - Given prefs written before these settings existed, then they load with everything off.

use std::path::Path;

use serde_json::json;

use crate::Session;
use crate::cmd::library::AutoImportScope;

/// The test's folder in Temp, removed when the test ends.
fn tmp(tag: &str) -> lcc_testkit::TempDir {
    lcc_testkit::TempDir::new(&format!("lcc-autoimport-{tag}"))
}

/// Sets a file's modification time to `secs` ago. The watched-folder rule waits for a file to be
/// left alone for `lcc_watch::QUIET` (against the real clock), so the tests that scan twice in a
/// row age the files they write.
fn backdate(path: &Path, secs: u64) {
    let f = std::fs::File::options().write(true).open(path).unwrap();
    f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(secs)).unwrap();
}

/// A small file, last modified an hour ago.
fn put(dir: &Path, name: &str) {
    let p = dir.join(name);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, b"data").unwrap();
    backdate(&p, 3600);
}

fn names(dir: &Path, listed: Vec<(String, u64)>) -> Vec<String> {
    let mut v: Vec<String> = listed.into_iter().map(|(p, _)| Path::new(&p).strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/")).collect();
    v.sort();
    v
}

#[test]
fn subfolders_are_listed_only_when_asked_and_hidden_and_library_folders_are_skipped() {
    let dir = tmp("list");
    put(&dir, "top.jpg");
    put(&dir, "notes.txt");
    put(&dir, "day1/a.jpg");
    put(&dir, "day1/readme.txt");
    put(&dir, "day1/deep/b.png");
    put(&dir, ".hidden/c.jpg");
    put(&dir, "Library/Originals/d.jpg");
    let scope = |subfolders| AutoImportScope { folder: dir.to_string_lossy().to_string(), subfolders, skip: Some(dir.join("Library")) };
    assert_eq!(names(&dir, scope(false).list().unwrap()), ["notes.txt", "top.jpg"]);
    assert_eq!(names(&dir, scope(true).list().unwrap()), ["day1/a.jpg", "day1/deep/b.png", "notes.txt", "top.jpg"]);

    // a folder link loop ends
    #[cfg(unix)]
    {
        let dir = tmp("loop");
        put(&dir, "sub/a.jpg");
        std::os::unix::fs::symlink(&*dir, dir.join("sub/back")).unwrap();
        let scope = AutoImportScope { folder: dir.to_string_lossy().to_string(), subfolders: true, skip: None };
        assert_eq!(names(&dir, scope.list().unwrap()), ["sub/a.jpg"], "link loop");
    }

    // a missing watched folder is an error, not an empty listing
    let scope = AutoImportScope { folder: dir.join("nope").to_string_lossy().to_string(), subfolders: true, skip: None };
    assert!(scope.list().is_err());

    // nesting deeper than the limit is cut off
    let dir = tmp("deep");
    let mut sub = String::new();
    for i in 0..(crate::import::AUTO_IMPORT_DEPTH + 4) {
        sub.push_str(&format!("d{i}/"));
    }
    put(&dir, &format!("{sub}far.jpg"));
    put(&dir, "d0/near.jpg");
    let scope = AutoImportScope { folder: dir.to_string_lossy().to_string(), subfolders: true, skip: None };
    assert_eq!(names(&dir, scope.list().unwrap()), ["d0/near.jpg"], "depth limit");
}

fn watching(dir: &Path) -> Session {
    let mut s = Session::with_demo();
    s.execute("library.autoImport", &json!({"folder": dir.to_string_lossy()})).unwrap();
    s
}

/// Scan twice (a file must stop growing) and return the import the second scan hands out.
fn scan(s: &mut Session) -> Option<serde_json::Value> {
    s.execute("library.autoImportScan", &json!({"start": false})).unwrap();
    s.execute("library.autoImportScan", &json!({"start": false})).unwrap().get("import").cloned()
}

#[test]
fn the_import_carries_the_naming_presets_and_keywords() {
    let dir = tmp("scan");
    put(&dir, "day1/a.jpg");
    let mut s = watching(&dir);
    let preset = s.presets.first().unwrap().id.clone();
    let r = s
        .execute(
            "library.autoImport",
            &json!({"copy": true, "subfolders": true, "rename": "{date}_{seq:3}", "preset": preset, "keywords": "Tethered, Studio, tethered"}),
        )
        .unwrap();
    assert_eq!((r["subfolders"].as_bool(), r["keywords"].clone()), (Some(true), json!(["Tethered", "Studio"])), "{r}");
    let import = scan(&mut s).expect("the nested photo is imported");
    assert_eq!(import["rename"], json!("{date}_{seq:3}"));
    assert_eq!(import["preset"], json!(preset));
    assert_eq!(import["keywords"], json!(["Tethered", "Studio"]));
    assert_eq!(import["paths"].as_array().map(Vec::len), Some(1));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn naming_applies_to_copies_only_and_nested_photos_wait_for_the_option() {
    let dir = tmp("add");
    put(&dir, "day1/a.jpg");
    let mut s = watching(&dir);
    s.execute("library.autoImport", &json!({"rename": "x_{seq:2}"})).unwrap();
    assert!(scan(&mut s).is_none(), "subfolders are off");
    s.execute("library.autoImport", &json!({"subfolders": true})).unwrap();
    let import = scan(&mut s).expect("now it is listed");
    assert!(import.get("rename").is_none(), "{import}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unknown_presets_are_refused_and_vanished_ones_do_not_fail_the_scan() {
    let dir = tmp("gone-preset");
    put(&dir, "a.jpg");
    let mut s = watching(&dir);
    assert!(s.execute("library.autoImport", &json!({"preset": "no-such-preset"})).is_err());
    assert!(s.execute("library.autoImport", &json!({"metadataPreset": "no-such"})).is_err());
    s.import_defaults.auto_options.preset = Some("deleted-meanwhile".into());
    s.import_defaults.auto_options.metadata_preset = Some("deleted-too".into());
    let import = scan(&mut s).expect("still imported");
    assert!(import.get("preset").is_none() && import.get("metadataPreset").is_none(), "{import}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn settings_written_before_these_options_load_with_everything_off() {
    let old: crate::import::ImportDefaults = serde_json::from_value(json!({"autoFolder": "/photos", "autoCopy": true})).unwrap();
    assert!(old.auto_options.is_default());
    assert_eq!(old.auto_active_folder().map(String::as_str), Some("/photos"));
    let mut on = old.clone();
    on.auto_options.subfolders = true;
    on.auto_options.keywords = vec!["k".into()];
    let back: crate::import::ImportDefaults = serde_json::from_value(serde_json::to_value(&on).unwrap()).unwrap();
    assert_eq!(back, on);
    assert!(serde_json::to_value(&old).unwrap().get("autoOptions").is_none());
}

/// Issue #1302: a file tried while it was partial (a non-photo now) is skipped while its size holds,
/// and tried again once it changes; one released by `auto_import_retry` is tried again too.
#[test]
fn a_tried_file_is_tried_again_when_its_size_changes_or_it_is_released() {
    let dir = tmp("retry");
    put(&dir, "w.jpg");
    let mut s = watching(&dir);
    let scan = |s: &mut Session| s.execute("library.autoImportScan", &json!({"start": false})).unwrap().get("import").cloned();
    assert!(scan(&mut s).is_none(), "first listing: the size is noted");
    assert!(scan(&mut s).is_some(), "size held: handed to an import");
    assert!(scan(&mut s).is_none(), "not again at the same size");
    assert!(scan(&mut s).is_none());
    std::fs::write(dir.join("w.jpg"), b"more data now").unwrap();
    backdate(&dir.join("w.jpg"), 600);
    assert!(scan(&mut s).is_none(), "grew: waits for the size to hold");
    assert!(scan(&mut s).is_some(), "and is tried again");
    let path = dir.join("w.jpg").to_string_lossy().to_string();
    s.auto_import_retry(std::slice::from_ref(&path));
    assert!(scan(&mut s).is_none());
    assert!(scan(&mut s).is_some(), "released: tried again");
}

/// A hostile listing (negative / huge sizes, non-strings, missing fields) is skipped, not a panic.
#[test]
fn hostile_listing_entries_are_skipped() {
    let dir = tmp("hostile");
    let mut s = watching(&dir);
    let listing = json!([[1, 2], ["a.jpg"], ["b.jpg", -4], ["c.jpg", u64::MAX], null, "x", [null, 3]]);
    for _ in 0..3 {
        let r = s.execute("library.autoImportScan", &json!({"listing": listing, "start": false})).unwrap();
        assert!(r.get("import").is_none_or(|i| i["paths"].as_array().is_some_and(|p| p.iter().all(|p| p == "c.jpg"))), "{r}");
    }
}

/// A copier that preallocates the final size and fills it in later: the file tried while it was
/// still empty bytes is tried again once it's rewritten at the same size (its time changed) and
/// has settled again (the watched-folder rule: two looks in a row agree).
#[test]
fn a_tried_file_rewritten_at_the_same_size_is_tried_again() {
    let dir = tmp("prealloc");
    put(&dir, "w.jpg");
    let mut s = watching(&dir);
    let scan = |s: &mut Session| s.execute("library.autoImportScan", &json!({"start": false})).unwrap().get("import").cloned();
    assert!(scan(&mut s).is_none());
    assert!(scan(&mut s).is_some(), "handed to an import");
    assert!(scan(&mut s).is_none(), "not again unchanged");
    std::fs::write(dir.join("w.jpg"), b"DATA").unwrap();
    let f = std::fs::File::options().write(true).open(dir.join("w.jpg")).unwrap();
    f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(60)).unwrap();
    drop(f);
    assert!(scan(&mut s).is_none(), "rewritten: seen, waiting for it to settle");
    assert!(scan(&mut s).is_some(), "same size, rewritten, settled: tried again");
}

/// A file written moments ago is not handed to an import by two scans made back to back (a copy that
/// stalled for a moment, scans with no gap between them): it waits until it has been left alone.
#[test]
fn a_file_written_just_now_waits_until_it_has_been_left_alone() {
    let dir = tmp("quiet");
    std::fs::write(dir.join("w.jpg"), b"just written").unwrap();
    let mut s = watching(&dir);
    let scan = |s: &mut Session| s.execute("library.autoImportScan", &json!({"start": false})).unwrap().get("import").cloned();
    for _ in 0..4 {
        assert!(scan(&mut s).is_none(), "written moments ago: not handed out");
    }
    // left alone for a while (the time moves): seen afresh, then handed out
    backdate(&dir.join("w.jpg"), 30);
    assert!(scan(&mut s).is_none());
    assert!(scan(&mut s).is_some(), "quiet and unchanged across two scans");
}

/// A file that is filled in at its final size between two scans (a copier that preallocates) is
/// still being written: its time changed, so the two scans don't agree and it waits for a third.
#[test]
fn a_file_filled_in_at_its_final_size_between_two_scans_waits() {
    let dir = tmp("filling");
    put(&dir, "w.jpg");
    let mut s = watching(&dir);
    let scan = |s: &mut Session| s.execute("library.autoImportScan", &json!({"start": false})).unwrap().get("import").cloned();
    assert!(scan(&mut s).is_none(), "first sight");
    std::fs::write(dir.join("w.jpg"), b"DATA").unwrap();
    backdate(&dir.join("w.jpg"), 600);
    assert!(scan(&mut s).is_none(), "same size, but written since the last scan");
    assert!(scan(&mut s).is_some(), "unchanged across two scans: handed out");
}

/// A file listed under a size and time that Auto Import handed out is still tried again when only
/// its time changes (the size held): the stamp and the settle rule see the same signature.
#[test]
fn the_tried_stamp_follows_size_and_time() {
    use lcc_watch::Sig;
    let t = |n: u64| Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(n));
    let stamp = |size, m| crate::cmd::library::tried_stamp(&Sig::new(size, m));
    assert_ne!(stamp(9, t(1)), stamp(9, t(2)), "same size, new time");
    assert_ne!(stamp(9, t(1)), stamp(10, t(1)), "new size");
    assert_eq!(stamp(9, t(1)), stamp(9, t(1)));
    assert_eq!(stamp(9, None), 9, "an unknown time: the size alone");
}

/// The watched folder's own listing reads at most the given number of entries and says it stopped
/// there (a folder of millions of files can't grow the listing without bound).
#[test]
fn the_top_level_listing_stops_at_its_entry_cap() {
    let dir = tmp("cap");
    for i in 0..10 {
        put(&dir, &format!("f{i}.jpg"));
    }
    let list = |max| crate::cmd::library::list_top_level_capped(&dir.to_string_lossy(), max).unwrap();
    let (files, truncated) = list(11);
    assert!(!truncated && files.len() == 10);
    assert!(!list(10).1, "exactly at the cap: nothing was left out");
    let (files, truncated) = list(9);
    assert!(truncated && files.len() == 9, "{}", files.len());
    let (files, truncated) = list(0);
    assert!(truncated && files.is_empty());
    assert!(crate::cmd::library::list_top_level_capped(&dir.join("nope").to_string_lossy(), 5).is_err());
}

/// A scan that imports itself (control, MCP) reports the files that failed, not only those imported.
#[cfg(unix)]
#[test]
fn a_scan_that_imports_reports_what_failed() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tmp("failed");
    put(&dir, "locked.jpg");
    let path = dir.join("locked.jpg");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    // (a process that can read it anyway, as root, has nothing fail)
    let readable = std::fs::read(&path).is_ok();
    let lib = tmp("failed-lib");
    let mut s = Session::new().with_fs();
    s.open_library(lib.join("lib"), false).unwrap();
    s.execute("library.autoImport", &json!({"folder": dir.to_string_lossy(), "copy": true})).unwrap();
    s.execute("library.autoImportScan", &json!({})).unwrap();
    let r = s.execute("library.autoImportScan", &json!({})).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    if !readable {
        assert_eq!(r["failed"].as_array().map(Vec::len), Some(1), "`failed` is passed on: {r}");
    }
    assert_eq!(r["imported"], json!([]), "{r}");
}
