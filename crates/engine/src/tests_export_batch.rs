//! One export run never writes a second file over one it wrote: within a batch, names that a volume takes for one
//! file (case, Unicode form).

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
        let to = Destination { dir: out.to_string_lossy().into(), exact: None };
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
