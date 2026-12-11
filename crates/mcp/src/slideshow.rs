//! The Slideshow module's command-line commands without a window (#2065): `slideshow.export`,
//! `slideshow.exportStatus` and `slideshow.renderSlide`, through `lcc-classic-slideshow` exactly as
//! the app runs them. There is no module here, so the settings are the defaults, a built-in
//! template's (`template`) and the request's own changes (`settings`, in `slideshow.set`'s form);
//! exports run to their end before the reply. Inside the app (`--connect`) the module's own
//! settings and photos are used instead.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use lcc_classic_slideshow::request::{self, ExportRun};
use lcc_classic_slideshow::{Settings, builtin_templates};
use serde_json::{Value, json};

use crate::headless::Headless;

/// `(id, label, params)` for `engine.commands`.
pub(crate) const COMMANDS: &[(&str, &str, &str)] = &[
    (
        "slideshow.export",
        "Export Slideshow",
        "{format: \"pdf\"|\"jpeg\"|\"video\", path: the .pdf / .mp4 / .mov file, or for jpeg the folder | dir + name?, size?: long side in pixels (16–8192, default 1920; the other side from the slide aspect, 16:9 for Screen) | width? + height?, quality?: 1–100 (default 90), fps?: 1–60 (video, default 30), codec?: \"h264\" (MP4 with the music as AAC, default) | \"prores\" (MOV with PCM sound), ids?: photo ids (default the photos in view), template?: a template name, settings?: changes in slideshow.set's form (playback, layout, options, overlays, backdrop, titles, music), wait?: bool}: the photos' slides with intro/ending screens, fades, pan and zoom and the mixed music → {format, dir, frames, files, warning}",
    ),
    (
        "slideshow.exportStatus",
        "Slideshow Export Status",
        "{} → the last slideshow export: {taskId, format, dir, running, done, total, cancelled, result? | error?} | {running: false}",
    ),
    (
        "slideshow.renderSlide",
        "Slideshow Slide Preview",
        "{id?: photo (default the active one) | title?: \"intro\"|\"ending\", size? | width? + height? (default 1280 long), template?, settings?, path?: write the PNG here}: one slide composed as export composes it → {id | title, width, height, path | png (base64)}",
    ),
];

fn settings(template: Option<&str>, patch: Option<&Value>) -> Result<Settings, String> {
    let base = match template {
        Some(n) => builtin_templates()
            .into_iter()
            .find(|t| t.name.eq_ignore_ascii_case(n))
            .map(|t| t.settings)
            .ok_or_else(|| format!("no built-in template named {n}"))?,
        None => Settings::default(),
    };
    match patch {
        Some(p) => base.patched(p),
        None => Ok(base),
    }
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
    h.session.check_write_target(&req.dir.display().to_string())?;
    let s = settings(req.template.as_deref(), req.settings.as_ref())?;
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
    let s = settings(req.template.as_deref(), req.settings.as_ref())?;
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
}
