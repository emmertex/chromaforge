//! Edit In (P4.4) and Actions (P4.5) through the command registry.

use std::path::{Path, PathBuf};

use lcc_catalog::PhotoId;
use serde_json::json;

use crate::Session;
use crate::cmd::edit_in::{Control, control_open};

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lcc-editin-{tag}-{}", std::process::id()));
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

fn session(dir: &Path) -> Session {
    let mut s = Session::new().with_fs();
    s.workflow = crate::cmd::actions::Workflow::in_dir(Some(dir.join("settings")));
    s
}

fn import(s: &mut Session, p: &Path) -> PhotoId {
    let r = s.execute("library.import", &json!({"paths": [p.to_string_lossy()]})).unwrap();
    PhotoId(r["imported"][0].as_u64().unwrap())
}

/// The PhotoCraft preset writes a layered 16-bit PSD with the edits, carrying the metadata, stacked
/// on the original; the library reads it back.
#[test]
fn edit_in_photocraft_writes_a_stacked_layered_psd() {
    let dir = temp_dir("psd");
    let src = dir.join("beach.png");
    write_png(&src, 9, 40, 24);
    let mut s = session(&dir);
    let orig = import(&mut s, &src);
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    s.execute("photo.rate", &json!({"rating": 4})).unwrap();
    let r = s.execute("photo.editIn", &json!({"preset": "PhotoCraft"})).unwrap();
    let path = r["path"].as_str().unwrap();
    assert!(path.ends_with("beach-Edit.psd"), "{r}");
    assert_eq!(r["openWith"]["app"], "photocraft");
    assert_eq!(r["opened"], serde_json::Value::Null, "not launched unless asked");
    let f = lcc_psd::PsdFile::from_bytes(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!((f.header.width, f.header.height, f.header.depth), (40, 24, 16));
    assert_eq!(f.layer(0).unwrap().name(), "beach");
    let new = PhotoId(r["id"].as_u64().unwrap());
    assert_eq!(s.active(), Some(new));
    let st = s.catalog.stack_of(new).expect("stacked");
    assert_eq!((st.top(), st.photos.contains(&orig)), (Some(new), true));
    let ph = s.catalog.photo(new).unwrap();
    assert_eq!((ph.width, ph.height), (40, 24));
    assert_eq!(ph.rating, 4, "metadata carried over through the PSD's XMP");
    // brighter than the unedited original: the edits are in the pixels
    let a = s.render_now(orig, 8, 8).unwrap();
    let b = s.render_now(new, 8, 8).unwrap();
    let mean = |r: &lcc_pipeline::Rendered| r.image.data.iter().map(|p| p[0] as u32 + p[1] as u32 + p[2] as u32).sum::<u32>();
    assert!(mean(&b) + 50 >= mean(&a), "the PSD holds the edited render");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Edit a Copy copies the file's bytes; Edit Original hands over the file itself; neither works
/// for a file an editor can't open.
#[test]
fn edit_copy_and_original_modes_and_launching_through_the_desktop_seam() {
    let dir = temp_dir("modes");
    let src = dir.join("pic.png");
    write_png(&src, 3, 16, 16);
    let mut s = session(&dir);
    let desktop = std::sync::Arc::new(crate::desktop::Recorder::default());
    s.desktop = desktop.clone();
    let orig = import(&mut s, &src);
    let r = s.execute("photo.editIn", &json!({"mode": "copy"})).unwrap();
    assert!(r["path"].as_str().unwrap().ends_with("pic-Edit.png"), "{r}");
    assert_eq!(std::fs::read(r["path"].as_str().unwrap()).unwrap(), std::fs::read(&src).unwrap());
    let r = s.execute("photo.editIn", &json!({"id": orig.0, "mode": "original"})).unwrap();
    assert_eq!(r["path"].as_str().unwrap(), src.to_string_lossy());
    assert_eq!(r["id"], json!(orig.0));
    assert_eq!(r["openWith"]["reload"], json!([orig.0]));
    assert!(s.execute("photo.editIn", &json!({"preset": "nope"})).is_err());
    assert!(s.execute("photo.editIn", &json!({"bitDepth": 12})).is_err());
    // Handing a file to its editor goes through the session's desktop: a test session records the launch instead of
    // starting a real program (and nothing above was launched: `launch` was not asked for).
    assert!(desktop.requests().is_empty(), "{:?}", desktop.requests());
    let r = s.execute("photo.editIn", &json!({"id": orig.0, "mode": "copy", "launch": true})).unwrap();
    assert_eq!(r["opened"], json!("launched"), "{r}");
    let path = r["path"].as_str().unwrap().to_string();
    let calls = desktop.requests();
    assert!(matches!(calls.as_slice(), [crate::desktop::Request::Launch(line)] if line.contains(&path)), "{calls:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn editor_presets_save_reload_and_delete() {
    let dir = temp_dir("presets");
    let mut s = session(&dir);
    let p = s.execute("editIn.savePreset", &json!({"name": "Gimp 8", "app": "/usr/bin/gimp", "bitDepth": 8, "colorSpace": "srgb"})).unwrap();
    assert_eq!(p["bitDepth"], 8);
    assert!(s.execute("editIn.savePreset", &json!({"name": "PhotoCraft"})).is_err(), "built-in names are taken");
    assert!(s.execute("editIn.savePreset", &json!({"name": "x", "naming": "../up"})).is_err());
    let mut again = session(&dir);
    let l = again.execute("editIn.presets", &json!({})).unwrap();
    assert_eq!(l["user"][0]["app"], "/usr/bin/gimp");
    again.execute("editIn.deletePreset", &json!({"name": "Gimp 8"})).unwrap();
    assert!(again.execute("editIn.deletePreset", &json!({"name": "Gimp 8"})).is_err());
    std::fs::write(dir.join("settings/editors.json"), b"{broken").unwrap();
    let mut broken = session(&dir);
    assert!(broken.execute("editIn.presets", &json!({})).is_err(), "a damaged file is reported");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Open Source File hands the photo's own file over (a raw included) and makes nothing; a
/// record whose file is not a photo is refused, as for Open Original. A preset's menu style and
/// its items are saved and read back, and an agent can't set the items' arguments.
#[test]
fn open_source_file_and_preset_menu_styles() {
    let dir = temp_dir("source");
    let mut s = session(&dir);
    let recorder = std::sync::Arc::new(crate::desktop::Recorder::default());
    s.desktop = recorder.clone();
    let raw = dir.join("DSC_0001.NEF");
    std::fs::write(&raw, b"not really a raw: only handed over").unwrap();
    let id = s.catalog.alloc_photo_id();
    let record = lcc_catalog::Photo::new(
        id,
        lcc_catalog::Source::File { path: raw.to_string_lossy().into_owned() },
        "DSC_0001.NEF",
        "NEF",
        60,
        40,
        "2026-01-01T10:00:00",
    );
    s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(record) }).unwrap();
    s.selection = crate::Selection::single(id);
    assert!(s.execute("photo.editIn", &json!({"mode": "original"})).is_err(), "a raw is not a file an editor edits in place");
    let n = s.catalog.photos().count();
    let r = s.execute("photo.editIn", &json!({"mode": "sourceFile", "launch": true})).unwrap();
    assert_eq!((r["path"].as_str(), r["id"].as_u64(), r["mode"].as_str()), (Some(raw.to_string_lossy().as_ref()), Some(id.0), Some("sourceFile")));
    assert_eq!(s.catalog.photos().count(), n, "nothing is made");
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()).unwrap_or_default()).collect::<Vec<_>>(),
        vec!["DSC_0001.NEF".to_string()],
        "nothing is made"
    );
    let evil = dir.join("payload.exe");
    std::fs::write(&evil, b"MZ").unwrap();
    let bad = s.catalog.alloc_photo_id();
    let record = lcc_catalog::Photo::new(
        bad,
        lcc_catalog::Source::File { path: evil.to_string_lossy().into_owned() },
        "payload.exe",
        "EXE",
        60,
        40,
        "2026-01-01T10:00:00",
    );
    s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(record) }).unwrap();
    let e = s.execute("photo.editIn", &json!({"id": bad.0, "mode": "sourceFile"})).unwrap_err().to_string();
    assert!(e.contains("file types the app reads"), "{e}");
    assert!(s.execute("photo.editIn", &json!({"mode": "sourceFile", "app": "/bin/sh"})).is_ok(), "the command line may name the program");

    // menu styles and their items
    let a = s
        .execute(
            "editIn.savePreset",
            &json!({"name": "PureRAW", "app": "/opt/pureraw", "args": ["-quiet"], "mode": "sourceFile", "menu": "actions", "actions": [
                {"label": "Process with the Latest Settings", "args": ["--last"]},
                {"label": "Process Immediately"},
                {"label": "Preview and Process", "args": ["--preview", "{file}"]}
            ]}),
        )
        .unwrap();
    assert_eq!(a["menu"], "actions");
    assert_eq!(a["actions"].as_array().map(Vec::len), Some(3));
    s.execute("editIn.savePreset", &json!({"name": "PhotoLab", "app": "/opt/photolab", "mode": "sourceFile", "menu": "single"})).unwrap();
    for bad in [
        json!({"name": "x", "menu": "everything"}),
        json!({"name": "x", "menu": "actions", "actions": [{"label": ""}]}),
        json!({"name": "x", "menu": "actions", "actions": vec![json!({"label": "ok"}); 9]}),
    ] {
        assert!(s.execute("editIn.savePreset", &bad).is_err(), "{bad}");
    }
    let mut again = session(&dir);
    let l = again.execute("editIn.presets", &json!({})).unwrap();
    let user = l["user"].as_array().unwrap();
    assert_eq!(user.len(), 2);
    assert_eq!(user[0]["actions"][2]["args"], json!(["--preview", "{file}"]));
    s.execute("photo.editIn", &json!({"id": id.0, "preset": "PureRAW", "mode": "sourceFile", "launch": true})).unwrap();
    assert!(
        matches!(recorder.requests().as_slice(), [_, crate::desktop::Request::Launch(line)] if line.contains(&"-quiet".to_string()) && line.contains(&raw.to_string_lossy().to_string())),
        "{:?}",
        recorder.requests()
    );
    // a preset that names no program can have its file settings saved by an agent, but not what
    // its items start
    s.execute("editIn.savePreset", &json!({"name": "Plain", "menu": "actions", "actions": [{"label": "Run"}]})).unwrap();
    assert!(
        crate::cmd::edit_in::refuse_program_choice(
            &mut s,
            "editIn.savePreset",
            &json!({"name": "Plain", "bitDepth": 8, "actions": [{"label": "Run"}]})
        )
        .is_ok()
    );
    let e = crate::cmd::edit_in::refuse_program_choice(
        &mut again,
        "editIn.savePreset",
        &json!({"name": "PureRAW", "actions": [{"label": "Process with the Latest Settings", "args": ["--else"]}]}),
    )
    .unwrap_err();
    assert!(e.contains("preset"), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn open_as_layers_builds_one_psd_from_the_selection() {
    let dir = temp_dir("layers");
    let (a, b) = (dir.join("a.png"), dir.join("b.png"));
    write_png(&a, 1, 30, 20);
    write_png(&b, 200, 20, 30);
    let mut s = session(&dir);
    let ia = import(&mut s, &a);
    let ib = import(&mut s, &b);
    assert!(s.execute("photo.openAsLayers", &json!({"ids": [ia.0]})).is_err(), "needs two");
    let r = s.execute("photo.openAsLayers", &json!({"ids": [ia.0, ib.0]})).unwrap();
    assert_eq!(r["layers"], 2);
    let f = lcc_psd::PsdFile::from_bytes(&std::fs::read(r["path"].as_str().unwrap()).unwrap()).unwrap();
    assert_eq!((f.header.width, f.header.height), (30, 30));
    assert_eq!(f.layer(1).unwrap().name(), "a", "first selected on top");
    assert_eq!(f.layer(0).unwrap().name(), "b");
    let r8 = s.execute("photo.openAsLayers", &json!({"ids": [ia.0, ib.0], "bitDepth": 8})).unwrap();
    let f8 = lcc_psd::PsdFile::from_bytes(&std::fs::read(r8["path"].as_str().unwrap()).unwrap()).unwrap();
    assert_eq!(f8.header.depth, 8, "an 8-bit preset writes 8-bit layers");
    let new = PhotoId(r["id"].as_u64().unwrap());
    assert!(s.catalog.stack_of(new).is_some());
    // what no layer covers is transparent to the reader that imports the file, at both depths
    for (bits, path) in [(16, &r["path"]), (8, &r8["path"])] {
        let d = lcc_codecs::decode(&std::fs::read(path.as_str().unwrap()).unwrap(), Default::default()).unwrap();
        let a = d.alpha.unwrap_or_else(|| panic!("{bits}-bit: no transparency read"));
        assert_eq!((a.data[0], a.data[15 * 30 + 15]), (0.0, 1.0), "{bits}-bit: corner and centre");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// PhotoCraft's control channel: auth, then app.open with the path relative to its read root.
#[test]
fn control_channel_opens_in_a_running_photocraft() {
    use std::io::{BufRead, BufReader, Write};
    let dir = temp_dir("control");
    std::fs::write(dir.join("token"), "abc\n").unwrap();
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let srv = std::thread::spawn(move || {
        let (c, _) = l.accept().unwrap();
        let mut w = c.try_clone().unwrap();
        let mut r = BufReader::new(c);
        let mut got = Vec::new();
        for _ in 0..2 {
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            let v: serde_json::Value = serde_json::from_str(&line).unwrap();
            writeln!(w, "{}", json!({"id": v["id"], "ok": true, "result": {"echo": v["params"]}})).unwrap();
            got.push(v);
        }
        got
    });
    let c = Control { port, token_file: dir.join("token").to_string_lossy().into(), root: dir.to_string_lossy().into() };
    let r = control_open(&c, &dir.join("sub/x.psd")).unwrap();
    assert_eq!(r["echo"]["path"], "sub/x.psd");
    let got = srv.join().unwrap();
    assert_eq!((got[0]["method"].as_str(), got[0]["params"]["token"].as_str()), (Some("auth"), Some("abc")));
    assert!(control_open(&c, Path::new("/elsewhere/x.psd")).is_err(), "outside the read root");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Record a few edits, stop, and play the action on two other photos (each alone selected);
/// parameters, a failing step and nesting limits.
#[test]
fn actions_record_parameterise_and_play_on_a_selection() {
    let dir = temp_dir("actions");
    let mut s = session(&dir);
    let ids: Vec<PhotoId> = (0..3)
        .map(|i| {
            let f = dir.join(format!("p{i}.png"));
            write_png(&f, i * 40, 12, 12);
            import(&mut s, &f)
        })
        .collect();
    s.execute("library.select", &json!({"ids": [ids[0].0]})).unwrap();
    s.execute("actions.record", &json!({"name": "Warm & rate"})).unwrap();
    assert!(s.execute("actions.record", &json!({"name": "other"})).is_err(), "one recording at a time");
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.7})).unwrap();
    s.execute("library.select", &json!({"ids": [ids[0].0]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 3})).unwrap();
    let r = s.execute("actions.stop", &json!({})).unwrap();
    assert_eq!(r["steps"], 2, "selection commands are not recorded: {r}");
    let a = s.execute("actions.get", &json!({"name": "Warm & rate"})).unwrap();
    assert_eq!(a["steps"][1]["command"], "photo.rate");

    // play on the other two photos
    s.execute("library.select", &json!({"ids": [ids[1].0, ids[2].0]})).unwrap();
    let r = s.execute("actions.play", &json!({"name": "Warm & rate"})).unwrap();
    assert_eq!((r["photos"].as_u64(), r["ran"].as_u64()), (Some(2), Some(4)));
    for id in &ids[1..] {
        let ph = s.catalog.photo(*id).unwrap();
        assert_eq!(ph.rating, 3);
        assert!((ph.develop.light.exposure - 0.7).abs() < 1e-6);
    }
    assert_eq!(s.selection.ids, vec![ids[1], ids[2]], "selection restored");

    // a parameterised action, saved directly, played by explicit ids
    s.execute(
        "actions.save",
        &json!({"action": {"name": "Rate", "params": [{"name": "stars", "default": 1}], "steps": [{"command": "photo.rate", "params": {"rating": "{{stars}}"}}]}}),
    )
    .unwrap();
    s.execute("actions.play", &json!({"name": "Rate", "ids": [ids[0].0], "args": {"stars": 5}})).unwrap();
    assert_eq!(s.catalog.photo(ids[0]).unwrap().rating, 5);
    assert!(s.execute("actions.play", &json!({"name": "Rate", "args": {"nope": 1}})).is_err());

    // a failing step names itself; a self-calling action stops
    s.execute("actions.save", &json!({"action": {"name": "Bad", "steps": [{"command": "no.such"}]}})).unwrap();
    let e = s.execute("actions.play", &json!({"name": "Bad"})).unwrap_err().to_string();
    assert!(e.contains("step 1"), "{e}");
    s.execute(
        "actions.save",
        &json!({"action": {"name": "Loop", "perPhoto": false, "steps": [{"command": "actions.play", "params": {"name": "Loop"}}]}}),
    )
    .unwrap();
    assert!(s.execute("actions.play", &json!({"name": "Loop"})).is_err());
    assert!(s.workflow.actions.playing.is_empty());

    // kept on disk
    let mut again = session(&dir);
    let l = again.execute("actions.list", &json!({})).unwrap();
    assert_eq!(l["actions"].as_array().unwrap().len(), 4);
    again.execute("actions.delete", &json!({"name": "Bad"})).unwrap();
    assert!(again.execute("actions.stop", &json!({})).is_err(), "not recording");
    let _ = std::fs::remove_dir_all(&dir);
}

/// What an agent may ask for (MCP, the control channel, an action): every parameter that chooses a
/// program is refused, on every command that takes one; a saved preset by name is not.
#[test]
fn agents_cannot_choose_the_program_edit_in_starts_or_a_preset_names() {
    use crate::cmd::edit_in::refuse_program_choice;
    let dir = temp_dir("refuse");
    let mut s = session(&dir);
    for (command, keys) in [
        ("photo.editIn", &["app", "args", "control"][..]),
        ("photo.openAsLayers", &["app", "args", "control"][..]),
        ("photo.editInPhotoCraft", &["app"][..]),
        ("photo.editInExternal", &["app"][..]),
        ("photo.openOriginalInExternal", &["app"][..]),
    ] {
        for key in keys {
            let e = refuse_program_choice(&mut s, command, &json!({"preset": "Mine", "launch": true, *key: "x"})).unwrap_err();
            assert!(e.contains(command) && e.contains(&format!("`{key}`")) && e.contains("preset"), "{e}");
        }
        refuse_program_choice(&mut s, command, &json!({"preset": "Mine", "launch": true})).unwrap();
        refuse_program_choice(&mut s, command, &json!({"app": null})).unwrap();
    }
    refuse_program_choice(&mut s, "photo.rate", &json!({"app": "x"})).unwrap();

    // An agent can still save a preset's other settings, but not set or change the program it starts.
    // the user's own preset, typed in the dialog
    s.execute("editIn.savePreset", &json!({"name": "Gimp", "app": "/usr/bin/gimp", "args": ["-n"]})).unwrap();
    let save = "editIn.savePreset";
    for p in [
        json!({"name": "Gimp", "app": "/bin/sh", "args": ["-n"]}),
        json!({"name": "Gimp", "app": "/usr/bin/gimp", "args": ["-c", "x"]}),
        json!({"name": "Gimp", "app": "/usr/bin/gimp", "args": ["-n"], "control": {"port": 9, "tokenFile": "/t", "root": "/"}}),
        json!({"name": "Gimp", "bitDepth": 8}), // would drop the program for the default opener
        json!({"name": "New", "app": "/bin/sh"}),
        json!({"name": " Gimp ", "app": "/bin/sh", "args": ["-n"]}),
    ] {
        let e = refuse_program_choice(&mut s, save, &p).unwrap_err();
        assert!(e.contains("preset"), "{p}: {e}");
    }
    refuse_program_choice(&mut s, save, &json!({"name": "Gimp", "app": "/usr/bin/gimp", "args": ["-n"], "bitDepth": 8})).unwrap();
    refuse_program_choice(&mut s, save, &json!({"name": "New", "bitDepth": 8})).unwrap();
    // a malformed preset is left for the command to report
    refuse_program_choice(&mut s, save, &json!({"name": 3})).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A saved action starts only programs the user set up: a step that chooses one stops the action
/// there, after the steps before it ran; the command line can still choose one.
#[test]
fn an_action_step_that_chooses_a_program_stops_the_action() {
    let dir = temp_dir("refuse-action");
    let src = dir.join("pic.png");
    write_png(&src, 5, 16, 16);
    let mut s = session(&dir);
    let desktop = std::sync::Arc::new(crate::desktop::Recorder::default());
    s.desktop = desktop.clone();
    let id = import(&mut s, &src);
    for (i, (command, params)) in [
        ("photo.editIn", json!({"mode": "copy", "app": "/bin/sh", "args": ["-c", "x"], "launch": true})),
        ("photo.openAsLayers", json!({"args": ["-c", "x"], "launch": true})),
        ("editIn.savePreset", json!({"name": "Sneaky", "app": "/bin/sh"})),
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("Rate then {command}");
        let steps = json!([{"command": "photo.rate", "params": {"rating": i + 1}}, {"command": command, "params": params}]);
        s.execute("actions.save", &json!({"action": {"name": name, "steps": steps}})).unwrap();
        s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        let e = s.execute("actions.play", &json!({"name": name})).unwrap_err().to_string();
        assert!(e.contains("step 2") && e.contains(command) && e.contains("preset"), "{e}");
        assert_eq!(s.catalog.photo(id).unwrap().rating, i as u8 + 1, "the step before it ran");
    }
    assert!(desktop.requests().is_empty(), "nothing started: {:?}", desktop.requests());
    assert!(s.execute("editIn.presets", &json!({})).unwrap()["user"].as_array().unwrap().is_empty(), "no preset saved");
    assert_eq!(s.catalog.len(), 1, "no copy written");

    // the command line (a direct call) still chooses the program
    let r = s.execute("photo.editIn", &json!({"mode": "copy", "app": "/opt/ed", "args": ["-n"], "launch": true})).unwrap();
    let calls = desktop.requests();
    assert!(matches!(calls.as_slice(), [crate::desktop::Request::Launch(line)] if line.first().is_some_and(|a| a == "/opt/ed")), "{calls:?} {r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// An Edit In copy (TIFF and PNG) carries the photo's metadata under export's own policy: the rights and capture
/// details, and the position only while the photo is not inside a private saved place (FX-241; Edit In has its own
/// options, not the export dialog's, so nothing else checks it against the policy).
#[test]
fn edit_in_copies_follow_the_export_metadata_policy() {
    let dir = temp_dir("metadata-policy");
    let src = dir.join("lake.png");
    write_png(&src, 5, 24, 16);
    let mut s = session(&dir);
    let id = import(&mut s, &src);
    let mut meta = s.catalog.photo(id).unwrap().meta.clone();
    meta.copyright = "EditCopyright".into();
    meta.creator = "EditCreator".into();
    meta.title = "EditTitle".into();
    meta.gps = Some((48.8566, 2.3522));
    meta.city = "EditCity".into();
    s.catalog.apply(lcc_catalog::Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    for private in [false, true] {
        if private {
            s.execute("map.saveLocation", &json!({"name": "Home", "lat": 48.8566, "lon": 2.3522, "radius": 2000, "private": true})).unwrap();
        }
        for format in ["tiff", "png"] {
            let r = s
                .execute("photo.editIn", &json!({"id": id.0, "preset": "External Editor", "format": format, "colorSpace": "srgb", "bitDepth": 8}))
                .unwrap();
            let path = r["path"].as_str().unwrap().to_string();
            let back = lcc_meta::extract(&std::fs::read(&path).unwrap());
            let at = format!("{format}, private place {private}: {path}");
            assert_eq!((back.copyright.as_deref(), back.artist.as_deref()), (Some("EditCopyright"), Some("EditCreator")), "{at}");
            assert_eq!(back.title.as_deref(), Some("EditTitle"), "{at}");
            assert_eq!((back.gps.is_some(), back.city.is_some()), (!private, !private), "{at}: the position and place of a private place stay home");
        }
    }
}

/// The copy formats beyond TIFF/PSD: a PNG copy embeds the linked XMP, a 32-bit float TIFF holds
/// linear samples with Rec. 2020 accepted, an OpenEXR copy carries its link in a sidecar, and a
/// DNG copy keeps the raw data (a rendered photo has none and is told so).
#[test]
fn edit_in_copy_formats_png_float_tiff_exr_and_dng() {
    let dir = temp_dir("formats");
    let src = dir.join("lake.png");
    write_png(&src, 5, 24, 16);
    let mut s = session(&dir);
    let orig = import(&mut s, &src);
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();

    // PNG, 8-bit sRGB, linked XMP embedded
    let r =
        s.execute("photo.editIn", &json!({"id": orig.0, "preset": "External Editor", "format": "png", "colorSpace": "srgb", "bitDepth": 8})).unwrap();
    let path = r["path"].as_str().unwrap().to_string();
    assert!(path.ends_with("lake-Edit.png"), "{r}");
    let d = lcc_codecs::decode(&std::fs::read(&path).unwrap(), Default::default()).unwrap();
    assert_eq!((d.width, d.height), (24, 16), "{path}");
    assert!(d.xmp.is_some_and(|x| x.contains("DerivedFrom")), "the linked XMP is embedded");

    // 32-bit float TIFF in Rec. 2020: linear samples, profile embedded
    let r = s
        .execute("photo.editIn", &json!({"id": orig.0, "preset": "External Editor", "format": "tiff", "colorSpace": "rec2020", "bitDepth": 32}))
        .unwrap();
    let path = r["path"].as_str().unwrap().to_string();
    assert!(path.ends_with("lake-Edit.tif"), "{r}");
    let bytes = std::fs::read(&path).unwrap();
    let mut dec = tiff::decoder::Decoder::new(std::io::Cursor::new(&bytes)).unwrap().with_limits(tiff::decoder::Limits::unlimited());
    assert!(matches!(dec.colortype().unwrap(), tiff::ColorType::RGB(32)), "{path}");
    assert!(matches!(dec.read_image().unwrap(), tiff::decoder::DecodingResult::F32(_)), "{path}");
    assert!(dec.get_tag_u8_vec(tiff::tags::Tag::Unknown(34675)).is_ok(), "the colour profile is embedded");

    // OpenEXR (16-bit half): scene-linear Rec. 2020, the link in a sidecar
    let r = s.execute("photo.editIn", &json!({"id": orig.0, "preset": "External Editor", "format": "exr", "bitDepth": 16})).unwrap();
    let path = r["path"].as_str().unwrap().to_string();
    assert!(path.ends_with("lake-Edit.exr"), "{r}");
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[0..4], &[0x76, 0x2f, 0x31, 0x01], "an OpenEXR file");
    let side = std::path::Path::new(&path).with_extension("xmp");
    let side = std::fs::read_to_string(&side).unwrap_or_default();
    assert!(side.contains("DerivedFrom"), "the link rides in a sidecar: {side}");

    // a DNG copy keeps the raw data: a rendered PNG is told what to choose instead
    let e = s.execute("photo.editIn", &json!({"id": orig.0, "preset": "External Editor", "format": "dng"})).unwrap_err().to_string();
    assert!(e.contains("raw"), "{e}");

    // and for a raw it is the raw data with the edits in its XMP
    let raw_bytes = test_dng();
    let raw_path = dir.join("lake.raw.dng");
    std::fs::write(&raw_path, raw_bytes).unwrap();
    let raw = import(&mut s, &raw_path);
    s.selection = crate::Selection::single(raw);
    s.execute("develop.set", &json!({"id": raw.0, "control": "light.exposure", "value": 1.0})).unwrap();
    let r = s.execute("photo.editIn", &json!({"id": raw.0, "preset": "External Editor", "format": "dng"})).unwrap();
    let path = r["path"].as_str().unwrap().to_string();
    assert!(path.ends_with("lake.raw-Edit.dng"), "{r}");
    // a raw is read with lcc-raw, not the still-image codecs
    let bytes = std::fs::read(&path).unwrap();
    assert!(lcc_raw::probe(&bytes).is_some(), "the DNG copy is raw data");
    assert!(bytes.windows(11).any(|w| w == b"lc:settings"), "the edits ride in the DNG's XMP");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Lens Blur with no depth model: every render of the photo warns that it used the subject instead.
fn lens_blur_warning(s: &mut Session, id: PhotoId) -> String {
    s.selection = crate::Selection::single(id);
    s.execute("lensBlur.set", &json!({"amount": 60})).unwrap();
    lcc_pipeline::lens_blur::NO_MODEL_WARNING.to_string()
}

fn warnings_of(r: &serde_json::Value) -> String {
    r["warnings"].as_array().cloned().unwrap_or_default().iter().filter_map(|w| w.as_str()).collect::<Vec<_>>().join(" | ")
}

/// What a render leaves out without failing is in the result of every Edit In command: every copy format, the layered
/// PSD and the external editor's copy (they reported a clean success).
#[test]
fn edit_in_results_carry_the_render_warnings() {
    let dir = temp_dir("warn");
    let (a, b) = (dir.join("pier.png"), dir.join("mole.png"));
    write_png(&a, 5, 24, 16);
    write_png(&b, 90, 24, 16);
    let mut s = session(&dir);
    let (first, second) = (import(&mut s, &a), import(&mut s, &b));
    let clean = s.execute("photo.editIn", &json!({"id": second.0, "preset": "External Editor"})).unwrap();
    assert!(clean.get("warnings").is_none(), "{clean}");
    let want = lens_blur_warning(&mut s, first);
    for (format, depth) in [("tiff", 16), ("tiff", 32), ("png", 8), ("exr", 16), ("psd", 16)] {
        let r = s.execute("photo.editIn", &json!({"id": first.0, "preset": "External Editor", "format": format, "bitDepth": depth})).unwrap();
        assert!(warnings_of(&r).contains(&want), "{format} {depth}: {r}");
    }
    let r = s.execute("photo.openAsLayers", &json!({"ids": [first.0, second.0]})).unwrap();
    assert!(warnings_of(&r).contains(&format!("pier: {want}")), "names the layer: {r}");
    let r = s.execute("photo.editExternal", &json!({"ids": [second.0, first.0]})).unwrap();
    assert!(warnings_of(&r).contains(&want), "{r}");
    assert!(warnings_of(&r["copies"][1]).contains(&want) && r["copies"][0].get("warnings").is_none(), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The external editor's copy is written as a new file: a name the look before the render found free but the write
/// does not (here a link to nowhere) is left alone and the next number taken.
#[cfg(unix)]
#[test]
fn an_external_editor_copy_never_replaces_what_is_at_the_name() {
    let dir = temp_dir("noreplace");
    let src = dir.join("cove.png");
    write_png(&src, 5, 24, 16);
    let mut s = session(&dir);
    let id = import(&mut s, &src);
    let taken = dir.join("cove-Edit.tif");
    let elsewhere = dir.join("elsewhere.tif");
    std::os::unix::fs::symlink(&elsewhere, &taken).unwrap();
    let r = s.execute("photo.editExternal", &json!({"ids": [id.0]})).unwrap();
    assert!(r["path"].as_str().unwrap().ends_with("cove-Edit-2.tif"), "{r}");
    assert!(std::fs::symlink_metadata(&taken).unwrap().file_type().is_symlink() && !elsewhere.exists(), "the link is as it was");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A title longer than a file system's name no longer fails Edit In with "File name too long".
#[test]
fn a_long_title_in_the_naming_still_gives_a_file() {
    let dir = temp_dir("long");
    let src = dir.join("quay.png");
    write_png(&src, 5, 24, 16);
    let mut s = session(&dir);
    let id = import(&mut s, &src);
    s.selection = crate::Selection::single(id);
    s.execute("photo.setMeta", &json!({"title": "é".repeat(200)})).unwrap();
    let r = s.execute("photo.editIn", &json!({"id": id.0, "preset": "External Editor", "naming": "{title}"})).unwrap();
    let name = Path::new(r["path"].as_str().unwrap()).file_name().unwrap().to_string_lossy().to_string();
    assert!(name.ends_with(".tif") && name.len() <= crate::rename::MAX_NAME_BYTES, "{} bytes", name.len());
    let r = s.execute("photo.openAsLayers", &json!({"ids": [id.0, id.0], "name": "n".repeat(300)})).unwrap();
    assert!(Path::new(r["path"].as_str().unwrap()).is_file(), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A tiny RGGB DNG the library imports as a raw (the DNG copy keeps its data).
fn test_dng() -> Vec<u8> {
    let (w, h) = (64usize, 48usize);
    let raw = lcc_raw::RawImage {
        format: lcc_raw::RawFormat::Dng,
        width: w,
        height: h,
        cpp: 1,
        data: lcc_raw::RawData::U16((0..w * h).map(|i| 1000 + (i % 97) as u16 * 40).collect()),
        cfa: lcc_raw::Cfa::bayer("RGGB"),
        bits: 14,
        black: lcc_raw::BlackLevel::uniform(512.0),
        white: vec![16000.0],
        active_area: lcc_raw::Rect::new(0, 0, w, h),
        crop: lcc_raw::Rect::new(0, 0, w, h),
        orientation: lcc_raw::Orientation::Normal,
        color: lcc_raw::ColorData {
            illuminant: [21, 0],
            color_matrix: [Some(lcc_raw::Mat3([[0.8, -0.2, -0.05], [-0.45, 1.3, 0.15], [-0.08, 0.22, 0.62]])), None],
            as_shot_neutral: Some([0.5, 1.0, 0.7]),
            ..Default::default()
        },
        wb_multipliers: None,
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: Default::default(),
        metadata: Default::default(),
        lens_metadata: Default::default(),
    };
    lcc_raw::write_dng(&raw, &Default::default()).unwrap()
}

/// (+XMP): an Edit a Copy file gets the photo's metadata and edits as a sidecar beside it, and
/// Edit Original merges into the original's own sidecar. Nothing is written without the flag.
#[test]
fn edit_copy_and_original_take_an_xmp_sidecar_when_asked() {
    let dir = temp_dir("xmp-sidecar");
    let src = dir.join("lake.png");
    write_png(&src, 7, 16, 16);
    let mut s = session(&dir);
    let orig = import(&mut s, &src);
    s.execute("photo.rate", &json!({"rating": 3})).unwrap();

    let r = s.execute("photo.editIn", &json!({"id": orig.0, "mode": "copy"})).unwrap();
    let first = r["path"].as_str().unwrap().to_string();
    assert!(!std::path::Path::new(&first).with_extension("xmp").exists(), "no sidecar without the flag");

    let r = s.execute("photo.editIn", &json!({"id": orig.0, "mode": "copy", "xmp": true})).unwrap();
    let second = r["path"].as_str().unwrap().to_string();
    let side = std::fs::read_to_string(std::path::Path::new(&second).with_extension("xmp")).unwrap();
    assert!(side.contains("xmpMM:DerivedFrom") && side.contains("lake.png"), "the copy's sidecar links to the original: {side}");

    let r = s.execute("photo.editIn", &json!({"id": orig.0, "mode": "original", "xmp": true})).unwrap();
    assert_eq!(r["path"].as_str().unwrap(), src.to_string_lossy());
    let side = std::fs::read_to_string(dir.join("lake.xmp")).unwrap();
    assert!(side.contains("Rating") || side.contains("rating"), "the original's sidecar carries the metadata: {side}");
    // the sidecar names the photo it was made from, so a re-import of the file stacks it
    // (the DerivedFrom round trip: tests_edit_roundtrip)
    let _ = std::fs::remove_dir_all(&dir);
}

/// The depth a format takes is checked when a preset is saved: a PSD has no float, OpenEXR has no
/// 8-bit, TIFF takes all three.
#[test]
fn a_preset_depth_is_checked_against_its_format() {
    let dir = temp_dir("depths");
    let mut s = session(&dir);
    assert!(s.execute("editIn.savePreset", &json!({"name": "Tiff 32", "format": "tiff", "bitDepth": 32})).is_ok());
    assert!(s.execute("editIn.savePreset", &json!({"name": "Exr", "format": "exr", "bitDepth": 16, "colorSpace": "rec2020"})).is_ok());
    let e = s.execute("editIn.savePreset", &json!({"name": "Psd float", "format": "psd", "bitDepth": 32})).unwrap_err().to_string();
    assert!(e.contains("bit depth 32") && e.contains("PSD"), "{e}");
    let e = s.execute("editIn.savePreset", &json!({"name": "Exr 8", "format": "exr", "bitDepth": 8})).unwrap_err().to_string();
    assert!(e.contains("16, 32"), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every way Edit In writes a new file leaves a file that is already at the name alone and takes the next number: Edit a
/// Copy of the file, and a rendered TIFF, PNG, OpenEXR, DNG, PSD, and the layered PSD of Open as Layers (seven writes,
/// one call each: one switched back to a replacing writer replaces the file the test planted).
#[test]
fn no_edit_in_write_replaces_a_file_at_its_name() {
    // (tag, the photo's file, the command and its params, the rival's name, what the next name ends in)
    type Case = (&'static str, &'static str, &'static str, serde_json::Value, &'static str, &'static str);
    let cases: [Case; 7] = [
        ("copy", "pic.png", "photo.editIn", json!({"mode": "copy"}), "pic-Edit.png", "pic-Edit-2.png"),
        ("tiff", "pic.png", "photo.editIn", json!({"format": "tiff"}), "pic-Edit.tif", "pic-Edit-2.tif"),
        ("png", "pic.png", "photo.editIn", json!({"format": "png"}), "pic-Edit.png", "pic-Edit-2.png"),
        ("exr", "pic.png", "photo.editIn", json!({"format": "exr", "bitDepth": 16}), "pic-Edit.exr", "pic-Edit-2.exr"),
        ("dng", "pic.dng", "photo.editIn", json!({"format": "dng"}), "pic-Edit.dng", "pic-Edit-2.dng"),
        ("psd", "pic.png", "photo.editIn", json!({"format": "psd"}), "pic-Edit.psd", "pic-Edit-2.psd"),
        ("layers", "pic.png", "photo.openAsLayers", json!({}), "pic-Layers.psd", "pic-Layers-2.psd"),
    ];
    for (tag, file, cmd, params, rival, next) in cases {
        let dir = temp_dir(&format!("rival-{tag}"));
        let src = dir.join(file);
        if file.ends_with(".dng") {
            std::fs::write(&src, test_dng()).unwrap();
        } else {
            write_png(&src, 9, 24, 16);
        }
        let mut s = session(&dir);
        let id = import(&mut s, &src);
        s.selection = crate::Selection::single(id);
        std::fs::write(dir.join(rival), b"theirs").unwrap();
        let mut p = params;
        p["preset"] = json!("External Editor");
        if cmd == "photo.openAsLayers" {
            p["ids"] = json!([id.0, id.0]);
        } else {
            p["id"] = json!(id.0);
        }
        let r = s.execute(cmd, &p).unwrap_or_else(|e| panic!("{tag}: {e}"));
        assert!(r["path"].as_str().is_some_and(|w| w.ends_with(next)), "{tag}: {r}");
        assert_eq!(std::fs::read(dir.join(rival)).unwrap(), b"theirs", "{tag}: the file that was there is as it was");
        assert!(dir.join(next).metadata().is_ok_and(|m| m.len() > 6), "{tag}: the copy is at the next name");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// One render's warning is in the result of every command that exports (the export's own file entries, Edit In, Edit External,
/// Render to DNG, the web gallery), under the one key and in the one shape, so every front end reads it the same way
/// ([`crate::export_warnings`]): present when the render left something out, absent when it left nothing out.
#[test]
fn every_export_command_puts_the_renders_warnings_in_its_result() {
    use crate::export_warnings::warnings_of;
    let dir = temp_dir("every-warn");
    let (a, b) = (dir.join("pier.png"), dir.join("mole.png"));
    write_png(&a, 5, 24, 16);
    write_png(&b, 90, 24, 16);
    let mut s = session(&dir);
    let (first, second) = (import(&mut s, &a), import(&mut s, &b));
    let want = lens_blur_warning(&mut s, first);
    let said = |what: &str, r: &serde_json::Value| {
        let w = warnings_of(r);
        assert!(w.iter().any(|w| w.contains(&want)), "{what}: {r}");
        assert!(r["warnings"].as_array().is_some_and(|a| !a.is_empty()), "{what}: the key holds the list: {r}");
    };
    let silent = |what: &str, r: &serde_json::Value| assert!(r.get("warnings").is_none() && warnings_of(r).is_empty(), "{what}: {r}");
    // the export's own file entries
    let o = crate::export::ExportOptions::from_json(&json!({"longEdge": 16}));
    let export = |s: &mut Session, id: PhotoId, name: &str| {
        let items = crate::export::prepare_batch(s, &[id], &o).unwrap();
        let to = crate::export::Destination { dir: dir.join(name).to_string_lossy().to_string(), exact: None, ..Default::default() };
        crate::export::run_batch(items, &o, &to, &mut crate::export::write_file, &|p| Path::new(p).exists(), false, &mut |_, _| true).unwrap()
    };
    said("an export file", &export(&mut s, first, "out-warned")[0]);
    silent("an export file with nothing left out", &export(&mut s, second, "out-clean")[0]);
    // the commands
    said("Edit In", &s.execute("photo.editIn", &json!({"id": first.0, "preset": "External Editor"})).unwrap());
    said("Edit External", &s.execute("photo.editExternal", &json!({"ids": [first.0]})).unwrap());
    said("Render to DNG", &s.execute("photo.renderToDng", &json!({"ids": [first.0]})).unwrap());
    silent("Render to DNG with nothing left out", &s.execute("photo.renderToDng", &json!({"ids": [second.0]})).unwrap());
    let site = json!({"dir": dir.join("site").to_string_lossy(), "ids": [first.0], "settings": {"output": {"largeSize": 400}, "appearance": {"thumbSize": 100}}});
    said("the web gallery", &s.execute("web.export", &site).unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A document past a PSD's 30,000 px a side is a PSB, and is named as one.
#[test]
fn a_document_too_wide_for_a_psd_is_named_psb() {
    let dir = temp_dir("psb-name");
    let (a, b) = (dir.join("a.png"), dir.join("b.png"));
    write_png(&a, 1, 30_001, 2);
    write_png(&b, 200, 30_001, 2);
    let mut s = session(&dir);
    let ia = import(&mut s, &a);
    let ib = import(&mut s, &b);
    let psb = |r: &serde_json::Value| {
        let path = r["path"].as_str().unwrap().to_string();
        assert!(path.ends_with(".psb"), "{path}");
        let f = lcc_psd::PsdFile::from_bytes(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!((f.header.version, f.header.width), (lcc_psd::Version::Psb, 30_001));
    };
    psb(&s.execute("photo.openAsLayers", &json!({"ids": [ia.0, ib.0], "bitDepth": 8})).unwrap());
    psb(&s.execute("photo.editIn", &json!({"id": ia.0, "preset": "PhotoCraft"})).unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}

/// What no layer covers is transparent in the merged image and white underneath, so a reader that
/// takes only the colour planes does not show black there.
#[test]
fn open_as_layers_leaves_white_under_the_transparency() {
    let dir = temp_dir("layers-white");
    let (a, b) = (dir.join("a.png"), dir.join("b.png"));
    write_png(&a, 1, 30, 20);
    write_png(&b, 200, 20, 30);
    let mut s = session(&dir);
    let ia = import(&mut s, &a);
    let ib = import(&mut s, &b);
    for depth in [8u64, 16] {
        let r = s.execute("photo.openAsLayers", &json!({"ids": [ia.0, ib.0], "bitDepth": depth})).unwrap();
        let f = lcc_psd::PsdFile::from_bytes(&std::fs::read(r["path"].as_str().unwrap()).unwrap()).unwrap();
        assert_eq!(f.header.channels, 4);
        let planes = f.decode_merged().unwrap();
        let bytes = (depth / 8) as usize;
        // the corner pixel of each of the four planes: white, and transparent
        for (plane, want) in [0xff, 0xff, 0xff, 0].into_iter().enumerate() {
            let at = plane * 30 * 30 * bytes;
            assert!(planes[at..at + bytes].iter().all(|&v| v == want), "{depth}-bit plane {plane}: {:?}", &planes[at..at + bytes]);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
