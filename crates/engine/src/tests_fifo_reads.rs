//! A catalogued photo whose file is a FIFO (a hostile or damaged catalog) is refused by the commands and functions that
//! read it whole, never waited on: opening a FIFO to read it blocks until something writes to it.

use std::path::Path;

use lcc_catalog::{MediaKind, Op, Photo, Source};
use serde_json::json;

use crate::Session;

/// A session (no file-system hooks: the commands then read the file themselves) holding one raw photo at `path`.
fn session_on(path: &str) -> Session {
    let mut s = Session::new();
    let id = s.catalog.alloc_photo_id();
    let mut p = Photo::new(id, Source::File { path: path.into() }, "pipe.nef", "NEF", 6, 4, "2026-01-01T00:00:00");
    p.kind = MediaKind::Raw;
    assert!(s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).is_ok());
    s
}

#[test]
fn a_fifo_in_place_of_a_photo_is_refused_not_waited_on() {
    let dir = lcc_testkit::TempDir::new("lc-fifo-photo");
    let fifo = dir.join("pipe.nef");
    if !lcc_testkit::make_fifo(&fifo) {
        lcc_testkit::skip!(System, "mkfifo is not available");
        return;
    }
    let path = fifo.to_string_lossy().into_owned();
    for (command, params) in [
        ("photo.allMetadata", json!({})),
        ("photo.sourceReport", json!({})),
        ("photo.pixelDefects", json!({})),
        ("camera.pixelMap.calibrate", json!({"paths": [path.clone()]})),
    ] {
        let path = path.clone();
        lcc_testkit::within(20, move || {
            let mut s = session_on(&path);
            let id = s.catalog.photos().next().map(|p| p.id.0);
            let mut params = params;
            params["id"] = json!(id);
            params["ids"] = json!([id]);
            // (an answer of either kind: what matters is that there is one)
            let _ = s.execute(command, &params);
        })
        .unwrap_or_else(|e| panic!("{command}: {e}"));
    }
    let p = path.clone();
    assert!(lcc_testkit::within(20, move || crate::chart_profiling::prepare_path(&p).is_err()).expect("prepare_path"));
    let p = path.clone();
    assert!(lcc_testkit::within(20, move || crate::chart_profiling::scan_path(&p).is_none()).expect("scan_path"));
    let p = path.clone();
    assert!(lcc_testkit::within(20, move || crate::cmd::vignetting_calibration::measure(&p, "pipe.nef", None).is_err()).expect("measure"));
    let p = path.clone();
    assert!(
        lcc_testkit::within(20, move || matches!(crate::dng_validate::check_file(&p), lcc_raw::dngdigest::DngCheck::Damaged(_))).expect("dng check")
    );
    let p = path.clone();
    assert!(lcc_testkit::within(20, move || crate::cmd::missing::file_hash(&p).is_none()).expect("file_hash"));
    let p = path.clone();
    assert!(lcc_testkit::within(20, move || crate::export::read_source_file(&p, &|| Ok(())).is_err()).expect("export source"));
    let p = path;
    assert!(lcc_testkit::within(20, move || crate::eyes::load(&crate::eyes::EyeSource::File(p)).is_none()).expect("eyes::load"));
    assert!(Path::new(&fifo).exists(), "the FIFO is left as it was");
}
