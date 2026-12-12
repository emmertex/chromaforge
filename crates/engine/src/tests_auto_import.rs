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

fn names(dir: &Path, listed: crate::cmd::library::AutoImportListing) -> Vec<String> {
    let mut v: Vec<String> =
        listed.files.into_iter().map(|(p, _)| Path::new(&p).strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/")).collect();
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

// ---- watched folders: one hidden rule, one listing parameter, retries that end, failures that are said ----

/// Marks `path` hidden the way the platform's own tools do (Finder's flag on macOS, the hidden
/// attribute on Windows). `false`: this platform has no such attribute (only dot names hide there).
fn hide_with_attribute(path: &Path) -> bool {
    let run = |program: &str, args: &[&str]| std::process::Command::new(program).args(args).arg(path).status().is_ok_and(|s| s.success());
    if cfg!(target_os = "macos") {
        assert!(run("/usr/bin/chflags", &["hidden"]), "chflags hidden");
        true
    } else if cfg!(windows) {
        assert!(run("attrib", &["+h"]), "attrib +h");
        true
    } else {
        false
    }
}

/// Tethered capture and Auto Import list one folder alike: a dot name, a file carrying the operating
/// system's hidden attribute (a regular file: the platform rule that reads it only for folders and
/// links left it in tether's listing), a folder, and a link are decided by the same rule. Both
/// listers run over the same folder.
#[test]
fn tethered_capture_and_auto_import_list_a_folder_alike() {
    let dir = tmp("parity");
    for n in ["a.cr3", "b.cr3", ".dot.cr3", "attr.cr3"] {
        put(&dir, n);
    }
    std::fs::create_dir(dir.join("folder.cr3")).unwrap();
    let attribute_hides = hide_with_attribute(&dir.join("attr.cr3"));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.join("a.cr3"), dir.join("link.cr3")).unwrap();
        // a link carrying the attribute itself, to a file that doesn't: the link's own counts
        std::os::unix::fs::symlink(dir.join("b.cr3"), dir.join("hidden-link.cr3")).unwrap();
        if cfg!(target_os = "macos") {
            assert!(
                std::process::Command::new("/usr/bin/chflags").args(["-h", "hidden"]).arg(dir.join("hidden-link.cr3")).status().unwrap().success()
            );
        }
    }
    let base = |p: &str| Path::new(p).file_name().unwrap().to_string_lossy().to_string();
    let mut auto: Vec<String> =
        crate::cmd::library::list_top_level_capped(&dir.to_string_lossy(), 100).unwrap().0.into_iter().map(|(p, _)| base(&p)).collect();
    let mut tether: Vec<String> =
        crate::cmd::tether::list_session_folder(&dir.to_string_lossy()).unwrap().into_iter().map(|(p, _)| base(&p)).collect();
    auto.sort();
    tether.sort();
    assert_eq!(tether, auto, "the same files");
    assert!(auto.contains(&"a.cr3".to_string()) && auto.contains(&"b.cr3".to_string()), "{auto:?}");
    assert!(!auto.contains(&".dot.cr3".to_string()) && !auto.contains(&"folder.cr3".to_string()), "{auto:?}");
    assert_eq!(auto.contains(&"attr.cr3".to_string()), !attribute_hides, "a regular file with the hidden attribute: {auto:?}");
    #[cfg(unix)]
    {
        assert!(auto.contains(&"link.cr3".to_string()), "a link to a file is listed by its target");
        assert_eq!(auto.contains(&"hidden-link.cr3".to_string()), !cfg!(target_os = "macos"), "{auto:?}");
    }
}

/// `listing` is one shape for both scan commands: `[path, size, modified?]`, hidden names left out,
/// whatever isn't of that shape skipped, and what isn't a list is no listing.
#[test]
fn the_listing_parameter_is_read_one_way() {
    let l = json!([["/w/a.jpg", 5, 7], ["/w/b.jpg", 6], ["/w/.c.jpg", 1, 1], ["/w/d.jpg"], ["/w/e.jpg", -1], [null, 1], 7, ["/w/f.jpg", 9, null]]);
    let got = crate::walk::parse_listing(Some(&l)).unwrap();
    let sig = |size, modified| lcc_watch::Sig { size, modified };
    assert_eq!(got, vec![("/w/a.jpg".into(), sig(5, Some(7))), ("/w/b.jpg".into(), sig(6, None)), ("/w/f.jpg".into(), sig(9, None))]);
    assert_eq!(crate::walk::parse_listing(Some(&json!({"a": 1}))), None);
    assert_eq!(crate::walk::parse_listing(None), None);
    assert_eq!(crate::walk::parse_listing(Some(&json!([]))), Some(vec![]));
    // a lister's result goes through the command's parameter and comes back as it was
    let files = vec![("/w/a.jpg".to_string(), sig(5, Some(7))), ("/w/b.jpg".to_string(), sig(6, None))];
    assert_eq!(crate::walk::parse_listing(Some(&crate::walk::listing_value(&files))), Some(files));
}

/// The scan settles files by the time the lister read with the size (no second look at the disk on the
/// calling thread): a listing that says a file was just written keeps it waiting, whatever the disk
/// says, and one that says it is old hands it out after two scans.
#[test]
fn the_scan_settles_by_the_time_the_listing_carries() {
    let dir = tmp("listed-time");
    put(&dir, "w.jpg");
    let mut s = watching(&dir);
    let path = dir.join("w.jpg").to_string_lossy().to_string();
    let now = std::time::SystemTime::now();
    let nanos = |t: std::time::SystemTime| u64::try_from(t.duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()).unwrap();
    let scan = |s: &mut Session, modified: u64| {
        s.execute("library.autoImportScan", &json!({"listing": [[path, 4, modified]], "start": false})).unwrap().get("import").cloned()
    };
    for _ in 0..4 {
        assert!(scan(&mut s, nanos(now)).is_none(), "just written, as the listing says (the file on disk is old)");
    }
    let old = nanos(now - std::time::Duration::from_secs(60));
    assert!(scan(&mut s, old).is_none(), "first sight at this time");
    assert!(scan(&mut s, old).is_some(), "left alone: handed out");
}

/// A listing that stopped at a limit says so in the reply (the cap used to be only a log line), and a
/// caller's own listing can say it did.
#[test]
fn a_scan_says_when_its_listing_stopped_at_a_limit() {
    let dir = tmp("limited");
    let mut s = watching(&dir);
    let r = s.execute("library.autoImportScan", &json!({"start": false})).unwrap();
    assert_eq!(r["scanLimited"], json!(false), "{r}");
    let r = s.execute("library.autoImportScan", &json!({"listing": [], "scanLimited": true, "start": false})).unwrap();
    assert_eq!(r["scanLimited"], json!(true), "{r}");
    assert!(s.auto_import_limited);
    let r = s.execute("library.autoImportScan", &json!({"listing": [["/w/a.jpg", 1, 1]], "scanLimited": true, "start": false})).unwrap();
    assert_eq!(r["scanLimited"], json!(true), "{r}");
    let r = s.execute("library.autoImportScan", &json!({"listing": [], "start": false})).unwrap();
    assert_eq!(r["scanLimited"], json!(false), "{r}");
    assert!(!s.auto_import_limited);
    // the listing reports a limit of the subfolder walk too
    let listing = AutoImportScope { folder: dir.to_string_lossy().to_string(), subfolders: true, skip: None }.list().unwrap();
    assert!(!listing.truncated);
    let (_, truncated) = crate::cmd::library::list_top_level_capped(&dir.to_string_lossy(), 0).unwrap();
    assert!(!truncated, "an empty folder has nothing left out at any cap");
    let listing = crate::cmd::library::AutoImportListing { files: vec![], truncated: true };
    assert_eq!(listing.params(false)["scanLimited"], json!(true));
    assert_eq!(listing.params(false)["start"], json!(false));
}

/// Files an import leaves undone for a reason outside the file are offered again; a copy left
/// unfinished (it may have landed), a file's own failure and anything unknown are not.
#[test]
fn only_files_left_undone_for_outside_reasons_are_retried() {
    let report = json!({
        "still_copying": ["/w/copying.jpg"],
        "failed": [["/w/bad.jpg", "unreadable"], ["/w/gone.jpg", "drive"], ["/w/mid.jpg", "copy"], ["/w/reader.jpg", "stopped"], ["/w/new.jpg", "?"]],
        "interrupted": [
            {"path": "/w/gone.jpg", "why": "volumeNotResponding", "volume": "/Volumes/x"},
            {"path": "/w/mid.jpg", "why": "outcomeUnknown", "folder": "/lib/2026"},
            {"path": "/w/reader.jpg", "why": "schedulerStopped"},
            {"path": "/w/new.jpg", "why": "a reason a later build adds"},
            {"why": "volumeNotResponding"},
        ],
    });
    assert_eq!(crate::cmd::library::retryable_files(&report), ["/w/copying.jpg", "/w/gone.jpg", "/w/reader.jpg"]);
    assert!(crate::cmd::library::retryable_files(&json!({})).is_empty());
    assert!(crate::cmd::library::retryable_files(&json!({"still_copying": "x", "interrupted": 3})).is_empty(), "hostile shapes");
}

/// Auto Import releases a file its import left undone, but not for ever: the first retry is at once,
/// the failure at `MAX_ATTEMPTS` is the last (just below, at and above it); a file that changed
/// starts over; cancelling or a busy app is no failure and never counts.
#[test]
fn auto_import_gives_up_on_a_file_that_keeps_failing() {
    let dir = tmp("giveup");
    put(&dir, "w.jpg");
    let mut s = watching(&dir);
    let path = dir.join("w.jpg").to_string_lossy().to_string();
    let paths = std::slice::from_ref(&path);
    let old =
        u64::try_from((std::time::SystemTime::now() - std::time::Duration::from_secs(60)).duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos())
            .unwrap();
    let stamp = |size| crate::cmd::library::tried_stamp(&lcc_watch::Sig { size, modified: Some(old) });
    // (each failure follows a hand-out, which marks the file tried)
    for n in 1..lcc_watch::MAX_ATTEMPTS {
        s.auto_import_tried.insert(path.clone(), stamp(4));
        assert!(s.auto_import_retry(paths).is_empty(), "failure {n} is retried");
        assert!(!s.auto_import_tried.contains_key(&path), "and released");
    }
    assert_eq!(s.auto_import_retries.attempts(&path), lcc_watch::MAX_ATTEMPTS - 1, "just below the bound");
    for _ in 0..50 {
        s.auto_import_release(paths);
    }
    assert_eq!(s.auto_import_retries.attempts(&path), lcc_watch::MAX_ATTEMPTS - 1, "releasing is no failure");
    s.auto_import_tried.insert(path.clone(), stamp(4));
    assert_eq!(s.auto_import_retry(paths), vec![path.clone()], "at the bound: given up");
    assert!(s.auto_import_tried.contains_key(&path), "it stays tried: not offered again");
    assert_eq!(s.auto_import_retry(paths), vec![path.clone()], "and above it: still given up");
    let scan = |s: &mut Session, size: u64| {
        s.execute("library.autoImportScan", &json!({"listing": [[path, size, old]], "start": false})).unwrap().get("import").cloned()
    };
    for _ in 0..4 {
        assert!(scan(&mut s, 4).is_none(), "given up and unchanged: left alone");
    }
    // it changed (a new size): the tries start over
    assert!(scan(&mut s, 5).is_none(), "seen afresh");
    assert_eq!(s.auto_import_retries.attempts(&path), 0, "a changed file starts over");
    assert!(scan(&mut s, 5).is_some(), "and is offered again");
}

/// A file waiting for its next try (the second failure waits) is not offered by the scans in between.
#[test]
fn a_released_file_waits_for_its_backoff() {
    let dir = tmp("backoff");
    put(&dir, "w.jpg");
    let mut s = watching(&dir);
    let path = dir.join("w.jpg").to_string_lossy().to_string();
    let scan = |s: &mut Session| s.execute("library.autoImportScan", &json!({"start": false})).unwrap().get("import").cloned();
    assert!(scan(&mut s).is_none() && scan(&mut s).is_some(), "handed out");
    s.auto_import_retry(std::slice::from_ref(&path));
    assert!(scan(&mut s).is_none() && scan(&mut s).is_some(), "the first retry is at once");
    s.auto_import_retry(std::slice::from_ref(&path));
    for _ in 0..6 {
        assert!(scan(&mut s).is_none(), "the second failure waits");
    }
}

// ---- tethered capture says what its imports did not do ----

fn png(path: &Path, seed: u8) {
    let (w, h) = (40usize, 30usize);
    let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i % w * 5) as u8, (i / w * 7) as u8, seed, 255]).collect();
    let img = lcc_raster::Rgba8 { width: w, height: h, data };
    let bytes = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(path, bytes).unwrap();
    backdate(path, 60);
}

/// A library on disk and a studio session on a folder next to it.
fn studio(tag: &str) -> (lcc_testkit::TempDir, Session, std::path::PathBuf) {
    let root = tmp(tag);
    let mut s = Session::new().with_fs();
    s.open_library(root.join("lib"), false).unwrap();
    let watch = root.join("camera");
    std::fs::create_dir_all(&watch).unwrap();
    s.execute("tether.start", &json!({"folder": watch.to_string_lossy(), "session": "Shoot"})).unwrap();
    (root, s, watch)
}

fn tether_scan(s: &mut Session) -> serde_json::Value {
    s.execute("tether.scan", &json!({})).unwrap()
}

/// A shot that fails inside an import that succeeds for the other shots is said (named, with why) and
/// passed on as `failed`, once: it is not offered again for ever, and the good shot arrives.
#[test]
fn a_shot_that_fails_inside_a_successful_import_is_reported_once() {
    let (_root, mut s, watch) = studio("tether-failed");
    png(&watch.join("good.png"), 1);
    std::fs::write(watch.join("bad.png"), b"this is not an image").unwrap();
    backdate(&watch.join("bad.png"), 60);
    assert_eq!(tether_scan(&mut s)["imported"], json!([]), "first sight");
    let r = tether_scan(&mut s);
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
    let e = r["error"].as_str().expect("the failed shot is said");
    assert!(e.contains("bad.png") && !e.contains("good.png"), "{e}");
    assert_eq!(r["failed"].as_array().map(Vec::len), Some(1), "passed on as `failed`: {r}");
    assert!(r.get("retrying").is_none() && r.get("gaveUp").is_none(), "its own failure is not retried: {r}");
    for _ in 0..6 {
        let r = tether_scan(&mut s);
        assert!(r["error"].is_null() && r["imported"] == json!([]), "said once, not offered again: {r}");
    }
    assert_eq!(s.catalog.len(), 1);
    assert_eq!(s.execute("tether.status", &json!({})).unwrap()["shots"], 1);
}

/// A shot that is a duplicate is passed on as such (not an error); the report's other parts too.
#[test]
fn a_duplicate_shot_is_passed_on_not_an_error() {
    let (_root, mut s, watch) = studio("tether-dup");
    png(&watch.join("a.png"), 1);
    std::fs::copy(watch.join("a.png"), watch.join("b.png")).unwrap();
    backdate(&watch.join("b.png"), 60);
    tether_scan(&mut s);
    let r = tether_scan(&mut s);
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
    assert_eq!(r["duplicates"].as_array().map(Vec::len), Some(1), "{r}");
    assert!(r["error"].is_null(), "{r}");
}

/// An import that fails as a whole (a preset deleted meanwhile) is said on its first try, retried at
/// once, and then waits longer between tries: a burst of scans does not repeat the error every cycle,
/// and the shot arrives once the import can run.
#[test]
fn a_persistent_whole_batch_failure_is_not_said_every_cycle() {
    let (_root, mut s, watch) = studio("tether-whole");
    let preset = s.presets.first().cloned().expect("a built-in preset");
    s.execute("tether.settings", &json!({"preset": preset.id})).unwrap();
    png(&watch.join("IMG_1.png"), 2);
    s.presets.retain(|p| p.id != preset.id);
    tether_scan(&mut s);
    let r = tether_scan(&mut s);
    let e = r["error"].as_str().expect("said on the first failure");
    assert!(e.contains("preset") && e.contains("tried again"), "{e}");
    assert_eq!(r["retrying"], json!(1), "{r}");
    // the second try (at once) fails too and waits: the scans after it are quiet
    let mut said = 0;
    for _ in 0..12 {
        let r = tether_scan(&mut s);
        said += usize::from(r["error"].is_string());
        assert_eq!(r["imported"], json!([]));
    }
    assert_eq!(said, 0, "the error repeated every cycle: said {said} more times in 12 scans");
    assert_eq!(s.catalog.len(), 0);
}

/// An import that fails after some of its shots went in (here: the shot was already in the library)
/// counts those shots as in (newest, shots, selection), and says why it failed with nothing left to
/// try again; the first retry does not repeat the shots the library has.
#[test]
fn shots_the_library_already_has_count_when_the_import_fails_as_a_whole() {
    let (_root, mut s, watch) = studio("tether-known");
    let preset = s.presets.first().cloned().expect("a built-in preset");
    s.execute("tether.settings", &json!({"preset": preset.id})).unwrap();
    png(&watch.join("IMG_1.png"), 2);
    let path = watch.join("IMG_1.png").to_string_lossy().to_string();
    let id = s.execute("library.import", &json!({"paths": [path], "mode": "add"})).unwrap()["imported"][0].as_u64().unwrap();
    s.presets.retain(|p| p.id != preset.id);
    tether_scan(&mut s);
    let r = tether_scan(&mut s);
    assert_eq!(r["imported"], json!([id]), "{r}");
    assert_eq!((r["newest"].as_u64(), r["shots"].as_u64()), (Some(id), Some(1)), "{r}");
    assert!(r["error"].as_str().is_some_and(|e| e.contains("preset") && !e.contains("tried again")), "nothing left to retry: {r}");
    assert!(r.get("retrying").is_none(), "{r}");
    for _ in 0..4 {
        assert_eq!(tether_scan(&mut s)["imported"], json!([]), "not offered again");
    }
    assert_eq!(s.catalog.len(), 1);
}

/// The caller's own listing is read as Auto Import's is: hidden names are left out, and a time the
/// listing carries decides when a shot has been left alone.
#[test]
fn tether_scan_reads_a_callers_listing_like_auto_import() {
    let (_root, mut s, watch) = studio("tether-listing");
    png(&watch.join("a.png"), 1);
    png(&watch.join(".b.png"), 2);
    let a = watch.join("a.png").to_string_lossy().to_string();
    let b = watch.join(".b.png").to_string_lossy().to_string();
    let size = |p: &str| std::fs::metadata(p).unwrap().len();
    let listing = json!([[a, size(&a)], [b, size(&b)]]);
    s.execute("tether.scan", &json!({"listing": listing})).unwrap();
    let r = s.execute("tether.scan", &json!({"listing": listing})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "the dot name is left out: {r}");
    assert_eq!(s.catalog.len(), 1);
}
