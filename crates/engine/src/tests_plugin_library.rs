//! What plug-ins learn of the Library and add to it: the `source` a command gets, and
//! `library.add` (a tool's file added from the folder of its photo, stacked on it or in an album
//! that holds it).

use std::path::{Path, PathBuf};

use lcc_catalog::{AlbumId, PhotoId};
use lcc_plugins::HostApi;
use serde_json::{Value, json};

use crate::Session;
use crate::cmd::plugins::SessionHost;

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lcc-plugin-library-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn write_png(path: &Path, seed: u8, w: usize, h: usize) {
    let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i % w * 6) as u8, (i / w * 9) as u8, seed, 255]).collect();
    let img = lcc_raster::Rgba8 { width: w, height: h, data };
    let bytes = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn import(s: &mut Session, p: &Path) -> PhotoId {
    let r = s.execute("library.import", &json!({"paths": [p.to_string_lossy()]})).unwrap();
    PhotoId(r["imported"][0].as_u64().unwrap())
}

fn album(s: &mut Session, name: &str, photos: &[PhotoId]) -> AlbumId {
    let a = s.execute("album.create", &json!({"name": name})).unwrap()["id"].as_u64().unwrap();
    if !photos.is_empty() {
        s.execute("album.addPhotos", &json!({"id": a, "ids": photos.iter().map(|p| p.0).collect::<Vec<_>>()})).unwrap();
    }
    AlbumId(a)
}

/// A library with one photo, `<dir>/beach.png`, in the album "Trip".
struct Fixture {
    dir: PathBuf,
    s: Session,
    photo: PhotoId,
    trip: AlbumId,
}

impl Fixture {
    fn new(tag: &str) -> Fixture {
        let dir = temp_dir(tag);
        write_png(&dir.join("beach.png"), 9, 32, 20);
        let mut s = Session::new().with_fs();
        let photo = import(&mut s, &dir.join("beach.png"));
        let trip = album(&mut s, "Trip", &[photo]);
        Fixture { dir, s, photo, trip }
    }

    /// A file the tool made: `<dir>/<name>`, folders made as needed.
    fn made(&self, name: &str, seed: u8) -> PathBuf {
        let p = self.dir.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        write_png(&p, seed, 32, 20);
        p
    }

    fn add(&mut self, p: Value) -> Result<Value, String> {
        SessionHost(&mut self.s).library_add(&p)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn photo_of(r: &Value) -> PhotoId {
    PhotoId(r["photo"].as_str().and_then(|p| p.parse().ok()).unwrap_or_else(|| panic!("a photo id: {r}")))
}

/// A module whose command answers with the request it got (`{"ok": <request>}`, built around the
/// request where the host put it).
fn echo_module(manifest: &Value) -> Vec<u8> {
    let manifest = manifest.to_string();
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let src = format!(
        r#"(module (memory (export "memory") 2)
  (data (i32.const 16) "{m}") (data (i32.const 4096) "{{\"ok\":")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param $n i32) (result i32) (local $old i32)
    (local.set $old (memory.grow (i32.shr_u (i32.add (local.get $n) (i32.const 65535)) (i32.const 16))))
    (if (result i32) (i32.eq (local.get $old) (i32.const -1)) (then (i32.const 0)) (else (i32.mul (local.get $old) (i32.const 65536)))))
  (func (export "lcc_handle") (param $ptr i32) (param $len i32) (result i64) (local $i i32)
    (block $done (loop $copy
      (br_if $done (i32.ge_u (local.get $i) (i32.const 6)))
      (i32.store8 (i32.add (i32.sub (local.get $ptr) (i32.const 6)) (local.get $i)) (i32.load8_u (i32.add (i32.const 4096) (local.get $i))))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br $copy)))
    (i32.store8 (i32.add (local.get $ptr) (local.get $len)) (i32.const 125))
    (i64.or (i64.shl (i64.extend_i32_u (i32.add (local.get $len) (i32.const 7))) (i64.const 32))
      (i64.extend_i32_u (i32.sub (local.get $ptr) (i32.const 6))))))"#,
        m = esc(&manifest),
        ml = manifest.len()
    );
    wat::parse_str(&src).unwrap()
}

/// A module whose every hook answers `{"ok": {"message": "<the request, as JSON text>"}}`: what a
/// `command.prepare` step got comes back through `plugin.prepare`.
fn quoting_echo_module(manifest: &Value) -> Vec<u8> {
    let manifest = manifest.to_string();
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    // the request is copied to 65536 after the 18-byte prefix, `"` and `\` escaped, and `"}}` closes it
    let src = format!(
        r#"(module (memory (export "memory") 2)
  (data (i32.const 16) "{m}") (data (i32.const 4096) "{{\"ok\":{{\"message\":\"")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param $n i32) (result i32) (local $old i32)
    (local.set $old (memory.grow (i32.shr_u (i32.add (local.get $n) (i32.const 65535)) (i32.const 16))))
    (if (result i32) (i32.eq (local.get $old) (i32.const -1)) (then (i32.const 0)) (else (i32.mul (local.get $old) (i32.const 65536)))))
  (func (export "lcc_handle") (param $ptr i32) (param $len i32) (result i64) (local $i i32) (local $o i32) (local $c i32)
    (memory.copy (i32.const 65536) (i32.const 4096) (i32.const 18))
    (local.set $o (i32.const 65554))
    (block $done (loop $copy
      (br_if $done (i32.ge_u (local.get $i) (local.get $len)))
      (local.set $c (i32.load8_u (i32.add (local.get $ptr) (local.get $i))))
      (if (i32.or (i32.eq (local.get $c) (i32.const 34)) (i32.eq (local.get $c) (i32.const 92)))
        (then (i32.store8 (local.get $o) (i32.const 92)) (local.set $o (i32.add (local.get $o) (i32.const 1)))))
      (i32.store8 (local.get $o) (local.get $c))
      (local.set $o (i32.add (local.get $o) (i32.const 1)))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br $copy)))
    (i32.store8 (local.get $o) (i32.const 34))
    (i32.store8 (i32.add (local.get $o) (i32.const 1)) (i32.const 125))
    (i32.store8 (i32.add (local.get $o) (i32.const 2)) (i32.const 125))
    (i64.or (i64.shl (i64.extend_i32_u (i32.sub (i32.add (local.get $o) (i32.const 3)) (i32.const 65536))) (i64.const 32))
      (i64.const 65536))))"#,
        m = esc(&manifest),
        ml = manifest.len()
    );
    wat::parse_str(&src).unwrap()
}

/// A command learns the Library source it was started from: the album (a regular one, the Quick
/// Collection, a smart one), the folder, All Photographs or another view, whatever search is on
/// top. `plugin.run` from an agent gets the session's source too, and a `source` it passes
/// replaces it.
#[test]
fn plugin_commands_learn_the_library_source_they_ran_from() {
    let mut f = Fixture::new("source");
    let s = &mut f.s;
    let smart = s.execute("album.createSmart", &json!({"name": "Rated", "rules": {"rating": 1}})).unwrap()["id"].as_u64().unwrap();
    s.execute("album.toggleTarget", &json!({"ids": [f.photo.0]})).unwrap();
    let quick = s.catalog.quick_collection().unwrap();
    let source = crate::cmd::plugin_library::source;

    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    assert_eq!(source(s), json!({"kind": "allPhotos"}));
    s.execute("library.source", &json!({"kind": "album", "id": f.trip.0})).unwrap();
    let trip = json!({"kind": "album", "id": f.trip.0.to_string(), "name": "Trip"});
    assert_eq!(source(s), trip);
    s.execute("library.filter", &json!({"text": "beach"})).unwrap();
    assert_eq!(source(s), trip, "a search on top of the album keeps it");
    s.execute("library.filter", &json!({"text": ""})).unwrap();
    s.execute("library.source", &json!({"kind": "quickCollection"})).unwrap();
    assert_eq!(source(s), json!({"kind": "album", "id": quick.0.to_string(), "name": "Quick Collection", "quick": true}));
    s.execute("library.source", &json!({"kind": "album", "id": smart})).unwrap();
    assert_eq!(source(s), json!({"kind": "smartAlbum", "id": smart.to_string(), "name": "Rated"}));
    let folder = f.dir.to_string_lossy().to_string();
    s.execute("library.source", &json!({"kind": "libraryFolder", "path": folder})).unwrap();
    assert_eq!(source(s), json!({"kind": "folder", "path": folder}));
    s.execute("library.browse", &json!({"path": folder})).unwrap();
    assert_eq!(source(s), json!({"kind": "folder", "path": folder}), "a folder browsed on disk");
    s.execute("library.source", &json!({"kind": "picks"})).unwrap();
    assert_eq!(source(s), json!({"kind": "other", "name": "picks"}));
    let set = s.execute("album.create", &json!({"name": "Trips", "folder": true})).unwrap()["id"].as_u64().unwrap();
    s.source = crate::LibrarySource::Album(AlbumId(set));
    assert_eq!(source(s), json!({"kind": "other", "name": "albumFolder"}), "an album folder holds no photos to file into");

    // through plugin.run, as an agent or the menu runs it
    let _turn = crate::cmd::plugins::tests::turn();
    let manifest = json!({"id": "test.source", "name": "Source", "version": "1.0.0", "requires": ["libraryAdd"],
        "commands": [{"id": "go", "label": "Go"}]});
    let path = f.dir.join("source.wasm");
    std::fs::write(&path, echo_module(&manifest)).unwrap();
    s.execute("plugin.install", &json!({"path": path})).unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": f.trip.0})).unwrap();
    let r = s.execute("plugin.run", &json!({"plugin": "test.source", "command": "go"})).unwrap();
    assert_eq!((r["hook"].as_str(), &r["source"]), (Some("command"), &trip), "the command gets the source shown: {r}");
    let given = json!({"kind": "other", "name": "search"});
    let r = s.execute("plugin.run", &json!({"plugin": "test.source", "command": "go", "source": given})).unwrap();
    assert_eq!(r["source"], given, "a source passed replaces it");
    for bad in [json!("album"), json!({"kind": "planet"}), json!({"kind": "album", "id": 7}), json!({"kind": "album", "extra": "x"})] {
        assert!(s.execute("plugin.run", &json!({"plugin": "test.source", "command": "go", "source": bad})).is_err(), "{bad} refused");
    }
    s.execute("plugin.uninstall", &json!({"id": "test.source"})).unwrap();

    // and its prepare step, through plugin.prepare
    let manifest = json!({"id": "test.prepsource", "name": "Prepare", "version": "1.0.0", "requires": ["libraryAdd"],
        "commands": [{"id": "go", "label": "Go", "prepare": true}]});
    let path = f.dir.join("prepsource.wasm");
    std::fs::write(&path, quoting_echo_module(&manifest)).unwrap();
    s.execute("plugin.install", &json!({"path": path})).unwrap();
    let prepared = |s: &mut Session, p: Value| {
        let r = s.execute("plugin.prepare", &p).unwrap();
        serde_json::from_str::<Value>(r["message"].as_str().unwrap_or_else(|| panic!("a message: {r}"))).unwrap()
    };
    let req = prepared(s, json!({"plugin": "test.prepsource", "command": "go"}));
    assert_eq!((req["hook"].as_str(), &req["source"]), (Some("command.prepare"), &trip), "the prepare step gets the source shown: {req}");
    let req = prepared(s, json!({"plugin": "test.prepsource", "command": "go", "source": given}));
    assert_eq!(req["source"], given, "a source passed to plugin.prepare replaces it");
    s.execute("plugin.uninstall", &json!({"id": "test.prepsource"})).unwrap();
}

/// A tool's file from the photo's folder (or below it) is added, stacked on its photo and put in
/// an album that holds the photo; it doesn't take the photo's develop settings, the user's
/// selection stays, and it is one undo step.
#[test]
fn library_add_stacks_a_tool_file_on_its_photo_and_files_it_in_the_album() {
    let mut f = Fixture::new("add");
    f.s.execute("develop.set", &json!({"ids": [f.photo.0], "control": "light.exposure", "value": 1.0})).unwrap();
    let other = import(&mut f.s, &{
        let p = f.dir.join("other.png");
        write_png(&p, 40, 8, 8);
        p
    });
    f.s.execute("library.select", &json!({"ids": [other.0]})).unwrap();
    let made = f.made("DxO/beach-out.png", 30);
    let undo = f.s.undo.len();

    let r = f.add(json!({"path": made, "from": f.photo.0.to_string(), "stack": true, "album": f.trip.0.to_string()})).unwrap();
    assert_eq!((r["added"].as_bool(), r["reloaded"].as_bool()), (Some(true), Some(false)), "{r}");
    let new = photo_of(&r);
    assert_ne!(new, f.photo);
    let st = f.s.catalog.stack_of(new).expect("stacked on its photo");
    assert!(st.photos.contains(&f.photo), "in the photo's stack");
    assert!(f.s.catalog.album(f.trip).unwrap().photos.contains(&new), "in the album the command came from");
    let exposure = |s: &mut Session, id: PhotoId| s.execute("photo.inspect", &json!({"id": id.0})).unwrap()["develop"]["light"]["exposure"].clone();
    assert_ne!(exposure(&mut f.s, new), exposure(&mut f.s, f.photo), "a new rendering base: the photo's settings aren't copied");
    assert_eq!(f.s.active(), Some(other), "the user's selection stays");
    assert_eq!(f.s.undo.len(), undo + 1, "one undo step");
    f.s.execute("edit.undo", &json!({})).unwrap();
    assert!(f.s.catalog.photo(new).is_none_or(|p| !p.in_library()), "undo takes it out again");

    // without `stack` nor `album`: only added
    let plain = f.made("beach-plain.png", 31);
    let r = f.add(json!({"path": plain, "from": f.photo.0})).unwrap();
    let new = photo_of(&r);
    assert!(f.s.catalog.stack_of(new).is_none(), "not stacked");
    assert!(!f.s.catalog.album(f.trip).unwrap().photos.contains(&new), "not in the album");
}

/// Everything is checked first: a file outside the photo's folder, a missing or unreadable file,
/// the photo's own original, a photo that left the library, and an album that can't take it
/// (smart, not holding the photo, gone) each give an error and add nothing.
#[test]
fn library_add_refuses_and_adds_nothing() {
    let mut f = Fixture::new("refuse");
    let elsewhere = temp_dir("refuse-elsewhere");
    write_png(&elsewhere.join("x.png"), 50, 8, 8);
    let ok = f.made("ok.png", 51);
    std::fs::write(f.dir.join("notes.png"), b"not an image").unwrap();
    let smart = f.s.execute("album.createSmart", &json!({"name": "Rated", "rules": {"rating": 1}})).unwrap()["id"].as_u64().unwrap();
    let empty = album(&mut f.s, "Empty", &[]);
    let set = f.s.execute("album.create", &json!({"name": "Trips", "folder": true})).unwrap()["id"].as_u64().unwrap();
    std::fs::create_dir_all(f.dir.join("sub")).unwrap();
    let outside = format!("sub/../../{}/x.png", elsewhere.file_name().unwrap().to_string_lossy());
    let gone = album(&mut f.s, "Gone", &[f.photo]);
    f.s.execute("album.delete", &json!({"id": gone.0})).unwrap();
    let from = f.photo.0.to_string();
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut cases = vec![
        (json!({"path": elsewhere.join("x.png"), "from": from}), "not in the folder"),
        (json!({"path": f.dir.join(&outside), "from": from}), "not in the folder"),
        (json!({"path": "ok.png", "from": from}), "absolute"),
        (json!({"path": f.dir.join("missing.png"), "from": from}), "can't be found"),
        (json!({"path": f.dir.join("notes.png"), "from": from}), "could not be added"),
        (json!({"path": f.dir.join("beach.png"), "from": from}), "own original"),
        (json!({"path": ok, "from": "999999"}), "not in the catalog"),
        (json!({"path": ok, "from": "beach"}), "not an id"),
        (json!({"path": ok}), "from"),
        (json!({"from": from}), "path"),
        (json!({"path": ok, "from": from, "stack": "yes"}), "stack"),
        (json!({"path": ok, "from": from, "album": smart}), "can't hold photos"),
        (json!({"path": ok, "from": from, "album": set}), "can't hold photos"),
        (json!({"path": ok, "from": from, "album": empty.0}), "doesn't hold"),
        (json!({"path": ok, "from": from, "album": gone.0}), "no album"),
        (json!({"path": ok, "from": from, "album": "x"}), "not an id"),
    ];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(elsewhere.join("x.png"), f.dir.join("link.png")).unwrap();
        cases.push((json!({"path": f.dir.join("link.png"), "from": from}), "not in the folder"));
    }
    let photos = f.s.catalog.len();
    let undo = f.s.undo.len();
    for (p, needle) in cases {
        let e = f.add(p.clone()).unwrap_err();
        assert!(e.contains(needle), "{p}: {e}");
        assert_eq!((f.s.catalog.len(), f.s.undo.len()), (photos, undo), "{p}: nothing added");
    }
    // a photo in Recently Deleted is not in the library
    f.s.execute("photo.delete", &json!({"ids": [f.photo.0]})).unwrap();
    let photos = f.s.catalog.len();
    let e = f.add(json!({"path": ok, "from": from})).unwrap_err();
    assert!(e.contains("not in the catalog"), "{e}");
    assert_eq!(f.s.catalog.len(), photos);
    let _ = std::fs::remove_dir_all(&elsewhere);
}

/// Adding a file the library has gives that photo back: `stack` and `album` still apply, nothing
/// is listed twice, and a file the tool wrote over is read again (as Reload from Disk does),
/// keeping the photo's id, settings, stack and albums.
#[test]
fn library_add_again_reuses_the_photo_and_reads_a_changed_file() {
    let mut f = Fixture::new("again");
    let made = f.made("beach-out.png", 60);
    let from = f.photo.0.to_string();
    let first = f.add(json!({"path": made, "from": from})).unwrap();
    let new = photo_of(&first);

    let r = f.add(json!({"path": made, "from": from, "stack": true, "album": f.trip.0})).unwrap();
    assert_eq!((photo_of(&r), r["added"].as_bool(), r["reloaded"].as_bool()), (new, Some(false), Some(false)), "{r}");
    let trip = f.trip;
    let count = |s: &Session| {
        let st = s.catalog.stack_of(new).map(|st| st.photos.iter().filter(|p| **p == new).count());
        let al = s.catalog.album(trip).map(|a| a.photos.iter().filter(|p| **p == new).count());
        (st, al)
    };
    assert_eq!(count(&f.s), (Some(1), Some(1)), "stacked and in the album once");
    let undo = f.s.undo.len();
    let r = f.add(json!({"path": made, "from": from, "stack": true, "album": f.trip.0})).unwrap();
    assert_eq!((r["added"].as_bool(), r["reloaded"].as_bool()), (Some(false), Some(false)));
    assert_eq!(count(&f.s), (Some(1), Some(1)), "still once");
    assert_eq!(f.s.undo.len(), undo, "nothing changed, no undo step");

    // the tool writes over its earlier result
    f.s.execute("develop.set", &json!({"ids": [new.0], "control": "light.exposure", "value": 0.5})).unwrap();
    let stack = f.s.catalog.stack_of(new).unwrap().id;
    write_png(&made, 61, 48, 30);
    let r = f.add(json!({"path": made, "from": from})).unwrap();
    assert_eq!((photo_of(&r), r["added"].as_bool(), r["reloaded"].as_bool()), (new, Some(false), Some(true)), "{r}");
    let ph = f.s.catalog.photo(new).unwrap();
    assert_eq!((ph.width, ph.height), (48, 30), "read again");
    assert_eq!(ph.file_size, std::fs::metadata(&made).unwrap().len());
    let v = f.s.execute("photo.inspect", &json!({"id": new.0})).unwrap();
    assert_eq!(v["develop"]["light"]["exposure"], 0.5, "its settings stay");
    assert_eq!(f.s.catalog.stack_of(new).map(|s| s.id), Some(stack), "its stack stays");
    assert!(f.s.catalog.album(f.trip).unwrap().photos.contains(&new), "its album stays");
}

/// A `program.end` hook runs on a worker: its `library.add` goes to the session's thread.
#[test]
fn library_add_from_a_worker_goes_through_the_session_thread() {
    let mut f = Fixture::new("relay");
    let made = f.made("beach-out.png", 70);
    let (mut host, rx) = crate::cmd::plugins::relay_host(&f.s);
    let p = json!({"path": made, "from": f.photo.0.to_string(), "stack": true});
    let worker = std::thread::spawn(move || host.library_add(&p));
    rx.recv().unwrap().answer(&mut f.s);
    let r = worker.join().unwrap().unwrap();
    assert_eq!(r["added"], true);
    assert!(f.s.catalog.stack_of(photo_of(&r)).is_some(), "stacked by the session");
}

/// FX-144: a relayed request (a `program.end` hook, a job) is answered only in the library its
/// call started in. Photo ids are per library: after another library is opened, the same number
/// names one of its photos, which the plug-in's metadata, crop or `library.add` must not reach.
/// Before, the request was answered against whichever library was open by then.
#[test]
fn a_relayed_request_never_reaches_another_library() {
    let root = temp_dir("relay-switch");
    let mut s = Session::new().with_fs();
    s.open_library(root.join("a"), true).unwrap();
    let id = s.visible_cloned()[0];
    let (mut from_a, rx) = crate::cmd::plugins::relay_host(&s);
    s.open_library(root.join("b"), true).unwrap();
    let title = |s: &Session| s.catalog.photo(id).map(|p| p.meta.title.clone());
    let before = title(&s);
    assert!(before.is_some(), "the same number names a photo of library B");
    let params = json!({"ids": [id.0.to_string()], "title": "set by a plug-in call from A"});
    let p = params.clone();
    let worker = std::thread::spawn(move || from_a.set_metadata(&p));
    rx.recv().unwrap().answer(&mut s);
    let err = worker.join().unwrap().unwrap_err();
    assert!(err.contains("has been closed"), "{err}");
    assert_eq!(title(&s), before, "B's photo is untouched");
    // a call started in the library open now is answered as before
    let (mut from_b, rx) = crate::cmd::plugins::relay_host(&s);
    let worker = std::thread::spawn(move || from_b.set_metadata(&params));
    rx.recv().unwrap().answer(&mut s);
    worker.join().unwrap().unwrap();
    assert_eq!(title(&s).as_deref(), Some("set by a plug-in call from A"));
    let _ = std::fs::remove_dir_all(&root);
}

/// A file reached through a link inside the photo's folder is added under the path the folder's
/// own files have, so adding it again by that path finds the same photo.
#[cfg(unix)]
#[test]
fn library_add_files_a_linked_path_under_the_folder_s_own_spelling() {
    let mut f = Fixture::new("spelling");
    let made = f.made("DxO/beach-out.png", 80);
    std::os::unix::fs::symlink(f.dir.join("DxO"), f.dir.join("alias")).unwrap();
    let from = f.photo.0.to_string();
    let r = f.add(json!({"path": f.dir.join("alias/beach-out.png"), "from": from})).unwrap();
    let new = photo_of(&r);
    let path = match &f.s.catalog.photo(new).unwrap().source {
        lcc_catalog::Source::File { path } => path.clone(),
        other => panic!("a file: {other:?}"),
    };
    assert_eq!(Path::new(&path), made, "filed under the folder's own path");
    let r = f.add(json!({"path": made, "from": from})).unwrap();
    assert_eq!((photo_of(&r), r["added"].as_bool()), (new, Some(false)), "the same photo, not a second one: {r}");
}

/// A result the user deleted comes back from Recently Deleted when the tool makes it again, and
/// is read again when the tool wrote over it.
#[test]
fn library_add_brings_a_deleted_result_back_and_reads_it_again() {
    let mut f = Fixture::new("restore");
    let made = f.made("beach-out.png", 90);
    let from = f.photo.0.to_string();
    let new = photo_of(&f.add(json!({"path": made, "from": from})).unwrap());
    f.s.execute("photo.delete", &json!({"ids": [new.0]})).unwrap();
    assert!(!f.s.catalog.photo(new).unwrap().in_library(), "in Recently Deleted");
    write_png(&made, 91, 48, 30);
    let r = f.add(json!({"path": made, "from": from})).unwrap();
    assert_eq!((photo_of(&r), r["added"].as_bool(), r["reloaded"].as_bool()), (new, Some(true), Some(true)), "{r}");
    let ph = f.s.catalog.photo(new).unwrap();
    assert!(ph.in_library(), "back in the library");
    assert_eq!((ph.width, ph.height), (48, 30), "read again");
}

/// What a `library.add` that failed half-way did is undone, leaving no redo step behind.
#[test]
fn a_failed_library_add_takes_back_what_it_did() {
    let mut f = Fixture::new("take-back");
    let made = f.made("beach-out.png", 95);
    let photos = f.s.catalog.photos().filter(|p| p.in_library()).count();
    let undo = f.s.undo.len();
    let r = f.s.execute("library.import", &json!({"paths": [made.to_string_lossy()]})).unwrap();
    let new = PhotoId(r["imported"][0].as_u64().unwrap());
    f.s.execute("album.addPhotos", &json!({"id": f.trip.0, "ids": [new.0]})).unwrap();
    let steps = f.s.undo.len() - undo;
    crate::cmd::plugin_library::take_back(&mut f.s, steps).unwrap();
    assert_eq!(f.s.catalog.photos().filter(|p| p.in_library()).count(), photos, "the import is undone");
    assert!(!f.s.catalog.album(f.trip).unwrap().photos.contains(&new), "the album is as it was");
    assert_eq!((f.s.undo.len(), f.s.redo.len()), (undo, 0), "no step left to undo or redo");
    assert!(made.exists(), "the tool's file stays on disk");
}

/// With the undo history full (it keeps the last 1000 steps), an add is still one undo step, and
/// undoing it takes the whole add back.
#[test]
fn library_add_is_one_undo_step_when_the_undo_history_is_full() {
    let mut f = Fixture::new("full-undo");
    for i in 0..1001 {
        f.s.execute("develop.set", &json!({"ids": [f.photo.0], "control": "light.exposure", "value": (i % 7) as f64 * 0.1})).unwrap();
    }
    let full = f.s.undo.len();
    let made = f.made("beach-out.png", 97);
    let r = f.add(json!({"path": made, "from": f.photo.0, "stack": true, "album": f.trip.0})).unwrap();
    let new = photo_of(&r);
    assert_eq!(f.s.undo.last().map(|e| e.label.as_str()), Some("Add from Plug-in"));
    assert!(f.s.undo.len() < full, "the add's steps are folded into one: {} of {full}", f.s.undo.len());
    f.s.execute("edit.undo", &json!({})).unwrap();
    assert!(f.s.catalog.photo(new).is_none_or(|p| !p.in_library()), "one undo takes the add back");
    assert!(!f.s.catalog.album(f.trip).unwrap().photos.contains(&new));
}

/// An add whose import stacks the file by its own link (`xmpMM:DerivedFrom`, as Edit In writes)
/// folds that into its own undo step and leaves the user's last step alone.
#[test]
fn library_add_leaves_the_user_s_last_undo_step_alone() {
    let mut f = Fixture::new("own-step");
    // a TIFF Edit In wrote, copied: the copy keeps its link to beach.png
    f.s.workflow = crate::cmd::actions::Workflow::in_dir(Some(f.dir.join("settings")));
    let r = f.s.execute("photo.editIn", &json!({"id": f.photo.0, "bitDepth": 8})).unwrap();
    let made = f.dir.join("beach-out.tif");
    std::fs::copy(r["path"].as_str().unwrap(), &made).unwrap();
    f.s.execute("develop.set", &json!({"ids": [f.photo.0], "control": "light.exposure", "value": 1.0})).unwrap();
    let before: Vec<String> = f.s.undo.iter().map(|e| e.label.clone()).collect();

    let new = photo_of(&f.add(json!({"path": made, "from": f.photo.0})).unwrap());
    assert!(f.s.catalog.stack_of(new).is_some_and(|st| st.photos.contains(&f.photo)), "the import stacked it by its link");
    let after: Vec<String> = f.s.undo.iter().map(|e| e.label.clone()).collect();
    assert_eq!(after, [before, vec!["Add from Plug-in".to_string()]].concat(), "one step of its own after the user's");
    f.s.execute("edit.undo", &json!({})).unwrap();
    let v = f.s.execute("photo.inspect", &json!({"id": f.photo.0})).unwrap();
    assert_eq!(v["develop"]["light"]["exposure"], 1.0, "undoing the add keeps the user's edit");
}

/// `library.remove` moves the photos to Recently Deleted (files untouched), skips ids already
/// there, fails on an unknown id before anything changes, and undo brings them back.
#[test]
fn library_remove_soft_deletes_and_skips_deleted() {
    let dir = temp_dir("remove");
    write_png(&dir.join("a.png"), 1, 16, 16);
    write_png(&dir.join("b.png"), 2, 16, 16);
    let mut s = Session::new().with_fs();
    let a = import(&mut s, &dir.join("a.png"));
    let b = import(&mut s, &dir.join("b.png"));
    let file_of = |p: PhotoId| match &s.catalog.photo(p).unwrap().source {
        lcc_catalog::Source::File { path } => path.clone(),
        _ => panic!("a file"),
    };
    let (a_file, b_file) = (file_of(a), file_of(b));

    // unknown id: refused, nothing changes
    let e = SessionHost(&mut s).library_remove(&json!({"ids": [a.0.to_string(), "999999"]})).unwrap_err();
    assert!(e.contains("999999"), "{e}");
    assert!(s.catalog.photo(a).unwrap().in_library());

    // both go to Recently Deleted; one asked again is skipped
    let r = SessionHost(&mut s).library_remove(&json!({"ids": [a.0.to_string(), b.0.to_string()]})).unwrap();
    assert_eq!(r, json!({"removed": 2, "skipped": 0}));
    assert!(!s.catalog.photo(a).unwrap().in_library());
    let r = SessionHost(&mut s).library_remove(&json!({"ids": [a.0.to_string(), b.0.to_string()]})).unwrap();
    assert_eq!(r, json!({"removed": 0, "skipped": 2}));
    // the files are untouched
    assert!(std::path::Path::new(&a_file).is_file() && std::path::Path::new(&b_file).is_file());
    // undo brings them back
    s.undo_step().unwrap();
    assert!(s.catalog.photo(a).unwrap().in_library() && s.catalog.photo(b).unwrap().in_library());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A module whose manifest is `manifest` and whose every call replies `reply` (as the host's
/// `{"ok": value}` value).
fn reply_module(manifest: &str, reply: &str) -> Vec<u8> {
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let (m, r) = (esc(manifest), esc(reply));
    let src = format!(
        r#"(module
  (memory (export "memory") 2)
  (data (i32.const 16) "{m}") (data (i32.const 32768) "{r}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param i32 i32) (result i64) (i64.or (i64.shl (i64.const {rl}) (i64.const 32)) (i64.const 32768))))"#,
        ml = manifest.len(),
        rl = reply.len()
    );
    wat::parse_str(&src).unwrap()
}

/// The `beforeImport` hook of `library.import` replaces and skips files: the replacement is
/// checked (it becomes the import), a skip is reported in `skippedByPlugin`, and a plug-in's own
/// `library.add` output (the same command with `pluginHooks: false`) is never asked.
#[test]
fn before_import_hook_replaces_and_skips_on_library_import() {
    use crate::cmd::plugins::{TEST_PLUGINS, use_in_memory_manager};
    let _guard = TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(true));
    let dir = temp_dir("before-import");
    write_png(&dir.join("first.png"), 1, 16, 16);
    write_png(&dir.join("second.png"), 2, 16, 16);
    write_png(&dir.join("third.png"), 3, 16, 16);
    let mut s = Session::new().with_fs();
    use_in_memory_manager();

    // every file is replaced by conv.png (in a folder it may read): one photo, imported from it
    // (each replacement stands for one file: the others import as they are)
    let conv = temp_dir("before-import-conv");
    write_png(&conv.join("conv.png"), 9, 16, 16);
    let fs = json!([{"path": dir.display().to_string()}, {"path": conv.display().to_string()}]);
    let manifest = json!({"id": "t.before", "name": "B", "version": "1.0.0", "requires": ["beforeImport"], "hooks": {"beforeImport": true},
        "permissions": {"fs": fs}})
    .to_string();
    let manifest = manifest.as_str();
    let grant: lcc_plugins::Permissions = serde_json::from_value(json!({"fs": fs})).unwrap();
    let reply = json!({"replace": conv.join("conv.png").display().to_string()}).to_string();
    install_all(&[(reply_module(manifest, &reply), grant.clone())]);

    let r = s.execute("library.import", &json!({"paths": [dir.join("first.png").display().to_string()]})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
    let file = match &s.catalog.photo(PhotoId(r["imported"][0].as_u64().unwrap())).unwrap().source {
        lcc_catalog::Source::File { path } => path.clone(),
        _ => panic!("a file"),
    };
    assert!(file.ends_with("conv.png"), "{file}");

    // skip: nothing is asked again (nothing to import now, and no error)
    let reply = r#"{"skip":true}"#.to_string();
    install_all(&[(reply_module(manifest, &reply), grant.clone())]);
    let r = s.execute("library.import", &json!({"paths": [dir.display().to_string()]})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(0), "{r}");
    assert_eq!(r["skippedByPlugin"], 3, "{r}");

    // a plug-in's own output (pluginHooks: false) is not asked: the same module active, still imports
    let r = s.execute("library.import", &json!({"paths": [dir.join("second.png").display().to_string()], "pluginHooks": false})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");

    // a bad replacement (the reply names a missing file) is logged and the original imports
    let reply = r#"{"replace":"/nowhere/no.png"}"#.to_string();
    install_all(&[(reply_module(manifest, &reply), grant.clone())]);
    let r = s.execute("library.import", &json!({"paths": [dir.join("third.png").display().to_string()]})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");

    // a file the plug-in may not read is never imported in the file's place (nor moved away)
    let elsewhere = temp_dir("before-import-elsewhere");
    write_png(&elsewhere.join("private.png"), 7, 16, 16);
    write_png(&dir.join("fourth.png"), 4, 16, 16);
    let reply = json!({"replace": elsewhere.join("private.png").display().to_string()}).to_string();
    install_all(&[(reply_module(manifest, &reply), grant.clone())]);
    let r = s.execute("library.import", &json!({"paths": [dir.join("fourth.png").display().to_string()]})).unwrap();
    assert!(file_of(&s, &r).ends_with("fourth.png"), "the file itself: {r}");
    assert!(elsewhere.join("private.png").exists());
    let _ = std::fs::remove_dir_all(&elsewhere);
    let _ = std::fs::remove_dir_all(&conv);
    s.execute("plugin.uninstall", &json!({"id": "t.before"})).unwrap();
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(false));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A module whose every call sends `request` to the host and answers with the host's reply.
fn forward_module(manifest: &str, request: &str) -> Vec<u8> {
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let src = format!(
        r#"(module
  (import "host" "call" (func $call (param i32 i32) (result i32)))
  (import "host" "response" (func $response (param i32)))
  (memory (export "memory") 2)
  (data (i32.const 16) "{m}") (data (i32.const 8192) "{r}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param i32 i32) (result i64) (local $n i32)
    (local.set $n (call $call (i32.const 8192) (i32.const {rl})))
    (call $response (i32.const 16384))
    (i64.or (i64.shl (i64.extend_i32_u (local.get $n)) (i64.const 32)) (i64.const 16384))))"#,
        m = esc(manifest),
        r = esc(request),
        ml = manifest.len(),
        rl = request.len()
    );
    wat::parse_str(&src).unwrap()
}

/// A `beforeImport` plug-in `id` answering `reply` (as the host's `{"ok": value}` value), with
/// folder `root` (writable) asked for and granted when given.
fn hook_plugin(id: &str, reply: &Value, root: Option<&Path>) -> (Vec<u8>, lcc_plugins::Permissions) {
    let fs: Vec<Value> = root.into_iter().map(|r| json!({"path": r.display().to_string(), "write": true})).collect();
    hook_plugin_fs(id, reply, Value::Array(fs))
}

/// [`hook_plugin`] with the folders `fs` (`[{path, write?}]`) asked for and granted.
fn hook_plugin_fs(id: &str, reply: &Value, fs: Value) -> (Vec<u8>, lcc_plugins::Permissions) {
    let manifest = json!({"id": id, "name": id, "version": "1.0.0", "requires": ["beforeImport", "importFiles"],
        "hooks": {"beforeImport": true}, "permissions": {"fs": fs}})
    .to_string();
    let grant = serde_json::from_value(json!({"fs": fs})).unwrap();
    (reply_module(&manifest, &reply.to_string()), grant)
}

/// Installs plug-ins `(bytes, grant)` in the process-wide manager, as the user would.
fn install_all(plugins: &[(Vec<u8>, lcc_plugins::Permissions)]) {
    let mut g = crate::cmd::plugins::manager();
    let m = g.get_or_insert_with(lcc_plugins::Manager::in_memory);
    for (bytes, grant) in plugins {
        m.install_bytes_by_user(bytes, Some(grant.clone()), false).unwrap();
    }
}

fn uninstall_all(ids: &[&str]) {
    let mut g = crate::cmd::plugins::manager();
    let m = g.get_or_insert_with(lcc_plugins::Manager::in_memory);
    for id in ids {
        let _ = m.uninstall(id);
    }
}

fn file_of(s: &Session, r: &Value) -> String {
    let id = PhotoId(r["imported"][0].as_u64().unwrap_or_else(|| panic!("one imported: {r}")));
    match &s.catalog.photo(id).unwrap().source {
        lcc_catalog::Source::File { path } => path.clone(),
        _ => panic!("a file"),
    }
}

/// Every plug-in with the `beforeImport` hook is asked, in order, each about the file the one
/// before left: the last replacement is imported, a later "as is" keeps the earlier one, a later
/// skip leaves the file out.
#[test]
fn before_import_hooks_chain_in_order() {
    use crate::cmd::plugins::{TEST_PLUGINS, use_in_memory_manager};
    let _guard = TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(true));
    use_in_memory_manager();
    let dir = temp_dir("before-chain");
    for (n, name) in ["first.png", "a.png", "b.png", "second.png", "third.png"].iter().enumerate() {
        write_png(&dir.join(name), n as u8 * 30, 16, 16);
    }
    let at = |n: &str| dir.join(n).display().to_string();
    let mut s = Session::new().with_fs();
    let a = hook_plugin("t.chain.a", &json!({"replace": at("a.png")}), Some(&dir));
    install_all(&[a, hook_plugin("t.chain.b", &json!({"replace": at("b.png")}), Some(&dir))]);
    let r = s.execute("library.import", &json!({"paths": [at("first.png")]})).unwrap();
    assert!(file_of(&s, &r).ends_with("b.png"), "the last answer wins: {r}");

    // the second as is: the first one's replacement
    install_all(&[hook_plugin("t.chain.b", &json!({}), Some(&dir))]);
    let r = s.execute("library.import", &json!({"paths": [at("second.png")]})).unwrap();
    assert!(file_of(&s, &r).ends_with("a.png"), "an earlier answer stands: {r}");

    // the second skips
    install_all(&[hook_plugin("t.chain.b", &json!({"skip": true}), None)]);
    let r = s.execute("library.import", &json!({"paths": [at("third.png")]})).unwrap();
    assert_eq!(r["skippedByPlugin"], 1, "{r}");
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(0), "{r}");
    uninstall_all(&["t.chain.a", "t.chain.b"]);
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(false));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A replacement that is gone by the time the import reads it (here a later plug-in removed it)
/// never fails the import: the file the import found is imported.
#[test]
fn a_replacement_that_vanishes_imports_the_original() {
    use crate::cmd::plugins::{TEST_PLUGINS, use_in_memory_manager};
    let _guard = TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(true));
    use_in_memory_manager();
    let dir = temp_dir("before-vanish");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    write_png(&dir.join("first.png"), 1, 16, 16);
    write_png(&work.join("gone.png"), 2, 16, 16);
    let gone = work.join("gone.png").display().to_string();
    let replaces = hook_plugin("t.vanish.a", &json!({"replace": gone}), Some(&work));
    // the second removes the first one's answer and keeps it ("as is")
    let manifest = json!({"id": "t.vanish.b", "name": "B", "version": "1.0.0", "requires": ["beforeImport", "importFiles"],
        "hooks": {"beforeImport": true}, "permissions": {"fs": [{"path": work.display().to_string(), "write": true}]}})
    .to_string();
    let remove = json!({"method": "fs.remove", "params": {"path": gone}}).to_string();
    let grant = serde_json::from_value(json!({"fs": [{"path": work.display().to_string(), "write": true}]})).unwrap();
    install_all(&[replaces, (forward_module(&manifest, &remove), grant)]);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [dir.join("first.png").display().to_string()]})).unwrap();
    assert!(!work.join("gone.png").exists(), "the second plug-in removed it");
    assert!(file_of(&s, &r).ends_with("first.png"), "{r}");
    assert!(r["failed"].as_array().is_some_and(Vec::is_empty), "{r}");
    uninstall_all(&["t.vanish.a", "t.vanish.b"]);
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(false));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A temporary replacement: in a copying import its copy is catalogued and the file deleted once
/// the afterImport hooks (told where the photo came from) have run, and the import's scratch
/// folder is gone; an import that adds files where they are refuses it (the original imports,
/// the replacement stays), and so does a plug-in that may not write where it is.
#[test]
fn temporary_replacements_are_cleaned_up_after_a_copying_import() {
    use crate::cmd::plugins::{TEST_PLUGINS, use_in_memory_manager};
    let _guard = TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(true));
    use_in_memory_manager();
    let dir = temp_dir("before-temporary");
    let (src, work, lib, runs) = (dir.join("src"), dir.join("work"), dir.join("lib"), dir.join("runs"));
    for d in [&src, &work, &runs] {
        std::fs::create_dir_all(d).unwrap();
    }
    write_png(&src.join("first.png"), 1, 16, 16);
    write_png(&src.join("second.png"), 2, 16, 16);
    write_png(&work.join("conv.png"), 3, 16, 16);
    crate::cmd::plugins::manager().get_or_insert_with(lcc_plugins::Manager::in_memory).set_runs_root(Some(runs.clone()));
    let conv = work.join("conv.png").display().to_string();
    let after = json!({"id": "t.temp.after", "name": "After", "version": "1.0.0", "requires": ["afterImport", "importFiles"],
        "hooks": {"afterImport": true}, "permissions": {}});
    install_all(&[
        hook_plugin("t.temp.conv", &json!({"replace": conv, "temporary": true}), Some(&work)),
        (echo_module(&after), lcc_plugins::Permissions::default()),
    ]);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let first = src.join("first.png").display().to_string();
    let r = s.execute("library.import", &json!({"paths": [first], "mode": "copy"})).unwrap();
    let stored = file_of(&s, &r);
    assert!(Path::new(&stored).starts_with(&lib) && Path::new(&stored).is_file(), "the copy is the library's: {stored}");
    assert!(!work.join("conv.png").exists(), "the temporary replacement is deleted");
    assert!(src.join("first.png").exists(), "the original is untouched");
    // the afterImport hook was told where it came from
    // (other tests' plug-ins may be installed in the process-wide manager too)
    let after = r["pluginResults"].as_array().and_then(|a| a.iter().find(|v| v["plugin"] == "t.temp.after")).unwrap_or_else(|| panic!("{r}"));
    let told = &after["ok"]["photos"][0]["import"];
    assert!(told["from"].as_str().is_some_and(|f| f.ends_with("conv.png")), "{r}");
    assert!(told["replacedFrom"].as_str().is_some_and(|f| f.ends_with("first.png")), "{r}");
    assert_eq!(told["sidecars"], json!([]));
    assert!(std::fs::read_dir(&runs).unwrap().next().is_none(), "the scratch folder is gone");

    // adding files where they are: a temporary replacement is refused, the original imports
    write_png(&work.join("conv.png"), 4, 16, 16);
    let second = src.join("second.png").display().to_string();
    let r = s.execute("library.import", &json!({"paths": [second], "mode": "add"})).unwrap();
    assert!(file_of(&s, &r).ends_with("second.png"), "{r}");
    assert!(work.join("conv.png").exists(), "never deleted when refused");

    // a plug-in that may only read there can't have it deleted
    install_all(&[hook_plugin_fs("t.temp.conv", &json!({"replace": conv, "temporary": true}), json!([{"path": work.display().to_string()}]))]);
    write_png(&src.join("third.png"), 5, 16, 16);
    let third = src.join("third.png").display().to_string();
    let r = s.execute("library.import", &json!({"paths": [third], "mode": "copy"})).unwrap();
    assert!(file_of(&s, &r).ends_with("third.png"), "the original's copy: {r}");
    assert!(work.join("conv.png").exists(), "not the plug-in's to delete");
    uninstall_all(&["t.temp.conv", "t.temp.after"]);
    crate::cmd::plugins::manager().get_or_insert_with(lcc_plugins::Manager::in_memory).set_runs_root(None);
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(false));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A replacement imports with the XMP sidecar of the file the import found (it is beside that
/// one, not beside the replacement in a folder of the plug-in's), and the afterImport hooks are
/// told about that sidecar.
#[test]
fn a_replacement_takes_the_originals_sidecar() {
    use crate::cmd::plugins::{TEST_PLUGINS, use_in_memory_manager};
    let _guard = TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(true));
    use_in_memory_manager();
    let dir = temp_dir("before-sidecar");
    let (src, work, lib) = (dir.join("src"), dir.join("work"), dir.join("lib"));
    for d in [&src, &work] {
        std::fs::create_dir_all(d).unwrap();
    }
    write_png(&src.join("shot.png"), 1, 16, 16);
    let xmp = r#"<x:xmpmeta xmlns:x='adobe:ns:meta/'><rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>
<rdf:Description rdf:about='' xmlns:xmp='http://ns.adobe.com/xap/1.0/'><xmp:Rating>4</xmp:Rating></rdf:Description></rdf:RDF></x:xmpmeta>"#;
    std::fs::write(src.join("shot.xmp"), xmp).unwrap();
    write_png(&work.join("conv.png"), 3, 16, 16);
    let conv = work.join("conv.png").display().to_string();
    let after = json!({"id": "t.side.after", "name": "After", "version": "1.0.0", "requires": ["afterImport", "importFiles"],
        "hooks": {"afterImport": true}, "permissions": {}});
    install_all(&[
        hook_plugin("t.side.conv", &json!({"replace": conv, "temporary": true}), Some(&work)),
        (echo_module(&after), lcc_plugins::Permissions::default()),
    ]);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let shot = src.join("shot.png").display().to_string();
    let r = s.execute("library.import", &json!({"paths": [shot], "mode": "copy"})).unwrap();
    let id = PhotoId(r["imported"][0].as_u64().unwrap_or_else(|| panic!("{r}")));
    assert_eq!(s.catalog.photo(id).unwrap().rating, 4, "the original's sidecar was read: {r}");
    let after = r["pluginResults"].as_array().and_then(|a| a.iter().find(|v| v["plugin"] == "t.side.after")).unwrap_or_else(|| panic!("{r}"));
    let told = &after["ok"]["photos"][0]["import"];
    assert!(told["replacedFrom"].as_str().is_some_and(|f| f.ends_with("shot.png")), "{r}");
    let sidecars: Vec<&str> = told["sidecars"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    assert!(sidecars.len() == 1 && sidecars[0].ends_with("shot.xmp"), "{r}");
    uninstall_all(&["t.side.conv", "t.side.after"]);
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(false));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A replacement that passed the checks but can't be imported (not the image it claims to be)
/// never fails the file: the file the import found is imported instead, the afterImport hooks
/// are told it was not replaced, and a temporary replacement is deleted all the same.
#[test]
fn a_replacement_that_fails_to_import_falls_back_to_the_original() {
    use crate::cmd::plugins::{TEST_PLUGINS, use_in_memory_manager};
    let _guard = TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(true));
    use_in_memory_manager();
    let dir = temp_dir("before-fallback");
    let (src, work, lib) = (dir.join("src"), dir.join("work"), dir.join("lib"));
    for d in [&src, &work] {
        std::fs::create_dir_all(d).unwrap();
    }
    write_png(&src.join("shot.png"), 1, 16, 16);
    std::fs::write(work.join("broken.png"), b"not a png at all").unwrap();
    let broken = work.join("broken.png").display().to_string();
    let after = json!({"id": "t.fall.after", "name": "After", "version": "1.0.0", "requires": ["afterImport", "importFiles"],
        "hooks": {"afterImport": true}, "permissions": {}});
    install_all(&[
        hook_plugin("t.fall.conv", &json!({"replace": broken, "temporary": true}), Some(&work)),
        (echo_module(&after), lcc_plugins::Permissions::default()),
    ]);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let shot = src.join("shot.png").display().to_string();
    let r = s.execute("library.import", &json!({"paths": [shot], "mode": "copy"})).unwrap();
    assert!(r["failed"].as_array().is_some_and(Vec::is_empty), "{r}");
    let stored = file_of(&s, &r);
    assert!(Path::new(&stored).starts_with(&lib) && stored.ends_with("shot.png"), "the original's copy: {stored}");
    assert!(!work.join("broken.png").exists(), "the temporary replacement is deleted");
    let after = r["pluginResults"].as_array().and_then(|a| a.iter().find(|v| v["plugin"] == "t.fall.after")).unwrap_or_else(|| panic!("{r}"));
    let told = &after["ok"]["photos"][0]["import"];
    assert!(told["from"].as_str().is_some_and(|f| f.ends_with("shot.png")) && told.get("replacedFrom").is_none(), "{r}");
    uninstall_all(&["t.fall.conv", "t.fall.after"]);
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(false));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The app's own Import (the hook asked batch by batch while the files stream in): a replacement
/// takes the original's sidecar, and one that fails to import falls back to the original.
#[test]
fn streamed_import_takes_the_originals_sidecar_and_falls_back() {
    use crate::cmd::plugins::{TEST_PLUGINS, use_in_memory_manager};
    let _guard = TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(true));
    use_in_memory_manager();
    let dir = temp_dir("before-streamed");
    let (src, work, lib) = (dir.join("src"), dir.join("work"), dir.join("lib"));
    for d in [&src, &work] {
        std::fs::create_dir_all(d).unwrap();
    }
    write_png(&src.join("shot.png"), 1, 16, 16);
    let xmp = r#"<x:xmpmeta xmlns:x='adobe:ns:meta/'><rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>
<rdf:Description rdf:about='' xmlns:xmp='http://ns.adobe.com/xap/1.0/'><xmp:Rating>3</xmp:Rating></rdf:Description></rdf:RDF></x:xmpmeta>"#;
    std::fs::write(src.join("shot.xmp"), xmp).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let after = json!({"id": "t.stream.after", "name": "After", "version": "1.0.0", "requires": ["afterImport", "importFiles"],
        "hooks": {"afterImport": true}, "permissions": {}});
    let run = |s: &mut Session, replacement: &Path| -> crate::import::ImportReport {
        let r = replacement.display().to_string();
        install_all(&[
            hook_plugin("t.stream.conv", &json!({"replace": r, "temporary": true}), Some(&work)),
            (echo_module(&after), lcc_plugins::Permissions::default()),
        ]);
        let p = json!({"paths": [src.join("shot.png").display().to_string()], "mode": "copy"});
        let req = crate::cmd::library::import_params(s, &p).unwrap();
        let mut job = crate::import::ImportJob::new(s, req.opts).unwrap();
        job.before_import = crate::cmd::plugins::before_import_hook(s, json!({"kind": "allPhotos"}), true);
        assert!(job.before_import.is_some());
        let files = job.expand(&[src.join("shot.png").display().to_string()]);
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut batches = Vec::new();
        job.prepare_stream(files, &cancel, |b| {
            batches.push(b);
            true
        });
        let mut out = crate::import::ImportReport::default();
        for b in batches {
            let rep = crate::import::commit_prepared(s, &job.opts, job.now(), b).unwrap();
            crate::import::remove_temporaries(&rep.temporaries);
            out.imported.extend(rep.imported);
            out.failed.extend(rep.failed);
            out.origins.extend(rep.origins);
        }
        out
    };

    // a replacement that imports: the original's sidecar is read and reported
    write_png(&work.join("conv.png"), 3, 16, 16);
    let r = run(&mut s, &work.join("conv.png"));
    assert_eq!(r.imported.len(), 1, "{:?}", r.failed);
    assert_eq!(s.catalog.photo(PhotoId(r.imported[0])).unwrap().rating, 3, "the original's sidecar");
    let o = &r.origins[0].1;
    assert!(o.replaced_from.as_deref().is_some_and(|f| f.ends_with("shot.png")), "{o:?}");
    assert!(o.sidecars.len() == 1 && o.sidecars[0].ends_with("shot.xmp"), "{o:?}");

    // one that can't be imported: the original is, and the replacement is deleted
    std::fs::write(work.join("broken.png"), b"not a png").unwrap();
    write_png(&src.join("shot.png"), 9, 16, 16);
    let r = run(&mut s, &work.join("broken.png"));
    assert!(r.failed.is_empty() && r.imported.len() == 1, "{:?}", r.failed);
    let o = &r.origins[0].1;
    assert!(o.from.ends_with("shot.png") && o.replaced_from.is_none(), "{o:?}");
    assert!(!work.join("broken.png").exists(), "the temporary replacement is deleted");
    uninstall_all(&["t.stream.conv", "t.stream.after"]);
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(false));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A raw whose replacement fails to copy falls back with its companion JPEG: the claim the
/// replacement made on the JPEG goes back, so a Move carries the original raw and its JPEG
/// together and the record points at the moved JPEG. The report warns of the fallback and the
/// afterImport hooks are told which replacement failed.
#[test]
fn a_failed_replacement_falls_back_with_the_raws_companion() {
    use crate::cmd::plugins::{TEST_PLUGINS, use_in_memory_manager};
    let _guard = TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(true));
    use_in_memory_manager();
    let dir = temp_dir("before-fallback-companion");
    let (src, work, lib) = (dir.join("src"), dir.join("work"), dir.join("lib"));
    for d in [&src, &work, &lib] {
        std::fs::create_dir_all(d).unwrap();
    }
    let dng = |title: &str| crate::tests_xmp::synthetic_dng_with(None, lcc_meta::Metadata { title: Some(title.into()), ..Default::default() });
    let (raw, jpg) = (src.join("IMG_0001.DNG"), src.join("IMG_0001.JPG"));
    std::fs::write(&raw, dng("original")).unwrap();
    write_png(&dir.join("pixels.png"), 7, 4, 4);
    let jpeg = lcc_codecs::encode_jpeg(
        &lcc_codecs::EncodeImage::new(2, 2, 3, lcc_codecs::Samples::U8(&[90u8; 12])),
        90,
        Default::default(),
        &Default::default(),
    )
    .unwrap();
    std::fs::write(&jpg, jpeg).unwrap();
    // the replacement: a good DNG whose copy fails ([`crate::import_move::Fault::FailWriteMarked`])
    let replacement = work.join("unwritable.DNG");
    std::fs::write(&replacement, dng("replacement")).unwrap();
    let after = json!({"id": "t.fallc.after", "name": "After", "version": "1.0.0", "requires": ["afterImport", "importFiles"],
        "hooks": {"afterImport": true}, "permissions": {}});
    install_all(&[
        hook_plugin("t.fallc.conv", &json!({"replace": replacement.display().to_string()}), Some(&work)),
        (echo_module(&after), lcc_plugins::Permissions::default()),
    ]);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    crate::import_move::inject(crate::import_move::Fault::FailWriteMarked);
    let r = s.execute(
        "library.import",
        &json!({"paths": [src.display().to_string()], "mode": "move", "destination": dir.join("Originals").display().to_string()}),
    );
    crate::import_move::inject(crate::import_move::Fault::None);
    let r = r.unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "the original raw only: {r}");
    assert!(r["failed"].as_array().is_some_and(Vec::is_empty), "{r}");
    let id = r["imported"][0].as_u64().unwrap();
    let p = s.catalog.photo(PhotoId(id)).unwrap();
    let companion = p.companion_jpeg.clone().unwrap_or_else(|| panic!("the companion travelled with the original: {r}"));
    assert!(Path::new(&companion).is_file() && !Path::new(&companion).starts_with(&src), "moved along: {companion}");
    assert!(!raw.exists() && !jpg.exists(), "both sources moved");
    assert!(replacement.is_file(), "a replacement that isn't temporary stays");
    assert_eq!(r["companions"][0]["raw"], id, "{r}");
    assert!(r["warnings"].as_array().is_some_and(|w| w.iter().any(|w| w["code"] == "replacementFailed" && w["photo"] == id)), "{r}");
    let after = r["pluginResults"].as_array().and_then(|a| a.iter().find(|v| v["plugin"] == "t.fallc.after")).unwrap_or_else(|| panic!("{r}"));
    let told = &after["ok"]["photos"][0]["import"];
    assert!(told["replacementFailed"].as_str().is_some_and(|f| f.ends_with("unwritable.DNG")) && told.get("replacedFrom").is_none(), "{r}");
    uninstall_all(&["t.fallc.conv", "t.fallc.after"]);
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(false));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A plug-in can't name another file the import found as a file's replacement (that one would
/// take the other's sidecar and, temporary, could be deleted): the reply is refused and each file
/// imports as itself, with its own sidecar.
#[test]
fn another_found_file_is_never_a_replacement() {
    use crate::cmd::plugins::{TEST_PLUGINS, use_in_memory_manager};
    let _guard = TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(true));
    use_in_memory_manager();
    let dir = temp_dir("before-sibling");
    let (src, lib) = (dir.join("src"), dir.join("lib"));
    std::fs::create_dir_all(&src).unwrap();
    let rating = |n: u8| {
        format!(
            "<x:xmpmeta xmlns:x='adobe:ns:meta/'><rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'><rdf:Description rdf:about='' xmlns:xmp='http://ns.adobe.com/xap/1.0/'><xmp:Rating>{n}</xmp:Rating></rdf:Description></rdf:RDF></x:xmpmeta>"
        )
    };
    write_png(&src.join("a.png"), 1, 16, 16);
    std::fs::write(src.join("a.xmp"), rating(4)).unwrap();
    write_png(&src.join("b.png"), 2, 16, 16);
    std::fs::write(src.join("b.xmp"), rating(2)).unwrap();
    // every file "replaced" with b.png, temporary: b.png is a file of this import
    let b = src.join("b.png").display().to_string();
    install_all(&[hook_plugin("t.sibling", &json!({"replace": b, "temporary": true}), Some(&src))]);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let r = s.execute("library.import", &json!({"paths": [src.display().to_string()], "mode": "copy"})).unwrap();
    let ids: Vec<u64> = r["imported"].as_array().map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default();
    assert_eq!(ids.len(), 2, "each file as itself: {r}");
    let mut ratings: Vec<(String, u8)> = ids.iter().map(|i| s.catalog.photo(PhotoId(*i)).unwrap()).map(|p| (p.file_name.clone(), p.rating)).collect();
    ratings.sort();
    assert_eq!(ratings, [("a.png".to_string(), 4), ("b.png".to_string(), 2)], "each with its own sidecar: {r}");
    assert!(src.join("b.png").is_file(), "never deleted as a temporary replacement");
    uninstall_all(&["t.sibling"]);
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(false));
    let _ = std::fs::remove_dir_all(&dir);
}

/// `library.import` from a plug-in: paths it may read, added with no plug-in's import hooks, the
/// user's selection left as it was; a regular album only.
#[test]
fn library_import_from_a_plugin_skips_the_hooks_and_keeps_the_selection() {
    use crate::cmd::plugins::{TEST_PLUGINS, use_in_memory_manager};
    let _guard = TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(true));
    use_in_memory_manager();
    let mut f = Fixture::new("library-import");
    let new = f.made("new/one.png", 40);
    // a hook that would skip everything: never asked about a plug-in's own import
    install_all(&[hook_plugin("t.import.skip", &json!({"skip": true}), None)]);
    let selection = f.s.selection.clone();
    let r = SessionHost(&mut f.s).library_import(&json!({"paths": [new.display().to_string()], "mode": "add", "album": f.trip.0})).unwrap();
    let id = PhotoId(r["imported"][0].as_str().and_then(|i| i.parse().ok()).unwrap_or_else(|| panic!("{r}")));
    assert!(f.s.catalog.photo(id).is_some());
    assert!(f.s.catalog.album(f.trip).unwrap().photos.contains(&id), "filed in the album");
    assert_eq!(f.s.selection, selection, "the selection is the user's");
    // again: a duplicate, nothing new
    let r = SessionHost(&mut f.s).library_import(&json!({"paths": [new.display().to_string()]})).unwrap();
    assert_eq!(r["imported"], json!([]), "{r}");
    // hostile: an unknown album, relative paths, a bad mode
    for p in [
        json!({"paths": [new.display().to_string()], "album": "999999"}),
        json!({"paths": ["one.png"]}),
        json!({"paths": [new.display().to_string()], "mode": "beam"}),
        json!({"paths": []}),
        json!({}),
    ] {
        assert!(SessionHost(&mut f.s).library_import(&p).is_err(), "{p}");
    }
    uninstall_all(&["t.import.skip"]);
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(false));
}

/// Plug-ins with the `beforeImport` hook are asked in the order they were installed (an update
/// keeps its place), not by id: the one installed last answers last.
#[test]
fn before_import_hooks_are_asked_in_install_order() {
    use crate::cmd::plugins::{TEST_PLUGINS, use_in_memory_manager};
    let _guard = TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(true));
    use_in_memory_manager();
    let dir = temp_dir("before-order");
    for (n, name) in ["first.png", "a.png", "b.png"].iter().enumerate() {
        write_png(&dir.join(name), n as u8 * 40, 16, 16);
    }
    let at = |n: &str| dir.join(n).display().to_string();
    install_all(&[
        hook_plugin("t.order.b", &json!({"replace": at("b.png")}), Some(&dir)),
        hook_plugin("t.order.a", &json!({"replace": at("a.png")}), Some(&dir)),
    ]);
    let order = || crate::cmd::plugins::manager().as_ref().map(lcc_plugins::Manager::before_import_plugins).unwrap_or_default();
    assert_eq!(order(), ["t.order.b", "t.order.a"]);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [at("first.png")]})).unwrap();
    assert!(file_of(&s, &r).ends_with("a.png"), "the one installed last answers last: {r}");
    // an update keeps its place
    install_all(&[hook_plugin("t.order.b", &json!({}), Some(&dir))]);
    assert_eq!(order(), ["t.order.b", "t.order.a"]);
    uninstall_all(&["t.order.a", "t.order.b"]);
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(false));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A moving import removes the file it reads: a replacement the plug-in may only read is
/// refused (the file the import found is moved, the replacement stays); one it may write is
/// moved in.
#[test]
fn a_moving_import_takes_only_a_replacement_the_plugin_may_write() {
    use crate::cmd::plugins::{TEST_PLUGINS, use_in_memory_manager};
    let _guard = TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(true));
    use_in_memory_manager();
    let dir = temp_dir("before-move");
    let (src, work, lib) = (dir.join("src"), dir.join("work"), dir.join("lib"));
    for d in [&src, &work] {
        std::fs::create_dir_all(d).unwrap();
    }
    write_png(&src.join("first.png"), 1, 16, 16);
    write_png(&src.join("second.png"), 2, 16, 16);
    write_png(&work.join("conv.png"), 3, 16, 16);
    let conv = work.join("conv.png").display().to_string();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    install_all(&[hook_plugin_fs("t.move.conv", &json!({"replace": conv}), json!([{"path": work.display().to_string()}]))]);
    let r = s.execute("library.import", &json!({"paths": [src.join("first.png").display().to_string()], "mode": "move"})).unwrap();
    assert!(file_of(&s, &r).ends_with("first.png"), "the file itself: {r}");
    assert!(work.join("conv.png").exists(), "a file it may only read is never moved away");
    install_all(&[hook_plugin("t.move.conv", &json!({"replace": conv}), Some(&work))]);
    let r = s.execute("library.import", &json!({"paths": [src.join("second.png").display().to_string()], "mode": "move"})).unwrap();
    assert!(file_of(&s, &r).ends_with("conv.png"), "its replacement: {r}");
    assert!(!work.join("conv.png").exists(), "moved into the library");
    uninstall_all(&["t.move.conv"]);
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(false));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A temporary answer never deletes the file the import found (a plug-in answering it back as
/// "temporary" is refused), nor the file the import goes on to read (a later plug-in naming an
/// earlier temporary replacement again).
#[test]
fn a_temporary_answer_never_deletes_the_original_or_the_file_imported() {
    use crate::cmd::plugins::{TEST_PLUGINS, use_in_memory_manager};
    let _guard = TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(true));
    use_in_memory_manager();
    let dir = temp_dir("before-keep");
    let (src, work, lib) = (dir.join("src"), dir.join("work"), dir.join("lib"));
    for d in [&src, &work] {
        std::fs::create_dir_all(d).unwrap();
    }
    for (n, f) in [src.join("first.png"), src.join("second.png"), work.join("a.png"), work.join("x.png"), work.join("y.png")].iter().enumerate() {
        write_png(f, n as u8 * 30, 16, 16);
    }
    let at = |p: PathBuf| p.display().to_string();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    // the second plug-in (which may write the source folder) answers the original back as temporary
    install_all(&[
        hook_plugin("t.keep.a", &json!({"replace": at(work.join("a.png"))}), Some(&work)),
        hook_plugin("t.keep.b", &json!({"replace": at(src.join("first.png")), "temporary": true}), Some(&src)),
    ]);
    let r = s.execute("library.import", &json!({"paths": [at(src.join("first.png"))], "mode": "copy"})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
    assert!(src.join("first.png").exists(), "the user's file is never deleted");
    assert!(work.join("a.png").exists(), "a replacement that isn't temporary stays");
    uninstall_all(&["t.keep.a", "t.keep.b"]);
    // a temporary x, replaced by y, then x again: x is imported, not deleted under it
    install_all(&[
        hook_plugin("t.keep.c", &json!({"replace": at(work.join("x.png")), "temporary": true}), Some(&work)),
        hook_plugin("t.keep.d", &json!({"replace": at(work.join("y.png"))}), Some(&work)),
        hook_plugin("t.keep.e", &json!({"replace": at(work.join("x.png"))}), Some(&work)),
    ]);
    let r = s.execute("library.import", &json!({"paths": [at(src.join("second.png"))], "mode": "copy"})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
    assert!(r["failed"].as_array().is_some_and(Vec::is_empty), "{r}");
    assert!(work.join("x.png").exists(), "the last answer isn't temporary: kept");
    uninstall_all(&["t.keep.c", "t.keep.d", "t.keep.e"]);
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(false));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A temporary replacement outside the scratch folder that the import doesn't catalogue (a
/// duplicate of a photo the library has) is deleted too.
#[test]
fn a_temporary_replacement_that_is_a_duplicate_is_deleted() {
    use crate::cmd::plugins::{TEST_PLUGINS, use_in_memory_manager};
    let _guard = TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(true));
    use_in_memory_manager();
    let dir = temp_dir("before-dup");
    let (src, work, lib) = (dir.join("src"), dir.join("work"), dir.join("lib"));
    for d in [&src, &work] {
        std::fs::create_dir_all(d).unwrap();
    }
    write_png(&src.join("same.png"), 3, 16, 16);
    write_png(&src.join("first.png"), 1, 16, 16);
    write_png(&work.join("conv.png"), 3, 16, 16);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    // the library has the replacement's content already
    s.execute("library.import", &json!({"paths": [src.join("same.png").display().to_string()], "mode": "copy"})).unwrap();
    let conv = work.join("conv.png").display().to_string();
    install_all(&[hook_plugin("t.dup.conv", &json!({"replace": conv, "temporary": true}), Some(&work))]);
    let r = s.execute("library.import", &json!({"paths": [src.join("first.png").display().to_string()], "mode": "copy"})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(0), "a duplicate: {r}");
    assert_eq!(r["duplicates"].as_array().map(Vec::len), Some(1), "{r}");
    assert!(!work.join("conv.png").exists(), "the temporary replacement is deleted");
    assert!(src.join("first.png").exists(), "the original is untouched");
    uninstall_all(&["t.dup.conv"]);
    crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|c| c.set(false));
    let _ = std::fs::remove_dir_all(&dir);
}
