//! Video clips in the outputs that take an export's file as bytes: a publish service gets the movie (it used to get 0
//! bytes, recorded as published), and a web gallery shows the clip's poster frame as its picture (it used to write an
//! empty file under the image's name).

use std::path::{Path, PathBuf};

use lcc_video::test_util::write_clip;
use serde_json::json;

use crate::Session;

fn import(s: &mut Session, path: &Path) -> u64 {
    let before: std::collections::HashSet<u64> = s.catalog.photos().map(|p| p.id.0).collect();
    s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    s.catalog.photos().map(|p| p.id.0).find(|id| !before.contains(id)).expect("imported")
}

/// Every file under `dir`, recursively.
fn all_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() { stack.push(p) } else { out.push(p) }
        }
    }
    out
}

#[test]
fn a_published_video_is_its_movie_not_an_empty_file() {
    let dir = lcc_testkit::TempDir::new("lcc-video-publish");
    let clip = dir.join("clip.mp4");
    write_clip(&clip, 64, 48, 10, |_| 120, &[]);
    // (publish services live in a library on disk)
    let mut s = Session::new().with_fs();
    s.open_library(dir.join("lib"), false).unwrap();
    let id = import(&mut s, &clip);
    let out = dir.join("published");
    s.execute("publish.createService", &json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "jpeg", "longEdge": 64}})).unwrap();
    s.execute("library.select", &json!({"ids": [id]})).unwrap();
    let coll = s.execute("publish.createCollection", &json!({"service": "Disk", "name": "Clips", "addSelected": true})).unwrap()["collection"]
        .as_u64()
        .unwrap();
    let r = s.execute("publish.run", &json!({"collection": coll})).unwrap();
    assert_eq!(r["runs"][0]["published"].as_array().map(Vec::len), Some(1), "{r}");
    let files = all_files(&out);
    assert_eq!(files.len(), 1, "{files:?}");
    let movie = std::fs::read(&files[0]).unwrap();
    assert!(movie.len() > 100 && movie.get(4..8) == Some(&b"ftyp"[..]), "the published file is not the movie: {} bytes", movie.len());
}

#[test]
fn a_web_gallery_shows_a_video_as_its_poster_frame() {
    let dir = lcc_testkit::TempDir::new("lcc-video-web");
    let clip = dir.join("clip.mp4");
    write_clip(&clip, 64, 48, 10, |_| 200, &[]);
    let mut s = Session::new().with_fs();
    let id = import(&mut s, &clip);
    let out = dir.join("site");
    s.execute(
        "web.export",
        &json!({"dir": out.to_string_lossy(), "ids": [id], "settings": {"output": {"largeSize": 400}, "appearance": {"thumbSize": 100}}}),
    )
    .unwrap();
    let images: Vec<PathBuf> = all_files(&out).into_iter().filter(|p| p.extension().is_some_and(|e| e == "jpg")).collect();
    assert!(!images.is_empty(), "no image for the clip: {:?}", all_files(&out));
    for p in images {
        let bytes = std::fs::read(&p).unwrap();
        let img = lcc_codecs::decode(&bytes, lcc_codecs::DecodeOptions::default()).map(|d| d.to_srgb8());
        let Ok(img) = img else { panic!("{}: not a picture ({} bytes)", p.display(), bytes.len()) };
        let mean = img.data.iter().map(|px| f64::from(px[1])).sum::<f64>() / img.data.len().max(1) as f64;
        assert!(mean > 100.0, "{}: not the clip's bright frame (mean green {mean})", p.display());
    }
}
