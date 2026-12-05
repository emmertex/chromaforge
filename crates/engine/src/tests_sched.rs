//! The ranked order for the machine's time (`crate::sched`): every batch of an import gets its previews, a requested
//! build waits while an export runs, and a build queued before Rename Photos builds the photos at their new paths.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use lcc_catalog::PhotoId;
use serde_json::json;

use crate::Session;
use crate::activity::Cancel;
use crate::cmd::previews::PreviewBuild;

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lcc-sched-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A 300 × 200 PNG whose pixels differ for every `n`.
fn png_n(p: &Path, n: usize) {
    let img = lcc_raster::Rgba8::from_fn(300, 200, |x, y| [((x + n) % 251) as u8, (y % 241) as u8, (n % 256) as u8, 255]);
    let b =
        crate::export::encode_image(&img, &crate::export::ExportOptions { format: crate::export::ExportFormat::Png, ..Default::default() }).unwrap();
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, b).unwrap();
}

/// A library on disk with `n` PNGs in its folder `shoot` (not imported yet) and their paths.
fn library(tag: &str, n: usize) -> (Session, PathBuf, Vec<String>) {
    let root = temp_dir(tag);
    let paths: Vec<String> = (0..n)
        .map(|i| {
            let p = root.join("shoot").join(format!("p{i:03}.png"));
            png_n(&p, i * 7 + 1);
            p.to_string_lossy().to_string()
        })
        .collect();
    let mut s = Session::new().with_fs();
    s.open_library(root.join("lib"), false).unwrap();
    (s, root, paths)
}

fn import(s: &mut Session, paths: &[String]) -> Vec<PhotoId> {
    let before: std::collections::HashSet<PhotoId> = s.catalog.photos().map(|p| p.id).collect();
    s.execute("library.import", &json!({"paths": paths})).unwrap();
    let mut ids: Vec<(String, PhotoId)> = s.catalog.photos().filter(|p| !before.contains(&p.id)).map(|p| (p.file_name.clone(), p.id)).collect();
    ids.sort();
    ids.into_iter().map(|(_, id)| id).collect()
}

/// Whether photo `id`'s standard preview (at `edge`) is in the cache.
fn has_view(s: &mut Session, id: PhotoId, edge: usize) -> bool {
    let jobs = crate::cmd::previews::jobs_for(s, id, Some(edge));
    crate::cmd::previews::already_built(&jobs)
}

/// Tick the preparation as the app does every frame until no build runs and none is owed (at most 30 s).
fn tick_until_idle(s: &mut Session) -> bool {
    for _ in 0..1500 {
        s.prep_tick(crate::prep::Mode::Library, None, false);
        let running = s.preview_build.as_ref().is_some_and(|b| b.running());
        if !running && s.prep.owed_import.is_empty() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    false
}

fn wait_done(b: &PreviewBuild) -> bool {
    for _ in 0..1500 {
        if !b.running() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    false
}

/// Every batch of an import gets its previews: a batch that comes in while the build of an earlier one runs waits for
/// it and is built after it (only the first batch was built: 16 of 261 photos). Both wait while an
/// export runs.
#[test]
fn every_import_batch_gets_its_previews_after_the_export() {
    let _keys = crate::sensor_maps::keep_generation();
    let (mut s, root, paths) = library("batches", 6);
    s.execute("library.previewSettings", &json!({"atImport": "standard", "standardEdge": 256})).unwrap();
    let edge = s.preview_prefs.standard_edge();
    s.prep_tick(crate::prep::Mode::Library, None, false);
    let export = s.activity.start_batch("export", "Exporting", Cancel::Yes);
    let first = import(&mut s, &paths[..3]);
    let build = s.preview_build.clone().expect("the first batch's build");
    assert!(!build.background);
    let second = import(&mut s, &paths[3..]);
    assert_eq!(s.prep.owed_import.len(), 3, "the second batch waits for the first one's build");
    std::thread::sleep(std::time::Duration::from_millis(400));
    s.prep_tick(crate::prep::Mode::Library, None, false);
    assert_eq!(build.done.load(Ordering::Relaxed), 0, "nothing built while the export runs");
    assert_eq!(s.spare_held(), Some("export"));
    drop(export);
    assert!(tick_until_idle(&mut s), "the builds end");
    for id in first.iter().chain(&second) {
        assert!(has_view(&mut s, *id, edge), "photo {id:?} has its preview");
    }
    let _ = std::fs::remove_dir_all(root);
}

/// A build queued before Rename Photos builds the photos at their new names: its jobs are made again when the files
/// move (84 "cannot find the file" errors after a rename done 10 s before an export).
#[test]
fn a_build_queued_before_a_rename_builds_the_renamed_files() {
    let _keys = crate::sensor_maps::keep_generation();
    let (mut s, root, paths) = library("rename", 3);
    let ids = import(&mut s, &paths);
    let export = s.activity.start_batch("export", "Exporting", Cancel::Yes);
    let ids_json: Vec<u64> = ids.iter().map(|i| i.0).collect();
    s.execute("library.buildPreviews", &json!({"ids": ids_json, "edge": 256})).unwrap();
    let build = s.preview_build.clone().expect("a build");
    s.execute("photo.rename", &json!({"ids": ids_json, "template": "Final-{seq:3}"})).unwrap();
    for p in &paths {
        assert!(!Path::new(p).exists(), "renamed on disk: {p}");
    }
    drop(export);
    assert!(wait_done(&build));
    assert_eq!(build.failed.load(Ordering::Relaxed), 0, "no photo failed for a path that is gone");
    for id in &ids {
        assert!(has_view(&mut s, *id, 256), "photo {id:?} was built at its new name");
    }
    let _ = std::fs::remove_dir_all(root);
}
