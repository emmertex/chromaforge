//! File ▸ Email Photo…: the dialog (long edge and quality of the copies), the background export of
//! the selection into a temporary folder, and the hand-off of the files to the system's mail
//! program ([`lcc_engine::email`]). The export is the ordinary one ([`crate::export_task`]: activity
//! row, ✕, one photo at a time in the order shown); the hand-off runs on its worker when the files
//! are written. With no mail program to ask, the files stay in their folder, which is shown, and
//! the message says where they are.
//!
//! Sources: own design.

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::LccApp;
use crate::state::Dialog;

/// UI commands: (id, label, shortcut, menu).
#[cfg(not(target_arch = "wasm32"))]
pub const COMMANDS: &[crate::menus::UiCommand] = &[
    ("dialog.emailPhoto", "Email Photo…", None, "File"),
    // {ids?, longEdge?, quality?}: exports the photos small and opens a new message with them attached
    ("app.emailPhoto", "Email Photo", None, ""),
];
#[cfg(target_arch = "wasm32")]
pub const COMMANDS: &[crate::menus::UiCommand] = &[];

/// Default and range of the copies' long edge (pixels), and the long edges the dialog offers.
pub const DEFAULT_EDGE: u32 = 1600;
pub const EDGE_RANGE: (u32, u32) = (100, 8000);
pub const EDGES: &[u32] = &[640, 1024, 1600, 2048, 3000];
/// Default JPEG quality.
pub const DEFAULT_QUALITY: u8 = 80;

/// The dialog's state, default first.
pub fn new_dialog() -> Dialog {
    Dialog::EmailPhoto { long_edge: DEFAULT_EDGE, quality: DEFAULT_QUALITY }
}

/// The dialog's `app.emailPhoto` params.
pub fn dialog_params(d: &Dialog) -> Option<Value> {
    let Dialog::EmailPhoto { long_edge, quality } = d else { return None };
    Some(json!({"longEdge": long_edge, "quality": quality}))
}

pub fn enabled(app: &LccApp, id: &str) -> Option<bool> {
    COMMANDS.iter().any(|c| c.0 == id).then(|| !app.session.selected().is_empty() && app.export.is_none() && app.services.write_shared.is_some())
}

pub fn run(app: &mut LccApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    Some(match id {
        "dialog.emailPhoto" if COMMANDS.iter().any(|c| c.0 == id) => {
            app.ui.dialog = Some(new_dialog());
            Ok(Value::Null)
        }
        "app.emailPhoto" if COMMANDS.iter().any(|c| c.0 == id) => start(app, p),
        _ => return None,
    })
}

fn number(p: &Value, key: &str, default: u64, range: (u64, u64)) -> Result<u64, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v
            .as_u64()
            .filter(|n| (range.0..=range.1).contains(n))
            .ok_or_else(|| format!("{key} must be a whole number from {} to {}", range.0, range.1)),
    }
}

/// The export the copies are made with: sRGB JPEGs of at most `edge` pixels on the long side, no location. A video clip
/// in the selection is a movie, not a JPEG, so the same limit sizes it (`videoMaxSide`; it never upscales): without it
/// the whole clip would be transcoded at full size and attached (FX-197).
fn options(edge: u64, quality: u64) -> Result<lcc_engine::export::ExportOptions, String> {
    lcc_engine::export::ExportOptions::from_params(&json!({
        "format": "jpeg",
        "quality": quality,
        "longEdge": edge,
        "videoMaxSide": edge,
        "colorSpace": "srgb",
        "removeLocation": true,
    }))
    .map_err(|e| e.to_string())
}

/// Export the photos (`ids`, else the selection) as small JPEGs into a new temporary folder in the
/// background, then hand them to the mail program → `{background: true, total}`.
pub fn start(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    use lcc_engine::email::{self, Os, Outcome};
    use lcc_engine::export::Destination;
    if app.export.is_some() {
        return Err("an export is already running".into());
    }
    let edge = number(p, "longEdge", u64::from(DEFAULT_EDGE), (u64::from(EDGE_RANGE.0), u64::from(EDGE_RANGE.1)))?;
    let quality = number(p, "quality", u64::from(DEFAULT_QUALITY), (1, 100))?;
    let ids = app.session.targets(p).map_err(|e| e.to_string())?;
    if ids.is_empty() {
        return Err("no photo selected".into());
    }
    if ids.len() > email::MAX_FILES {
        return Err(format!("a message takes at most {} attachments: select fewer photos", email::MAX_FILES));
    }
    let opts = options(edge, quality)?;
    let after = app.session.after_export(&opts)?;
    let items = lcc_engine::export::prepare_batch(&mut app.session, &ids, &opts)?;
    let dir = email::temp_dir(lcc_brand::BINARY)?;
    let to = Destination { dir: dir.to_string_lossy().into_owned(), exact: None, ..Default::default() };
    let desktop = app.session.desktop.clone();
    let then: crate::export_task::Then = Box::new(move |files: &[Value]| {
        let paths: Vec<PathBuf> = files.iter().filter_map(lcc_engine::export::FileOutcome::written_path).map(PathBuf::from).collect();
        if paths.is_empty() {
            return None;
        }
        let shown = match email::hand_off(&*desktop, Os::current(), &paths, "", &email::find_program) {
            Ok(Outcome::Opened { program }) => json!({"opened": program, "count": paths.len(), "dir": dir}),
            Ok(Outcome::Folder { dir, why }) => json!({"folder": dir, "why": why, "count": paths.len()}),
            Err(why) => json!({"folder": dir, "why": why, "count": paths.len()}),
        };
        Some(json!({"email": shown}))
    });
    crate::export_task::start_then(app, items, opts, to, Some(after), Some(then))
}

/// The toast's account of the hand-off (`email` of the batch's last result).
pub fn note(e: &Value) -> String {
    match e.get("folder").and_then(Value::as_str) {
        Some(dir) => {
            let why = e.get("why").and_then(Value::as_str).unwrap_or("");
            crate::i18n::tr_format!("Not emailed: {why}. The photos are in {dir}", why = why, dir = dir)
        }
        None => crate::i18n::tr_format!("New email opened · {n} attached", n = e.get("count").and_then(Value::as_u64).unwrap_or(0)),
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use lcc_engine::desktop::{Recorder, Request};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn app_with(rec: Arc<Recorder>) -> LccApp {
        let services = crate::Services { write_shared: Some(Arc::new(lcc_engine::export::write_file)), ..Default::default() };
        let mut app = LccApp::new(lcc_engine::Session::with_demo(), services);
        app.session.desktop = rec;
        app
    }

    fn finish(app: &mut LccApp) {
        let ctx = egui::Context::default();
        let deadline = Instant::now() + Duration::from_secs(300);
        while app.export.is_some() {
            crate::export_task::poll(app, &ctx);
            assert!(Instant::now() < deadline, "the export did not finish");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The menu item opens the dialog; confirming exports the selection small into a temp folder and
    /// asks the desktop for a mail program (recorded, never opened). With no mail program the files stay in
    /// their folder and the folder is shown. (Either way the files are what was asked for.)
    #[test]
    fn the_selection_is_exported_small_and_handed_to_the_mail_program() {
        let rec = Arc::new(Recorder::default());
        let mut app = app_with(rec.clone());
        assert!(crate::menus::menu_entries(&app).iter().any(|e| e.id == "dialog.emailPhoto" && e.menu == ["File"]));
        let ids: Vec<u64> = app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
        app.run("library.select", json!({"ids": ids, "active": ids[0]})).unwrap();
        app.run("dialog.emailPhoto", json!({})).unwrap();
        let Some(Dialog::EmailPhoto { long_edge, .. }) = app.ui.dialog.as_mut() else { panic!("no email dialog") };
        *long_edge = 320;
        let params = dialog_params(app.ui.dialog.as_ref().unwrap()).unwrap();
        app.ui.dialog = None;
        app.run("app.emailPhoto", params).unwrap();
        assert!(app.export.is_some(), "the export runs in the background");
        assert_eq!(app.session.activity.list().len(), 1, "with its row in the activity stack");
        finish(&mut app);
        let result = app.last_export_result.clone().expect("the batch reports");
        let files: Vec<&str> = result["files"].as_array().unwrap().iter().filter_map(|f| f["path"].as_str()).collect();
        assert_eq!(files.len(), 2, "{result}");
        let mail = result["files"].as_array().unwrap().last().unwrap()["email"].clone();
        assert!(mail.is_object(), "the hand-off is reported: {result}");
        for f in &files {
            let bytes = std::fs::read(f).unwrap();
            assert!(bytes.starts_with(&[0xFF, 0xD8]), "{f} is a JPEG");
            let head = lcc_codecs::read_header(&bytes).unwrap();
            assert!(head.width.max(head.height) <= 320, "{f}: {}x{}", head.width, head.height);
        }
        // either a mail program was launched with every file, or the folder was shown instead
        let requests = rec.requests();
        match (mail["opened"].is_string(), mail["folder"].is_string()) {
            (true, _) => {
                assert!(matches!(requests.as_slice(), [Request::Launch(line)] if files.iter().all(|f| line.iter().any(|a| a == f))), "{requests:?}")
            }
            (_, true) => assert!(matches!(requests.as_slice(), [Request::Reveal(_)]), "{requests:?}"),
            _ => panic!("neither opened nor shown: {mail}"),
        }
        assert!(app.session.activity.list().is_empty());
        if let Some(dir) = files.first().and_then(|f| std::path::Path::new(f).parent()) {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn bad_params_and_a_busy_export_are_errors_not_panics() {
        let mut app = app_with(Arc::new(Recorder::default()));
        for bad in [json!({"longEdge": 5}), json!({"longEdge": "x"}), json!({"quality": 0}), json!({"quality": 500}), json!({"ids": [1.5]})] {
            assert!(start(&mut app, &bad).is_err(), "{bad}");
        }
        assert!(app.export.is_none());
        assert!(note(&json!({"folder": "/tmp/x", "why": "no mail program"})).contains("/tmp/x"));
    }

    /// FX-197: the long-edge limit sizes a video clip's movie too, at, below and above the clip's size (it never upscales).
    #[test]
    fn the_long_edge_also_limits_a_video_clips_movie() {
        for edge in [u64::from(EDGE_RANGE.0), 640, u64::from(EDGE_RANGE.1)] {
            let o = options(edge, 80).unwrap();
            assert_eq!(o.video_max_side, Some(edge as u32), "longEdge {edge}");
        }
        let dir = lcc_testkit::TempDir::new("lcc-email-clip");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let clip = dir.join("clip.mp4");
        write_clip(&clip, 320, 180, 4);
        let run = |edge: u64| -> (u64, u64) {
            let rec = Arc::new(Recorder::default());
            let services = crate::Services { write_shared: Some(Arc::new(lcc_engine::export::write_file)), ..Default::default() };
            let mut app = LccApp::new(lcc_engine::Session::new().with_fs(), services);
            app.session.desktop = rec;
            app.run("library.import", json!({"paths": [clip.to_string_lossy()]})).unwrap();
            let id = app.session.catalog.photos().find(|p| p.file_name == "clip.mp4").expect("the clip is imported").id;
            app.run("library.select", json!({"ids": [id.0], "active": id.0})).unwrap();
            app.run("app.emailPhoto", json!({"longEdge": edge})).unwrap();
            finish(&mut app);
            let result = app.last_export_result.clone().expect("the batch reports");
            let f = result["files"].as_array().unwrap()[0].clone();
            assert!(f["path"].as_str().is_some_and(|p| p.ends_with(".mp4")), "{result}");
            if let Some(dir) = f["path"].as_str().and_then(|p| std::path::Path::new(p).parent()) {
                let _ = std::fs::remove_dir_all(dir);
            }
            (f["width"].as_u64().unwrap(), f["height"].as_u64().unwrap())
        };
        assert_eq!(run(160), (160, 90), "below the clip's size: the movie is made small");
        assert_eq!(run(320), (320, 180), "at the clip's size: unchanged");
        assert_eq!(run(640), (320, 180), "above it: never upscaled");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `w` x `h` 30 fps clip of `frames` flat frames (a test helper: clippy only exempts `#[test]` fns from the unwrap lint).
    #[allow(clippy::unwrap_used)]
    fn write_clip(path: &std::path::Path, w: u32, h: u32, frames: usize) {
        use filmcraft_h264enc::{Encoder, EncoderConfig, PacketFormat, RateControl, YuvFrame};
        use filmcraft_isobmff::{AvcConfig, Brand, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions};
        let mut cfg = EncoderConfig::new(w, h, 30, 1);
        cfg.format = PacketFormat::LengthPrefixed;
        cfg.bframes = 0;
        cfg.keyint = 30;
        cfg.scenecut = false;
        cfg.rate = RateControl::Crf(12.0);
        cfg.threads = 1;
        let mut enc = Encoder::new(cfg).unwrap();
        let (wu, hu) = (w as usize, h as usize);
        let mut packets = Vec::new();
        for k in 0..frames {
            let (y, u, v) = (vec![(16 + 3 * k) as u8; wu * hu], vec![128u8; wu * hu / 4], vec![128u8; wu * hu / 4]);
            packets.extend(enc.encode(&YuvFrame { y: &y, u: &u, v: &v, y_stride: wu, uv_stride: wu / 2 }, k as i64).unwrap());
        }
        packets.extend(enc.flush());
        let avcc = AvcConfig::parse(&enc.avcc()).unwrap();
        let mut mux = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).unwrap();
        let t = mux.add_track(TrackConfig::new(SampleEntry::avc(avcc, w as u16, h as u16), 30)).unwrap();
        for (k, p) in packets.iter().enumerate() {
            let off = (p.pts - k as i64) as i32;
            mux.write_sample(t, WriteSample { data: &p.data, duration: 1, composition_offset: off, is_sync: p.keyframe }).unwrap();
        }
        std::fs::write(path, mux.finish().unwrap().into_inner()).unwrap();
    }
}
