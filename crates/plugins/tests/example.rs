//! The SDK example plug-in (`sdk/examples/catalog-tools`), built to wasm32 by this test, installed
//! in a [`Manager`] and driven through every hook with a fake catalog.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use lcc_plugins::publish::{PluginPublisher, PublishItem, PublishProvider};
use lcc_plugins::{HostApi, Manager, Permissions};
use serde_json::{Value, json};

struct FakeCatalog {
    calls: Vec<String>,
}

impl HostApi for FakeCatalog {
    fn catalog(&mut self, method: &str, _: &Value) -> Result<Value, String> {
        self.calls.push(method.into());
        Ok(json!({"photos": 42}))
    }
}

fn wasm32_installed() -> bool {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    Command::new(rustc)
        .args(["--print", "target-libdir", "--target", "wasm32-unknown-unknown"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .is_some_and(|o| Path::new(String::from_utf8_lossy(&o.stdout).trim()).exists())
}

/// Builds the catalog-tools example; `None` (test skipped) without the wasm32 target.
fn build_example() -> Option<Vec<u8>> {
    build_sdk_example("catalog-tools")
}

/// Builds `sdk/examples/<name>` to wasm32; `None` (test skipped) without the wasm32 target.
fn build_sdk_example(name: &str) -> Option<Vec<u8>> {
    if !wasm32_installed() {
        lcc_testkit::skip!(System, "the wasm32-unknown-unknown target is not installed (rustup target add wasm32-unknown-unknown)");
        return None;
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sdk/examples").join(name);
    let target = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("plugin-example-{name}"));
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let status = Command::new(cargo)
        .current_dir(&root)
        .args(["build", "--release", "--target", "wasm32-unknown-unknown"])
        .env("CARGO_TARGET_DIR", &target)
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .status()
        .unwrap();
    assert!(status.success(), "building the example plug-in failed");
    Some(std::fs::read(target.join("wasm32-unknown-unknown/release").join(format!("{}.wasm", name.replace('-', "_")))).unwrap())
}

fn temp(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("plugins-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn example_plugin_end_to_end() {
    let Some(wasm) = build_example() else { return };
    let dir = temp("example");
    let mut m = Manager::open(&dir).unwrap();
    let info = m.install_bytes_by_user(&wasm, Some(Permissions { catalog: true, ..Default::default() }), false).unwrap().info();
    assert_eq!(info["id"], "org.example.catalog-tools");
    assert_eq!(info["granted"]["catalog"], true);
    // `export_plugin!(package: …)`: what the manifest JSON leaves out comes from the crate's Cargo.toml
    let cargo = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sdk/examples/catalog-tools/Cargo.toml")).unwrap();
    let version = cargo.lines().find_map(|l| l.strip_prefix("version = \"")?.strip_suffix('"')).unwrap();
    assert_eq!(info["version"], version, "the version is the crate's");
    assert_eq!(info["about"]["license"], "MIT", "so is the licence");
    assert_eq!(info["description"], "Example plug-in for the SDK", "the manifest's own description stays");
    let id = "org.example.catalog-tools";
    let mut host = FakeCatalog { calls: vec![] };

    // menu command with its dialog defaults
    let r = m.run_command(id, "count", &json!({}), &[], &mut host).unwrap();
    assert_eq!(r["message"], "Photos: 42");
    assert_eq!(host.calls, vec!["catalog.stats"]);
    let r = m.run_command(id, "count", &json!({"label": "All"}), &[], &mut host).unwrap();
    assert_eq!(r["message"], "All: 42");
    assert!(m.get(id).unwrap().log.iter().any(|l| l.text.contains("counted photos for All")), "{:?}", m.get(id).unwrap().log);

    // own namespace
    let r = m.run_command(id, "mark", &json!({}), &["p1".into(), "p2".into()], &mut host).unwrap();
    assert_eq!(r["marked"], 2);

    // metadata provider
    let s = m.suggest_metadata(&[json!({"id": "p1", "fileName": "/x/Beach_sunset.jpg"})], &mut host);
    assert_eq!(s[0]["ok"]["suggestions"][0]["keywords"], json!(["beach", "sunset"]));

    // export hook
    let r = m.post_export(&[json!({"path": dir.join("out.jpg").display().to_string(), "photo": "p1"})], &mut host);
    assert_eq!(r[0]["ok"]["files"], 1, "{r:?}");

    // publish service through the trait boundary
    let mut publisher = PluginPublisher::new(&mut m, id).unwrap();
    assert_eq!(publisher.label(), "Example Folder");
    let item = PublishItem { path: "/tmp/a.jpg".into(), photo: "p1".into(), ..Default::default() };
    let r = publisher.upload(&mut host, &item).unwrap();
    assert_eq!(r.remote_id, "p1");

    // namespace data persisted (per library; none open here: the unnamed one); grants and enabled state survive a restart
    let data: Value = serde_json::from_slice(&std::fs::read(dir.join("data").join(format!("{id}.json"))).unwrap()).unwrap();
    assert_eq!(data["libraries"][""]["p1"]["marked"], true);
    assert_eq!(data["libraries"][""]["p1"]["lastExport"], dir.join("out.jpg").display().to_string());

    // revoking the catalog permission takes effect on the next call
    m.set_grant(id, Permissions::default()).unwrap();
    let e = m.run_command(id, "count", &json!({}), &[], &mut host).unwrap_err();
    assert!(e.to_string().contains("needs `catalog`, not granted"), "{e}");
    drop(m);
    let mut m = Manager::open(&dir).unwrap();
    assert!(m.get(id).unwrap().enabled);
    assert!(m.get(id).unwrap().effective().is_empty());
    m.set_enabled(id, false).unwrap();
    assert!(m.run_command(id, "mark", &json!({}), &[], &mut host).is_err());
    m.uninstall(id).unwrap();
    assert!(!dir.join(format!("{id}.wasm")).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A catalog of photos with numeric-string ids that records metadata writes.
struct FakeLibrary {
    writes: Vec<Value>,
}

impl HostApi for FakeLibrary {
    fn catalog(&mut self, method: &str, p: &Value) -> Result<Value, String> {
        match method {
            "photo.inspect" => {
                let id = p["id"].as_str().ok_or("id")?;
                Ok(json!({"id": id, "file_name": format!("IMG_{id}.JPG"), "captured": "2026-09-20T05:40:00", "meta": {"camera": "X2"}}))
            }
            other => Err(format!("unexpected {other}")),
        }
    }
    fn set_metadata(&mut self, p: &Value) -> Result<Value, String> {
        self.writes.push(p.clone());
        Ok(Value::Null)
    }
}

#[test]
fn batch_metadata_example_end_to_end() {
    let Some(wasm) = build_sdk_example("batch-metadata") else { return };
    let dir = temp("batch-metadata");
    let mut m = Manager::open(&dir).unwrap();
    let id = "org.example.batch-metadata";
    // installed with read access only: the write is refused by the host
    m.install_bytes_by_user(&wasm, Some(Permissions { catalog: true, ..Default::default() }), false).unwrap();
    let mut host = FakeLibrary { writes: vec![] };
    let sel: Vec<String> = vec!["7".into(), "8".into(), "9".into()];
    let e = m.run_command(id, "template", &json!({}), &sel, &mut host).unwrap_err();
    assert!(e.to_string().contains("metadataWrite"), "{e}");
    assert!(host.writes.is_empty());
    m.set_grant_by_user(id, Permissions { catalog: true, metadata_write: true, ..Default::default() }).unwrap();

    // titles from the dialog's default template; captions from a numbered one
    let r = m.run_command(id, "template", &json!({}), &sel, &mut host).unwrap();
    assert_eq!(r["changed"], 3, "{r}");
    assert_eq!(host.writes[0], json!({"ids": ["7"], "title": "IMG_7 · 2026-09-20"}));
    host.writes.clear();
    let r = m.run_command(id, "template", &json!({"field": "caption", "template": "{camera} #{n}", "start": 10}), &sel, &mut host).unwrap();
    assert_eq!(r["changed"], 3);
    let captions: Vec<&Value> = host.writes.iter().map(|w| &w["caption"]).collect();
    assert_eq!(captions, [&json!("X2 #10"), &json!("X2 #11"), &json!("X2 #12")]);
    // the host checks dialog values against the manifest before the plug-in sees them
    assert!(m.run_command(id, "template", &json!({"field": "rating"}), &sel, &mut host).is_err());

    // keywords: one write for the whole selection, trimmed and de-duplicated
    host.writes.clear();
    m.run_command(id, "keywords", &json!({"keywords": "beach, Sunset, beach"}), &sel, &mut host).unwrap();
    assert_eq!(host.writes, vec![json!({"ids": ["7", "8", "9"], "addKeywords": ["beach", "Sunset"]})]);
    assert!(m.run_command(id, "keywords", &json!({"keywords": " , "}), &sel, &mut host).is_err());
    assert!(m.run_command(id, "keywords", &json!({"keywords": "x"}), &[], &mut host).is_err(), "nothing selected");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn export_tools_example_hook_and_destination() {
    let Some(wasm) = build_sdk_example("export-tools") else { return };
    let dir = temp("export-tools");
    let mut m = Manager::open(&dir).unwrap();
    let id = "org.example.export-tools";
    m.install_bytes(&wasm, None, false).unwrap();
    let file = dir.join("out.jpg");
    std::fs::write(&file, b"123456789").unwrap();
    let files = [json!({"path": file.display().to_string(), "photo": "5"})];
    let mut host = lcc_plugins::NoHost;

    // post-process hook: reads the lent (binary) file, records its checksum
    let r = m.post_export(&files, &mut host);
    assert_eq!(r[0]["ok"]["checksums"][0]["crc32"], "cbf43926", "{r:?}");
    let r = m.export_to(id, "webdav", &json!({"dryRun": true}), &[], &mut host).unwrap();
    assert_eq!(r["uploaded"], json!([]), "no files, nothing sent");

    // the destination: dry run lists the uploads; dialog values are checked first
    assert_eq!(m.export_destinations().len(), 1);
    let r = m.export_to(id, "webdav", &json!({"url": "https://dav.example.com/p/", "dryRun": true}), &files, &mut host).unwrap();
    assert_eq!(r["uploaded"][0]["url"], "https://dav.example.com/p/out.jpg", "{r}");
    assert!(m.export_to(id, "webdav", &json!({"dryRun": "yes"}), &files, &mut host).is_err());
    assert!(m.export_to(id, "nope", &json!({}), &files, &mut host).is_err());
    assert!(m.export_to(id, "webdav", &json!({"url": "ftp://x"}), &files, &mut host).is_err());
    // without the network grant, a real upload is refused by the host
    let e = m.export_to(id, "webdav", &json!({"url": "https://dav.example.com/p"}), &files, &mut host).unwrap_err();
    assert!(e.to_string().contains("network"), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The publish-folder example (`publishBatch`, with `folderSettings` and `fsFiles`): with no
/// gallery folder chosen, `publish.begin` fails the run before anything is sent; with one, the
/// context names the folder for every call of the run (granting nothing: a folder no longer chosen
/// is refused), uploads leave notes, and `publish.end` writes the index once and answers its
/// address, after a cancel too.
#[test]
fn publish_folder_example_publishes_and_removes() {
    use lcc_plugins::publish::{RunCounts, RunResult};
    let Some(wasm) = build_sdk_example("publish-folder") else { return };
    let dir = temp("publish-folder");
    let root = temp("publish-folder-gallery");
    let other = temp("publish-folder-other");
    let mut m = Manager::open(&dir).unwrap();
    let id = "org.example.publish-folder";
    m.install_bytes_by_user(&wasm, None, false).unwrap();
    let src = dir.join("render.jpg");
    std::fs::write(&src, [0u8, 1, 2, 255]).unwrap();
    let mut host = CopyHost;
    let index = || -> Value { serde_json::from_str(&std::fs::read_to_string(root.join("index.json")).unwrap_or_default()).unwrap_or(Value::Null) };
    let photo = format!("g{}", std::process::id());
    let item = PublishItem { path: src.display().to_string(), photo: photo.clone(), title: "T".into(), ..Default::default() };

    // no folder chosen: the run fails at its start and says what to do
    {
        let mut p = PluginPublisher::new(&mut m, id).unwrap();
        assert_eq!(p.label(), "Local Gallery");
        assert!(p.has_batch(), "the example is told about whole runs");
        let e = p.begin(&mut host, &RunCounts { new: 1, update: 0, remove: 0 }).unwrap_err().to_string();
        assert!(e.contains("Choose the gallery folder"), "{e}");
    }
    m.set_chosen_by_user(id, "gallery", Some(&root.display().to_string())).unwrap();
    let mut p = PluginPublisher::new(&mut m, id).unwrap();

    // a run: begin gives the context, uploads leave notes, end writes the index once
    let ctx = p.begin(&mut host, &RunCounts { new: 1, update: 0, remove: 0 }).unwrap().unwrap();
    assert_eq!((ctx["folder"].as_str(), ctx["sending"].as_u64()), (Some(root.display().to_string().as_str()), Some(1)), "{ctx}");
    let r = p.upload(&mut host, &item).unwrap();
    let published = root.join(&r.remote_id);
    assert_eq!(std::fs::read(&published).unwrap(), [0u8, 1, 2, 255], "binary copy");
    assert!(index()[&r.remote_id].is_null(), "the index waits for the run's end");
    let done = [RunResult { photo: photo.clone(), remote_id: Some(r.remote_id.clone()), ..Default::default() }];
    let url = p.end(&mut host, &done, false).unwrap().unwrap_or_default();
    assert!(url.starts_with("file:///") && url.ends_with("/index.json") && !url.contains('\\'), "{url}");
    assert_eq!(index()[&r.remote_id]["title"], "T");
    assert!(!root.join(format!(".pending-{}.json", r.remote_id)).exists(), "the run's notes are folded in");
    drop(p);

    // a run keeps the folder its begin named. The context grants nothing: when the user picks
    // another folder mid-run, the rest of the run fails instead of splitting the collection
    let mut p = PluginPublisher::new(&mut m, id).unwrap();
    let ctx = p.begin(&mut host, &RunCounts { new: 0, update: 0, remove: 1 }).unwrap();
    drop(p);
    m.set_chosen_by_user(id, "gallery", Some(&other.display().to_string())).unwrap();
    let mut p = PluginPublisher::new(&mut m, id).unwrap().with_context(ctx.clone());
    let e = p.delete(&mut host, &r.remote_id).unwrap_err().to_string();
    assert!(e.contains("not inside a folder"), "{e}");
    assert!(published.exists() && std::fs::read_dir(&other).unwrap().next().is_none(), "nothing removed, nothing written elsewhere");
    drop(p);
    // a cancelled run that removed the photo still ends, and the index follows
    m.set_chosen_by_user(id, "gallery", Some(&root.display().to_string())).unwrap();
    let mut p = PluginPublisher::new(&mut m, id).unwrap().with_context(ctx);
    p.delete(&mut host, &r.remote_id).unwrap();
    assert!(!published.exists(), "removed from the run's folder");
    let removed = [RunResult { photo, removed: true, ..Default::default() }];
    p.end(&mut host, &removed, true).unwrap();
    assert!(index()[&r.remote_id].is_null(), "a removed photo leaves the index");
    // a hostile remote id can't reach outside the folder
    assert!(p.delete(&mut host, "..").is_err());
    for d in [&dir, &root, &other] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// The app's side of `fs.copy` for the publish-folder example: a plain copy.
struct CopyHost;

impl HostApi for CopyHost {
    fn copy_file(&mut self, req: &lcc_plugins::CopyRequest, _: &mut dyn FnMut(u64) -> bool) -> Result<u64, String> {
        std::fs::copy(&req.from, &req.to).map_err(|e| e.to_string())
    }
}

#[test]
fn custom_fields_example_shows_and_edits_fields() {
    let Some(wasm) = build_sdk_example("custom-fields") else { return };
    let dir = temp("custom-fields");
    let mut m = Manager::open(&dir).unwrap();
    let id = "org.example.custom-fields";
    m.install_bytes(&wasm, None, false).unwrap();
    let mut host = lcc_plugins::NoHost;
    let f = m.metadata_fields("3");
    assert_eq!(f[0]["fields"].as_array().map(Vec::len), Some(4), "{f:?}");
    assert!(f[0]["fields"].as_array().unwrap().iter().all(|x| x["value"].is_null()));

    m.run_command(id, "set", &json!({"client": "ACME", "job": "J-1", "usage": "Commercial"}), &["3".into()], &mut host).unwrap();
    let value = |f: &[Value], k: &str| f[0]["fields"].as_array().unwrap().iter().find(|x| x["key"] == k).unwrap()["value"].clone();
    let f = m.metadata_fields("3");
    assert_eq!(value(&f, "client"), "ACME");
    assert_eq!(value(&f, "usage"), "Commercial");

    // the user edits a field; read-only and invalid values are refused
    m.set_metadata_field(id, "3", "job", &json!("J-2")).unwrap();
    assert!(m.set_metadata_field(id, "3", "delivered", &json!(true)).is_err());
    assert!(m.set_metadata_field(id, "3", "usage", &json!("Stolen")).is_err());
    assert!(m.set_metadata_field(id, "3", "nope", &json!("x")).is_err());
    assert_eq!(value(&m.metadata_fields("3"), "job"), "J-2");

    // the export hook fills the read-only field; the provider suggests the client keyword
    m.post_export(&[json!({"path": dir.join("a.jpg").display().to_string(), "photo": "3"})], &mut host);
    assert_eq!(value(&m.metadata_fields("3"), "delivered"), true);
    let s = m.suggest_metadata(&[json!({"id": "3"})], &mut host);
    assert_eq!(s[0]["ok"]["suggestions"][0]["keywords"], json!(["ACME"]), "{s:?}");
    m.set_metadata_field(id, "3", "client", &Value::Null).unwrap();
    assert!(value(&m.metadata_fields("3"), "client").is_null());

    // photo 3 of another library has none of these values (data is kept per library)
    m.set_library("other-library");
    assert!(value(&m.metadata_fields("3"), "job").is_null());
    m.run_command(id, "set", &json!({"client": "B", "job": "B-1", "usage": "Commercial"}), &["3".into()], &mut host).unwrap();
    assert_eq!(value(&m.metadata_fields("3"), "job"), "B-1");
    m.set_library("");
    assert_eq!(value(&m.metadata_fields("3"), "job"), "J-2");

    // survives a restart; disabled plug-ins show no fields
    drop(m);
    let mut m = Manager::open(&dir).unwrap();
    assert_eq!(value(&m.metadata_fields("3"), "job"), "J-2");
    m.set_enabled(id, false).unwrap();
    assert!(m.metadata_fields("3").is_empty());
    assert!(m.set_metadata_field(id, "3", "job", &json!("x")).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// What the stand-in converter does (`$1` is the job list of `<photo>\t<original>` lines): writes
/// `<original>-converted.tif` next to each original, and one `<photo>\t<made>` line per photo into
/// `result.txt` next to the list.
#[cfg(unix)]
const STAND_IN: &str = r#"d=$(dirname "$1"); t=$(printf '\t'); while IFS="$t" read -r p o; do m="${o%.*}-converted.tif"; : > "$m"; printf '%s\t%s\n' "$p" "$m"; done < "$1" > "$d/result.txt""#;

/// The app's side of `program.start`, with `/bin/sh` running [`STAND_IN`] as the installed program.
/// Its catalog: each photo's original is `<originals>/<id>.raw`; `library.add` calls are recorded.
#[cfg(unix)]
struct StandIn {
    installed: bool,
    runs: Vec<(lcc_plugins::StartRequest, std::process::Child)>,
    originals: std::path::PathBuf,
    added: Vec<Value>,
}

#[cfg(unix)]
impl HostApi for StandIn {
    fn catalog(&mut self, method: &str, p: &Value) -> Result<Value, String> {
        match (method, p["id"].as_str()) {
            ("photo.inspect", Some(id)) => Ok(json!({"id": id, "source": {"type": "file", "path": self.originals.join(format!("{id}.raw"))}})),
            _ => Err(format!("{method}: no catalog here")),
        }
    }

    fn library_add(&mut self, p: &Value) -> Result<Value, String> {
        self.added.push(p.clone());
        Ok(json!({"photo": format!("new{}", self.added.len()), "added": true, "reloaded": false}))
    }

    fn find_program(&mut self, decl: &lcc_plugins::ProgramDecl) -> Vec<lcc_plugins::Found> {
        if !self.installed {
            return vec![];
        }
        let bundle_id = if cfg!(target_os = "macos") { decl.mac_bundle_ids.first().cloned() } else { None };
        vec![lcc_plugins::Found { bundle_id, path: "/bin/sh".into(), version: Some("1.0".into()) }]
    }

    fn start_program(&mut self, run: lcc_plugins::StartRequest) -> Result<(), String> {
        match Command::new(&run.found.path).arg("-c").arg(STAND_IN).arg("stand-in").args(&run.args).spawn() {
            Ok(child) => {
                self.runs.push((run, child));
                Ok(())
            }
            Err(e) => Err(e.to_string()),
        }
    }
}

#[cfg(unix)]
#[test]
fn program_tools_example_starts_its_program_and_reads_what_it_made() {
    let Some(wasm) = build_sdk_example("program-tools") else { return };
    let dir = temp("program-tools");
    let mut m = Manager::open(&dir).unwrap();
    let id = "org.example.program-tools";
    let requested = m.install_bytes_by_user(&wasm, None, false).unwrap().info()["requested"].clone();
    assert_eq!(requested["programs"][0]["id"], "converter", "the manifest's programs are asked for");
    let originals = dir.join("originals");
    std::fs::create_dir_all(&originals).unwrap();
    let mut host = StandIn { installed: false, runs: vec![], originals: originals.clone(), added: vec![] };
    let photos = ["p1".to_string(), "p2".to_string()];
    let album = json!({"kind": "album", "id": "7", "name": "Trip"});

    // not granted yet: the example says so, and nothing starts
    let r = m.run_command(id, "send", &json!({}), &photos, &mut host).unwrap();
    assert!(r["message"].as_str().unwrap().contains("Allow"), "{r}");
    assert!(requested["catalog"] == true && requested["libraryAdd"] == true, "it asks to add its results: {requested}");
    let grant: Permissions = serde_json::from_value(json!({"catalog": true, "libraryAdd": true, "programs": requested["programs"]})).unwrap();
    m.set_grant_by_user(id, grant).unwrap();
    let r = m.run_command(id, "send", &json!({}), &photos, &mut host).unwrap();
    assert!(r["message"].as_str().unwrap().contains("not installed"), "{r}");
    assert!(host.runs.is_empty(), "nothing starts while the program isn't installed");

    // granted and installed, started from an album: the job list and the album are in the run's
    // folder before the program starts
    host.installed = true;
    let r = m.run_command_from(id, "send", &json!({}), &photos, &album, &mut host).unwrap();
    assert_eq!(r["message"], "Sent 2 photo(s) to Example Converter.");
    let (run, mut child) = host.runs.pop().unwrap();
    assert_eq!(r["run"], run.run());
    let job = run.dir.path().join("job.txt");
    assert_eq!(run.args, vec![job.display().to_string()], "{{tmpDir}} became the run's folder");
    let raw = |p: &str| originals.join(format!("{p}.raw")).display().to_string();
    assert_eq!(std::fs::read_to_string(&job).unwrap(), format!("p1\t{}\np2\t{}\n", raw("p1"), raw("p2")));
    assert_eq!(std::fs::read_to_string(run.dir.path().join("album.txt")).unwrap(), "7");

    // one run at a time per program
    assert!(m.run_command(id, "send", &json!({}), &photos, &mut host).is_err(), "a second start while the run is active fails");
    assert!(host.runs.is_empty());

    // the program exits: program.end adds what it made, stacked on each photo and in the album
    assert!(child.wait().unwrap().success());
    let mut call = m.program_end_call(id, run.run(), "converter", lcc_plugins::EndStatus::Exited, Some(0), run.dir.path()).unwrap();
    let outcome = call.run(&mut host);
    let ended = m.end(call, Some(outcome)).unwrap();
    assert_eq!(ended["converted"], json!(["p1", "p2"]));
    assert_eq!(ended["photos"], json!(["new1", "new2"]), "the new photos are reported");
    let made = |p: &str| originals.join(format!("{p}-converted.tif")).display().to_string();
    assert_eq!(
        host.added,
        vec![
            json!({"path": made("p1"), "from": "p1", "stack": true, "album": "7"}),
            json!({"path": made("p2"), "from": "p2", "stack": true, "album": "7"}),
        ],
        "each result is added from its photo's folder, stacked on the photo and in the album the command came from"
    );
    host.added.clear();

    // the run is over: the folder goes and a new start works
    let lcc_plugins::StartRequest { dir: run_dir, reservation, .. } = run;
    let folder = run_dir.path().to_path_buf();
    run_dir.remove();
    assert!(!folder.exists());
    drop(reservation);
    // started from a view that isn't an album: the results are only stacked
    let picks = json!({"kind": "other", "name": "picks"});
    m.run_command_from(id, "send", &json!({}), &photos, &picks, &mut host).unwrap();
    let (again, mut child) = host.runs.pop().unwrap();
    child.wait().unwrap();
    let mut call = m.program_end_call(id, again.run(), "converter", lcc_plugins::EndStatus::Exited, Some(0), again.dir.path()).unwrap();
    let outcome = call.run(&mut host);
    m.end(call, Some(outcome)).unwrap();
    assert_eq!(host.added.len(), 2);
    assert!(host.added.iter().all(|a| a["stack"] == true && a["album"].is_null()), "no album to add to: {:?}", host.added);
    // a program that exits with an error: nothing is recorded, and the log says why
    let mut call = m.program_end_call(id, again.run(), "converter", lcc_plugins::EndStatus::Exited, Some(2), again.dir.path()).unwrap();
    let outcome = call.run(&mut host);
    assert_eq!(m.end(call, Some(outcome)).unwrap()["converted"], json!([]), "a failed run converts nothing");
    assert!(m.get(id).unwrap().log.iter().any(|l| l.text.contains("exit code 2")), "the plug-in sees the exit code");
    again.dir.remove();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The keyword-picker example's catalog: a keyword tree, and the metadata writes it is asked for.
struct Keywords {
    writes: Vec<Value>,
}

impl HostApi for Keywords {
    fn catalog(&mut self, method: &str, _: &Value) -> Result<Value, String> {
        match method {
            "keyword.list" => Ok(json!([
                {"name": "Places", "path": "Places", "count": 0, "children": [
                    {"name": "Oslo", "path": "Places|Oslo", "count": 4, "children": []},
                    {"name": "Bergen", "path": "Places|Bergen", "count": 9, "children": []}]},
                {"name": "sunset", "path": "sunset", "count": 20, "children": []}
            ])),
            other => Err(format!("{other}: not in this test")),
        }
    }

    fn set_metadata(&mut self, params: &Value) -> Result<Value, String> {
        self.writes.push(params.clone());
        Ok(json!({}))
    }
}

/// The keyword-picker example: its settings decide which keywords its prepare step offers, the
/// dialog remembers the keyword (not *Remove it instead*), one keyword runs at once, none explains.
#[test]
fn keyword_picker_example_settings_remember_and_prepare() {
    use lcc_plugins::Prepared;
    let Some(wasm) = build_sdk_example("keyword-picker") else { return };
    let dir = temp("keyword-picker");
    let mut m = Manager::open(&dir).unwrap();
    let grant = Permissions { catalog: true, metadata_write: true, ..Default::default() };
    m.install_bytes_by_user(&wasm, Some(grant), false).unwrap();
    let id = "org.example.keyword-picker";
    let mut host = Keywords { writes: vec![] };
    let sel = ["1".to_string(), "2".to_string()];
    let options = |p: Prepared| match p {
        Prepared::Dialog { fields, error: None } => serde_json::to_value(&fields[0]).unwrap()["options"].clone(),
        other => panic!("a dialog: {other:?}"),
    };

    assert!(matches!(m.prepare_command(id, "apply", &[], &mut host).unwrap(), Prepared::Message(t) if t.contains("Select")), "no selection");
    assert_eq!(
        options(m.prepare_command(id, "apply", &sel, &mut host).unwrap()),
        json!(["sunset", "Places|Bergen", "Places|Oslo"]),
        "most used first"
    );
    m.set_settings(id, &json!({"minCount": 3, "order": "A to Z"}), &mut host).unwrap();
    let Prepared::Dialog { fields, .. } = m.prepare_command(id, "apply", &sel, &mut host).unwrap() else { panic!("a dialog") };
    assert_eq!(serde_json::to_value(&fields[0]).unwrap()["options"], json!(["Places|Bergen", "Places|Oslo", "sunset"]), "as the settings say");

    // run from the dialog: written, and the keyword (not `remove`) remembered
    let r = m.run_command(id, "apply", &json!({"keyword": "Places|Oslo", "remove": true}), &sel, &mut host).unwrap();
    assert!(r["message"].as_str().unwrap().contains("Removed"), "{r}");
    assert_eq!(host.writes.pop().unwrap(), json!({"ids": ["1", "2"], "removeKeywords": ["Places|Oslo"]}));
    assert_eq!(Value::Object(m.command_values(id, "apply", &fields)), json!({"keyword": "Places|Oslo", "remove": false}));
    assert!(m.run_command(id, "apply", &json!({"keyword": "Places|Oslo|Old"}), &sel, &mut host).is_err(), "not offered");

    // one keyword qualifies: it runs at once; none: the plug-in says why
    m.set_settings(id, &json!({"minCount": 10}), &mut host).unwrap();
    assert_eq!(m.prepare_command(id, "apply", &sel, &mut host).unwrap(), Prepared::Run(json!({"keyword": "sunset", "remove": false})));
    m.run_command(id, "apply", &Value::Null, &sel, &mut host).unwrap();
    assert_eq!(host.writes.pop().unwrap(), json!({"ids": ["1", "2"], "addKeywords": ["sunset"]}));
    m.set_settings(id, &json!({"minCount": 100}), &mut host).unwrap();
    let r = m.run_command(id, "apply", &Value::Null, &sel, &mut host).unwrap();
    assert_eq!(r["ran"], false, "{r}");
    assert!(host.writes.is_empty());
    drop(m);

    let mut m = Manager::open(&dir).unwrap();
    assert_eq!(m.settings(id, &mut lcc_plugins::NoHost).unwrap().values["minCount"], json!(100.0), "kept after a restart");
}

/// Counts what the job-tools example reports; cancelled once `cancel_after` photos were counted.
#[derive(Default)]
struct JobRow {
    items: std::cell::Cell<u64>,
    failed: std::cell::RefCell<Vec<String>>,
    last: std::cell::Cell<(u64, u64)>,
    cancel_after: Option<u64>,
}

impl lcc_plugins::JobReporter for JobRow {
    fn progress(&self, done: u64, total: u64, _: lcc_plugins::JobUnit) {
        self.last.set((done, total));
    }
    fn detail(&self, _: &str) {}
    fn item_done(&self) {
        self.items.set(self.items.get() + 1);
    }
    fn item_failed(&self, why: &str) {
        self.items.set(self.items.get() + 1);
        self.failed.borrow_mut().push(why.to_string());
    }
    fn cancelled(&self) -> bool {
        self.cancel_after.is_some_and(|n| self.items.get() >= n)
    }
}

/// A catalog that can't inspect photo 13.
struct Inspect;
impl HostApi for Inspect {
    fn catalog(&mut self, method: &str, p: &Value) -> Result<Value, String> {
        match p["id"].as_str() {
            Some("13") => Err("the file is missing".into()),
            _ => Ok(json!({"method": method})),
        }
    }
}

#[test]
fn job_tools_example_works_through_the_photos_and_stops_when_asked() {
    let Some(wasm) = build_sdk_example("job-tools") else { return };
    let mut m = Manager::in_memory();
    m.install_bytes_by_user(&wasm, Some(Permissions { catalog: true, ..Default::default() }), false).unwrap();
    let id = "org.example.job-tools";
    let photos: Vec<String> = (1..=25).map(|n| n.to_string()).collect();
    let run = |m: &mut Manager, row: &JobRow| {
        let lcc_plugins::Begun::Call(mut call) = m.begin_command(id, "check", &json!({}), &photos, &Value::Null, &mut Inspect).unwrap() else {
            panic!("check runs")
        };
        assert!(call.is_job());
        let outcome = call.run_with(&mut Inspect, row);
        m.end(*call, Some(outcome))
    };
    let row = JobRow::default();
    assert_eq!(run(&mut m, &row).unwrap(), json!({"message": "Checked 25 photos"}));
    assert_eq!(row.items.get(), 25, "every photo counted, over three calls");
    assert_eq!(row.last.get(), (25, 25));
    assert_eq!(*row.failed.borrow(), vec!["13: the file is missing".to_string()]);

    let row = JobRow { cancel_after: Some(12), ..JobRow::default() };
    assert_eq!(run(&mut m, &row).unwrap(), json!({"message": "Stopped after 12 of 25 photos"}), "it stops cleanly and says how far it got");
    assert_eq!(row.items.get(), 12);
}

/// The watch-tools example: its commands start a watch on the inbox the user chose and a report
/// timer (kept in `plugins.json`, planned while enabled and granted); its watch hook reads each lent
/// file's first bytes and notes it for the report; its timer hook folds the notes into the report;
/// its Stop command ends both.
#[test]
fn watch_tools_example_watches_reports_and_stops() {
    let Some(wasm) = build_sdk_example("watch-tools") else { return };
    let dir = temp("watch-tools");
    let inbox = temp("watch-tools-inbox");
    let reports = temp("watch-tools-reports");
    let id = "org.example.watch-tools";
    let mut m = Manager::open(&dir).unwrap();
    m.install_bytes_by_user(&wasm, Some(Permissions::default()), false).unwrap();
    let mut host = FakeCatalog { calls: Vec::new() };
    let message = |r: &Value| r["message"].as_str().unwrap_or_default().to_string();
    let run = |m: &mut Manager, cmd: &str, host: &mut FakeCatalog| m.run_command(id, cmd, &json!({}), &[], host).unwrap();

    // nothing chosen: each start says what to pick, and nothing runs
    assert!(message(&run(&mut m, "watch", &mut host)).contains("inbox folder"));
    assert!(message(&run(&mut m, "report", &mut host)).contains("report folder"));
    assert!(m.background_plan().is_empty());
    assert_eq!(message(&run(&mut m, "status", &mut host)), "Nothing runs in the background");

    m.set_chosen_by_user(id, "inbox", Some(&inbox.display().to_string())).unwrap();
    m.set_chosen_by_user(id, "report", Some(&reports.display().to_string())).unwrap();
    m.set_settings(id, &json!({"patterns": "*.cr2, *.JPG", "minutes": 2}), &mut host).unwrap();
    let r = run(&mut m, "watch", &mut host);
    assert!(message(&r).contains("*.cr2, *.JPG"), "{r}");
    let r = run(&mut m, "report", &mut host);
    assert_eq!(r["everySeconds"], 120, "{r}");
    let plan = m.background_plan();
    assert_eq!((plan.len(), plan[0].watches.len(), plan[0].timers.len()), (1, 1, 1));
    assert_eq!(plan[0].watches[0].patterns, ["*.cr2", "*.JPG"]);
    assert!(!plan[0].watches[0].recursive);
    assert_eq!(message(&run(&mut m, "status", &mut host)), "1 folder(s) watched, 1 timer(s) running");

    // kept for the next start
    drop(m);
    let mut m = Manager::open(&dir).unwrap();
    assert_eq!(m.background_plan(), plan, "resumed from plugins.json");

    // a timer turn with nothing new writes nothing
    let mut call = m.timer_call(id, "report").unwrap();
    let outcome = call.run(&mut host);
    assert_eq!(m.end(call, Some(outcome)).unwrap()["reported"], 0);
    assert!(!reports.join("inbox-report.txt").exists());

    // the app hands over two settled files: each is read and noted
    std::fs::write(inbox.join("a.CR2"), b"II*\0\x10\0\0\0CR\x02\0rest of the raw").unwrap();
    std::fs::write(inbox.join("b.JPG"), [0xFF, 0xD8, 0xFF, 0xE1, 0, 0]).unwrap();
    let files = vec![(inbox.join("a.CR2"), 26), (inbox.join("b.JPG"), 6)];
    let mut call = m.watch_call(id, "inbox", &files).unwrap();
    let outcome = call.run(&mut host);
    assert_eq!(m.end(call, Some(outcome)).unwrap()["noted"], 2);
    let pending = std::fs::read_to_string(reports.join("inbox-pending.tsv")).unwrap();
    assert!(pending.starts_with("raw\t26\t") && pending.contains("jpeg\t6\t"), "{pending}");

    // the timer folds them into the report, twice numbered, and clears the notes
    for n in 1..=2 {
        if n == 2 {
            let mut call = m.watch_call(id, "inbox", &files[1..]).unwrap();
            let outcome = call.run(&mut host);
            m.end(call, Some(outcome)).unwrap();
        }
        let mut call = m.timer_call(id, "report").unwrap();
        let outcome = call.run(&mut host);
        assert!(m.end(call, Some(outcome)).unwrap()["reported"].as_u64().is_some_and(|k| k > 0));
        assert!(!reports.join("inbox-pending.tsv").exists());
    }
    let report = std::fs::read_to_string(reports.join("inbox-report.txt")).unwrap();
    assert!(report.contains("Report 1: 2 files") && report.contains("raw 1, jpeg 1"), "{report}");
    assert!(report.contains("Report 2: 1 files"), "{report}");
    let log = m.get(id).unwrap().log.iter().map(|l| l.text.clone()).collect::<Vec<_>>().join("\n");
    assert!(log.contains("No new files since the last report") && log.contains("2 new file(s)"), "{log}");

    // Stop ends both for good
    assert_eq!(message(&run(&mut m, "stop", &mut host)), "Stopped watching the inbox and the report");
    assert!(m.background_plan().is_empty());
    assert_eq!(message(&run(&mut m, "stop", &mut host)), "Nothing was running");
    assert!(host.calls.is_empty(), "no catalog calls");
    for d in [&dir, &inbox, &reports] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// Builds the SDK's stamp tool (`sdk/stamp`) on its own, from its own lockfile, as an author's CI does.
/// Built once per test binary: tests in this file run in parallel, and two cargo builds into one
/// directory would replace the binary while the other test is running it.
fn build_stamp_tool() -> PathBuf {
    static STAMP_TOOL: OnceLock<PathBuf> = OnceLock::new();
    STAMP_TOOL
        .get_or_init(|| {
            let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sdk/stamp");
            let target = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("plugin-stamp-tool");
            let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
            let status = Command::new(cargo)
                .current_dir(&root)
                .args(["build", "--locked"])
                .env("CARGO_TARGET_DIR", &target)
                .env_remove("RUSTFLAGS")
                .env_remove("CARGO_ENCODED_RUSTFLAGS")
                .status()
                .unwrap();
            assert!(status.success(), "building plugin-stamp on its own failed");
            target.join("debug").join(format!("plugin-stamp{}", std::env::consts::EXE_SUFFIX))
        })
        .clone()
}

#[test]
fn stamped_example_installs_and_the_tool_checks_it() {
    let Some(wasm) = build_example() else { return };
    let tool = build_stamp_tool();
    let lock = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sdk/stamp/Cargo.lock")).unwrap();
    for name in lock.lines().filter_map(|l| l.strip_prefix("name = \"")?.strip_suffix('"')) {
        assert!(
            !name.starts_with("lcc-") && !["rustls", "ureq", "reqwest", "hyper"].contains(&name),
            "the tool needs no app or network crate: {name}"
        );
    }
    let dir = temp("stamp-tool");
    let (raw, stamped) = (dir.join("raw.wasm"), dir.join("stamped.wasm"));
    std::fs::write(&raw, &wasm).unwrap();
    let run = |args: &[&Path]| Command::new(&tool).args(args).output().unwrap();

    let out = run(&[&raw, Path::new("-o"), &stamped]);
    assert!(out.status.success(), "stamping the example: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(std::fs::read(&raw).unwrap(), wasm, "-o leaves the build alone");
    let bytes = std::fs::read(&stamped).unwrap();

    // `export_plugin!(package: …)` fills the version in at run time; the section has it
    let section: Value = serde_json::from_slice(plugin_stamp::read_section(&bytes).unwrap().expect("a section")).unwrap();
    let cargo = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sdk/examples/catalog-tools/Cargo.toml")).unwrap();
    let version = cargo.lines().find_map(|l| l.strip_prefix("version = \"")?.strip_suffix('"')).unwrap();
    assert_eq!(section["version"], version, "the section holds the version the package form filled in");

    let check = run(&[Path::new("--check"), &stamped]);
    assert!(check.status.success(), "--check passes the stamped file: {}", String::from_utf8_lossy(&check.stderr));
    let check = run(&[Path::new("--check"), &raw]);
    assert_eq!(check.status.code(), Some(1), "--check fails an unstamped file");
    assert!(String::from_utf8_lossy(&check.stderr).contains("wasn't stamped"), "and says why");
    assert_eq!(run(&[Path::new("--bogus")]).status.code(), Some(2), "a usage error");

    let mut m = Manager::in_memory();
    let info = m.install_bytes_by_user(&bytes, Some(Permissions { catalog: true, ..Default::default() }), false).unwrap().info();
    assert_eq!(info["id"], section["id"], "the stamped example installs as itself");
    assert_eq!(info["version"], section["version"]);
}

/// The tool's signing commands, as an author runs them: `keygen` makes a key once, `sign` signs a
/// stamped file, `--check` reports the signature, and stamping a signed file says to sign it again.
#[test]
fn the_stamp_tool_makes_a_key_signs_and_checks_the_signature() {
    let tool = build_stamp_tool();
    let dir = temp("stamp-sign");
    let run = |args: &[&Path]| Command::new(&tool).args(args).output().unwrap();
    let text = |o: &std::process::Output| format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let manifest = r#"{"id":"test.cli.signed","name":"Signed","version":"1.0.0"}"#;
    let raw = wat::parse_str(format!(
        r#"(module (memory (export "memory") 1) (data (i32.const 16) "{m}") (data (i32.const 4096) "{{}}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 8192))
  (func (export "lcc_handle") (param i32 i32) (result i64) (i64.or (i64.shl (i64.const 2) (i64.const 32)) (i64.const 4096))))"#,
        m = manifest.replace('"', "\\\""),
        ml = manifest.len()
    ))
    .unwrap();
    let (key, plugin, signed) = (dir.join("author.key"), dir.join("p.wasm"), dir.join("signed.wasm"));
    std::fs::write(&plugin, &raw).unwrap();

    let out = run(&[Path::new("keygen"), &key]);
    assert!(out.status.success(), "keygen: {}", text(&out));
    let secret = plugin_stamp::secret_key_from_text(&std::fs::read_to_string(&key).unwrap()).unwrap();
    let fingerprint = plugin_stamp::fingerprint(&plugin_stamp::public_key(&secret));
    assert!(text(&out).contains(&fingerprint), "keygen prints the fingerprint: {}", text(&out));
    let again = run(&[Path::new("keygen"), &key]);
    assert_eq!(again.status.code(), Some(1), "a second keygen to the same file fails");
    assert!(text(&again).contains("never overwritten"), "{}", text(&again));
    assert_eq!(plugin_stamp::secret_key_from_text(&std::fs::read_to_string(&key).unwrap()).unwrap(), secret, "the key is kept");

    let unstamped = run(&[Path::new("sign"), Path::new("--key"), &key, &plugin]);
    assert_eq!(unstamped.status.code(), Some(1), "an unstamped file isn't signed: {}", text(&unstamped));
    assert_eq!(run(&[Path::new("sign"), &plugin]).status.code(), Some(2), "sign without --key is a usage error");
    assert!(run(&[&plugin]).status.success(), "stamp");
    let out = run(&[Path::new("sign"), Path::new("--key"), &key, &plugin, Path::new("-o"), &signed]);
    assert!(out.status.success() && text(&out).contains(&fingerprint), "sign: {}", text(&out));
    let check = run(&[Path::new("--check"), &signed]);
    assert!(check.status.success() && text(&check).contains(&format!("signed by {fingerprint}")), "--check: {}", text(&check));
    assert!(text(&run(&[Path::new("--check"), &plugin])).contains("not signed"), "the unsigned input");

    // changed after signing: --check fails and says why
    let tampered = dir.join("tampered.wasm");
    std::fs::write(&tampered, [std::fs::read(&signed).unwrap().as_slice(), &[0, 2, 1, b'x']].concat()).unwrap();
    let check = run(&[Path::new("--check"), &tampered]);
    assert_eq!(check.status.code(), Some(1), "{}", text(&check));
    assert!(text(&check).contains("invalid"), "{}", text(&check));

    // stamping the signed file again drops the signature, and says so
    let out = run(&[&signed]);
    assert!(out.status.success() && text(&out).contains("sign it again"), "{}", text(&out));
    assert!(text(&run(&[Path::new("--check"), &signed])).contains("not signed"));
}

/// The import-tools example: its beforeImport hook replaces and skips by rule (the host checks a
/// replacement), its afterImport hook tags each imported photo in its namespace, and its command
/// moves the selection to Recently Deleted with `library.remove`.
#[test]
fn import_tools_example_end_to_end() {
    use lcc_plugins::PendingCall;
    let Some(wasm) = build_sdk_example("import-tools") else { return };
    let dir = temp("import-tools");
    let mut m = Manager::open(&dir).unwrap();
    let id = "org.example.import-tools";
    let grant = Permissions { library_remove: true, metadata_write: true, ..Default::default() };
    let info = m.install_bytes_by_user(&wasm, Some(grant), false).unwrap().info();
    assert_eq!(info["granted"]["libraryRemove"], true);
    assert_eq!(info["granted"]["metadataWrite"], true);
    let mut host = RemoveLog::default();
    let ask = |m: &mut Manager, path: &str, size: u64, host: &mut RemoveLog| -> Value {
        let mut call: PendingCall = m.before_import_call(path, size, &json!({"kind": "allPhotos"})).unwrap().unwrap();
        let outcome = call.run(host);
        m.end(call, Some(outcome)).unwrap()
    };

    // no rules: as is
    assert_eq!(ask(&mut m, "/x/IMG_0001.CR2", 100, &mut host), json!({}));
    // the skip rule wins; the transcode rule answers the twin, which the host checks
    m.set_settings(id, &json!({"transcodeExt": "jxl", "skipExt": ".CR2"}), &mut host).unwrap();
    assert_eq!(ask(&mut m, "/x/IMG_0001.CR2", 100, &mut host), json!({"skip": true}));
    assert_eq!(ask(&mut m, "/x/IMG_0002.NEF", 200, &mut host), json!({"replace": "/x/IMG_0002.jxl"}));
    assert!(m.get(id).unwrap().log.iter().any(|l| l.text.contains("IMG_0002.NEF")));
    // a bad rule (not an extension) is ignored; junk replies are the host's to refuse
    m.set_settings(id, &json!({"transcodeExt": "not an ext!", "skipExt": ""}), &mut host).unwrap();
    assert_eq!(ask(&mut m, "/x/IMG_0003.CR2", 0, &mut host), json!({}));

    // afterImport: the namespace holds the import date per photo
    let calls = m.after_import_calls(
        &[json!({"id": "7", "imported": "2026-11-25T10:00:00"}), json!({"id": "8", "imported": "2026-11-25T10:00:00"})],
        &json!({"kind": "allPhotos"}),
    );
    assert_eq!(calls.len(), 1);
    let (pid, call) = calls.into_iter().next().unwrap();
    assert_eq!(pid, id);
    let mut call = call.unwrap();
    let outcome = call.run(&mut host);
    let r = m.end(call, Some(outcome)).unwrap();
    assert!(r["message"].as_str().unwrap().contains("Tagged 2"), "{r}");
    let data: Value = serde_json::from_slice(&std::fs::read(dir.join("data").join(format!("{id}.json"))).unwrap()).unwrap();
    assert_eq!(data["libraries"][""]["7"]["imported"], "2026-11-25T10:00:00");

    // library.remove through the command
    let r = m.run_command(id, "remove", &json!({}), &["7".into(), "8".into(), "9".into()], &mut host).unwrap();
    assert_eq!(host.removes, vec![json!({"ids": ["7", "8", "9"]})]);
    assert!(r["message"].as_str().unwrap().contains("3 photo(s)"), "{r}");
    // no selection explains instead of calling
    let r = m.run_command(id, "remove", &json!({}), &[], &mut host).unwrap();
    assert!(host.removes.len() == 1 && r["message"].as_str().unwrap().contains("Select"), "{r}");
    // revoking the permission is the next call's error
    m.set_grant(id, Permissions::default()).unwrap();
    let e = m.run_command(id, "remove", &json!({}), &["7".into()], &mut host).unwrap_err();
    assert!(e.to_string().contains("needs `libraryRemove`"), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Answers `library.remove` and records the calls.
#[derive(Default)]
struct RemoveLog {
    removes: Vec<Value>,
}

impl HostApi for RemoveLog {
    fn library_remove(&mut self, p: &Value) -> Result<Value, String> {
        self.removes.push(p.clone());
        Ok(json!({"removed": p["ids"].as_array().map_or(0, Vec::len), "skipped": 0}))
    }
}

/// The archive-tools example: with nothing chosen it says what to pick; once the user picks its
/// folders it copies originals by year with `fs.copy` (checked against each photo's hash), skips
/// what is archived already, keeps the previous index (`fs.rename`), writes the new one in pieces
/// and verifies the archive by reading it back in ranges; its server status reads the user's token
/// from the secret store, keeps a session of its own there, and never shows either in its log.
#[test]
fn archive_tools_example_end_to_end() {
    let Some(wasm) = build_sdk_example("archive-tools") else { return };
    let dir = temp("archive-tools");
    let photos = temp("archive-tools-photos");
    let archive = temp("archive-tools-archive");
    let mut m = Manager::open(&dir).unwrap();
    let id = "org.example.archive-tools";
    let grant = Permissions { catalog: true, secrets: true, ..Default::default() };
    m.install_bytes_by_user(&wasm, Some(grant), false).unwrap();
    std::fs::write(photos.join("a.CR2"), vec![1u8; 1000]).unwrap();
    std::fs::write(photos.join("b.NEF"), vec![2u8; 3000]).unwrap();
    let mut host = ArchiveHost::default();
    let file = |name: &str| json!({"type": "file", "path": photos.join(name).display().to_string()});
    host.photos.insert(
        "1".into(),
        json!({"id": 1, "source": file("a.CR2"), "file_size": 1000, "captured": "2026-03-01T10:00:00", "content_hash": "ab".repeat(16)}),
    );
    host.photos.insert("2".into(), json!({"id": 2, "source": file("b.NEF"), "file_size": 3000}));
    // a photo whose file no longer matches its hash
    host.photos
        .insert("3".into(), json!({"id": 3, "source": file("b.NEF"), "file_size": 3000, "captured": "2025-01-01", "content_hash": "0".repeat(32)}));
    let message = |r: &Value| r["message"].as_str().unwrap_or_default().to_string();
    let run = |m: &mut Manager, cmd: &str, sel: &[&str], host: &mut ArchiveHost| {
        m.run_command(id, cmd, &json!({}), &sel.iter().map(|s| s.to_string()).collect::<Vec<_>>(), host).unwrap()
    };

    // nothing chosen: it says what to pick, and the manifest grants no folder
    assert!(message(&run(&mut m, "archive", &["1"], &mut host)).contains("Choose an archive folder"));
    assert!(m.get(id).unwrap().effective().fs.is_empty());

    // the user picks both folders: the originals are copied by year, checked against the hash
    m.set_chosen_by_user(id, "photos", Some(&photos.display().to_string())).unwrap();
    m.set_chosen_by_user(id, "archive", Some(&archive.display().to_string())).unwrap();
    let r = run(&mut m, "archive", &["1", "2", "3"], &mut host);
    assert_eq!((r["copied"].as_u64(), r["skipped"].as_u64(), r["failed"].as_u64()), (Some(2), Some(0), Some(1)), "{r}");
    assert_eq!(std::fs::read(archive.join("2026").join("a.CR2")).unwrap(), vec![1u8; 1000]);
    assert_eq!(std::fs::read(archive.join("Undated").join("b.NEF")).unwrap().len(), 3000);
    assert!(!archive.join("2025").join("b.NEF").exists(), "a copy that fails its hash leaves nothing");
    assert_eq!(host.copies.len(), 3);
    assert_eq!(host.copies[0].expect_hash.as_deref(), Some("ab".repeat(16).as_str()));
    assert!(host.copies.iter().all(|c| !c.overwrite));
    assert_eq!(std::fs::read_to_string(archive.join("index.txt")).unwrap(), "2026/a.CR2\t1000\nUndated/b.NEF\t3000\n");

    // again: skipped, nothing copied
    let r = run(&mut m, "archive", &["1", "2"], &mut host);
    assert_eq!((r["copied"].as_u64(), r["skipped"].as_u64()), (Some(0), Some(2)), "{r}");
    assert_eq!(host.copies.len(), 3);
    // a new photo: the previous index is kept beside the new one
    std::fs::write(photos.join("c.ARW"), vec![3u8; 10]).unwrap();
    host.photos.insert("4".into(), json!({"id": 4, "source": file("c.ARW"), "file_size": 10, "captured": "2026-04-01"}));
    let r = run(&mut m, "archive", &["4"], &mut host);
    assert_eq!(r["copied"], 1, "{r}");
    assert_eq!(std::fs::read_to_string(archive.join("index.prev.txt")).unwrap().lines().count(), 2);
    assert_eq!(std::fs::read_to_string(archive.join("index.txt")).unwrap().lines().count(), 3);

    // verify reads the index back and checks each file
    let r = run(&mut m, "verify", &[], &mut host);
    assert!(message(&r).contains("3 of 3"), "{r}");
    std::fs::write(archive.join("Undated").join("b.NEF"), b"short").unwrap();
    let r = run(&mut m, "verify", &[], &mut host);
    assert_eq!(r["bad"], json!(["Undated/b.NEF"]), "{r}");

    // revoking the archive folder clears the choice: the next run asks again
    m.revoke(id, &lcc_plugins::Request::value(lcc_plugins::Group::Fs, archive.display().to_string())).unwrap();
    assert!(message(&run(&mut m, "archive", &["1"], &mut host)).contains("Choose an archive folder"));

    // server status: the chosen host, the user's token from the store, a session kept there
    assert!(message(&run(&mut m, "status", &[], &mut host)).contains("Allow a server"));
    m.set_chosen_by_user(id, "server", Some("Archive.Example.com")).unwrap();
    assert!(message(&run(&mut m, "status", &[], &mut host)).contains("no API token"));
    host.secrets.insert("token".into(), "tok-123456789".into());
    let r = run(&mut m, "status", &[], &mut host);
    assert!(message(&r).contains("archive.example.com") && !message(&r).contains("tok-"), "{r}");
    let session = host.secrets.get("session").cloned().unwrap();
    assert!(session.starts_with("session-archive.example.com"), "{session}");
    let log = m.get(id).unwrap().log.iter().map(|l| l.text.clone()).collect::<Vec<_>>().join("\n");
    assert!(log.contains("[secret]") && !log.contains(&session) && !log.contains("tok-123456789"), "{log}");
    assert!(host.services.iter().all(|s| s == "plugin:org.example.archive-tools"));
    assert!(message(&run(&mut m, "forget", &[], &mut host)).contains("forgotten"));
    assert!(!host.secrets.contains_key("session") && host.secrets.contains_key("token"));
    assert!(message(&run(&mut m, "forget", &[], &mut host)).contains("No session"));

    // without the secrets grant, status fails with what it needs
    m.set_grant(id, Permissions { catalog: true, ..Default::default() }).unwrap();
    let e = m.run_command(id, "status", &json!({}), &[], &mut host).unwrap_err();
    assert!(e.to_string().contains("secrets"), "{e}");
    for d in [&dir, &photos, &archive] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// A catalog of `photos` (`photo.inspect`), an `fs.copy` that copies and checks the hash
/// (`"0"` × 32 never matches), and a secret store.
#[derive(Default)]
struct ArchiveHost {
    photos: std::collections::HashMap<String, Value>,
    copies: Vec<lcc_plugins::CopyRequest>,
    secrets: std::collections::HashMap<String, String>,
    services: Vec<String>,
}

impl HostApi for ArchiveHost {
    fn catalog(&mut self, method: &str, p: &Value) -> Result<Value, String> {
        assert_eq!(method, "photo.inspect");
        self.photos.get(p["id"].as_str().unwrap_or_default()).cloned().ok_or_else(|| "no such photo".into())
    }
    fn copy_file(&mut self, req: &lcc_plugins::CopyRequest, tick: &mut dyn FnMut(u64) -> bool) -> Result<u64, String> {
        self.copies.push(req.clone());
        if req.expect_hash.as_deref() == Some("0".repeat(32).as_str()) {
            return Err("the copy does not match the photo's hash".into());
        }
        let n = std::fs::copy(&req.from, &req.to).map_err(|e| e.to_string())?;
        tick(n);
        Ok(n)
    }
    fn secret(&mut self, req: &lcc_plugins::SecretRequest) -> Result<Value, String> {
        self.services.push(req.service());
        Ok(match &req.op {
            lcc_plugins::SecretOp::Get => self.secrets.get(&req.name).map_or(Value::Null, |v| json!(v)),
            lcc_plugins::SecretOp::Set(v) => {
                self.secrets.insert(req.name.clone(), v.clone());
                Value::Null
            }
            lcc_plugins::SecretOp::Delete => json!(self.secrets.remove(&req.name).is_some()),
        })
    }
}

/// The convert-tools example: its beforeImport hook converts a listed raw into the import's scratch
/// folder (the app's converter, or a declared program run to its end and its result copied out)
/// and imports the DNG as a temporary replacement, keeping the original in an import that adds
/// files where they are and on any failure; its afterImport hook queues the converted photos for
/// its job handler, which records each one's original in slices of ten; its command imports the
/// chosen inbox folder with `library.import`.
#[test]
fn convert_tools_example_end_to_end() {
    use lcc_plugins::BeforeImportAsk;
    let Some(wasm) = build_sdk_example("convert-tools") else { return };
    let dir = temp("convert-tools");
    let photos = temp("convert-tools-photos");
    let scratch = temp("convert-tools-scratch");
    let inbox = temp("convert-tools-inbox");
    let mut m = Manager::open(&dir).unwrap();
    let id = "org.example.convert-tools";
    m.install_bytes_by_user(&wasm, None, false).unwrap();
    let programs = m.get(id).unwrap().plugin.manifest().permissions.programs.clone();
    assert!(programs.iter().all(|p| p.hooks), "its program may run from hooks");
    m.set_grant_by_user(id, Permissions { library_import: true, programs, ..Default::default() }).unwrap();
    for name in ["IMG_1.CR2", "IMG_2.NEF", "IMG_3.JPG", "bad.CR2"] {
        std::fs::write(photos.join(name), b"raw").unwrap();
    }
    let source = json!({"kind": "allPhotos"});
    let mut host = ConvertHost::default();
    let ask = |m: &mut Manager, name: &str, mode: &str, host: &mut ConvertHost| -> Value {
        let path = photos.join(name).display().to_string();
        let a =
            BeforeImportAsk { path: &path, original: &path, size: 3, source: &source, tmp_dir: Some(&scratch), mode, attended: true, previous: None };
        let mut call = m.before_import_call_for(id, &a).unwrap();
        let outcome = call.run(host);
        m.end(call, Some(outcome)).unwrap()
    };

    // nothing listed: every file as it is
    assert_eq!(ask(&mut m, "IMG_1.CR2", "copy", &mut host), json!({}));
    m.set_settings(id, &json!({"extensions": "cr2, .NEF"}), &mut host).unwrap();
    // the built-in converter, into the scratch folder, as a temporary replacement
    let r = ask(&mut m, "IMG_1.CR2", "copy", &mut host);
    assert_eq!(r["temporary"], true, "{r}");
    let dng = PathBuf::from(r["replace"].as_str().unwrap());
    assert!(dng.starts_with(&scratch) && dng.extension().is_some_and(|e| e == "dng"), "{r}");
    assert_eq!(std::fs::read(&dng).unwrap(), b"DNG");
    assert_eq!(host.dngs.len(), 1);
    // the same name again gets a name of its own
    let again = ask(&mut m, "IMG_1.CR2", "move", &mut host);
    assert!(again["replace"].as_str().is_some_and(|p| p != r["replace"].as_str().unwrap()), "{again}");
    // not listed, an import that adds, a conversion that fails: the original imports
    assert_eq!(ask(&mut m, "IMG_3.JPG", "copy", &mut host), json!({}));
    assert_eq!(ask(&mut m, "IMG_2.NEF", "add", &mut host), json!({}));
    assert_eq!(ask(&mut m, "bad.CR2", "copy", &mut host), json!({}));
    assert!(m.get(id).unwrap().log.iter().any(|l| l.text.contains("bad.CR2") && l.text.contains("original imports")));
    assert_eq!(host.dngs.len(), 3, "the add-mode file was never converted");

    // the program: run to its end, its out.dng copied out of the run's folder before it goes
    m.set_settings(id, &json!({"extensions": "nef", "converter": "program"}), &mut host).unwrap();
    let r = ask(&mut m, "IMG_2.NEF", "copy", &mut host);
    let out = PathBuf::from(r["replace"].as_str().unwrap());
    assert_eq!(std::fs::read(&out).unwrap(), b"from the program", "{r}");
    let (args, run_dir) = host.runs.last().cloned().unwrap();
    assert_eq!(args.last().cloned(), Some(photos.join("IMG_2.NEF").display().to_string()));
    assert!(!run_dir.exists(), "the run's folder went with the call");

    // afterImport: only the converted photos are queued, as one item for the job handler
    let mut batch: Vec<Value> =
        (10..22).map(|n| json!({"id": n.to_string(), "import": {"from": "/s/x.dng", "replacedFrom": format!("/cards/{n}.CR2")}})).collect();
    batch.push(
        json!({"id": "7", "import": {"from": dng.display().to_string(), "replacedFrom": "/cards/IMG_1.CR2", "sidecars": [], "companion": null}}),
    );
    batch.push(json!({"id": "8", "import": {"from": "/cards/IMG_3.JPG", "sidecars": [], "companion": null}}));
    batch.push(json!({"id": "9"}));
    let (_, call) = m.after_import_calls(&batch, &source).into_iter().next().unwrap();
    let mut call = call.unwrap();
    let outcome = call.run(&mut host);
    let r = m.end(call, Some(outcome)).unwrap();
    assert!(r["message"].as_str().unwrap().contains("13 converted"), "{r}");
    let (label, mut request) = host.spawned.pop().unwrap();
    assert_eq!(label, "Record 13 converted photo(s)");
    assert_eq!(request["hook"], "job");

    // the handler: ten per call, then on with the rest
    let row = JobRow::default();
    let mut calls = 0;
    let last = loop {
        calls += 1;
        let mut call = m.begin_spawned(id, &label, request.clone()).unwrap();
        let outcome = call.run_with(&mut host, &row);
        let reply = m.end(call, Some(outcome)).unwrap();
        match reply.get("continue") {
            Some(state) => request["state"] = state.clone(),
            None => break reply,
        }
    };
    assert_eq!(calls, 2);
    assert_eq!(last, json!({"message": "Recorded 13 converted photo(s)"}));
    assert_eq!(row.items.get(), 13);
    let data: Value = serde_json::from_slice(&std::fs::read(dir.join("data").join(format!("{id}.json"))).unwrap()).unwrap();
    assert_eq!(data["libraries"][""]["7"]["convertedFrom"], "/cards/IMG_1.CR2");
    assert!(data["libraries"][""].get("8").is_none(), "an unconverted photo isn't recorded");

    // Import Inbox: nothing chosen says so; once chosen, the folder is imported
    let run = |m: &mut Manager, args: Value, host: &mut ConvertHost| m.run_command(id, "inbox", &args, &[], host).unwrap();
    assert!(run(&mut m, json!({"mode": "copy"}), &mut host)["message"].as_str().unwrap().contains("Choose an inbox"));
    assert!(host.imports.is_empty());
    m.set_chosen_by_user(id, "inbox", Some(&inbox.display().to_string())).unwrap();
    let r = run(&mut m, json!({"mode": "add"}), &mut host);
    assert!(r["message"].as_str().unwrap().contains("Imported 2 photo(s)"), "{r}");
    assert_eq!(host.imports.len(), 1);
    assert_eq!(host.imports[0]["mode"], "add");
    assert_eq!(host.imports[0]["paths"].as_array().map(Vec::len), Some(1));
    for d in [&dir, &photos, &scratch, &inbox] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// The app's side for convert-tools: a DNG converter that fails on `bad.*`, a converter program
/// that writes `out.dng` in its run folder, a copy, queued work and `library.import`, each recorded.
#[derive(Default)]
struct ConvertHost {
    dngs: Vec<lcc_plugins::DngRequest>,
    runs: Vec<(Vec<String>, PathBuf)>,
    spawned: Vec<(String, Value)>,
    imports: Vec<Value>,
}

impl HostApi for ConvertHost {
    fn write_dng(&mut self, req: &lcc_plugins::DngRequest) -> Result<u64, String> {
        self.dngs.push(req.clone());
        if req.from.file_stem().is_some_and(|s| s == "bad") {
            return Err("not a raw file the app reads".into());
        }
        std::fs::write(&req.out, b"DNG").map_err(|e| e.to_string())?;
        Ok(3)
    }
    fn find_program(&mut self, decl: &lcc_plugins::ProgramDecl) -> Vec<lcc_plugins::Found> {
        let bundle_id = decl.mac_bundle_ids.first().filter(|_| cfg!(target_os = "macos")).cloned();
        vec![lcc_plugins::Found { bundle_id, path: "/opt/dngconv".into(), version: None }]
    }
    fn run_program(&mut self, run: lcc_plugins::StartRequest, _: &mut dyn FnMut() -> bool) -> Result<lcc_plugins::Ran, String> {
        std::fs::write(run.dir.path().join("out.dng"), b"from the program").map_err(|e| e.to_string())?;
        self.runs.push((run.args.clone(), run.dir.path().to_path_buf()));
        Ok(lcc_plugins::Ran { code: Some(0), dir: run.dir })
    }
    fn copy_file(&mut self, req: &lcc_plugins::CopyRequest, _: &mut dyn FnMut(u64) -> bool) -> Result<u64, String> {
        std::fs::copy(&req.from, &req.to).map_err(|e| e.to_string())
    }
    fn spawn_job(&mut self, req: lcc_plugins::SpawnRequest) -> Result<Value, String> {
        self.spawned.push((req.label, req.request));
        Ok(json!({"job": 1, "queued": 0}))
    }
    fn library_import(&mut self, p: &Value) -> Result<Value, String> {
        self.imports.push(p.clone());
        Ok(json!({"imported": ["40"], "restored": ["41"], "duplicates": [], "failed": []}))
    }
}

/// The transfer-tools example: originals sent to an HTTP server as a form and with `PUT` (streamed
/// from disk), a file fetched into the downloads folder (`saveTo`) and an error answer left
/// unsaved, the server's status read as bytes with a timeout; an SFTP host key the user trusts from
/// a command they started, then a backup job that uploads once and skips what is there, and a
/// restore; the printers of a CUPS server, and the selected JPEGs printed with copies and quality.
#[test]
fn transfer_tools_example_end_to_end() {
    use std::io::{BufRead, BufReader, Read, Write};
    let Some(wasm) = build_sdk_example("transfer-tools") else { return };
    let dir = temp("transfer-tools");
    let photos = temp("transfer-tools-photos");
    let downloads = temp("transfer-tools-downloads");
    let mut m = Manager::open(&dir).unwrap();
    let id = "org.example.transfer-tools";
    let grant = Permissions { catalog: true, secrets: true, print: true, sftp: vec!["*.local".into()], ..Default::default() };
    m.install_bytes_by_user(&wasm, Some(grant), false).unwrap();
    std::fs::write(photos.join("a.jpg"), [0xFFu8, 0xD8, 0xFF, 0xE0, 1, 2, 3]).unwrap();
    std::fs::write(photos.join("b.CR2"), vec![2u8; 3000]).unwrap();
    let mut host = TransferHost::default();
    let file = |name: &str| json!({"type": "file", "path": photos.join(name).display().to_string()});
    host.photos.insert("1".into(), json!({"id": 1, "source": file("a.jpg")}));
    host.photos.insert("2".into(), json!({"id": 2, "source": file("b.CR2")}));
    host.secrets.insert("sftpPassword".into(), "pw-123".into());
    let sel = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let message = |r: &Value| r["message"].as_str().unwrap_or_default().to_string();

    // an HTTP server on 127.0.0.1: uploads answer 201 with a Location, one file to fetch
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    type Seen = std::sync::Arc<std::sync::Mutex<Vec<(String, String, Vec<u8>)>>>;
    let seen: Seen = Seen::default();
    let seen2 = seen.clone();
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let Ok(mut s) = s else { return };
            let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(10)));
            let Ok(read_half) = s.try_clone() else { continue };
            let mut r = BufReader::new(read_half);
            let mut line = String::new();
            if r.read_line(&mut line).is_err() {
                continue;
            }
            let mut parts = line.split_whitespace();
            let (method, path) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").to_string());
            let mut len = 0usize;
            loop {
                let mut l = String::new();
                if r.read_line(&mut l).is_err() || l.trim_end().is_empty() {
                    break;
                }
                if let Some((k, v)) = l.split_once(':')
                    && k.trim().eq_ignore_ascii_case("content-length")
                {
                    len = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0; len];
            let _ = r.read_exact(&mut body);
            let (status, headers, reply): (&str, &str, Vec<u8>) = match (method.as_str(), path.as_str()) {
                ("POST", "/api/upload") | ("PUT", _) => ("201 Created", "Location: /files/42\r\n", b"ok".to_vec()),
                ("GET", "/api/files/hello.txt") => ("200 OK", "", b"hello from the server".to_vec()),
                ("GET", "/api/status") => ("200 OK", "Server: TestServer\r\n", vec![0, 1, 2, 255]),
                _ => ("404 Not Found", "", b"no such file".to_vec()),
            };
            seen2.lock().unwrap().push((method, path, body));
            let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n", reply.len());
            let _ = s.write_all(head.as_bytes());
            let _ = s.write_all(&reply);
        }
    });

    // nothing chosen: it says what to set
    assert!(message(&m.run_command(id, "send", &json!({}), &sel(&["1"]), &mut host).unwrap()).contains("Allow a server"));
    m.set_chosen_by_user(id, "server", Some("127.0.0.1")).unwrap();
    m.set_chosen_by_user(id, "photos", Some(&photos.display().to_string())).unwrap();
    m.set_chosen_by_user(id, "downloads", Some(&downloads.display().to_string())).unwrap();
    m.set_settings(id, &json!({"scheme": "http", "port": port, "apiPath": "/api"}), &mut host).unwrap();

    // a form: the file streamed from disk, the photo's id, a JSON part from memory
    let r = m.run_command(id, "send", &json!({}), &sel(&["1", "2"]), &mut host).unwrap();
    let log = m.get(id).unwrap().log.iter().map(|l| l.text.clone()).collect::<Vec<_>>().join(
        "
",
    );
    assert_eq!((r["sent"].as_u64(), r["failed"].as_u64()), (Some(2), Some(0)), "{r} {log}");
    {
        let seen = seen.lock().unwrap();
        assert!(seen.iter().all(|(m, p, _)| m == "POST" && p == "/api/upload"), "{seen:?}");
        let text = String::from_utf8_lossy(&seen[0].2);
        assert!(text.contains("name=\"file\"") && text.contains("a.jpg") && text.contains("meta.json"), "{text}");
        assert!(seen[1].2.windows(3000).any(|w| w.iter().all(|b| *b == 2)), "the raw went whole");
    }
    let log = m.get(id).unwrap().log.iter().map(|l| l.text.clone()).collect::<Vec<_>>().join("\n");
    assert!(log.contains("/files/42"), "the Location header is read: {log}");
    // a PUT with the file as the body
    m.set_settings(id, &json!({"uploadAs": "put"}), &mut host).unwrap();
    let r = m.run_command(id, "send", &json!({}), &sel(&["2"]), &mut host).unwrap();
    assert_eq!(r["sent"], 1, "{r}");
    let last = seen.lock().unwrap().last().map(|(m, p, b)| (m.clone(), p.clone(), b.len()));
    assert_eq!(last, Some(("PUT".into(), "/api/files/b.CR2".into(), 3000)));

    // fetch: saved into the downloads folder; an error answer saves nothing and says why
    let fetch = |m: &mut Manager, name: &str, host: &mut TransferHost| m.run_command(id, "fetch", &json!({"name": name}), &[], host).unwrap();
    let r = fetch(&mut m, "hello.txt", &mut host);
    assert!(message(&r).contains("Saved hello.txt, 21 bytes"), "{r}");
    assert_eq!(std::fs::read(downloads.join("hello.txt")).unwrap(), b"hello from the server");
    assert!(message(&fetch(&mut m, "hello.txt", &mut host)).contains("already"), "never over a file there");
    let r = fetch(&mut m, "missing.txt", &mut host);
    assert!(message(&r).contains("404") && message(&r).contains("no such file"), "{r}");
    assert!(!downloads.join("missing.txt").exists());
    assert!(message(&fetch(&mut m, "../escape.txt", &mut host)).contains("Give the name"));
    // status: the answer's bytes and headers
    let r = m.run_command(id, "status", &json!({}), &[], &mut host).unwrap();
    assert!(message(&r).contains("TestServer") && message(&r).contains("200 with 4 bytes"), "{r}");

    // SFTP: the host key isn't trusted yet; from a command the user started, they are asked
    m.set_settings(id, &json!({"sftpHost": "nas.local", "sftpUser": "me", "sftpFolder": "/backup/photos"}), &mut host).unwrap();
    let lcc_plugins::Begun::Call(mut call) = m.begin_command(id, "sftpCheck", &json!({}), &[], &Value::Null, &mut host).unwrap() else {
        panic!("the check runs")
    };
    call.ask_user();
    let outcome = call.run(&mut host);
    let needs = call.take_needs();
    let e = m.end(*call, Some(outcome)).unwrap_err().to_string();
    assert!(e.contains(&sftp_key()), "{e}");
    let trust = lcc_plugins::Request::value(lcc_plugins::Group::HostKey, format!("nas.local:22 {}", sftp_key()));
    assert_eq!(needs, vec![trust.clone()]);
    assert!(host.opened.is_empty(), "nothing sent to a server whose key isn't trusted");
    m.allow_by_user(id, &trust).unwrap();
    let r = m.run_command(id, "sftpCheck", &json!({}), &[], &mut host).unwrap();
    assert!(message(&r).contains("logged in") && message(&r).contains("first backup"), "{r}");
    let opened = host.opened.last().map(|t| (t.user.clone(), t.login.clone()));
    assert_eq!(opened, Some(("me".into(), lcc_plugins::sftp::SftpLogin::Password("pw-123".into()))));

    // the backup job: uploads both, then skips them
    let backup = |m: &mut Manager, host: &mut TransferHost| {
        let lcc_plugins::Begun::Call(mut call) = m.begin_command(id, "backup", &json!({}), &sel(&["1", "2"]), &Value::Null, host).unwrap() else {
            panic!("the backup runs")
        };
        assert!(call.is_job());
        let row = JobRow::default();
        let outcome = call.run_with(host, &row);
        let failed = row.failed.borrow().clone();
        (m.end(*call, Some(outcome)).unwrap(), row.items.get(), failed)
    };
    let (r, items, failed) = backup(&mut m, &mut host);
    assert!(message(&r).contains("holds 2 file(s)") && items == 2 && failed.is_empty(), "{r} {failed:?}");
    assert_eq!(host.remote.lock().unwrap().get("/backup/photos/b.CR2").map(Vec::len), Some(3000));
    let uploads = host.uploads.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(uploads, 2);
    let _ = backup(&mut m, &mut host);
    assert_eq!(host.uploads.load(std::sync::atomic::Ordering::SeqCst), uploads, "what is there at the same size is skipped");
    // restore into the downloads folder
    let r = m.run_command(id, "restore", &json!({"name": "a.jpg"}), &[], &mut host).unwrap();
    assert!(message(&r).contains("Restored a.jpg, 7 bytes"), "{r}");
    assert_eq!(std::fs::read(downloads.join("a.jpg")).unwrap(), std::fs::read(photos.join("a.jpg")).unwrap());

    // printing: the CUPS server's printers, then only the JPEG sent, with copies and quality
    let r = m.run_command(id, "printers", &json!({}), &[], &mut host).unwrap();
    assert_eq!(r["printers"], json!(["ipp://localhost:631/printers/Office"]), "{r}");
    assert!(message(&m.run_command(id, "print", &json!({}), &sel(&["1"]), &mut host).unwrap()).contains("Set the printer"));
    m.set_settings(id, &json!({"printer": "ipp://office.local/printers/Office", "copies": 2, "quality": "high"}), &mut host).unwrap();
    let r = m.run_command(id, "print", &json!({}), &sel(&["1", "2"]), &mut host).unwrap();
    assert_eq!(r["jobs"], json!([{"photo": "1", "job": 1, "state": "completed"}]), "{r}");
    let (target, job) = host.printed.last().cloned().unwrap();
    assert_eq!(target.host, "office.local");
    assert_eq!((job.format, job.copies, job.name.as_str(), job.options.print_quality), ("image/jpeg", 2, "a.jpg", Some(5)));
    for d in [&dir, &photos, &downloads] {
        let _ = std::fs::remove_dir_all(d);
    }
}

fn sftp_key() -> String {
    format!("SHA256:{}", "t".repeat(43))
}

type RemoteFiles = std::sync::Arc<std::sync::Mutex<std::collections::BTreeMap<String, Vec<u8>>>>;

/// The app's side for transfer-tools: a catalog of `photos`, its secrets, an SFTP server held in
/// memory whose host key is [`sftp_key`], and a printer that takes every job.
#[derive(Default)]
struct TransferHost {
    photos: std::collections::HashMap<String, Value>,
    secrets: std::collections::HashMap<String, String>,
    remote: RemoteFiles,
    uploads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    opened: Vec<lcc_plugins::sftp::SftpTarget>,
    printed: Vec<(lcc_plugins::print::PrintTarget, lcc_plugins::print::PrintJob)>,
}

/// One connection to [`TransferHost`]'s server: files by absolute path; a folder is any path a file
/// lies below, or one made with mkdir (kept as `<path>/`).
struct MemoryConn(RemoteFiles, std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl lcc_plugins::sftp::SftpConn for MemoryConn {
    fn is_closed(&self) -> bool {
        false
    }
    fn stat(&mut self, path: &str) -> Result<Option<lcc_plugins::sftp::SftpStat>, String> {
        use lcc_plugins::sftp::SftpStat;
        let files = self.0.lock().unwrap();
        if let Some(f) = files.get(path) {
            return Ok(Some(SftpStat { dir: false, size: f.len() as u64, mtime: Some(1) }));
        }
        let dir = format!("{}/", path.trim_end_matches('/'));
        Ok(files.keys().any(|k| k.starts_with(&dir)).then_some(SftpStat { dir: true, size: 0, mtime: None }))
    }
    fn list(&mut self, path: &str, max: usize) -> Result<Vec<lcc_plugins::sftp::SftpEntry>, String> {
        use lcc_plugins::sftp::{SftpEntry, SftpStat};
        let dir = format!("{}/", path.trim_end_matches('/'));
        let files = self.0.lock().unwrap();
        Ok(files
            .iter()
            .filter_map(|(k, v)| k.strip_prefix(&dir).filter(|n| !n.is_empty() && !n.contains('/')).map(|n| (n, v)))
            .map(|(n, v)| SftpEntry { name: n.into(), stat: SftpStat { dir: false, size: v.len() as u64, mtime: Some(1) } })
            .take(max)
            .collect())
    }
    fn mkdir(&mut self, path: &str) -> Result<(), String> {
        self.0.lock().unwrap().insert(format!("{}/", path.trim_end_matches('/')), Vec::new());
        Ok(())
    }
    fn rename(&mut self, from: &str, to: &str, _: bool) -> Result<(), String> {
        let mut files = self.0.lock().unwrap();
        let data = files.remove(from).ok_or("no such file")?;
        files.insert(to.into(), data);
        Ok(())
    }
    fn remove(&mut self, path: &str, _: bool) -> Result<(), String> {
        self.0.lock().unwrap().remove(path).map(|_| ()).ok_or_else(|| "no such file".into())
    }
    fn upload(&mut self, from: &mut dyn std::io::Read, to: &str, overwrite: bool, tick: &mut dyn FnMut(u64) -> bool) -> Result<u64, String> {
        if !overwrite && self.0.lock().unwrap().contains_key(to) {
            return Err("something is there already".into());
        }
        let mut data = Vec::new();
        from.read_to_end(&mut data).map_err(|e| e.to_string())?;
        if !tick(data.len() as u64) {
            return Err("cancelled".into());
        }
        let n = data.len() as u64;
        self.0.lock().unwrap().insert(to.into(), data);
        self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(n)
    }
    fn download(&mut self, from: &str, to: &mut dyn std::io::Write, tick: &mut dyn FnMut(u64) -> bool) -> Result<u64, String> {
        let data = self.0.lock().unwrap().get(from).cloned().ok_or("no such file")?;
        to.write_all(&data).map_err(|e| e.to_string())?;
        tick(data.len() as u64);
        Ok(data.len() as u64)
    }
}

impl HostApi for TransferHost {
    fn catalog(&mut self, method: &str, p: &Value) -> Result<Value, String> {
        assert_eq!(method, "photo.inspect");
        self.photos.get(p["id"].as_str().unwrap_or_default()).cloned().ok_or_else(|| "no such photo".into())
    }
    fn secret(&mut self, req: &lcc_plugins::SecretRequest) -> Result<Value, String> {
        Ok(self.secrets.get(&req.name).map_or(Value::Null, |v| json!(v)))
    }
    fn sftp_host_key(&mut self, _: &str, _: u16) -> Result<String, String> {
        Ok(sftp_key())
    }
    fn sftp_open(
        &mut self,
        target: &lcc_plugins::sftp::SftpTarget,
    ) -> Result<Box<dyn lcc_plugins::sftp::SftpConn>, lcc_plugins::sftp::SftpOpenError> {
        if !target.pins.contains(&sftp_key()) {
            return Err(lcc_plugins::sftp::SftpOpenError::HostKey { fingerprint: sftp_key() });
        }
        self.opened.push(target.clone());
        Ok(Box::new(MemoryConn(self.remote.clone(), self.uploads.clone())))
    }
    fn print_printers(&mut self, server: &str) -> Result<Value, String> {
        Ok(json!([{"name": "Office", "uri": format!("ipp://{server}/printers/Office"), "info": "Laser"}]))
    }
    fn print_info(&mut self, _: &lcc_plugins::print::PrintTarget) -> Result<Value, lcc_plugins::print::PrintFailure> {
        Ok(json!({"name": "Office", "state": "idle", "formats": ["application/pdf", "image/jpeg"]}))
    }
    fn print_send(
        &mut self,
        t: &lcc_plugins::print::PrintTarget,
        job: &lcc_plugins::print::PrintJob,
    ) -> Result<Value, lcc_plugins::print::PrintFailure> {
        self.printed.push((t.clone(), job.clone()));
        Ok(json!({"job": self.printed.len(), "warnings": []}))
    }
    fn print_status(&mut self, _: &lcc_plugins::print::PrintTarget, job: i32) -> Result<Value, lcc_plugins::print::PrintFailure> {
        Ok(json!({"job": job, "state": "completed", "stateCode": 9, "final": true, "reasons": [], "message": ""}))
    }
}
