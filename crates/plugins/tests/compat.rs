//! Compatibility: the host features a plug-in requires (`requires`), the `version` rule and
//! downgrades. A plug-in this version can't run is never installed, and one that stops loading
//! (the app was downgraded) loses nothing.

use std::path::{Path, PathBuf};

use lcc_plugins::{Error, Manager, Manifest, Permissions};
use serde_json::{Value, json};

/// A module whose manifest is `manifest`; it answers every call with `{}`.
fn module(manifest: &Value) -> Vec<u8> {
    let manifest = manifest.to_string();
    let esc = |s: &str| s.bytes().map(|b| format!("\\{b:02x}")).collect::<String>();
    let src = format!(
        r#"(module
  (memory (export "memory") 2)
  (data (i32.const 16) "{m}")
  (data (i32.const 32768) "{{}}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param i32 i32) (result i64) (i64.or (i64.shl (i64.const 2) (i64.const 32)) (i64.const 32768))))"#,
        m = esc(&manifest),
        ml = manifest.len()
    );
    wat::parse_str(&src).unwrap()
}

/// A plug-in `id` at `version` asking for the catalog (and metadata writes when `write`), with a
/// custom metadata field `job` (its data lives in the plug-in's own file).
fn plugin(id: &str, version: &str, requires: &[&str], write: bool) -> Vec<u8> {
    module(&json!({
        "id": id, "name": "Test", "version": version, "requires": requires,
        "permissions": {"catalog": true, "metadataWrite": write},
        "metadataFields": [{"key": "job", "label": "Job", "type": "text"}],
    }))
}

fn catalog_and_write() -> Permissions {
    Permissions { catalog: true, metadata_write: true, ..Default::default() }
}

/// A fresh plug-in folder.
fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lcc-plugins-compat-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn files(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> =
        walk(dir).into_iter().map(|p| p.strip_prefix(dir).unwrap().iter().map(|c| c.to_string_lossy()).collect::<Vec<_>>().join("/")).collect();
    v.sort();
    v
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() { out.extend(walk(&p)) } else { out.push(p) }
    }
    out
}

fn plugins_json(dir: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(dir.join("plugins.json")).unwrap()).unwrap()
}

#[test]
fn a_plugin_needing_features_the_host_lacks_is_not_installed() {
    let dir = folder("requires");
    let mut m = Manager::open_with_features(&dir, &["jobs"]).unwrap();
    let e =
        m.install_bytes_by_user(&plugin("t.needs", "1.0.0", &["settings", "jobs", "programs"], false), Some(catalog_and_write()), false).unwrap_err();
    assert_eq!(e, Error::Unsupported(vec!["settings".into(), "programs".into()]), "every missing feature, and only those");
    let msg = e.to_string();
    assert!(msg.contains("`settings`") && msg.contains("`programs`") && !msg.contains("`jobs`"), "{msg}");
    assert!(m.get("t.needs").is_none(), "not installed");
    assert!(files(&dir).is_empty(), "no module, grant or data written: {:?}", files(&dir));

    // no `requires`, an empty one, or only features the host has: installs as before
    m.install_bytes(&module(&json!({"id": "t.plain", "name": "P", "version": "1.0.0"})), None, false).unwrap();
    m.install_bytes(&plugin("t.empty", "1.0.0", &[], false), None, false).unwrap();
    let ok = m.install_bytes(&plugin("t.known", "1.0.0", &["jobs"], false), None, false).unwrap();
    assert_eq!(ok.info()["requires"], json!(["jobs"]));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_malformed_requires_is_a_manifest_error() {
    let many: Vec<String> = (0..65).map(|i| format!("f{i}")).collect();
    for bad in [
        json!("jobs"),
        json!([1]),
        json!([null]),
        json!(["bad name"]),
        json!([""]),
        json!(["x".repeat(65)]),
        json!(["a", "a"]),
        json!(many),
        json!({"jobs": true}),
    ] {
        let m = json!({"id": "t.bad", "name": "B", "version": "1.0.0", "requires": bad});
        assert!(matches!(Manifest::parse(m.to_string().as_bytes()), Err(Error::Manifest(_))), "{bad}");
        let mut mgr = Manager::in_memory();
        mgr.set_features(&["jobs", "a"]);
        assert!(mgr.install_bytes(&module(&m), None, false).is_err(), "{bad}");
        assert_eq!(mgr.list().count(), 0, "nothing installed for {bad}");
    }
    let max: Vec<String> = (0..64).map(|i| format!("f{i}")).collect();
    assert!(Manifest::parse(json!({"id": "t", "name": "T", "requires": max}).to_string().as_bytes()).is_ok(), "64 names are fine");
}

#[test]
fn a_plugin_that_stops_loading_keeps_its_entry_and_data() {
    let dir = folder("kept");
    let mut m = Manager::open_with_features(&dir, &["jobs"]).unwrap();
    m.install_bytes_by_user(&plugin("t.jobs", "1.0.0", &["jobs"], true), Some(catalog_and_write()), false).unwrap();
    m.set_metadata_field("t.jobs", "7", "job", &json!("J-1")).unwrap();
    m.install_bytes(&plugin("t.other", "1.0.0", &[], false), None, false).unwrap();
    m.set_enabled("t.other", false).unwrap();
    let entry = plugins_json(&dir)["plugins"]["t.jobs"].clone();
    assert_eq!(entry["enabled"], true);
    let data = std::fs::read(dir.join("data/t.jobs.json")).unwrap();
    drop(m);

    // the app was downgraded: it no longer knows `jobs`
    let mut m = Manager::open_with_features(&dir, &[]).unwrap();
    assert!(m.get("t.jobs").is_none(), "not loaded");
    let f = m.failed.iter().find(|f| f.file.ends_with("t.jobs.wasm")).expect("listed as failed");
    assert_eq!(f.missing, vec!["jobs".to_string()]);
    assert!(f.error.contains("`jobs`"), "{}", f.error);
    // every change rewrites plugins.json: the entry of the plug-in that didn't load survives
    m.set_enabled("t.other", true).unwrap();
    m.install_bytes(&plugin("t.third", "1.0.0", &[], false), None, false).unwrap();
    m.uninstall("t.third").unwrap();
    assert_eq!(plugins_json(&dir)["plugins"]["t.jobs"], entry, "enabled state and grant unchanged");
    assert_eq!(std::fs::read(dir.join("data/t.jobs.json")).unwrap(), data, "its data unchanged");
    drop(m);

    // installing an older version over it is still a downgrade
    let m = Manager::open_with_features(&dir, &[]).unwrap();
    assert_eq!(m.installed_version("t.jobs").as_deref(), Some("1.0.0"));
    assert_eq!(m.unloaded("t.jobs"), Some(("1.0.0".to_string(), catalog_and_write())));
    let mut m = m;
    let e = m.install_bytes(&plugin("t.jobs", "0.9.0", &[], true), None, false).unwrap_err();
    assert_eq!(e, Error::Downgrade { installed: "1.0.0".into(), new: "0.9.0".into() });
    assert_eq!(plugins_json(&dir)["plugins"]["t.jobs"], entry, "nothing changed");
    drop(m);

    // updated again: it loads with the same grant and data
    let mut m = Manager::open_with_features(&dir, &["jobs"]).unwrap();
    let p = m.get("t.jobs").expect("loaded again");
    assert!(p.enabled);
    assert_eq!(p.effective(), catalog_and_write());
    let fields = m.metadata_fields("7");
    assert_eq!(fields[0]["fields"][0]["value"], "J-1", "{fields:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn installing_needs_a_semver_version() {
    for bad in [None, Some(""), Some("1.0"), Some("v1.0.0"), Some("1"), Some("1.0.0.0"), Some("latest")] {
        let mut man = json!({"id": "t.ver", "name": "V"});
        if let Some(v) = bad {
            man["version"] = json!(v);
        }
        let mut m = Manager::in_memory();
        let e = m.install_bytes(&module(&man), None, false).unwrap_err();
        assert!(matches!(e, Error::Manifest(_)) && e.to_string().contains("MAJOR.MINOR.PATCH"), "{bad:?}: {e}");
        assert!(m.get("t.ver").is_none());
    }
    for good in ["0.1.0", "1.4.0", "2.0.0-beta.1", "1.0.0+build.7"] {
        let mut m = Manager::in_memory();
        assert!(m.install_bytes(&module(&json!({"id": "t.ver", "name": "V", "version": good})), None, false).is_ok(), "{good}");
    }
}

#[test]
fn a_module_already_installed_without_a_valid_version_still_loads() {
    let dir = folder("legacy");
    std::fs::write(dir.join("t.old.wasm"), module(&json!({"id": "t.old", "name": "Old", "version": "1.0"}))).unwrap();
    std::fs::write(dir.join("t.none.wasm"), module(&json!({"id": "t.none", "name": "None"}))).unwrap();
    std::fs::write(dir.join("plugins.json"), r#"{"plugins":{"t.old":{"enabled":true,"grant":{}},"t.none":{"enabled":true,"grant":{}}}}"#).unwrap();
    let mut m = Manager::open(&dir).unwrap();
    for id in ["t.old", "t.none"] {
        let p = m.get(id).unwrap_or_else(|| panic!("{id} loads: {:?}", m.failed));
        assert!(p.enabled);
        assert!(p.log.iter().any(|l| l.text.contains("without a valid version")), "{id}: {:?}", p.log);
    }
    // a new version replaces it without a downgrade check (there's nothing to compare with)
    m.install_bytes(&module(&json!({"id": "t.old", "name": "Old", "version": "0.1.0"})), None, false).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_downgrade_needs_confirming() {
    let dir = folder("downgrade");
    let mut m = Manager::open(&dir).unwrap();
    m.install_bytes_by_user(&plugin("t.dg", "1.4.0", &[], true), Some(catalog_and_write()), false).unwrap();
    let installed = std::fs::read(dir.join("t.dg.wasm")).unwrap();
    let state = std::fs::read(dir.join("plugins.json")).unwrap();

    // 1.3.0 asks for less than 1.4.0 did
    let older = plugin("t.dg", "1.3.0", &[], false);
    let e = m.install_bytes(&older, None, false).unwrap_err();
    assert_eq!(e, Error::Downgrade { installed: "1.4.0".into(), new: "1.3.0".into() });
    assert!(e.to_string().contains("1.4.0") && e.to_string().contains("1.3.0"), "{e}");
    assert_eq!(m.get("t.dg").unwrap().plugin.manifest().version, "1.4.0", "nothing changed");
    assert_eq!(std::fs::read(dir.join("t.dg.wasm")).unwrap(), installed);
    assert_eq!(std::fs::read(dir.join("plugins.json")).unwrap(), state);

    let p = m.install_bytes_by_user(&older, None, true).unwrap();
    assert_eq!(p.plugin.manifest().version, "1.3.0");
    assert_eq!(p.effective(), Permissions { catalog: true, ..Default::default() }, "grant kept, cut back to the request");
    assert!(p.log.iter().any(|l| l.text == "downgraded from 1.4.0 to 1.3.0"), "{:?}", p.log);

    // the same version again is a repair; a higher one an update
    m.install_bytes(&older, None, false).unwrap();
    m.install_bytes(&plugin("t.dg", "2.0.0", &[], false), None, false).unwrap();
    // semver precedence: a pre-release comes before its release; build metadata is ignored
    assert!(matches!(m.install_bytes(&plugin("t.dg", "2.0.0-rc.1", &[], false), None, false), Err(Error::Downgrade { .. })));
    m.install_bytes(&plugin("t.dg", "2.0.0+build.1", &[], false), None, false).unwrap();
    m.install_bytes(&plugin("t.dg", "2.0.0+build.0", &[], false), None, false).unwrap();
    m.install_bytes(&plugin("t.dg", "2.0.1-alpha", &[], false), None, false).unwrap();
    assert!(matches!(m.install_bytes(&plugin("t.dg", "1.99.99", &[], false), None, false), Err(Error::Downgrade { .. })));
    assert!(matches!(m.install_bytes(&plugin("t.dg", "2.0.0", &[], false), None, false), Err(Error::Downgrade { .. })), "2.0.0 < 2.0.1-alpha");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every place that compares plug-in versions agrees with `version_order`: the update feed offers
/// only a newer one, the marketplace calls only a newer one an update, and the install check calls
/// only an older one a downgrade. Build metadata never counts; a pre-release comes before its release.
#[test]
fn every_version_comparison_agrees_on_the_same_table() {
    use std::cmp::Ordering::{Equal, Greater, Less};
    let table = [
        ("1.3.0", "1.3.0", Equal),
        ("1.3.0+rebuild", "1.3.0", Equal),
        ("1.3.0", "1.3.0+rebuild", Equal),
        ("1.3.0+b.2", "1.3.0+b.1", Equal),
        ("1.3.0+b.1", "1.3.0+b.2", Equal),
        ("1.3.1", "1.3.0+b.9", Greater),
        ("1.3.0+b.9", "1.3.1", Less),
        ("1.3.0", "1.3.0-beta.1", Greater),
        ("1.3.0-beta.1", "1.3.0", Less),
        ("1.3.0-beta.2+x", "1.3.0-beta.2", Equal),
        ("1.3.0-beta.10", "1.3.0-beta.2", Greater),
        ("2.0.0", "1.99.99", Greater),
        ("1.2.9", "1.3.0", Less),
    ];
    for (offered, installed, order) in table {
        let (o, i) = (lcc_plugins::manifest::parse_version(offered).unwrap(), lcc_plugins::manifest::parse_version(installed).unwrap());
        assert_eq!(lcc_plugins::manifest::version_order(&o, &i), order, "{offered} vs {installed}");
        assert_eq!(lcc_plugins::marketplace::newer(offered, installed), order == Greater, "marketplace: {offered} over {installed}");
        let feed = json!({"format": 1, "e": {"id": "t.v", "version": offered, "url": "https://feed.test/v.wasm", "sha256": "0".repeat(64)}});
        let mut log = Vec::new();
        let offer = lcc_plugins::updates::read_feed(feed.to_string().as_bytes(), "t.v", installed, &mut log).unwrap();
        assert_eq!(offer.is_some(), order == Greater, "update feed: {offered} over {installed}; log {log:?}");
        let mut m = Manager::in_memory();
        m.install_bytes(&plugin("t.v", installed, &[], false), None, false).unwrap();
        let man = Manifest::parse(json!({"id": "t.v", "name": "V", "version": offered}).to_string().as_bytes()).unwrap();
        let (_, _, downgrade) = m.install_check(&man);
        assert_eq!(downgrade.is_some(), order == Less, "install check: {offered} over {installed}");
    }
}

#[test]
fn the_install_check_reports_what_would_stop_an_install() {
    let mut m = Manager::in_memory();
    m.install_bytes(&plugin("t.c", "1.4.0", &[], false), None, false).unwrap();
    let man =
        |v: &str, req: &[&str]| Manifest::parse(json!({"id": "t.c", "name": "C", "version": v, "requires": req}).to_string().as_bytes()).unwrap();
    assert_eq!(m.install_check(&man("1.5.0", &[])), (vec![], None, None));
    assert_eq!(m.install_check(&man("1.3.0", &["notYet"])), (vec!["notYet".to_string()], None, Some("1.4.0".to_string())));
    let (_, version, downgrade) = m.install_check(&man("1.3", &[]));
    assert!(version.is_some_and(|v| v.contains("MAJOR.MINOR.PATCH")) && downgrade.is_none());
}

#[test]
fn a_plugin_that_did_not_load_can_be_removed() {
    let dir = folder("remove");
    let mut m = Manager::open_with_features(&dir, &["jobs"]).unwrap();
    m.install_bytes_by_user(&plugin("t.jobs", "1.0.0", &["jobs"], true), Some(catalog_and_write()), false).unwrap();
    m.set_metadata_field("t.jobs", "7", "job", &json!("J-1")).unwrap();
    m.install_bytes(&plugin("t.other", "1.0.0", &[], false), None, false).unwrap();
    drop(m);
    // a module that can't be read at all, with an entry of its own
    std::fs::write(dir.join("t.broken.wasm"), b"\0asm garbage").unwrap();
    let mut state = plugins_json(&dir);
    state["plugins"]["t.broken"] = json!({"enabled": true, "grant": {"catalog": true}});
    std::fs::write(dir.join("plugins.json"), state.to_string()).unwrap();

    let m = Manager::open_with_features(&dir, &[]).unwrap();
    let ids: Vec<&str> = m.failed.iter().map(|f| f.id.as_str()).collect();
    assert_eq!(ids, ["t.broken", "t.jobs"], "each failed module gives its id");
    drop(m);
    // the module is found by its own path, not only as `<id>.wasm`: one copied in under another name
    std::fs::rename(dir.join("t.jobs.wasm"), dir.join("copied-in.wasm")).unwrap();
    let mut m = Manager::open_with_features(&dir, &[]).unwrap();
    m.uninstall("t.jobs").unwrap();
    m.uninstall("t.broken").unwrap();
    assert!(m.failed.is_empty(), "{:?}", m.failed);
    assert_eq!(files(&dir), ["plugins.json", "t.other.wasm"], "modules and data gone; the other plug-in untouched");
    let plugins = plugins_json(&dir)["plugins"].clone();
    assert!(plugins.get("t.jobs").is_none() && plugins.get("t.broken").is_none() && plugins.get("t.other").is_some(), "{plugins}");
    assert_eq!(m.unloaded("t.jobs"), None);
    // gone: removing again, or something never there, is an error
    assert_eq!(m.uninstall("t.jobs"), Err(Error::NotFound("t.jobs".into())));
    assert!(matches!(m.uninstall("nope"), Err(Error::NotFound(_))));
    drop(m);
    let m = Manager::open_with_features(&dir, &["jobs"]).unwrap();
    assert!(m.get("t.jobs").is_none() && m.failed.is_empty(), "removed for good");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A module that can't be deleted (a read-only folder): the plug-in stays listed and its entry saved.
#[cfg(unix)]
#[test]
fn a_failed_removal_forgets_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let dir = folder("readonly");
    let mut m = Manager::open_with_features(&dir, &["jobs"]).unwrap();
    m.install_bytes_by_user(&plugin("t.jobs", "1.0.0", &["jobs"], true), Some(catalog_and_write()), false).unwrap();
    m.set_metadata_field("t.jobs", "7", "job", &json!("J-1")).unwrap();
    drop(m);
    let entry = plugins_json(&dir)["plugins"]["t.jobs"].clone();
    // copied in under another name: `<id>.wasm` isn't there, the module is found by its own path
    std::fs::rename(dir.join("t.jobs.wasm"), dir.join("copied-in.wasm")).unwrap();
    let mut m = Manager::open_with_features(&dir, &[]).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let r = m.uninstall("t.jobs");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(r, Err(Error::Io(_))), "{r:?}");
    assert!(m.failed.iter().any(|f| f.id == "t.jobs"), "still listed");
    assert!(dir.join("copied-in.wasm").exists());
    assert!(dir.join("data/t.jobs.json").exists(), "its data kept with it");
    m.install_bytes(&plugin("t.other", "1.0.0", &[], false), None, false).unwrap();
    assert_eq!(plugins_json(&dir)["plugins"]["t.jobs"], entry, "the next save keeps its entry");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Two modules in the folder with one id: the first by file name loads, the other is listed with
/// why, and removing it by its file leaves the one that loaded.
#[test]
fn of_two_modules_with_one_id_the_first_by_file_name_loads() {
    let dir = folder("duplicate");
    std::fs::write(dir.join("a-first.wasm"), plugin("t.dup", "1.0.0", &[], false)).unwrap();
    std::fs::write(dir.join("b-second.wasm"), plugin("t.dup", "2.0.0", &[], false)).unwrap();
    let mut m = Manager::open(&dir).unwrap();
    assert_eq!(m.get("t.dup").unwrap().plugin.manifest().version, "1.0.0", "the first by file name");
    let second = dir.join("b-second.wasm").display().to_string();
    let row = m.failed.iter().find(|f| f.id == "t.dup").cloned().expect("the other is listed");
    assert_eq!(row.file, second);
    assert_eq!(row.path.as_deref(), Some(dir.join("b-second.wasm").as_path()));
    assert!(row.error.contains("another module has this id") && row.error.contains("a-first.wasm"), "{}", row.error);

    m.remove_failed_module(&second).unwrap();
    assert!(m.failed.is_empty(), "{:?}", m.failed);
    assert_eq!(files(&dir), ["a-first.wasm"], "only that file went");
    assert!(m.get("t.dup").is_some(), "the one that loaded stays");
    assert!(matches!(m.remove_failed_module(&second), Err(Error::NotFound(_))));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A module that can't load (it needs features this version lacks) doesn't hold its id: the
/// working version installed beside it, later by file name, still loads at the next start.
#[test]
fn a_module_that_cant_load_gives_way_to_a_later_one_with_its_id() {
    let dir = folder("gives-way");
    std::fs::write(dir.join("a-old.wasm"), plugin("t.way", "2.0.0", &["programs"], false)).unwrap();
    let mut m = Manager::open_with_features(&dir, &[]).unwrap();
    assert!(m.get("t.way").is_none() && m.failed.iter().any(|f| f.id == "t.way"), "it can't load here");
    m.install_bytes(&plugin("t.way", "1.0.0", &[], false), None, true).unwrap();
    drop(m);
    let m = Manager::open_with_features(&dir, &[]).unwrap();
    assert_eq!(m.get("t.way").map(|p| p.plugin.manifest().version.clone()).as_deref(), Some("1.0.0"), "the installed one loads: {:?}", m.failed);
    let row = m.failed.iter().find(|f| f.id == "t.way").expect("the other is still listed");
    assert!(row.file.ends_with("a-old.wasm") && !row.error.contains("another module has this id"), "{}", row.error);
    assert!(m.unloaded("t.way").is_none(), "it counts as installed");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A plug-in copied in under another name: removing it deletes that file, and an update replaces
/// it, so the old version never loads again at the next start.
#[test]
fn a_module_copied_in_under_another_name_goes_with_its_plugin() {
    let dir = folder("copied");
    std::fs::write(dir.join("copied-in.wasm"), plugin("t.copied", "1.0.0", &[], false)).unwrap();
    let mut m = Manager::open(&dir).unwrap();
    assert_eq!(m.get("t.copied").unwrap().path(), Some(dir.join("copied-in.wasm").as_path()));
    m.install_bytes(&plugin("t.copied", "1.1.0", &[], false), None, false).unwrap();
    assert_eq!(
        files(&dir),
        ["plugins.json", "previous/t.copied.json", "previous/t.copied.wasm", "t.copied.wasm"],
        "the old file replaced (and kept to go back to)"
    );
    drop(m);
    let m = Manager::open(&dir).unwrap();
    assert_eq!(m.get("t.copied").unwrap().plugin.manifest().version, "1.1.0");
    assert!(m.failed.is_empty(), "{:?}", m.failed);

    std::fs::rename(dir.join("t.copied.wasm"), dir.join("again.wasm")).unwrap();
    drop(m);
    let mut m = Manager::open(&dir).unwrap();
    m.uninstall("t.copied").unwrap();
    assert_eq!(files(&dir), ["plugins.json"], "its own file went too");
    let _ = std::fs::remove_dir_all(&dir);
}

/// More modules than the folder loads: the rest are listed as skipped, not dropped silently.
#[test]
fn modules_past_the_most_a_folder_loads_are_listed_as_skipped() {
    let dir = folder("skipped");
    for i in 0..258 {
        std::fs::write(dir.join(format!("m{i:03}.wasm")), b"\0asm").unwrap();
    }
    let m = Manager::open(&dir).unwrap();
    assert_eq!(m.failed.len(), 256, "the ones looked at");
    assert_eq!(m.skipped, [dir.join("m256.wasm"), dir.join("m257.wasm")]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Fields the host doesn't know (a typo, or a field from a newer host) are named by path, and the
/// install says so in the plug-in's log; fields it knows are never named, even at their defaults.
#[test]
fn unknown_manifest_fields_are_named_and_the_install_goes_ahead() {
    let manifest = json!({
        "id": "t.unknown", "name": "U", "version": "1.0.0", "descripton": "typo",
        "description": "", "author": "", "requires": [], "hooks": {}, "settings": [],
        "permissions": {"catalog": true, "netwrok": ["example.com"], "network": []},
        "commands": [{"id": "go", "label": "Go", "lable": "Go!", "menu": "",
            "dialog": [{"key": "n", "label": "N", "type": "number", "min": 0, "max": 9, "default": 0, "stepp": 1}]}],
    });
    let parsed = Manifest::parse(manifest.to_string().as_bytes()).unwrap();
    let mut unknown = parsed.unknown_fields.clone();
    unknown.sort();
    assert_eq!(unknown, ["commands[0].dialog[0].stepp", "commands[0].lable", "descripton", "permissions.netwrok"]);
    let clean = json!({"id": "t.clean", "name": "C", "version": "1.0.0", "description": "", "hooks": {}, "permissions": {}});
    assert!(Manifest::parse(clean.to_string().as_bytes()).unwrap().unknown_fields.is_empty(), "known fields at their defaults");
    // pictures are known fields, even one the host drops
    let pictures = json!({"id": "t.pics", "name": "P", "icon": "not an svg", "header": {"dark": 3}});
    assert!(Manifest::parse(pictures.to_string().as_bytes()).unwrap().unknown_fields.is_empty(), "icon and header are known");
    // many known fields at their defaults before a typo don't crowd it out
    let commands: Vec<Value> = (0..40).map(|i| json!({"id": format!("c{i}"), "label": "C", "job": false, "prepare": false})).collect();
    let crowded = json!({"id": "t.crowded", "name": "C", "version": "1.0.0", "commands": commands, "zz_typo": 1});
    assert_eq!(Manifest::parse(crowded.to_string().as_bytes()).unwrap().unknown_fields, ["zz_typo"]);

    let mut m = Manager::in_memory();
    let p = m.install_bytes(&module(&manifest), None, false).unwrap();
    assert!(
        p.log
            .iter()
            .any(|l| l.text.starts_with("unknown manifest fields: ") && l.text.contains("descripton") && l.text.contains("commands[0].lable")),
        "{:?}",
        p.log
    );
}

/// What the app keeps for a plug-in goes only with the plug-in: one that is disabled, whose file is missing or doesn't
/// load, or that needs a newer host is still installed.
#[test]
fn a_plug_in_that_cant_run_is_still_known() {
    let dir = folder("known");
    let mut m = Manager::open(&dir).unwrap();
    for id in ["t.off", "t.missing", "t.broken", "t.newer", "t.gone"] {
        m.install_bytes(&plugin(id, "1.0.0", &[], false), None, false).unwrap();
    }
    m.set_enabled("t.off", false).unwrap();
    m.uninstall("t.gone").unwrap();
    drop(m);
    std::fs::remove_file(dir.join("t.missing.wasm")).unwrap();
    std::fs::write(dir.join("t.broken.wasm"), b"not a module").unwrap();
    std::fs::write(dir.join("t.newer.wasm"), plugin("t.newer", "1.0.0", &["jobs"], false)).unwrap();
    let m = Manager::open_with_features(&dir, &[]).unwrap();
    for id in ["t.off", "t.missing", "t.broken", "t.newer"] {
        assert!(m.knows(id), "{id}: {:?}", m.failed);
    }
    for id in ["t.missing", "t.broken", "t.newer"] {
        assert!(m.get(id).is_none(), "{id} doesn't run");
    }
    assert!(!m.knows("t.gone") && !m.knows("t.never"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A dialog that doesn't say how its window behaves is noted in the plug-in's log when it is installed and when it is
/// loaded, and so is a value the host doesn't know; the plug-in works either way.
#[test]
fn a_dialog_with_no_window_behaviour_is_in_the_log() {
    let dir = folder("dialog-keeps");
    let dialog = json!([{"key": "k", "label": "K", "type": "text"}]);
    let manifest = json!({"id": "t.keeps", "name": "K", "version": "1.0.0", "commands": [
        {"id": "none", "label": "None", "dialog": dialog},
        {"id": "odd", "label": "Odd", "dialog": dialog, "dialogKeeps": "forever"},
        {"id": "good", "label": "Good", "dialog": dialog, "dialogKeeps": "fixed"},
    ]});
    let has = |p: &lcc_plugins::Installed, words: [&str; 2]| p.log.iter().any(|l| words.iter().all(|w| l.text.contains(w)));
    let mut m = Manager::open(&dir).unwrap();
    let p = m.install_bytes(&module(&manifest), None, false).unwrap();
    let noted = |p: &lcc_plugins::Installed| has(p, ["names no", ": none."]) && has(p, ["doesn't know", ": odd (\"forever\")"]);
    assert!(noted(p), "{:?}", p.log);
    drop(m);
    let m = Manager::open(&dir).unwrap();
    let p = m.get("t.keeps").unwrap();
    assert!(noted(p), "{:?}", p.log);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_import_hook_and_library_remove_features_are_known() {
    // this host has them (every name in HOST_FEATURES is known by construction; the hooks in
    // `requires` are spelled as the manifest does)
    let dir = folder("import-features");
    let mut m = Manager::open(&dir).unwrap();
    m.install_bytes(&plugin("t.imports", "1.0.0", &["beforeImport", "afterImport", "libraryRemove"], false), None, false).unwrap();
    assert!(m.get("t.imports").is_some());
    let _ = std::fs::remove_dir_all(&dir);

    // a host without them refuses each by name
    let dir = folder("import-features-missing");
    let mut m = Manager::open_with_features(&dir, &["jobs"]).unwrap();
    let e =
        m.install_bytes_by_user(&plugin("t.imports", "1.0.0", &["beforeImport", "afterImport", "libraryRemove"], false), None, false).unwrap_err();
    assert_eq!(
        e,
        Error::Unsupported(vec!["beforeImport".into(), "afterImport".into(), "libraryRemove".into()]),
        "every missing feature, and only those"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_fs_files_feature_is_known() {
    let dir = folder("fs-files");
    let mut m = Manager::open(&dir).unwrap();
    m.install_bytes(&plugin("t.files", "1.0.0", &["fsFiles"], false), None, false).unwrap();
    assert!(m.get("t.files").is_some());
    let _ = std::fs::remove_dir_all(&dir);

    let dir = folder("fs-files-missing");
    let mut m = Manager::open_with_features(&dir, &["jobs"]).unwrap();
    let e = m.install_bytes_by_user(&plugin("t.files", "1.0.0", &["fsFiles"], false), None, false).unwrap_err();
    assert_eq!(e, Error::Unsupported(vec!["fsFiles".into()]));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_folder_settings_and_secrets_features_are_known() {
    let dir = folder("settings-kinds");
    let mut m = Manager::open(&dir).unwrap();
    for feature in ["folderSettings", "secrets"] {
        m.install_bytes(&plugin(&format!("t.{feature}"), "1.0.0", &[feature], false), None, false).unwrap();
        assert!(m.get(&format!("t.{feature}")).is_some());
    }
    let _ = std::fs::remove_dir_all(&dir);

    let dir = folder("settings-kinds-missing");
    let mut m = Manager::open_with_features(&dir, &["fsFiles"]).unwrap();
    let e = m.install_bytes_by_user(&plugin("t.kinds", "1.0.0", &["folderSettings", "secrets"], false), None, false).unwrap_err();
    assert_eq!(e, Error::Unsupported(vec!["folderSettings".into(), "secrets".into()]));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_publish_batch_feature_is_known() {
    let dir = folder("publish-batch");
    let mut m = Manager::open(&dir).unwrap();
    m.install_bytes(&plugin("t.batch", "1.0.0", &["publishBatch"], false), None, false).unwrap();
    assert!(m.get("t.batch").is_some());
    let _ = std::fs::remove_dir_all(&dir);

    let dir = folder("publish-batch-missing");
    let mut m = Manager::open_with_features(&dir, &["publishServices"]).unwrap();
    let e = m.install_bytes_by_user(&plugin("t.batch", "1.0.0", &["publishBatch"], false), None, false).unwrap_err();
    assert_eq!(e, Error::Unsupported(vec!["publishBatch".into()]));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A grant written by an older version (no `secrets`) reads as before; the new group round-trips.
#[test]
fn the_secrets_group_round_trips() {
    let old: Permissions = serde_json::from_value(json!({"catalog": true, "network": [], "fs": []})).unwrap();
    assert!(!old.secrets);
    let new = Permissions { secrets: true, ..Default::default() };
    let v = serde_json::to_value(&new).unwrap();
    assert_eq!(v["secrets"], true);
    assert_eq!(serde_json::from_value::<Permissions>(v).unwrap(), new);
    assert_eq!(lcc_plugins::Group::parse("secrets"), Some(lcc_plugins::Group::Secrets));
}

#[test]
fn the_import_files_and_library_import_features_are_known() {
    let dir = folder("import-files");
    let mut m = Manager::open(&dir).unwrap();
    m.install_bytes(&plugin("t.importfiles", "1.0.0", &["importFiles", "libraryImport"], false), None, false).unwrap();
    assert!(m.get("t.importfiles").is_some());
    let _ = std::fs::remove_dir_all(&dir);

    let dir = folder("import-files-missing");
    let mut m = Manager::open_with_features(&dir, &["beforeImport", "afterImport"]).unwrap();
    let e = m.install_bytes_by_user(&plugin("t.importfiles", "1.0.0", &["importFiles", "libraryImport"], false), None, false).unwrap_err();
    assert_eq!(e, Error::Unsupported(vec!["importFiles".into(), "libraryImport".into()]));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A grant written by an older version (no `libraryImport`) reads as before; the new group
/// round-trips.
#[test]
fn the_library_import_group_round_trips() {
    let old: Permissions = serde_json::from_value(json!({"catalog": true, "network": [], "fs": []})).unwrap();
    assert!(!old.library_import);
    let new = Permissions { library_import: true, ..Default::default() };
    let v = serde_json::to_value(&new).unwrap();
    assert_eq!(v["libraryImport"], true);
    assert_eq!(serde_json::from_value::<Permissions>(v).unwrap(), new);
    assert_eq!(lcc_plugins::Group::parse("libraryImport"), Some(lcc_plugins::Group::LibraryImport));
}

#[test]
fn the_job_spawn_program_run_and_convert_features_are_known() {
    let dir = folder("spawn-run-convert");
    let mut m = Manager::open(&dir).unwrap();
    m.install_bytes(&plugin("t.spawn", "1.0.0", &["jobSpawn", "programRun", "convert"], false), None, false).unwrap();
    assert!(m.get("t.spawn").is_some());
    let _ = std::fs::remove_dir_all(&dir);

    let dir = folder("spawn-run-convert-missing");
    let mut m = Manager::open_with_features(&dir, &["jobs", "programs"]).unwrap();
    let e = m.install_bytes_by_user(&plugin("t.spawn", "1.0.0", &["jobSpawn", "programRun", "convert"], false), None, false).unwrap_err();
    assert_eq!(e, Error::Unsupported(vec!["jobSpawn".into(), "programRun".into(), "convert".into()]));
    let _ = std::fs::remove_dir_all(&dir);
}

/// `httpFiles` is known; a version without it refuses a plug-in that requires it. A grant written
/// before trusted certificates existed reads as before, and one with them round-trips (the field is
/// left out when empty, so older versions read new grants too).
#[test]
fn the_http_files_feature_is_known_and_certificate_grants_round_trip() {
    let dir = folder("http-files");
    let mut m = Manager::open(&dir).unwrap();
    m.install_bytes(&plugin("t.http", "1.0.0", &["httpFiles"], false), None, false).unwrap();
    assert!(m.get("t.http").is_some());
    let _ = std::fs::remove_dir_all(&dir);
    let dir = folder("http-files-missing");
    let mut m = Manager::open_with_features(&dir, &["jobs"]).unwrap();
    let e = m.install_bytes_by_user(&plugin("t.http", "1.0.0", &["httpFiles"], false), None, false).unwrap_err();
    assert_eq!(e, Error::Unsupported(vec!["httpFiles".into()]));
    let _ = std::fs::remove_dir_all(&dir);

    let old: Permissions = serde_json::from_value(json!({"catalog": true, "network": ["nas.local"], "fs": []})).unwrap();
    assert!(old.certificates.is_empty());
    assert!(serde_json::to_value(&old).unwrap().get("certificates").is_none());
    let fp = "AB:".repeat(31) + "AB";
    let new = Permissions { network: vec!["nas.local".into()], certificates: vec![format!("nas.local {fp}")], ..Default::default() };
    let v = serde_json::to_value(&new).unwrap();
    assert_eq!(v["certificates"][0], format!("nas.local {fp}"));
    assert_eq!(serde_json::from_value::<Permissions>(v).unwrap(), new);
    assert_eq!(lcc_plugins::Group::parse("certificate"), Some(lcc_plugins::Group::Certificate));
}

/// `sftp` is known; a version without it refuses a plug-in that requires it. A grant written before
/// SFTP existed reads as before, and one with SFTP hosts and trusted host keys round-trips (both
/// left out when empty, so older versions read new grants too).
#[test]
fn the_sftp_feature_is_known_and_host_key_grants_round_trip() {
    let dir = folder("sftp");
    let mut m = Manager::open(&dir).unwrap();
    m.install_bytes(&plugin("t.sftp", "1.0.0", &["sftp"], false), None, false).unwrap();
    assert!(m.get("t.sftp").is_some());
    let _ = std::fs::remove_dir_all(&dir);
    let dir = folder("sftp-missing");
    let mut m = Manager::open_with_features(&dir, &["jobs"]).unwrap();
    let e = m.install_bytes_by_user(&plugin("t.sftp", "1.0.0", &["sftp"], false), None, false).unwrap_err();
    assert_eq!(e, Error::Unsupported(vec!["sftp".into()]));
    let _ = std::fs::remove_dir_all(&dir);

    let old: Permissions = serde_json::from_value(json!({"catalog": true, "network": ["nas.local"], "fs": []})).unwrap();
    assert!(old.sftp.is_empty() && old.host_keys.is_empty());
    let v = serde_json::to_value(&old).unwrap();
    assert!(v.get("sftp").is_none() && v.get("hostKeys").is_none());
    let fp = format!("SHA256:{}", "Ab+/".repeat(10) + "xyz");
    let new = Permissions { sftp: vec!["nas.local".into()], host_keys: vec![format!("nas.local:22 {fp}")], ..Default::default() };
    let v = serde_json::to_value(&new).unwrap();
    assert_eq!(v["sftp"][0], "nas.local");
    assert_eq!(v["hostKeys"][0], format!("nas.local:22 {fp}"));
    assert_eq!(serde_json::from_value::<Permissions>(v).unwrap(), new);
    assert_eq!(lcc_plugins::Group::parse("sftp"), Some(lcc_plugins::Group::Sftp));
    assert_eq!(lcc_plugins::Group::parse("hostKey"), Some(lcc_plugins::Group::HostKey));
}

/// `print` is known; a version without it refuses a plug-in that requires it. A grant written
/// before printing existed reads as before, and one with `print` round-trips (left out when false,
/// so older versions read new grants too).
#[test]
fn the_print_feature_is_known_and_print_grants_round_trip() {
    let dir = folder("print");
    let mut m = Manager::open(&dir).unwrap();
    m.install_bytes(&plugin("t.print", "1.0.0", &["print"], false), None, false).unwrap();
    assert!(m.get("t.print").is_some());
    let _ = std::fs::remove_dir_all(&dir);
    let dir = folder("print-missing");
    let mut m = Manager::open_with_features(&dir, &["jobs"]).unwrap();
    let e = m.install_bytes_by_user(&plugin("t.print", "1.0.0", &["print"], false), None, false).unwrap_err();
    assert_eq!(e, Error::Unsupported(vec!["print".into()]));
    let _ = std::fs::remove_dir_all(&dir);

    let old: Permissions = serde_json::from_value(json!({"catalog": true, "network": [], "fs": []})).unwrap();
    assert!(!old.print);
    assert!(serde_json::to_value(&old).unwrap().get("print").is_none());
    let new = Permissions { print: true, certificates: vec![format!("192.168.1.20 {}", "AB:".repeat(31) + "AB")], ..Default::default() };
    let v = serde_json::to_value(&new).unwrap();
    assert_eq!(v["print"], true);
    assert_eq!(serde_json::from_value::<Permissions>(v).unwrap(), new);
    assert_eq!(lcc_plugins::Group::parse("print"), Some(lcc_plugins::Group::Print));
}

/// A program grant written by an older version (no `hooks`) reads as before and doesn't cover an
/// entry that asks for `hooks`; one with it round-trips.
#[test]
fn a_program_grant_without_hooks_does_not_cover_an_entry_with_them() {
    let old: Permissions = serde_json::from_value(json!({"programs": [{"id": "conv", "name": "Converter", "linuxExe": "conv"}]})).unwrap();
    assert!(!old.programs[0].hooks);
    let asks: Permissions =
        serde_json::from_value(json!({"programs": [{"id": "conv", "name": "Converter", "linuxExe": "conv", "hooks": true}]})).unwrap();
    assert!(old.intersect(&asks).programs.is_empty(), "the standing grant is the user's to give");
    assert_eq!(asks.intersect(&asks).programs.len(), 1);
    assert_eq!(asks.intersect(&old).programs.len(), 1, "a grant with hooks covers an entry without them");
    let v = serde_json::to_value(&asks).unwrap();
    assert_eq!(v["programs"][0]["hooks"], true);
    assert!(serde_json::to_value(&old).unwrap()["programs"][0].get("hooks").is_none(), "written only when set");
}

/// `watch` and `timers` are known; a version without them refuses a plug-in that requires them,
/// and the hooks need their feature in `requires`. A `plugins.json` entry written before
/// background work existed reads as before.
#[test]
fn the_watch_and_timers_features_are_known() {
    let dir = folder("watch-timers");
    let mut m = Manager::open(&dir).unwrap();
    m.install_bytes(&plugin("t.bg", "1.0.0", &["watch", "timers"], false), None, false).unwrap();
    assert!(m.get("t.bg").is_some());
    assert!(m.get("t.bg").unwrap().background().is_empty());
    assert!(plugins_json(&dir)["plugins"]["t.bg"].get("background").is_none(), "nothing written while there is none");
    let _ = std::fs::remove_dir_all(&dir);

    let dir = folder("watch-timers-missing");
    let mut m = Manager::open_with_features(&dir, &["jobs"]).unwrap();
    let e = m.install_bytes_by_user(&plugin("t.bg", "1.0.0", &["watch", "timers"], false), None, false).unwrap_err();
    assert_eq!(e, Error::Unsupported(vec!["watch".into(), "timers".into()]));
    let _ = std::fs::remove_dir_all(&dir);

    for (hooks, needs) in [(json!({"watch": true}), "watch"), (json!({"timer": true}), "timers")] {
        let bytes = module(&json!({"id": "t.hooks", "name": "Test", "version": "1.0.0", "hooks": hooks}));
        let e = Manager::in_memory().install_bytes(&bytes, None, false).unwrap_err().to_string();
        assert!(e.contains(needs), "{e}");
    }
}
