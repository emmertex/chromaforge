//! An in-process [`Session`] that answers the control-channel methods the MCP tools use, so the
//! MCP server (and the CLI) work without a window.

use std::path::Path;

use lcc_engine::Session;
use lcc_engine::catalog::PhotoId;
use lcc_raster::Rgba8;
use serde_json::{Value, json};

use crate::backend::{Backend, BackendError, ProgressHook};

/// Headless backend: a [`Session`] with filesystem hooks.
pub struct Headless {
    pub session: Session,
    progress: Option<ProgressHook>,
    /// The caller is the user at a shell (`run`), not an agent (`mcp`): it may choose the program
    /// Edit In starts, and a scan it left running (quality, culling) is run to its end at exit. Off unless set.
    pub trusted: bool,
    /// The last `slideshow.export`'s status ([`crate::slideshow`]).
    pub(crate) slideshow_last: Option<Value>,
}

impl Drop for Headless {
    /// Snapshot a persistent library on exit (a no-op for in-memory sessions), after any Apple
    /// Photos import still running (`export.addToPhotos {wait: false}`) has ended: the process
    /// must not end in the middle of one, abandoning osascript and the import's result.
    fn drop(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.session.wait_for_photos_imports();
        // nothing pumps a background scan without a window: end each with its results written (#1768) — the
        // user's `run` does the rest of the work, an agent's server stops it between batches
        for ended in self.session.finish_scans_before_exit(self.trusted) {
            if let Some(e) = ended["error"].as_str() {
                log::error!("a scan's results could not be written before exiting: {e}");
            }
        }
        let _ = self.session.close_library();
    }
}

impl Default for Headless {
    fn default() -> Self {
        Self::new(
            Session::new()
                .with_fs()
                .with_default_denoise_models()
                .with_default_genfill()
                .with_system_clock()
                .with_default_connections()
                .with_default_face_models()
                .with_default_ml_models()
                .with_default_lens_profiles()
                .with_default_sam3_model(),
        )
    }
}

impl Headless {
    pub fn new(session: Session) -> Self {
        Self { session, progress: None, trusted: false, slideshow_last: None }
    }

    /// A headless session with the procedurally generated demo library.
    pub fn demo() -> Self {
        Self::new(
            Session::with_demo()
                .with_fs()
                .with_default_denoise_models()
                .with_default_genfill()
                .with_system_clock()
                .with_default_connections()
                .with_default_face_models()
                .with_default_ml_models()
                .with_default_lens_profiles()
                .with_default_sam3_model(),
        )
    }

    fn photo_or_active(&self, p: &Value) -> Result<PhotoId, String> {
        let given = match p.get("id") {
            None | Some(Value::Null) => None,
            Some(v) => Some(PhotoId(v.as_u64().ok_or_else(|| format!("`id` must be a non-negative integer photo id, got {v}"))?)),
        };
        given.or(self.session.active()).ok_or_else(|| "no photo (import one or pass `id`)".to_string())
    }

    /// Render `id` (or the active photo) so its long edge is at most `size` pixels.
    pub fn render(&mut self, p: &Value, default_size: u64) -> Result<Rgba8, String> {
        let id = self.photo_or_active(p)?;
        let size = p.get("size").or(p.get("longEdge")).and_then(Value::as_u64).unwrap_or(default_size).clamp(16, 16384) as usize;
        // a picture to be written (`written`, or a `path`) must hold every spot of the photo
        let written = p.get("written").and_then(Value::as_bool).unwrap_or_else(|| p.get("path").and_then(Value::as_str).is_some());
        let render = if written { self.session.render_to_write(id, size, size) } else { self.session.render_now(id, size, size) };
        Ok(render?.image)
    }

    /// The UI command `app.export`, emulated with the same parameters as the desktop app
    /// (see `lcc_engine::export::ExportOptions::from_json`, plus `ids`, `dir`, `path`).
    /// With `path` and no `format`, the format follows the path's extension ([`ExtensionPick`]); a path that names none
    /// is written as a PNG.
    fn export(&mut self, p: &Value) -> Result<Value, String> {
        use lcc_engine::export::{BatchStop, Destination, ExportFormat, ExportOptions, ExtensionPick, prepare_batch, run_batch_outcome};
        let p = &self.session.export_params_or(p, ExportFormat::Png)?;
        // `bitDepth` is checked against the format written
        let mut opts = ExportOptions::from_params_or(p, ExportFormat::Png).map_err(|e| e.to_string())?;
        let exact = p.get("path").and_then(Value::as_str);
        // the extension of a path picks the format (`from_params_or`, by [`ExtensionPick`], as for the command line's
        // `render`; a path that names none is written as a PNG here, the fallback this backend has always had and
        // pins in `export_checks_the_depth_of_the_format_a_bare_path_gets`: `render` refuses it instead). A movie path
        // picks the clip's movie format, the format staying a rendered one.
        if let (Some(path), None, None) = (exact, p.get("format"), p.get("videoFormat"))
            && let Some(ExtensionPick::Movie(video)) = ExtensionPick::of(path)
        {
            opts.video_format = video;
        }
        // the default size is the engine's one decision ([`ExportOptions::default_size`]), the tool's too
        let default_size = opts.apply_default_size(p);
        let ids: Vec<_> = match p.get("ids").and_then(Value::as_array) {
            Some(a) => a
                .iter()
                .map(|v| serde_json::from_value(v.clone()).map_err(|_| format!("`ids` must be non-negative integer photo ids, got {v}")))
                .collect::<Result<_, _>>()?,
            // like the desktop app: the selection (in grid order), else the given / active photo
            None if p.get("id").is_none() && self.session.selection.ids.len() > 1 => {
                let sel: std::collections::HashSet<_> = self.session.selection.ids.iter().copied().collect();
                self.session.visible_cloned().into_iter().filter(|id| sel.contains(id)).collect()
            }
            None => vec![self.photo_or_active(p)?],
        };
        let dir = p.get("dir").and_then(Value::as_str).unwrap_or("");
        let write = &mut lcc_engine::export::write_file;
        // Add to Apple Photos: refused before anything is written when it can't be done
        let after = self.session.after_export(&opts)?;
        let mut items = prepare_batch(&mut self.session, &ids, &opts)?;
        let total = items.len();
        // video clips: a row in the activity stack whose cancel stops the movie within a frame
        let _video_row = items.iter().any(|i| i.is_video()).then(|| {
            let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let row = self.session.activity.start("export", "Exporting video", lcc_engine::activity::Cancel::Flag(cancel.clone()));
            let h = row.handle();
            let progress: lcc_engine::export_video::VideoProgress =
                std::sync::Arc::new(move |name: &str, x: f64| h.detail(&format!("{name} {:.0}%", x.clamp(0.0, 1.0) * 100.0)));
            lcc_engine::export::set_video_hooks(&mut items, &lcc_engine::export_video::VideoHooks { cancel, progress: Some(progress) });
            row
        });
        // a batch goes on past a photo that fails (a missing original) and lists it in `files`;
        // a single-photo export that fails is an error (upstream #4737)
        let stop_on_error = total == 1;
        let mut hook = self.progress.take();
        let mut cancelled = false;
        let outcome = run_batch_outcome(
            items,
            &opts,
            &Destination::on_disk(dir.to_string(), exact.map(str::to_string)),
            write,
            &|path| Path::new(path).exists(),
            stop_on_error,
            &mut |done, name| {
                cancelled = hook.as_mut().is_some_and(|h| !h(done, total, name));
                !cancelled
            },
        );
        // a single photo that failed is an error (it wrote nothing); a batch stopped by a cancel still reports, marks
        // and hands on the files it wrote, saying it stopped (FX-187)
        if let Some(BatchStop::Failed(e)) = &outcome.stopped
            && !outcome.wrote_any()
        {
            return Err(e.clone());
        }
        if !cancelled && let Some(hook) = hook.as_mut() {
            cancelled = !hook(total, total, "");
        }
        let stopped = outcome.stopped.as_ref().map(BatchStop::name);
        let files = outcome.files;
        lcc_engine::export::mark_exported(&mut self.session, &files);
        // remember for Export with Previous and the Previous Export source, as the desktop app does
        self.session.remember_export(p, dir, default_size, &ids);
        // Single-photo exports also report path/width/height at the top level (back-compat); a
        // per-file error is never promoted to the top level.
        let mut out = files.first().filter(|file| file.get("error").is_none()).cloned().unwrap_or_else(|| json!({}));
        // (a cancelled export adds nothing to Photos, as in the app)
        if let Some(photos) = after.run(&files, cancelled) {
            out["applePhotos"] = photos;
        }
        // plug-in export hooks, then the plug-in destination the export named (if any)
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(r) = lcc_engine::cmd::plugins::after_export(&mut self.session, &files, p.get("pluginDestination")) {
            out["plugins"] = json!(r);
        }
        out["files"] = json!(files);
        if let Some(stopped) = stopped {
            out["stopped"] = json!(stopped);
        }
        Ok(out)
    }
}

impl Backend for Headless {
    fn take_warnings(&mut self) -> Vec<String> {
        self.session.take_notices().iter().map(lcc_engine::notice::Notice::english).collect()
    }

    fn set_progress(&mut self, hook: Option<ProgressHook>) {
        self.progress = hook;
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.call_typed(method, params).map_err(String::from)
    }

    fn call_typed(&mut self, method: &str, params: Value) -> Result<Value, BackendError> {
        let p = if params.is_null() { json!({}) } else { params };
        match method {
            "engine.execute" | "ui.menu.invoke" | "command" => {
                let id = p.get("command").or(p.get("id")).and_then(Value::as_str).ok_or("missing `command`")?;
                let params = p.get("params").cloned().filter(|v| !v.is_null()).unwrap_or(json!({}));
                // an agent's request: the program comes only from what the user set up
                if !self.trusted {
                    lcc_engine::cmd::edit_in::refuse_program_choice(&mut self.session, id, &params)?;
                }
                if id == "app.export" {
                    return self.export(&params).map_err(BackendError::from);
                }
                if let Some(r) = crate::slideshow::run(self, id, &params) {
                    return r.map_err(BackendError::from);
                }
                // as the app's control server: a menu click's reply is the message alone
                self.session.execute(id, &params).map_err(|e| if method == "ui.menu.invoke" { e.to_string().into() } else { e.into() })
            }
            "engine.commands" => {
                let mut v: Vec<Value> = self.session.commands().into_iter().map(|c| serde_json::to_value(c).unwrap_or_default()).collect();
                v.push(json!({"id": "app.export", "label": "Export Now", "menu": [], "shortcut": null,
                    "params": "{path?: output file (.jpg/.png/.tif/.webp/.avif/.jxl/.exr/.psd/.dng) | dir?, ids?, preset?, format?: jpeg|png|tiff|webp|avif|jxl|exr|psd|dng|original, exrPrimaries?: rec2020|acescg, longEdge?|shortEdge?|width?|height?|megapixels?|percent? (default longEdge 3000, never for a video clip's movie, which videoMaxSide sizes; longEdge 0 = full size), fit?: dimensions|widthHeight (with width + height: dimensions fits either orientation, widthHeight limits the width to `width` and the height to `height`), dontEnlarge?, ppi?, quality?: 1..100, jxlLossless?, webpLossless?, jxlEffort?: fast|normal, jxlProgressive?, videoFormat?: h264|prores (video clips export as movies: trim + video edits), videoQuality?: 1..100, videoMaxSide?: px (0 = clip size), limitKb?, colorSpace?: srgb|displayP3|adobeRgb|proPhoto|rec2020, bitDepth?: 8|10|16|32, hdr? (HDR output for HDR edits: gain map JPEG, PQ AVIF / PNG / JPEG XL, float TIFF), hdrMode?: hdr|gainMap (AVIF and JPEG XL: one HDR image, the default, or an SDR image with a gain map), sharpen?: none|screen|matte|glossy, sharpenAmount?: low|standard|high, metadata?: all|allExceptCamera|copyright|copyrightContact|none|custom, metadataFields? (with custom: the groups to write, of copyright creator creatorContact gps placeNames titleCaption categories keywords personKeywords captureTime camera exposure rating software developSettings; not with format original), removeLocation?, removePersonInfo? (leave out person keywords), naming?, startNumber?, customText? (the {custom} token), destinationMode?: specificFolder|sameAsOriginal|chooseLater (sameAsOriginal = each photo into its original's folder, `dir` unused; chooseLater = the desktop app asks for the folder when the export starts, elsewhere `dir` as specificFolder), subfolder? (one folder name), conflict?: unique|overwrite|skip, tiffCompression?: none|lzw|zip, dngCompression?: lossless|deflate|uncompressed, addToPhotos?: bool (macOS: then add the files written to Apple Photos; outcome in `applePhotos`), photosAlbum?: top-level album name (made when missing), watermark?: text | {text?, vertical? (upright columns, right to left), size? (text height, 0.005..0.5 of the short edge; default 0.035), opacity? (0..1; 0.7), anchor?: topLeft|top|topRight|left|center|right|bottomLeft|bottom|bottomRight, insetX? (margin from the left/right edge, 0..0.4 of the short edge; 0.025), insetY? (from the top/bottom edge; 0.025), inset? (sets both), rotation?: 0|90|180|270 (degrees clockwise; 0), color? [r,g,b] sRGB, shadow?, image? (graphic drawn instead of the text), imageWidth? (0.01..1 of the photo's width; 0.2)}}: an unknown parameter, an out-of-range watermark size or a value of the wrong kind is an error, not a default",
                    "enabled": self.session.active().is_some()}));
                for (id, label, params) in crate::slideshow::commands() {
                    v.push(json!({"id": id, "label": label, "menu": [], "shortcut": null, "params": params, "enabled": true}));
                }
                Ok(Value::Array(v))
            }
            "ui.render" => {
                let img = self.render(&p, 1600)?;
                match p.get("path").and_then(Value::as_str) {
                    Some(path) => {
                        self.session.check_write_target(path)?;
                        write_image(Path::new(path), &img, 92)?;
                        Ok(json!({"path": path, "width": img.width, "height": img.height}))
                    }
                    None if p.get("inline").and_then(Value::as_bool).unwrap_or(false) => {
                        let png = encode_image("png", &img, 92)?;
                        Ok(json!({"width": img.width, "height": img.height, "png": lcc_engine::base64::encode(&png)}))
                    }
                    None => Ok(json!({"width": img.width, "height": img.height})),
                }
            }
            "app.export" => self.export(&p).map_err(BackendError::from),
            m if m.starts_with("ui.") || m == "app.quit" => {
                Err(format!("`{m}` needs the desktop app: start `{} --control 7980` and run the MCP server with `--connect`", lcc_brand::BINARY)
                    .into())
            }
            other => Err(format!("unknown method `{other}`").into()),
        }
    }

    fn has_ui(&self) -> bool {
        false
    }

    fn describe(&self) -> String {
        "headless".into()
    }
}

/// Expand folders (recursively, sorted; bounded, see `lcc_engine::walk`) into photo files
/// and make paths absolute. Folders take the extensions `library.import` takes
/// (`lcc_engine::import::EXTENSIONS`), so the two can't drift apart (issue #1080).
pub fn expand_paths(paths: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for p in paths {
        let path = Path::new(p);
        if path.is_dir() {
            let w = lcc_engine::walk::files_in(path, None, lcc_engine::walk::Limits::default(), lcc_engine::import::is_supported);
            out.extend(w.files.iter().map(|f| absolute(f)));
        } else {
            // Explicit files are kept even with unknown extensions (the probe decides).
            out.push(absolute(path));
        }
    }
    out
}

/// `path` as the backend (another process, with its own working folder) can find it.
pub(crate) fn absolute(path: &Path) -> String {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()).to_string_lossy().to_string()
}

/// Encode by extension: `.png` (default), `.jpg`/`.jpeg` (quality), `.tif`/`.tiff`, `.webp` (lossless),
/// `.avif`, `.jxl` — via the shared export encoder (embeds an sRGB profile).
pub fn encode_image(ext: &str, img: &Rgba8, quality: u8) -> Result<Vec<u8>, String> {
    use lcc_engine::export::{ExportFormat, ExportOptions};
    let format = ExportFormat::parse(ext).unwrap_or(ExportFormat::Png);
    lcc_engine::export::encode_image(img, &ExportOptions { format, quality: quality.clamp(1, 100), ..Default::default() })
}

/// Encode by the path's extension and write the file.
pub fn write_image(path: &Path, img: &Rgba8, quality: u8) -> Result<(), String> {
    let ext = path.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
    let bytes = encode_image(&ext, img, quality)?;
    lcc_engine::export::write_file(&path.to_string_lossy(), &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_discovery_matches_engine_extensions() {
        let dir = std::env::temp_dir().join(format!("lc-mcp-discovery-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // (one component at a time: `join("trip/day2")` keeps the `/` on Windows, where the scan reports `\`)
        let nested = dir.join("trip").join("day2");
        std::fs::create_dir_all(&nested).unwrap();
        let mut expected = Vec::new();
        for ext in lcc_engine::import::EXTENSIONS {
            for (folder, name) in [(&dir, format!("lower.{ext}")), (&nested, format!("upper.{}", ext.to_ascii_uppercase()))] {
                let path = folder.join(name);
                std::fs::write(&path, b"discovery only, not a decoded photo").unwrap();
                expected.push(path.to_string_lossy().into_owned());
            }
        }
        std::fs::write(nested.join("notes.txt"), b"not a photo").unwrap();
        let mut found = expand_paths(&[dir.to_string_lossy().into_owned()]);
        expected.sort();
        found.sort();
        assert_eq!(found, expected);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// An agent's request can't choose the program Edit In starts: it is refused and starts or
    /// writes nothing, while a preset the user saved still opens by name.
    #[test]
    fn edit_in_takes_the_program_only_from_a_saved_preset() {
        let dir = std::env::temp_dir().join(format!("lc-mcp-editin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let img = lcc_raster::Rgba8 { width: 8, height: 8, data: vec![[40, 3, 9, 255]; 64] };
        let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
        std::fs::write(dir.join("a.png"), png).unwrap();
        let mut session = Session::new().with_fs();
        session.workflow = lcc_engine::cmd::actions::Workflow::in_dir(Some(dir.join("settings")));
        let desktop = std::sync::Arc::new(lcc_engine::desktop::Recorder::default());
        session.desktop = desktop.clone();
        session.execute("editIn.savePreset", &json!({"name": "Mine", "app": "/opt/ed"})).unwrap();
        let mut h = Headless::new(session);
        h.call("engine.execute", json!({"command": "library.import", "params": {"paths": [dir.join("a.png").to_string_lossy()]}})).unwrap();
        let files = || std::fs::read_dir(&dir).unwrap().count();
        let (before, presets) = (files(), std::fs::read(dir.join("settings/editors.json")).unwrap());
        for (command, params) in [
            ("photo.editIn", json!({"mode": "copy", "app": "/bin/sh", "args": ["-c", "x"], "launch": true})),
            ("photo.editIn", json!({"preset": "Mine", "args": ["-c", "x"], "launch": true})),
            ("photo.openAsLayers", json!({"app": "/bin/sh", "launch": true})),
            ("editIn.savePreset", json!({"name": "Mine", "app": "/bin/sh"})),
        ] {
            let e = h.call("engine.execute", json!({"command": command, "params": params})).unwrap_err();
            assert!(e.contains("preset"), "{command}: {e}");
        }
        assert!(desktop.requests().is_empty(), "nothing started: {:?}", desktop.requests());
        assert_eq!(files(), before, "no copy written");
        assert_eq!(std::fs::read(dir.join("settings/editors.json")).unwrap(), presets, "presets unchanged");
        h.call("engine.execute", json!({"command": "photo.editIn", "params": {"preset": "Mine", "launch": true}})).unwrap();
        let calls = desktop.requests();
        assert!(
            matches!(calls.as_slice(), [lcc_engine::desktop::Request::Launch(line)] if line.first().is_some_and(|a| a == "/opt/ed")),
            "{calls:?}"
        );
        drop(h);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Headless sessions look for the SAM 3 model where the desktop app does, and `segment.model.status` reports it (issue #619).
    #[test]
    fn headless_sessions_get_the_sam3_model_folder() {
        let dir = lcc_engine::config::default_sam3_dir();
        assert_eq!(Headless::default().session.segmenter.dir, dir);
        assert_eq!(Headless::demo().session.segmenter.dir, dir);
        let dir = std::env::temp_dir().join("lc-mcp-sam3-dir");
        let mut session = Session::new();
        session.segmenter.dir = Some(dir.clone());
        let mut h = Headless::new(session);
        let r = h.call("engine.execute", json!({"command": "segment.model.status", "params": {}})).unwrap();
        assert_eq!(r["dir"], json!(dir.display().to_string()), "{r}");
    }

    /// `--import <folder>` picks up every extension `library.import` takes, HEIC included (issue #1080).
    #[test]
    fn expand_paths_takes_the_engine_extensions() {
        let dir = std::env::temp_dir().join(format!("lc-mcp-expand-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for e in lcc_engine::import::EXTENSIONS {
            std::fs::write(dir.join(format!("a.{e}")), b"x").unwrap();
        }
        std::fs::write(dir.join("B.HEIC"), b"x").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        let found = expand_paths(&[dir.to_string_lossy().to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
        let ext = |f: &String| Path::new(f).extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
        let mut got: Vec<String> = found.iter().map(ext).collect();
        got.sort();
        let mut want: Vec<String> = lcc_engine::import::EXTENSIONS.iter().map(|e| e.to_string()).chain(["HEIC".to_string()]).collect();
        want.sort();
        assert_eq!(got, want);
    }

    /// A headless session stamps imports and edits with the system clock, not the engine's fixed test clock.
    #[test]
    fn headless_uses_the_system_clock() {
        const FIXED: &str = "2026-09-30T12:00:00";
        assert_ne!((Headless::default().session.clock)(), FIXED);
        assert_ne!((Headless::demo().session.clock)(), FIXED);
    }

    /// `app.export` without `ids` exports the selection (as the desktop app does), else the active photo.
    #[test]
    fn export_follows_the_selection() {
        let dir = std::env::temp_dir().join(format!("lc-mcp-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut h = Headless::demo();
        let ids: Vec<u64> = h.session.visible_cloned().iter().take(3).map(|p| p.0).collect();
        h.call("engine.execute", json!({"command": "library.select", "params": {"ids": ids}})).unwrap();
        let r = h
            .call("engine.execute", json!({"command": "app.export", "params": {"dir": dir.to_string_lossy(), "longEdge": 64, "format": "png"}}))
            .unwrap();
        assert_eq!(r["files"].as_array().map(Vec::len), Some(3), "{r}");
        h.call("engine.execute", json!({"command": "library.select", "params": {"ids": [ids[0]]}})).unwrap();
        let r = h
            .call("engine.execute", json!({"command": "app.export", "params": {"dir": dir.to_string_lossy(), "longEdge": 64, "format": "png"}}))
            .unwrap();
        assert_eq!(r["files"].as_array().map(Vec::len), Some(1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// FX-187: a headless batch cancelled part-way (the client's cancel) still reports the files it wrote, marks
    /// their photos exported and says it stopped, rather than ending in an error that drops them. A cancel that
    /// comes only once every photo is written leaves the batch complete.
    #[test]
    fn a_cancelled_headless_batch_reports_and_marks_what_it_wrote() {
        for cancel_at in [1, 2, 3] {
            let out = std::env::temp_dir().join(format!("lc-mcp-cancel-export-{}-{cancel_at}", std::process::id()));
            let _ = std::fs::remove_dir_all(&out);
            let mut h = Headless::demo();
            let ids: Vec<u64> = h.session.visible_cloned().iter().take(3).map(|p| p.0).collect();
            // (the hook is called before each photo with the photos done, then once with the total)
            h.set_progress(Some(Box::new(move |done, _, _| done < cancel_at)));
            let r = h.call("app.export", json!({"ids": ids, "dir": out.to_string_lossy(), "longEdge": 32, "format": "png"})).unwrap();
            let files = r["files"].as_array().unwrap();
            assert_eq!(files.len(), cancel_at, "{cancel_at}: {r}");
            assert_eq!(r.get("stopped").and_then(Value::as_str), (cancel_at < ids.len()).then_some("cancelled"), "{cancel_at}: {r}");
            for (i, id) in ids.iter().enumerate() {
                let exported = h.session.catalog.photo(PhotoId(*id)).unwrap().exported.is_some();
                assert_eq!(exported, i < cancel_at, "{cancel_at}: photo {i} marked exported only when written: {r}");
            }
            for f in files {
                assert!(Path::new(f["path"].as_str().unwrap()).is_file(), "{cancel_at}: {r}");
            }
            let _ = std::fs::remove_dir_all(&out);
        }
    }

    /// A headless export is remembered as the desktop app remembers it: Export with Previous and the Previous Export
    /// source.
    /// An export to one `path` takes its format from the extension (case and spelling as the command line's `render`
    /// reads it, one engine reading, `ExtensionPick`); a path that names none is written as a PNG, the pinned fallback
    /// of this backend (`render` refuses it).
    #[test]
    fn the_extension_of_a_path_picks_the_format_and_an_unknown_one_is_a_png() {
        let dir = std::env::temp_dir().join(format!("lc-mcp-export-ext-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut h = Headless::demo();
        let id = h.session.visible_cloned()[0].0;
        for (name, magic) in [
            ("a.JPG", &b"\xff\xd8"[..]),
            ("a.jpeg", b"\xff\xd8"),
            ("a.png", b"\x89PNG"),
            ("a.bin", b"\x89PNG"),
            ("noextension", b"\x89PNG"),
            ("a.", b"\x89PNG"),
        ] {
            h.call("app.export", json!({"id": id, "path": dir.join(name).to_string_lossy(), "longEdge": 32}))
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            let bytes = std::fs::read(dir.join(name)).unwrap();
            assert!(bytes.starts_with(magic), "{name}: {:?}", &bytes[..4.min(bytes.len())]);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_headless_export_is_remembered() {
        let dir = std::env::temp_dir().join(format!("lc-mcp-export-previous-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut h = Headless::demo();
        let ids: Vec<u64> = h.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
        h.call("app.export", json!({"ids": ids, "dir": dir.to_string_lossy(), "format": "png"})).unwrap();
        let last = h.session.last_export.clone().unwrap();
        assert_eq!((last["dir"].as_str(), last["format"].as_str()), (Some(dir.to_string_lossy().as_ref()), Some("png")), "{last}");
        assert_eq!(last["longEdge"], 3000, "the size written is the size remembered: {last}");
        assert!(last.get("ids").is_none() && last.get("path").is_none(), "{last}");
        h.call("engine.execute", json!({"command": "library.source", "params": {"kind": "previousExport"}})).unwrap();
        let shown: Vec<u64> = h.session.visible_cloned().iter().map(|p| p.0).collect();
        assert_eq!(shown.len(), 2, "{shown:?}");
        assert!(ids.iter().all(|i| shown.contains(i)), "{shown:?}");
        // an export to one path remembers the folder of the last export, not the path
        h.call("app.export", json!({"id": ids[0], "path": dir.join("one.png").to_string_lossy(), "longEdge": 32})).unwrap();
        let last = h.session.last_export.clone().unwrap();
        assert_eq!((last["dir"].as_str(), last["longEdge"].as_u64()), (Some(dir.to_string_lossy().as_ref()), Some(32)), "{last}");
        assert!(last.get("path").is_none() && last.get("id").is_none(), "{last}");
        // a copy of an original takes no default size, so none is remembered
        let out =
            h.call("engine.execute", json!({"command": "library.import", "params": {"paths": [dir.join("one.png").to_string_lossy()]}})).unwrap();
        let copy = dir.join("copies");
        h.call("app.export", json!({"ids": [out["imported"][0]], "dir": copy.to_string_lossy(), "format": "original"})).unwrap();
        let last = h.session.last_export.clone().unwrap();
        assert!(last.get("longEdge").is_none(), "{last}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The headless backend remembers an export through the one function every front end calls
    /// (`Session::remember_export`): what it holds is what that function makes of the same input, in the cases where the
    /// front ends used to differ. The desktop app's own `app.export` passes no default size (it has none), pinned in
    /// `ui-egui`'s `an_app_export_is_remembered_as_every_front_end_remembers_it`; this backend passes it when it applied
    /// the default size, and keeps the previous export's folder when the call names none.
    #[test]
    fn a_headless_export_is_remembered_as_every_front_end_remembers_it() {
        let dir = std::env::temp_dir().join(format!("lc-mcp-export-remember-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut h = Headless::demo();
        let ids: Vec<PhotoId> = h.session.visible_cloned().into_iter().take(2).collect();
        let mut reference = Session::with_demo();
        let named = json!({"ids": ids.iter().map(|i| i.0).collect::<Vec<_>>(), "dir": dir.to_string_lossy(), "format": "png"});
        // a size named: that size is remembered; none: the default is
        for (call, default_size) in [(json!({"longEdge": 32}), false), (json!({}), true)] {
            let mut p = named.clone();
            p.as_object_mut().unwrap().extend(call.as_object().unwrap().clone());
            h.call("app.export", p.clone()).unwrap();
            reference.remember_export(&p, &dir.to_string_lossy(), default_size, &ids);
            assert_eq!(h.session.last_export, reference.last_export, "{p}");
            assert_eq!(h.session.previous_export, reference.previous_export);
        }
        // no folder named: the previous export's folder (the same function's rule), written to nowhere
        // that is not the previous folder: an export to one path
        let one = json!({"id": ids[0].0, "path": dir.join("one.png").to_string_lossy(), "longEdge": 32});
        h.call("app.export", one.clone()).unwrap();
        reference.remember_export(&one, "", false, &ids[..1]);
        assert_eq!(h.session.last_export, reference.last_export);
        assert_eq!(h.session.last_export.as_ref().and_then(|l| l.get("dir")).and_then(Value::as_str), Some(dir.to_string_lossy().as_ref()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Upstream #4737 (issue #4714): a missing original in a headless export is reported per file, and later photos still export.
    #[test]
    fn a_missing_original_does_not_stop_a_headless_batch_export() {
        let base = std::env::temp_dir().join(format!("lc-mcp-missing-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (source, output) = (base.join("source"), base.join("output"));
        std::fs::create_dir_all(&source).unwrap();

        let mut h = Headless::demo();
        let mut ids = Vec::new();
        for (i, name) in ["missing.png", "before.png", "after.png"].into_iter().enumerate() {
            let img = lcc_raster::Rgba8 { width: 8, height: 8, data: vec![[20 + i as u8, 3, 9, 255]; 64] };
            let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
            let path = source.join(name);
            std::fs::write(&path, &png).unwrap();
            let r = crate::call_tool(&mut h, "import", &json!({"paths": [path.to_string_lossy()]}));
            assert!(!r.is_error, "{r:?}");
            ids.push(h.session.catalog.photos().find(|p| p.file_name == name).unwrap().id.0);
        }
        std::fs::remove_file(source.join("missing.png")).unwrap();

        let r = h.call("app.export", json!({"ids": ids, "dir": output.to_string_lossy(), "longEdge": 32, "format": "png"})).unwrap();
        let files = r["files"].as_array().unwrap();
        assert_eq!(files.len(), 3, "{r}");
        assert!(files[0]["error"].as_str().is_some_and(|e| e.contains("missing.png")), "{r}");
        assert!(r.get("error").is_none(), "{r}");
        assert!(output.join("before.png").is_file(), "{r}");
        assert!(output.join("after.png").is_file(), "{r}");

        let _ = std::fs::remove_dir_all(&base);
    }

    /// A new library in a temporary folder holding `count` identical small photos, open in a
    /// headless session. Returns the session, the library folder and the photo ids.
    fn library_of(tag: &str, count: usize) -> (Headless, std::path::PathBuf, Vec<u64>) {
        let dir = std::env::temp_dir().join(format!("lc-mcp-exit-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let source = dir.join("source");
        std::fs::create_dir_all(&source).unwrap();
        let mut paths = Vec::new();
        for i in 0..count {
            // (a different corner pixel: identical files are duplicates, not two photos)
            let mut data = vec![[90, 120, 30, 255]; 64 * 48];
            data[0] = [i as u8, 0, 0, 255];
            let img = lcc_raster::Rgba8 { width: 64, height: 48, data };
            let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
            let path = source.join(format!("{i:02}.png"));
            std::fs::write(&path, png).unwrap();
            paths.push(path.to_string_lossy().into_owned());
        }
        let lib = dir.join("library");
        let mut h = Headless::new(Session::new().with_fs());
        h.session.open_library(&lib, false).unwrap();
        let r = h.call("engine.execute", json!({"command": "library.import", "params": {"paths": paths}})).unwrap();
        let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().filter_map(Value::as_u64).collect();
        assert_eq!(ids.len(), count, "{r}");
        (h, lib, ids)
    }

    fn reopened(lib: &Path) -> Headless {
        let mut h = Headless::new(Session::new().with_fs());
        h.session.open_library(lib, false).unwrap();
        h
    }

    fn culled(h: &Headless, ids: &[u64]) -> usize {
        ids.iter().filter(|id| h.session.catalog.photo(PhotoId(**id)).unwrap().cull_report.is_some()).count()
    }

    /// An Assisted Culling run still going when the process ends (a `wait` past its limit, or
    /// none) keeps its results: the user's `run` measures the rest, an agent's server stops between
    /// batches and writes what it measured.
    #[test]
    fn a_cull_left_running_is_written_before_exit() {
        for trusted in [true, false] {
            let (mut h, lib, ids) = library_of(&format!("analyze-{trusted}"), 11);
            h.trusted = trusted;
            let started = h.call("engine.execute", json!({"command": "photo.analyze", "params": {"ids": ids}})).unwrap();
            assert_eq!(started["started"], true, "{started}");
            // one batch on its way
            h.call("engine.execute", json!({"command": "photo.analyzePump", "params": {}})).unwrap();
            drop(h);
            let h = reopened(&lib);
            let written = culled(&h, &ids);
            if trusted {
                assert_eq!(written, ids.len(), "the user's run is finished");
            } else {
                assert!(written > 0 && written < ids.len(), "stopped part way with what was measured: {written}");
            }
            drop(h);
            let _ = std::fs::remove_dir_all(lib.parent().unwrap());
        }
    }

    /// The same for a burst-stacking run, whose stacks are written only when it ends: finished for
    /// the user's `run`; stopped for an agent's server, which (as a cancel does) writes no partial stacks.
    #[test]
    fn a_burst_stacking_run_left_running_is_written_before_exit() {
        for trusted in [true, false] {
            let (mut h, lib, ids) = library_of(&format!("stack-{trusted}"), 11);
            h.trusted = trusted;
            let started = h.call("engine.execute", json!({"command": "cull.stackBursts", "params": {"ids": ids, "ignoreTimestamp": true}})).unwrap();
            assert_eq!(started["started"], true, "{started}");
            drop(h);
            let h = reopened(&lib);
            let stacked = ids.iter().filter(|id| h.session.catalog.stack_of(PhotoId(**id)).is_some()).count();
            assert_eq!(stacked, if trusted { ids.len() } else { 0 });
            drop(h);
            let _ = std::fs::remove_dir_all(lib.parent().unwrap());
        }
    }

    /// The export file-name template takes the Rename Photos tokens.
    #[test]
    fn export_naming_tokens() {
        let dir = std::env::temp_dir().join(format!("lc-mcp-export-naming-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut h = Headless::demo();
        let ids: Vec<u64> = h.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
        for (id, title) in ids.iter().zip(["Harbour", "Hills"]) {
            h.call("engine.execute", json!({"command": "photo.setMeta", "params": {"ids": [id], "title": title}})).unwrap();
            h.call("engine.execute", json!({"command": "photo.rate", "params": {"ids": [id], "rating": 4}})).unwrap();
        }
        let params = json!({"dir": dir.to_string_lossy(), "ids": ids, "longEdge": 32, "format": "png", "naming": "{title}_{rating}star_{seq:2}", "startNumber": 5});
        let r = h.call("engine.execute", json!({"command": "app.export", "params": params})).unwrap();
        let mut names: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        names.sort();
        assert_eq!(names, ["Harbour_4star_05.png", "Hills_4star_06.png"], "{r}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
