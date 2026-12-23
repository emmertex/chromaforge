//! One export run never writes a second file over one it wrote: within a batch, names that a volume takes for one
//! file (case, Unicode form), and across the photos and presets of Export with Several Presets.

use std::path::Path;

use lcc_catalog::PhotoId;
use serde_json::json;

use crate::Session;
use crate::export::{Conflict, Destination, ExportOptions};

fn jpeg_bytes(seed: u8) -> Vec<u8> {
    let img = lcc_raster::Rgba8::from_fn(48, 32, |x, y| [(x * 5) as u8 ^ seed, (y * 7) as u8, seed, 255]);
    crate::export::encode_image(&img, &ExportOptions::default()).unwrap()
}

fn import(s: &mut Session, path: &Path) -> PhotoId {
    let before: std::collections::HashSet<PhotoId> = s.catalog.photos().map(|p| p.id).collect();
    s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    s.catalog.photos().map(|p| p.id).find(|id| !before.contains(id)).expect("imported")
}

/// A name as a case- and normalisation-insensitive volume compares it (written here independently of the code).
fn folded(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    name.to_lowercase().nfc().collect()
}

fn files_in(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> =
        std::fs::read_dir(dir).map(|d| d.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
    v.sort();
    v
}

/// Photos whose names differ only in case (`Harbour.jpg`, `harbour.jpg`) or Unicode form (`Café.jpg` composed and
/// decomposed), exported in one batch with `{name}` into one folder: four files, under Overwrite (the second of a pair
/// gets the next free name, as an exact repeat does) and Unique. On APFS, NTFS, exFAT and SMB the pairs used to leave
/// one file each, every photo reported written.
#[test]
fn a_batch_never_writes_two_files_a_volume_takes_for_one() {
    let dir = lcc_testkit::TempDir::new("lcc-export-fold");
    let names = [("a", "Harbour.jpg"), ("b", "harbour.jpg"), ("c", "Cafe\u{301}.jpg"), ("d", "Caf\u{e9}.jpg")];
    let mut s = Session::new().with_fs();
    let mut ids = Vec::new();
    for (i, (sub, name)) in names.iter().enumerate() {
        std::fs::create_dir_all(dir.join(sub)).unwrap();
        let src = dir.join(sub).join(name);
        std::fs::write(&src, jpeg_bytes(40 + i as u8 * 30)).unwrap();
        ids.push(import(&mut s, &src));
    }
    for conflict in [Conflict::Overwrite, Conflict::Unique] {
        let out = dir.join(format!("out-{conflict:?}"));
        std::fs::create_dir_all(&out).unwrap();
        let to = Destination::on_disk(out.to_string_lossy().into(), None);
        let o = ExportOptions { naming: "{name}".into(), conflict, ..Default::default() };
        let files = crate::export::export_batch(&mut s, &ids, &o, &to, &mut crate::export::write_file, &|p| Path::new(p).exists()).unwrap();
        let reported: Vec<String> = files.iter().filter_map(|f| f["path"].as_str()).map(str::to_string).collect();
        assert_eq!(reported.len(), 4, "{conflict:?}: {files:?}");
        let distinct: std::collections::HashSet<String> = reported.iter().map(|p| folded(p)).collect();
        assert_eq!(distinct.len(), 4, "{conflict:?}: two files of the batch are one file on such a volume: {reported:?}");
        assert_eq!(files_in(&out).len(), 4, "{conflict:?}: on disk {:?}, reported {reported:?}", files_in(&out));
        // A later run under Overwrite replaces the first of each pair; the second moves on to the next number that is
        // free on disk, as the second of two photos with exactly one name always has (pinned as it is: whether
        // Overwrite should replace the earlier run's numbered file instead is an open question).
        if conflict == Conflict::Overwrite {
            let again = crate::export::export_batch(&mut s, &ids, &o, &to, &mut crate::export::write_file, &|p| Path::new(p).exists()).unwrap();
            let reported: std::collections::HashSet<String> = again.iter().filter_map(|f| f["path"].as_str()).map(folded).collect();
            assert_eq!(reported.len(), 4, "{again:?}");
            assert_eq!(files_in(&out).len(), 6, "{:?}", files_in(&out));
        }
    }
}

fn save_preset(s: &mut Session, name: &str, params: serde_json::Value) {
    s.execute("export.savePreset", &json!({"name": name, "params": params})).unwrap();
}

/// Export with Several Presets runs each photo with each preset as its own batch. Its files used to replace each other
/// under Overwrite: two photos named alike by one preset, or two presets sharing a folder and a naming. Now the run is
/// one export as far as its own files go.
#[test]
fn several_presets_never_replace_another_file_of_the_run() {
    let dir = lcc_testkit::TempDir::new("lcc-run-presets-taken");
    // one preset, two photos, a naming that gives both the same name
    let mut s = Session::with_demo();
    let one = dir.join("one");
    save_preset(&mut s, "Fixed", json!({"format": "jpeg", "longEdge": 32, "naming": "fixed", "conflict": "overwrite", "dir": one.to_string_lossy()}));
    let ids: Vec<u64> = s.visible_cloned().iter().take(2).map(|p| p.0).collect();
    let r = s.execute("export.runPresets", &json!({"presetIds": ["Fixed"], "ids": ids})).unwrap();
    assert_eq!((files_in(&one).len(), r["written"].as_u64()), (2, Some(2)), "{:?} {r}", files_in(&one));
    // two presets sharing a folder and a naming, one photo
    let mut s = Session::with_demo();
    let two = dir.join("two");
    for (name, edge) in [("A", 32), ("B", 24)] {
        save_preset(
            &mut s,
            name,
            json!({"format": "jpeg", "longEdge": edge, "naming": "{name}", "conflict": "overwrite", "dir": two.to_string_lossy()}),
        );
    }
    let ids: Vec<u64> = s.visible_cloned().iter().take(1).map(|p| p.0).collect();
    let r = s.execute("export.runPresets", &json!({"presetIds": ["A", "B"], "ids": ids})).unwrap();
    assert_eq!((files_in(&two).len(), r["written"].as_u64()), (2, Some(2)), "{:?} {r}", files_in(&two));
    // run again: A's file is replaced and B's moves on to the next free number, as within one batch (see above)
    let r = s.execute("export.runPresets", &json!({"presetIds": ["A", "B"], "ids": ids})).unwrap();
    assert_eq!((files_in(&two).len(), r["written"].as_u64()), (3, Some(2)), "{:?} {r}", files_in(&two));
}

/// FX-190: under Skip, Export with Several Presets skipped the second of two presets sharing a folder and a naming
/// (and the second of two photos one preset names alike) as if an earlier run had written the name. They now take a
/// number, as under Overwrite; a second run skips them all, its files being from before it.
#[test]
fn several_presets_under_skip_number_a_name_the_run_wrote() {
    let dir = lcc_testkit::TempDir::new("lcc-run-presets-skip");
    let mut s = Session::with_demo();
    let two = dir.join("two");
    for (name, edge) in [("A", 32), ("B", 24)] {
        save_preset(&mut s, name, json!({"format": "jpeg", "longEdge": edge, "naming": "{name}", "conflict": "skip", "dir": two.to_string_lossy()}));
    }
    save_preset(
        &mut s,
        "Fixed",
        json!({"format": "jpeg", "longEdge": 32, "naming": "fixed", "conflict": "skip", "dir": dir.join("one").to_string_lossy()}),
    );
    let ids: Vec<u64> = s.visible_cloned().iter().take(2).map(|p| p.0).collect();
    let r = s.execute("export.runPresets", &json!({"presetIds": ["A", "B", "Fixed"], "ids": ids})).unwrap();
    assert_eq!((files_in(&two).len(), files_in(&dir.join("one")).len(), r["written"].as_u64()), (4, 2, Some(6)), "{r}");
    // run again: everything is from before, nothing written or replaced
    let r = s.execute("export.runPresets", &json!({"presetIds": ["A", "B", "Fixed"], "ids": ids})).unwrap();
    assert_eq!((files_in(&two).len(), files_in(&dir.join("one")).len(), r["written"].as_u64()), (4, 2, Some(0)), "{r}");
    assert_eq!((r["skipped"].as_u64(), r["failed"].as_u64()), (Some(6), Some(0)), "{r}");
    // a preset whose folder can't be made: its photos are counted as failed, not left out of the counts
    std::fs::write(dir.join("a-file"), b"").unwrap();
    save_preset(&mut s, "Bad", json!({"format": "jpeg", "longEdge": 32, "dir": dir.join("a-file").join("in").to_string_lossy()}));
    let r = s.execute("export.runPresets", &json!({"presetIds": ["Bad"], "ids": ids})).unwrap();
    assert_eq!((r["written"].as_u64(), r["skipped"].as_u64(), r["failed"].as_u64()), (Some(0), Some(0), Some(2)), "{r}");
}

/// `fallbackDir` (what the desktop sends once it asked for a folder) is the folder of the presets that name none; a
/// preset with its own folder keeps it. `dir` replaces every preset's folder, as documented.
#[test]
fn several_presets_keep_their_own_folders_beside_one_that_names_none() {
    let dir = lcc_testkit::TempDir::new("lcc-run-presets-folders");
    let mut s = Session::with_demo();
    let own = dir.join("own");
    save_preset(&mut s, "Own", json!({"format": "jpeg", "longEdge": 32, "dir": own.to_string_lossy()}));
    save_preset(&mut s, "None", json!({"format": "jpeg", "longEdge": 24}));
    let ids: Vec<u64> = s.visible_cloned().iter().take(1).map(|p| p.0).collect();
    // without a folder for the preset that names none: refused, nothing written
    let e = s.execute("export.runPresets", &json!({"presetIds": ["Own", "None"], "ids": ids})).unwrap_err().to_string();
    assert!(e.contains("fallbackDir"), "{e}");
    assert!(files_in(&own).is_empty());
    let asked = dir.join("asked");
    s.execute("export.runPresets", &json!({"presetIds": ["Own", "None"], "ids": ids, "fallbackDir": asked.to_string_lossy()})).unwrap();
    assert_eq!((files_in(&own).len(), files_in(&asked).len()), (1, 1), "own {:?}, asked {:?}", files_in(&own), files_in(&asked));
    // `dir` is one folder for every preset
    let all = dir.join("all");
    s.execute("export.runPresets", &json!({"presetIds": ["Own", "None"], "ids": ids, "dir": all.to_string_lossy()})).unwrap();
    assert_eq!((files_in(&own).len(), files_in(&all).len()), (1, 2), "own {:?}, all {:?}", files_in(&own), files_in(&all));
    // a bad `fallbackDir` is refused like a bad `dir`
    for bad in [json!(5), json!(""), json!(["x"])] {
        assert!(s.execute("export.runPresets", &json!({"presetIds": ["None"], "ids": ids, "fallbackDir": bad})).is_err(), "{bad}");
    }
}

/// FX-217: `export.runPresets` and `export.contactSheet` run a whole export on the calling thread, so a window's own
/// export (a worker holding a row of kind `export`) could run beside them and race it for the same folders. They are
/// refused while an `export` row is in flight, as the window's `app.runPresets` is, and nothing is written; other
/// kinds of task don't count (a face scan, a preview build), and the row's end lifts the refusal.
#[test]
fn the_export_commands_are_refused_while_another_export_runs() {
    use crate::activity::Cancel;
    let dir = lcc_testkit::TempDir::new("lcc-export-busy");
    let mut s = Session::with_demo();
    let out = dir.join("out");
    save_preset(&mut s, "Small", json!({"format": "jpeg", "longEdge": 32, "dir": out.to_string_lossy()}));
    let ids: Vec<u64> = s.visible_cloned().iter().take(2).map(|p| p.0).collect();
    let sheet = dir.join("sheet.pdf");
    let presets = json!({"presetIds": ["Small"], "ids": ids});
    let contact = json!({"path": sheet.to_string_lossy(), "ids": ids, "columns": 3, "rows": 3});
    // below: another kind of task is no export
    let other = s.activity.start("faces", "Finding faces", Cancel::Drop("test"));
    for (cmd, p) in [("export.runPresets", &presets), ("export.contactSheet", &contact)] {
        assert!(s.execute(cmd, p).is_ok(), "{cmd} runs beside a task of another kind");
    }
    drop(other);
    for f in [&out, &sheet] {
        let _ = std::fs::remove_dir_all(f);
        let _ = std::fs::remove_file(f);
    }
    // at: an export row, one already being stopped included (it holds its files until it ends); and a batch row of
    // kind `export` (the window's own)
    let rows = [s.activity.start("export", "Exporting", Cancel::Yes), s.activity.start_batch("export", "Exporting", Cancel::Yes)];
    for row in &rows {
        for stopping in [false, true] {
            if stopping {
                s.activity.cancel(row.id()).unwrap();
            }
            for (cmd, p) in [("export.runPresets", &presets), ("export.contactSheet", &contact)] {
                let e = s.execute(cmd, p).expect_err(cmd).to_string();
                assert!(e.contains("already running"), "{cmd}: {e}");
            }
        }
    }
    assert!(!out.exists() && !sheet.exists(), "nothing written while another export runs");
    assert_eq!(s.previous_export.iter().map(|p| p.0).collect::<Vec<_>>(), ids, "a refused run leaves Previous Export alone");
    // above: once the exports end, both run
    drop(rows);
    for (cmd, p) in [("export.runPresets", &presets), ("export.contactSheet", &contact)] {
        assert!(s.execute(cmd, p).is_ok(), "{cmd} runs once the other export has ended");
    }
    assert_eq!(files_in(&out).len(), 2);
    assert!(sheet.exists());
    assert!(s.activity.list().is_empty(), "their rows end with them");
}
