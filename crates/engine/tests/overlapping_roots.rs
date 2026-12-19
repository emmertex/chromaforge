//! Overlapping import roots (a folder named twice, or inside another root) are walked once and
//! keep the first path spelling; the same holds for preset imports (adapted from upstream #1638).

use lcc_engine::Session;
use serde_json::json;

fn temp(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("overlapping-roots-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("real")).unwrap();
    dir
}

#[test]
fn overlapping_photo_roots_are_walked_once_and_keep_the_first_path() {
    let dir = temp("photos");
    let real = dir.join("real");
    std::fs::write(real.join("photo.jpg"), b"not really a jpeg").unwrap();
    let roots = [real.to_string_lossy().to_string(), dir.to_string_lossy().to_string(), real.to_string_lossy().to_string()];
    let (files, truncated) = lcc_engine::import::expand_within(&roots, None, lcc_engine::walk::Limits::default());
    assert!(!truncated);
    assert_eq!(files, [real.join("photo.jpg").to_string_lossy().to_string()]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn overlapping_preset_roots_import_once_and_keep_the_first_path() {
    let dir = temp("presets");
    let real = dir.join("real");
    let file = real.join("look.lrtemplate");
    std::fs::write(&file, r#"return { title = "Linked Look", value = { settings = { Exposure2012 = 0.5 } } }"#).unwrap();
    let mut s = Session::new();
    let r = s.execute("preset.import", &json!({"paths": [real, dir, file], "dryRun": true})).unwrap();
    let imported = r["imported"].as_array().unwrap();
    assert_eq!(imported.len(), 1, "{r}");
    assert_eq!(imported[0]["file"], file.to_string_lossy().as_ref());
    assert_eq!(r["failed"], json!([]));
    std::fs::remove_dir_all(dir).unwrap();
}
