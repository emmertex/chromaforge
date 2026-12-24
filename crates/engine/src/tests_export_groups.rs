//! Export preset groups, naming memory, blocks and the rename summary: old files load unchanged,
//! and a preset's group never changes what an export writes.

use std::sync::Arc;

use serde_json::json;

use crate::Session;
use crate::export::{ExportOptions, ExportPreset, export_photo};
use crate::rename::{Block, join_blocks, split_blocks, summarize_rename};

/// A prefs.json written before groups and naming memory existed.
fn old_prefs() -> serde_json::Value {
    json!({
        "exportPresets": [
            {"name": "Client full size", "params": {"format": "jpeg", "quality": 90, "dir": "/out/wedding"}},
            {"name": "Web copies", "params": {"format": "jpeg", "quality": 80, "longEdge": 2048}},
        ],
        "namingPresets": [{"name": "Weddings", "template": "{text:Couple}-{seq:4}"}],
    })
}

#[test]
fn old_preset_and_naming_files_load_unchanged() {
    let dir = lcc_testkit::TempDir::new("lc-engine-groups-old");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("prefs.json"), serde_json::to_vec(&old_prefs()).unwrap()).unwrap();
    let mut s = Session::new();
    s.open_library(&dir, false).unwrap();
    // presets, params and names are as written; none has a group, so all sit in My presets
    assert_eq!(s.export_presets.len(), 2);
    assert_eq!(s.export_presets[0].name, "Client full size");
    assert_eq!(s.export_presets[0].params, old_prefs()["exportPresets"][0]["params"]);
    assert!(s.export_presets.iter().all(|p| p.group.is_empty()));
    assert_eq!(s.naming_presets[0].template, "{text:Couple}-{seq:4}");
    assert!(s.naming_memory.is_empty() && s.export_groups.is_empty());
    let g = s.execute("export.groups", &json!({})).unwrap();
    assert_eq!(g[0]["label"], "My presets");
    assert_eq!(g[0]["presets"], json!(["Client full size", "Web copies"]));
    assert_eq!(g[1]["name"], "Full size", "built-in groups follow");
    // saving writes the same presets back without a group key, so an older build reads the file too
    s.save_prefs().unwrap();
    let back: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("prefs.json")).unwrap()).unwrap();
    assert_eq!(back["exportPresets"], old_prefs()["exportPresets"]);
    assert_eq!(back["namingPresets"], old_prefs()["namingPresets"]);
}

#[test]
fn groups_move_rename_delete_and_survive_a_restart() {
    let dir = lcc_testkit::TempDir::new("lc-engine-groups-groups");
    let mut s = Session::new();
    s.open_library(&dir, false).unwrap();
    for n in ["A", "B", "C"] {
        s.execute("export.savePreset", &json!({"name": n, "params": {"format": "jpeg"}})).unwrap();
    }
    s.execute("export.addGroup", &json!({"name": "Weddings"})).unwrap();
    s.execute("export.addGroup", &json!({"name": "Social media"})).unwrap();
    assert!(s.execute("export.addGroup", &json!({"name": "weddings"})).is_err(), "names are unique");
    assert!(s.execute("export.addGroup", &json!({"name": "Full size"})).is_err(), "built-in names are taken");
    s.execute("export.movePreset", &json!({"name": "C", "group": "Weddings"})).unwrap();
    s.execute("export.movePreset", &json!({"name": "A", "group": "Weddings", "before": "C"})).unwrap();
    s.execute("export.moveGroup", &json!({"name": "Social media", "before": "Weddings"})).unwrap();
    // a group is never put inside another, and a built-in group holds only built-in presets
    assert!(s.execute("export.movePreset", &json!({"name": "B", "group": "Full size"})).is_err());
    // updating a preset (saving it again) keeps its group
    s.execute("export.savePreset", &json!({"name": "A", "params": {"format": "png"}})).unwrap();
    assert_eq!(s.export_presets.iter().find(|p| p.name == "A").unwrap().group, "Weddings");
    drop(s);
    let mut again = Session::new();
    again.open_library(&dir, false).unwrap();
    let g = again.execute("export.groups", &json!({})).unwrap();
    let labels: Vec<_> = g.as_array().unwrap().iter().map(|x| x["label"].as_str().unwrap().to_string()).collect();
    assert_eq!(labels, ["My presets", "Social media", "Weddings", "Full size", "Web and social", "Originals"]);
    assert_eq!(g[2]["presets"], json!(["A", "C"]));
    // renaming a group renames it on its presets; deleting one moves them to My presets
    again.execute("export.renameGroup", &json!({"name": "Weddings", "newName": "Clients"})).unwrap();
    assert_eq!(again.export_presets.iter().find(|p| p.name == "C").unwrap().group, "Clients");
    again.execute("export.deleteGroup", &json!({"name": "Clients"})).unwrap();
    assert!(again.export_presets.iter().all(|p| p.group.is_empty()), "none lost");
    assert_eq!(again.export_presets.len(), 3);
}

#[test]
fn naming_memory_comes_back_as_it_was_last_used() {
    let dir = lcc_testkit::TempDir::new("lc-engine-groups-memory");
    let mut s = Session::new();
    s.open_library(&dir, false).unwrap();
    assert!(s.execute("naming.recall", &json!({"scope": "rename"})).unwrap().is_null());
    s.execute(
        "naming.remember",
        &json!({"scope": "rename", "template": "{text:Couple}-{seq:4}", "start": 17, "texts": {"Couple": "Smith-Jones"}, "preset": "Weddings"}),
    )
    .unwrap();
    drop(s);
    let mut again = Session::new();
    again.open_library(&dir, false).unwrap();
    let m = again.execute("naming.recall", &json!({"scope": "rename"})).unwrap();
    assert_eq!((m["start"].as_u64(), m["texts"]["Couple"].as_str(), m["preset"].as_str()), (Some(17), Some("Smith-Jones"), Some("Weddings")));
    // hostile input is bounded, not a panic
    assert!(again.execute("naming.remember", &json!({"scope": "", "template": "x"})).is_err());
    again.execute("naming.remember", &json!({"scope": "export", "template": "x".repeat(10_000), "start": 4_000_000_000u64})).unwrap();
    let m = again.execute("naming.recall", &json!({"scope": "export"})).unwrap();
    assert!(m["template"].as_str().unwrap().len() <= 500 && m["start"].as_u64().unwrap() <= 999_999);
}

#[test]
fn a_group_changes_nothing_an_export_writes() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let params = json!({"format": "jpeg", "quality": 80, "longEdge": 256, "colorSpace": "srgb", "sharpen": "screen"});
    s.export_presets.push(ExportPreset { name: "Plain".into(), params: params.clone(), ..Default::default() });
    s.export_presets.push(ExportPreset { name: "Grouped".into(), params: params.clone(), group: "Weddings".into(), ..Default::default() });
    let write = |s: &Session, name: &str| {
        let p = s.export_params(&json!({"preset": name})).unwrap();
        ExportOptions::from_params(&p).unwrap()
    };
    let (a, b) = (write(&s, "Plain"), write(&s, "Grouped"));
    assert_eq!(a.to_json(), b.to_json());
    let (ea, eb) = (export_photo(&mut s, id, &a, 1).unwrap(), export_photo(&mut s, id, &b, 1).unwrap());
    assert_eq!((ea.width, ea.height, ea.contents().unwrap()), (eb.width, eb.height, eb.contents().unwrap()), "same pixels, same file");
    // the same through the preset the way it was saved before groups existed
    let direct = ExportOptions::from_params(&params).unwrap();
    assert_eq!(export_photo(&mut s, id, &direct, 1).unwrap().contents().unwrap(), ea.contents().unwrap());
}

#[test]
fn blocks_round_trip_every_template() {
    for t in ["", "{name}", "{text:Couple}-{seq:4}", "a{b", "}x{", "{}{{x}}", "IMG_{date:%Y%m%d}_{seq:3}.jpg", "{text:Smith & Jones} é {seq}"] {
        assert_eq!(join_blocks(&split_blocks(t)), t, "{t}");
    }
    assert_eq!(split_blocks("{text:Couple} - {seq:4}"), [Block::Tag("text:Couple".into()), Block::Text(" - ".into()), Block::Tag("seq:4".into())]);
}

#[test]
fn rename_summary_counts_names_in_use_and_finds_the_first_free_start() {
    use lcc_catalog::{Photo, PhotoId, Source};
    let photos: Vec<Arc<Photo>> = (1..=8)
        .map(|i| {
            let path = format!("/card/R5C_{i:04}.CR3");
            Arc::new(Photo::new(PhotoId(i), Source::File { path }, &format!("R5C_{i:04}.CR3"), "CR3", 1, 1, "2026-01-01T00:00:00"))
        })
        .collect();
    let none = summarize_rename(&photos, "Wedding-{seq:4}", 1, 3, &|_| false);
    assert_eq!((none.total, none.in_use, none.first_free), (8, 0, None));
    assert_eq!(none.first.len(), 3);
    assert!(none.last.as_ref().unwrap().to.starts_with("Wedding-0008"));
    // names 2 and 3 are taken by other files
    let taken = |p: &str| p.contains("Wedding-0002.") || p.contains("Wedding-0003.");
    let some = summarize_rename(&photos, "Wedding-{seq:4}", 1, 3, &taken);
    assert_eq!(some.in_use, 2);
    assert!(some.first.iter().any(|r| r.to.contains("Wedding-0002-1")), "-1 is added");
    // starting at the first free number leaves none in use
    let at = some.first_free.unwrap();
    assert_eq!(at, 4);
    assert_eq!(summarize_rename(&photos, "Wedding-{seq:4}", at, 3, &taken).in_use, 0);
}

#[test]
fn rename_summary_counts_a_taken_companion_jpeg_name() {
    use lcc_catalog::{Photo, PhotoId, Source};
    // the companion is a file on the disk (a missing one has nothing to move, so it is never planned)
    let dir = lcc_testkit::TempDir::new("lc-engine-groups-companion");
    let (raw_path, jpeg_path) =
        (dir.path().join("R5C_0001.CR3").to_string_lossy().to_string(), dir.path().join("R5C_0001.JPG").to_string_lossy().to_string());
    std::fs::write(&jpeg_path, b"jpeg").unwrap();
    let mut raw = Photo::new(PhotoId(1), Source::File { path: raw_path }, "R5C_0001.CR3", "CR3", 1, 1, "2026-01-01T00:00:00");
    raw.companion_jpeg = Some(jpeg_path);
    let photos = vec![Arc::new(raw)];
    // nothing in the way: the pair is free
    let free = summarize_rename(&photos, "Wedding-{seq:4}", 1, 3, &|_| false);
    assert_eq!(free.in_use, 0);
    // only the JPEG's target name is on disk: a name is free only for the photo and its companion
    // together, so the pair takes -1 and stays a pair (`Wedding-0001-1.CR3` + `Wedding-0001-1.JPG`)
    let jpeg_taken = |p: &str| p.ends_with("Wedding-0001.JPG");
    let clash = summarize_rename(&photos, "Wedding-{seq:4}", 1, 3, &jpeg_taken);
    assert_eq!(clash.first.first().map(|r| r.to.as_str()), Some("Wedding-0001-1.CR3"));
    let companion = clash
        .first
        .first()
        .and_then(|r| r.companion.as_ref())
        .and_then(|(_, to)| Some(std::path::Path::new(to).file_name()?.to_string_lossy().to_string()));
    assert_eq!(companion.as_deref(), Some("Wedding-0001-1.JPG"), "the companion follows the photo's name");
    assert_eq!(clash.in_use, 1, "the companion's name is in use");
    assert_eq!(clash.first_bumped, [true]);
    assert_eq!(clash.first_free, Some(2), "the next number frees both names");
}
