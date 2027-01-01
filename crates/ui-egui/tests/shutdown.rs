use std::time::{Duration, Instant};

use lcc_ui_egui::headless::Headless;
use lcc_ui_egui::{LccApp, Services};
use serde_json::json;

#[test]
fn shutdown_leaves_no_render_worker_running() {
    let services = Services { png: None, ..Default::default() };
    lcc_engine::scene_disk::use_build_dir();
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::with_demo(), services), [1200.0, 760.0], 1.0);

    let t0 = Instant::now();
    while h.app.renderer.live_workers() == 0 || h.app.renderer.in_flight() == 0 {
        assert!(t0.elapsed() < Duration::from_secs(120), "no render started");
        h.step();
    }
    assert!(!lcc_engine::gpu::shutting_down());

    assert!(h.app.shutdown(Duration::from_secs(120)), "the jobs that were running ended in time");
    assert_eq!(h.app.renderer.live_workers(), 0);
    assert_eq!(h.app.renderer.queued(), 0, "jobs that had not started are dropped");
    assert!(lcc_engine::gpu::shutting_down());
    assert!(lcc_engine::gpu::wait_idle(Duration::ZERO), "nothing is inside the GPU");

    for _ in 0..3 {
        h.step();
    }
    assert_eq!(h.app.renderer.live_workers(), 0);
    assert_eq!(h.app.renderer.queued(), 0);

    let id = h.app.session.active().or_else(|| h.app.session.catalog.photos().next().map(|p| p.id)).expect("a demo photo");
    let job = h.app.session.render_job(id, 300, 200, false, true).expect("a render job");
    assert_eq!(job.run().rendered.err().as_deref(), Some(lcc_engine::gpu::CLOSING));

    a_file_being_written_is_given_a_moment(&mut h);
}

/// Metadata that is being written into an image file when the app ends (here with nothing else left to wait for): the
/// write is given up, and the end waits for its temporary file to be gone, but not for good.
fn a_file_being_written_is_given_a_moment(h: &mut Headless) {
    use lcc_engine::embedded_sync::Stage;
    let dir = lcc_testkit::TempDir::new("lc-ui-shutdown-image-file");
    let img = lcc_raster::Rgba8::from_fn(32, 24, |x, y| [(x * 7) as u8, (y * 9) as u8, 90, 255]);
    let bytes = lcc_codecs::encode_jpeg(&lcc_codecs::EncodeImage::rgba8(&img), 90, Default::default(), &Default::default()).unwrap();
    let file = dir.path().join("a.jpg");
    std::fs::write(&file, &bytes).unwrap();
    let files = || std::fs::read_dir(dir.path()).unwrap().count();

    let mut s = lcc_engine::Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let ids = json!([s.catalog.photos().next().unwrap().id.0]);
    s.execute("photo.setMeta", &json!({"ids": ids, "title": "After"})).unwrap();
    s.execute("photo.writeMetadataToImageFiles", &json!({"ids": ids, "confirm": true, "overwrite": true, "background": true})).unwrap();
    s.hold_embedded_work(Some(Stage::Copy));
    s.execute("photo.embeddedMetadataPump", &json!({"budgetMs": 0})).unwrap();
    let t0 = Instant::now();
    while s.embedded_work_held() == 0 {
        assert!(t0.elapsed() < Duration::from_secs(120), "the file is not written");
        std::thread::sleep(Duration::from_millis(1));
    }
    h.app.session = s;
    assert!(!h.app.shutdown(Duration::from_millis(50)), "a drive that does not answer is not waited for");
    assert!(!h.app.session.embedded_job_running());
    assert_eq!(files(), 2);
    h.app.session.hold_embedded_work(None);
    assert!(h.app.shutdown(Duration::from_secs(120)));
    assert_eq!(files(), 1, "the temporary file is gone");
    assert_eq!(std::fs::read(&file).unwrap(), bytes, "and the original as it was");
}
