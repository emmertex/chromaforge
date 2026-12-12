//! The Slideshow module's command-line commands without a window (#2065): `slideshow.export`,
//! `slideshow.exportStatus` and `slideshow.renderSlide`, through `lcc-classic-slideshow` exactly as
//! the app runs them: the request is parsed, its settings resolved (`ExportRequest::settings`) and
//! the export prepared and run by the same functions, the library's originals guarded inside them.
//! There is no module here, so the settings are the defaults, a template's (`template`: a
//! built-in one, or one of the retired templates folder the CLI names) and the request's own changes
//! (`settings`, in `slideshow.set`'s form); exports run to their end before the reply, so `wait`
//! has no effect. Inside the app (`--connect`) the module's own settings, templates and photos are
//! used instead. A test in `apps/cli/tests/slideshow_parity.rs` runs one request through both.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use lcc_classic_slideshow::legacy;
use lcc_classic_slideshow::request::{self, ExportRun};
use lcc_classic_slideshow::{Settings, Template, builtin_templates};
use serde_json::{Value, json};

use crate::headless::Headless;

/// `(id, label, params)` for `engine.commands`.
pub(crate) const COMMANDS: &[(&str, &str, &str)] = &[
    (
        "slideshow.export",
        "Export Slideshow",
        "{format: \"pdf\"|\"jpeg\"|\"video\", path: the .pdf / .mp4 / .mov file, or for jpeg the folder | dir + name?, size?: long side in pixels (16–8192, default 1920; a video's 64–4096 and at most 4096×2304 pixels, rounded down to even; the other side from the slide aspect, 16:9 for Screen) | width? + height?, quality?: 1–100 (default 90), fps?: 1–60 (video, default 30), codec?: \"h264\" (MP4 with the music as AAC, default) | \"prores\" (MOV with PCM sound), container?: \"mp4\"|\"mov\" (the codec by its file type), ids?: photo ids (default the photos in view), template?: a built-in template's name, or one of the retired templates folder, settings?: changes in slideshow.set's form (playback, layout, options, overlays, backdrop, titles, music), wait?: bool (accepted; an export here always runs to its end)}: the photos' slides with intro/ending screens, fades, pan and zoom and the mixed music → {format, dir, frames, files, warning}",
    ),
    (
        "slideshow.exportStatus",
        "Slideshow Export Status",
        "{} → the last slideshow export that started (a request refused before it started leaves the earlier one): {taskId, format, dir, running, done, total, cancelled, result? | error?} | {running: false}",
    ),
    (
        "slideshow.renderSlide",
        "Slideshow Slide Preview",
        "{id?: photo (default the active one) | title?: \"intro\"|\"ending\", size? | width? + height? (default 1280 long), template? (as for slideshow.export), settings?, path?: write the PNG here}: one slide composed as export composes it → {id | title, width, height, path | png (base64)}",
    ),
];

/// The templates a request's `template` can name: the built-in ones and the user templates of
/// the retired templates folder (`<settings>/slideshow-templates`, [`lcc_engine::slideshow_legacy`]),
/// which the CLI names. (Inside the app, the module's own templates are used instead.) Read when a
/// request names a template; a file that can't be read is left out, as it is when the app brings
/// those over.
fn templates(h: &Headless, wanted: Option<&str>) -> Vec<Template> {
    let mut all = builtin_templates();
    let (Some(_), Some(dir)) = (wanted, h.session.legacy_slideshow.templates_dir.as_deref()) else { return all };
    let catalog = &h.session.catalog;
    let photo_file = |id: u64| match catalog.photo(lcc_engine::catalog::PhotoId(id)).map(|p| p.source.clone()) {
        Some(lcc_engine::catalog::Source::File { path }) => Some(path),
        _ => None,
    };
    let read = legacy::read_template_folder_noted(dir, &photo_file);
    for line in read.problem_lines(dir) {
        log::warn!("slideshow: an earlier template was left out: {line}");
    }
    all.extend(read.templates.into_iter().map(|i| i.template));
    all
}

pub(crate) fn run(h: &mut Headless, id: &str, p: &Value) -> Option<Result<Value, String>> {
    Some(match id {
        "slideshow.export" => export(h, p),
        "slideshow.exportStatus" => Ok(h.slideshow_last.clone().unwrap_or_else(|| json!({"running": false}))),
        "slideshow.renderSlide" => render(h, p),
        _ => return None,
    })
}

fn export(h: &mut Headless, p: &Value) -> Result<Value, String> {
    let req = request::parse_export(p)?;
    let ids = req.ids.clone().unwrap_or_else(|| h.session.visible_cloned());
    if let Some(missing) = ids.iter().find(|i| h.session.catalog.photo(**i).is_none()) {
        return Err(format!("no photo {}", missing.0));
    }
    // the module's settings (here the defaults), or a template's, and the request's changes: the one
    // resolver the app uses
    let s = req.settings(&Settings::default(), &templates(h, req.template.as_deref()))?;
    // (the library's originals are guarded inside prepare and run, as in the app)
    let job = req.prepare(&mut h.session, &ids, &s, lcc_brand::DISPLAY_NAME, "Slideshow")?;
    let cancel = Arc::new(AtomicBool::new(false));
    let guard = h.session.activity.start("export", "Exporting slideshow", lcc_engine::activity::Cancel::Flag(cancel.clone()));
    let run = ExportRun::new(guard.id(), req.kind, &req.dir, job.len(), cancel);
    let r = run.run(job, &|k, n, label| {
        guard.progress(k as u64, n as u64);
        guard.detail(label);
    });
    drop(guard);
    h.slideshow_last = Some(run.json());
    r
}

fn render(h: &mut Headless, p: &Value) -> Result<Value, String> {
    let req = request::parse_slide(p)?;
    let s = req.settings(&Settings::default(), &templates(h, req.template.as_deref()))?;
    let what = match (req.title, req.id) {
        (Some(intro), _) => Err(intro),
        (None, Some(id)) => Ok(id),
        (None, None) => Ok(h.session.active().ok_or("no photo selected (select one or pass `id`)")?),
    };
    if let Some(path) = &req.path {
        h.session.check_write_target(path)?;
    }
    let img = request::render_slide(&mut h.session, what, &s, req.size, lcc_brand::DISPLAY_NAME)?;
    let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).map_err(|e| format!("PNG: {e}"))?;
    let mut out = json!({"width": img.width, "height": img.height});
    match what {
        Ok(id) => out["id"] = json!(id.0),
        Err(intro) => out["title"] = json!(if intro { "intro" } else { "ending" }),
    }
    match &req.path {
        Some(path) => {
            lcc_engine::export::write_file(path, &png)?;
            out["path"] = json!(path);
        }
        None => out["png"] = json!(lcc_engine::base64::encode(&png)),
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use lcc_classic_slideshow::request;
    use serde_json::json;

    use crate::backend::Backend;
    use crate::headless::Headless;

    fn exec(h: &mut Headless, id: &str, params: serde_json::Value) -> Result<serde_json::Value, String> {
        h.call("engine.execute", json!({"command": id, "params": params}))
    }

    /// Headless export through the Slideshow module's code: a PDF and JPEG slides on disk, the
    /// status of the last one, a hostile request refused, and each id listed once.
    #[test]
    fn slideshow_exports_and_renders_without_a_window() {
        let dir = lcc_testkit::TempDir::new("lc-mcp-slideshow");
        let mut h = Headless::demo();
        let ids: Vec<u64> = h.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
        let pdf = dir.join("show.pdf");
        let r = exec(
            &mut h,
            "slideshow.export",
            json!({"format": "pdf", "path": pdf.to_string_lossy(), "ids": ids, "size": 128,
            "settings": {"titles": {"intro": {"enabled": true}}}}),
        )
        .unwrap();
        assert_eq!(r["frames"], 3, "two slides and the intro: {r}");
        assert!(std::fs::read(&pdf).unwrap().starts_with(b"%PDF"));
        let jpegs = dir.join("jpegs");
        let r = exec(
            &mut h,
            "slideshow.export",
            json!({"format": "jpeg", "path": jpegs.to_string_lossy(), "ids": ids, "size": 96, "template": "Simple"}),
        )
        .unwrap();
        assert_eq!(r["files"].as_array().map(Vec::len), Some(2), "{r}");
        let st = exec(&mut h, "slideshow.exportStatus", json!({})).unwrap();
        assert_eq!((st["running"].as_bool(), st["format"].as_str()), (Some(false), Some("jpeg")), "{st}");
        for bad in [
            json!({"format": "gif", "path": "/tmp/x.gif"}),
            json!({"format": "pdf", "path": pdf.to_string_lossy(), "size": -5}),
            json!({"format": "pdf", "path": pdf.to_string_lossy(), "template": "Nope"}),
        ] {
            assert!(exec(&mut h, "slideshow.export", bad.clone()).is_err(), "{bad}");
        }
        let r = exec(&mut h, "slideshow.renderSlide", json!({"id": ids[0], "width": 64, "height": 48})).unwrap();
        assert!(r["width"] == 64 && r["height"] == 48 && r["png"].is_string(), "{r}");
        let list = h.call("engine.commands", json!({})).unwrap();
        for id in ["slideshow.export", "slideshow.exportStatus", "slideshow.renderSlide"] {
            let n = list.as_array().map_or(0, |a| a.iter().filter(|c| c["id"] == id).count());
            assert_eq!(n, 1, "{id} listed once");
        }
    }

    /// A catalogued photo's own file is never replaced by an export: the check is inside the
    /// export itself (the app, this server and the CLI all reach it), for every kind of file it writes.
    #[test]
    fn an_export_never_replaces_a_library_original() {
        use lcc_engine::catalog::{Op, Photo, PhotoId, Source};
        let dir = lcc_testkit::TempDir::new("lc-mcp-slideshow-originals");
        let mut h = Headless::demo();
        let ids: Vec<u64> = h.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
        for (n, f) in ["Show-002.jpg", "Show.pdf"].iter().enumerate() {
            std::fs::write(dir.join(f), b"ORIGINAL").unwrap();
            let photo =
                Photo::new(PhotoId(900_000 + n as u64), Source::File { path: dir.join(f).display().to_string() }, f, "JPEG", 10, 10, "2026-01-01");
            h.session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        }
        for (format, file) in [("jpeg", "Show-002.jpg"), ("pdf", "Show.pdf")] {
            let r = exec(&mut h, "slideshow.export", json!({"format": format, "dir": dir.to_string_lossy(), "name": "Show", "ids": ids, "size": 96}));
            let e = r.unwrap_err();
            assert!(e.contains("original") && e.contains(file), "{format}: {e}");
            assert_eq!(std::fs::read(dir.join(file)).unwrap(), b"ORIGINAL", "{file}");
        }
        assert!(!dir.join("Show-001.jpg").exists(), "refused before the first frame was written");
        // a free name in the same folder is written
        exec(&mut h, "slideshow.export", json!({"format": "pdf", "dir": dir.to_string_lossy(), "name": "Free", "ids": ids, "size": 96})).unwrap();
        assert!(dir.join("Free.pdf").exists());
    }

    /// `template` names a built-in template or one of the retired templates folder the CLI names, and
    /// anything else is the same refusal the app gives; `wait` is accepted and the export has run
    /// when the reply comes.
    #[test]
    fn templates_come_from_the_built_ins_and_the_retired_templates_folder() {
        let dir = lcc_testkit::TempDir::new("lc-mcp-slideshow-templates");
        let folder = dir.join("templates");
        std::fs::create_dir_all(&folder).unwrap();
        let format = lcc_engine::legacy::SLIDESHOW_TEMPLATE_FORMAT;
        std::fs::write(
            folder.join("dark.json"),
            json!({"format": format, "version": 1, "name": "Night", "layout": {"backdropColor": "#102030"}}).to_string(),
        )
        .unwrap();
        std::fs::write(folder.join("broken.json"), b"{\"format\": 3, ").unwrap();
        let mut h = Headless::demo();
        let id = h.session.visible_cloned()[0].0;
        let png =
            |h: &mut Headless, template: &str| exec(h, "slideshow.renderSlide", json!({"id": id, "width": 64, "height": 48, "template": template}));

        // no folder named: only the built-ins
        let e = png(&mut h, "Night").unwrap_err();
        assert!(e.contains("no template named Night") && !e.contains("built-in"), "{e}");
        assert!(png(&mut h, "Simple").is_ok());

        h.session.legacy_slideshow.templates_dir = Some(folder.clone());
        let night = png(&mut h, "night").unwrap();
        let plain = exec(&mut h, "slideshow.renderSlide", json!({"id": id, "width": 64, "height": 48})).unwrap();
        assert_ne!(night["png"], plain["png"], "the template's backdrop is drawn");
        assert!(png(&mut h, "Simple").is_ok(), "the built-ins are still there");
        assert!(png(&mut h, "broken").is_err() && png(&mut h, "Nope").is_err());
        // a user template that is named like a built-in cannot be told from it: the request is refused, not guessed
        std::fs::write(folder.join("simple.json"), json!({"format": format, "version": 1, "name": "Simple"}).to_string()).unwrap();
        let e = png(&mut h, "Simple").unwrap_err();
        assert!(e.contains("2 templates are named Simple"), "{e}");

        // `wait: false` is accepted, and the export is done when the reply is there
        let jpegs = dir.join("jpegs");
        let r = exec(&mut h, "slideshow.export", json!({"format": "jpeg", "path": jpegs.to_string_lossy(), "ids": [id], "size": 64, "wait": false}))
            .unwrap();
        assert_eq!(r["files"].as_array().map(Vec::len), Some(1), "{r}");
        assert!(jpegs.join("jpegs-001.jpg").exists());
    }

    /// The listing names every parameter the parsers take, so what is documented is what works.
    #[test]
    fn the_listing_names_every_parameter_the_parsers_take() {
        let keys_of = |refusal: String| -> Vec<String> {
            refusal.split("one of ").nth(1).unwrap().trim_end_matches(')').split(", ").map(str::to_string).collect()
        };
        let doc_of = |id: &str| super::COMMANDS.iter().find(|c| c.0 == id).map(|c| c.2).unwrap();
        for k in keys_of(request::parse_export(&json!({"zzz": 1})).unwrap_err()) {
            assert!(doc_of("slideshow.export").contains(&k), "slideshow.export's listing does not name `{k}`");
        }
        for k in keys_of(request::parse_slide(&json!({"zzz": 1})).unwrap_err()) {
            assert!(doc_of("slideshow.renderSlide").contains(&k), "slideshow.renderSlide's listing does not name `{k}`");
        }
    }
}
