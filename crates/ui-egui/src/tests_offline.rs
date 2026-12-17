use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use lcc_catalog::{Op, Photo, PhotoId, Source};
use lcc_engine::{LibrarySource, Session};
use serde_json::json;

use crate::headless::Headless;
use crate::state::{RightPanel, ViewMode};
use crate::{LccApp, Services};

const SLOW: Duration = Duration::from_millis(400);

const FRAME_LIMIT: Duration = Duration::from_millis(300);
const N: u64 = 12;

#[derive(Clone, Default)]
struct Calls {
    threads: Arc<Mutex<Vec<ThreadId>>>,
    n: Arc<AtomicUsize>,
}

impl Calls {
    fn record(&self) {
        self.threads.lock().unwrap().push(std::thread::current().id());
        self.n.fetch_add(1, Ordering::SeqCst);
    }
    fn on(&self, t: ThreadId) -> usize {
        self.threads.lock().unwrap().iter().filter(|x| **x == t).count()
    }
}

fn offline_library(calls: &Calls) -> Session {
    let mut s = Session::new();
    for i in 0..N {
        let path = format!("/app-offline-nas/IMG_{i:03}.jpg");
        let p = Photo::new(PhotoId(i + 1), Source::File { path }, &format!("IMG_{i:03}.jpg"), "JPEG", 600, 400, "2026-01-01T00:00:00");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    s.media.smart_dir = Some(std::env::temp_dir().join("app-offline-smart-previews-none"));
    let c = calls.clone();
    s.media.availability.set_probe(Arc::new(move |_| {
        c.record();
        std::thread::sleep(SLOW);
        false
    }));
    s
}

fn frame_budget(worst: Duration, what: &str) {
    if lcc_brand::env_is_set("PERF_ASSERT") {
        assert!(worst < FRAME_LIMIT, "{what} frame took {worst:?}");
    } else if worst >= FRAME_LIMIT {
        eprintln!("note: {what} frame took {worst:?} (over {FRAME_LIMIT:?}; set {} to enforce)", lcc_brand::env_var("PERF_ASSERT"));
    }
}

fn max_frame(h: &mut Headless, frames: usize) -> Duration {
    let mut worst = Duration::ZERO;
    for _ in 0..frames {
        let t0 = Instant::now();
        h.step();
        worst = worst.max(t0.elapsed());
    }
    worst
}

#[test]
fn offline_originals_never_block_a_frame() {
    let calls = Calls::default();
    let app = LccApp::new(offline_library(&calls), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let ui_thread = std::thread::current().id();
    h.app.ui.view = ViewMode::PhotoGrid;
    h.step();

    h.step();
    assert!(h.app.fonts_ready, "the UI is initialized before frame timing starts");
    assert!(h.app.session.media.availability.is_background(), "the app checks files off the UI thread");

    h.app.session.execute("library.select", &json!({"ids": [1]})).unwrap();
    let worst = max_frame(&mut h, 20);
    frame_budget(worst, "grid");

    h.app.ui.view = ViewMode::Detail;
    h.app.ui.right = RightPanel::Info;
    let worst = max_frame(&mut h, 20);
    frame_budget(worst, "Info panel");

    h.app.ui.view = ViewMode::PhotoGrid;
    h.app.ui.right = RightPanel::None;
    h.app.session.execute("library.source", &json!({"kind": "missing"})).unwrap();
    assert_eq!(h.app.session.source, LibrarySource::Missing);
    let t0 = Instant::now();
    let mut worst = Duration::ZERO;
    while h.app.session.visible().len() < N as usize && t0.elapsed() < Duration::from_secs(60) {
        let f = Instant::now();
        h.step();
        worst = worst.max(f.elapsed());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(h.app.session.visible().len(), N as usize, "every photo found missing in the end");
    frame_budget(worst, "Missing Photos");

    h.app.session.execute("library.select", &json!({"ids": [1, 2, 3]})).unwrap();
    h.app.ui.dialog = Some(crate::state::Dialog::Rename { template: "Trip-{seq:3}".into(), start: 1, texts: Default::default() });
    let worst = max_frame(&mut h, 20);
    frame_budget(worst, "Rename dialog");

    assert!(calls.n.load(Ordering::SeqCst) > 0, "the probe was asked");
    assert_eq!(calls.on(ui_thread), 0, "the slow probe never ran on the UI thread");
}

#[test]
fn import_reads_files_off_the_ui_thread_and_can_be_cancelled() {
    let dir = lcc_testkit::TempDir::new("lc-ui-slow-import");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let n = 120;
    for i in 0..n {
        std::fs::write(dir.join(format!("IMG_{i:03}.jpg")), format!("not really a jpeg {i}")).unwrap();
    }
    let calls = Calls::default();
    let mut s = Session::new();
    let c = calls.clone();
    s.media.file_probe = Some(Arc::new(move |p: &str| {
        c.record();
        std::thread::sleep(Duration::from_millis(150));
        Ok(lcc_engine::media::ProbeInfo { width: 60, height: 40, format: "JPEG".into(), content_hash: Some(p.to_string()), ..Default::default() })
    }));
    let app = LccApp::new(s, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let ui_thread = std::thread::current().id();
    h.step();

    h.step();
    assert!(h.app.fonts_ready, "the UI is initialized before import timing starts");
    let undo0 = h.app.session.undo.len();
    crate::import::start_paths(&mut h.app, vec![dir.to_string_lossy().to_string()]).unwrap();

    let t0 = Instant::now();
    let mut worst = Duration::ZERO;
    while h.app.import.as_ref().is_some_and(|t| t.imported < 8) && t0.elapsed() < Duration::from_secs(60) {
        let f = Instant::now();
        h.step();
        worst = worst.max(f.elapsed());
        std::thread::sleep(Duration::from_millis(5));
    }
    frame_budget(worst, "import");
    assert!(h.app.import.is_some(), "still importing");
    let status = h.app.import.as_ref().map(crate::import::ImportTask::status).unwrap_or_default();
    assert!(status["total"].as_u64().unwrap_or(0) >= 8, "{status}");

    let id = h.app.session.activity.list().first().map(|t| t.id).expect("an import row");
    let cross = format!("activity:cancel:{id}");
    assert!(h.step_until(Duration::from_secs(10), |h| h.app.widgets.iter().any(|(w, _)| *w == cross)), "the row shows");
    let r = h.request("ui.clickWidget", json!({"id": cross}), Duration::from_secs(10));
    assert_eq!(r["ok"], true, "{r}");
    let t0 = Instant::now();
    while h.app.import.is_some() && t0.elapsed() < Duration::from_secs(60) {
        h.step();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(h.app.import.is_none(), "stopped");
    let added = h.app.session.catalog.len();
    assert!((8..n).contains(&added), "cancelled part-way: {added} of {n} added");
    assert_eq!(h.app.session.undo.len(), undo0 + 1, "one undo step");
    assert_eq!(calls.on(ui_thread), 0, "files were never read on the UI thread");
    let _ = std::fs::remove_dir_all(&dir);
}
