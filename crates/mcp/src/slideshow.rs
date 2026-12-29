//! The Slideshow module's command-line commands without a window (#2065): `slideshow.export`,
//! `slideshow.exportStatus` and `slideshow.renderSlide`, through `lcc-classic-slideshow` exactly as
//! the app runs them: the request is parsed, its settings resolved (`ExportRequest::settings`) and
//! the export prepared and run by the same functions, the library's originals guarded inside them,
//! and `renderSlide` answered by the one function (`request::render_slide_reply`). There is no module
//! here, so the settings are the defaults, a template's (`template`: a built-in one, or one of the
//! retired templates folder the CLI names, which `earlierTemplates` in the reply describes) and the
//! request's own changes (`settings`, in `slideshow.set`'s form); exports run to their end before the
//! reply, so `wait` has no effect. Inside the app (`--connect`) the module's own settings, templates
//! and photos are used instead. What the two hosts hand the shared code differently (the module's
//! settings and templates, the photos in view or the module's, the identity plate's text, the saved
//! slideshow's name) is listed in `docs/slideshow.md`; a test in `apps/cli/tests/slideshow_parity.rs`
//! runs requests through both and pins the rest as the same.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use lcc_classic_slideshow::legacy::{self, FolderRead, Note};
use lcc_classic_slideshow::request::{self, ExportRun, HostWords};
use lcc_classic_slideshow::settings::{find_template, normalized_template_name, resolve_settings, template_name_taken};
use lcc_classic_slideshow::{Settings, Template, builtin_templates};
use serde_json::{Value, json};

use crate::headless::Headless;

/// What this host's listings say that depends on it ([`HostWords`]); the rest is the shared text.
const HOST_WORDS: HostWords<'static> = HostWords {
    ids: "the photos in view",
    templates: "a built-in template's name, or one of the retired templates folder (see `earlierTemplates` in the reply)",
    wait: "bool (accepted; an export here always runs to its end)",
    reply: "{format, dir, frames, files, replaced, stale, warning, earlierTemplates?}",
};

/// `(id, label, params)` for `engine.commands`.
pub(crate) fn commands() -> Vec<(&'static str, &'static str, String)> {
    vec![
        ("slideshow.export", "Export Slideshow", request::export_params_doc(&HOST_WORDS)),
        (
            "slideshow.exportStatus",
            "Slideshow Export Status",
            "{} \u{2192} the last slideshow export that started (a request refused before it started leaves the earlier one): {taskId, format, dir, running, done, total, cancelled, result? | error?} | {running: false}".into(),
        ),
        ("slideshow.renderSlide", "Slideshow Slide Preview", request::slide_params_doc(&HOST_WORDS)),
    ]
}

/// The templates a request's `template` can name, and what reading the retired folder said.
struct Templates {
    /// The built-in ones, then the user templates of the retired templates folder.
    all: Vec<Template>,
    /// Each retired template (its name here) with what its old settings had that does not carry over.
    retired: Vec<(String, Vec<Note>)>,
    /// What the folder read left out; `None` when the folder was not read.
    folder: Option<FolderRead>,
}

/// The templates a request's `template` can name: the built-in ones and the user templates of the
/// retired templates folder (`<settings>/slideshow-templates`, [`lcc_engine::slideshow_legacy`]), which
/// the CLI names. (Inside the app, the module's own templates are used instead.) The folder is read
/// only when the request names a template that is not a built-in one (it is read once per such request,
/// within the reader's own limits: its files, their sizes and the entries looked at are capped), and
/// its templates are named as the app names them: one named like a built-in or another is
/// "Simple (2)", not a second "Simple".
fn templates(h: &Headless, wanted: Option<&str>) -> Templates {
    let mut all = builtin_templates();
    let none = |all| Templates { all, retired: Vec::new(), folder: None };
    let (Some(wanted), Some(dir)) = (wanted, h.session.legacy_slideshow.templates_dir.as_deref()) else { return none(all) };
    if find_template(&all, wanted).is_ok() {
        return none(all);
    }
    let catalog = &h.session.catalog;
    let read = legacy::read_template_folder_noted(dir, &|id| legacy::catalog_photo_file(catalog, id));
    for line in read.problem_lines(dir) {
        log::warn!("slideshow: an earlier template was left out: {line}");
    }
    let mut retired = Vec::new();
    for imported in &read.templates {
        let mut t = imported.template.clone();
        let wanted = normalized_template_name(&t.name).unwrap_or_else(|| t.name.clone());
        t.name = lcc_engine::cmd::metadata_files::free_name(&wanted, |n| template_name_taken(&all, n, None));
        t.settings = t.settings.sanitized();
        retired.push((t.name.clone(), imported.notes.clone()));
        all.push(t);
    }
    Templates { all, retired, folder: Some(read) }
}

impl Templates {
    /// Resolve a request's settings: its template (or the defaults) and its own changes. A template
    /// that was asked for but is not there says what the retired folder left out, when it did.
    fn resolve(&self, base: &Settings, template: Option<&str>, patch: Option<&Value>) -> Result<Settings, String> {
        resolve_settings(base, &self.all, template, patch).map_err(|e| match (&self.folder, template) {
            (Some(read), Some(name)) if find_template(&self.all, name).is_err() => {
                let lines = read.problem_lines(std::path::Path::new("the earlier templates folder"));
                if lines.is_empty() { e } else { format!("{e} ({})", lines.join("; ")) }
            }
            _ => e,
        })
    }

    /// `earlierTemplates` for a reply: what the retired folder left out, and the notes of the retired
    /// template the request used (typed: the lists of [`Note`] and the fields of [`FolderRead`]). `None`
    /// when the folder was not read.
    fn describe(&self, template: Option<&str>) -> Option<Value> {
        let read = self.folder.as_ref()?;
        let used = template.and_then(|n| find_template(&self.all, n).ok()).map(|t| t.name.clone());
        let notes = used.as_ref().and_then(|u| self.retired.iter().find(|(n, _)| n == u)).map(|(_, notes)| notes.clone()).unwrap_or_default();
        Some(json!({
            "used": used,
            "notes": notes,
            "folder": {
                "listError": read.list_error,
                "scanTruncated": read.scan_truncated,
                "unreadableEntries": read.unreadable_entries,
                "filesOverCap": read.files_over_cap,
                "problems": read.problems,
            },
        }))
    }
}

/// `v.earlierTemplates = info` (a reply that is not an object is left alone).
fn attach(v: &mut Value, info: Option<Value>) {
    if let (Some(o), Some(info)) = (v.as_object_mut(), info) {
        o.insert("earlierTemplates".into(), info);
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
    // the module's settings (here the defaults), or a template's, and the request's changes: the one
    // resolver the app uses
    let templates = templates(h, req.template.as_deref());
    let s = templates.resolve(&Settings::default(), req.template.as_deref(), req.settings.as_ref())?;
    // (the library's originals are guarded inside prepare and run, as in the app)
    let job = req
        .prepare(&mut h.session, &ids, &s, lcc_brand::DISPLAY_NAME, "Slideshow")
        .map_err(|e| e.into_message(lcc_classic_slideshow::export::MEMORY_WHAT, lcc_classic_slideshow::export::MEMORY_SHRINK))?;
    let cancel = Arc::new(AtomicBool::new(false));
    let guard = h.session.activity.start("export", "Exporting slideshow", lcc_engine::activity::Cancel::Flag(cancel.clone()));
    let run = ExportRun::new(guard.id(), req.kind, &req.dir, job.len(), cancel);
    let r = run.run(job, &|k, n, label| {
        guard.progress(k as u64, n as u64);
        guard.detail(label);
    });
    drop(guard);
    let info = templates.describe(req.template.as_deref());
    let mut last = run.json();
    attach(&mut last, info.clone());
    h.slideshow_last = Some(last);
    r.map(|mut v| {
        attach(&mut v, info);
        v
    })
}

fn render(h: &mut Headless, p: &Value) -> Result<Value, String> {
    let req = request::parse_slide(p)?;
    let templates = templates(h, req.template.as_deref());
    let s = templates.resolve(&Settings::default(), req.template.as_deref(), req.settings.as_ref())?;
    let active = h.session.active();
    let mut out = request::render_slide_reply(&mut h.session, &req, &s, active, lcc_brand::DISPLAY_NAME)?;
    attach(&mut out, templates.describe(req.template.as_deref()));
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
        let e = png(&mut h, "broken").unwrap_err();
        assert!(e.contains("no template named broken") && e.contains("broken.json"), "the refusal says what the folder left out: {e}");
        assert!(png(&mut h, "Nope").is_err());
        // a retired template named like a built-in is named as the app names it: the built-in keeps its name
        std::fs::write(folder.join("simple.json"), json!({"format": format, "version": 1, "name": "Simple"}).to_string()).unwrap();
        assert!(png(&mut h, "Simple").is_ok(), "Simple is the built-in one, not ambiguous");
        assert!(png(&mut h, "simple (2)").is_ok(), "the retired one is Simple (2), as in the app");

        // `wait: false` is accepted, and the export is done when the reply is there
        let jpegs = dir.join("jpegs");
        let r = exec(&mut h, "slideshow.export", json!({"format": "jpeg", "path": jpegs.to_string_lossy(), "ids": [id], "size": 64, "wait": false}))
            .unwrap();
        assert_eq!(r["files"].as_array().map(Vec::len), Some(1), "{r}");
        assert!(jpegs.join("jpegs-001.jpg").exists());
    }

    /// What the retired folder left out, and what a retired template lost, reach the caller as typed
    /// fields of the reply; the folder is read only for a request that names a template that is not a
    /// built-in one; a template's background picture is its photo's file.
    #[test]
    fn the_replies_say_what_the_retired_folder_and_template_left_out() {
        use lcc_engine::catalog::{Op, Photo, PhotoId, Source};
        let dir = lcc_testkit::TempDir::new("lc-mcp-slideshow-earlier");
        let folder = dir.join("templates");
        std::fs::create_dir_all(&folder).unwrap();
        let format = lcc_engine::legacy::SLIDESHOW_TEMPLATE_FORMAT;
        let mut h = Headless::demo();
        let id = h.session.visible_cloned()[0].0;
        // a background photo that is a file of the library, and one that is not
        let img = lcc_raster::Rgba8::from_fn(8, 8, |x, _| [200, (x * 30) as u8, 40, 255]);
        let o = lcc_engine::export::ExportOptions { format: lcc_engine::export::ExportFormat::Png, ..Default::default() };
        let backdrop = dir.join("back.png");
        std::fs::write(&backdrop, lcc_engine::export::encode_image(&img, &o).unwrap()).unwrap();
        let photo = Photo::new(PhotoId(900_100), Source::File { path: backdrop.display().to_string() }, "back.png", "PNG", 8, 8, "2026-01-01");
        h.session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        std::fs::write(
            folder.join("pic.json"),
            json!({"format": format, "version": 1, "name": "Pic", "description": "text", "layout": {"backgroundImage": 900_100}}).to_string(),
        )
        .unwrap();
        std::fs::write(
            folder.join("lost.json"),
            json!({"format": format, "version": 1, "name": "Lost", "layout": {"backgroundImage": 424_242}}).to_string(),
        )
        .unwrap();
        std::fs::write(folder.join("broken.json"), b"not json").unwrap();
        h.session.legacy_slideshow.templates_dir = Some(folder);
        let slide = |h: &mut Headless, template: Option<&str>| {
            let mut p = json!({"id": id, "width": 64, "height": 48});
            if let Some(t) = template {
                p["template"] = json!(t);
            }
            exec(h, "slideshow.renderSlide", p)
        };

        // a built-in template: the folder is not read, so the reply has nothing to say about it
        let r = slide(&mut h, Some("Simple")).unwrap();
        assert!(r.get("earlierTemplates").is_none(), "{r}");
        let plain = slide(&mut h, None).unwrap();
        assert!(plain.get("earlierTemplates").is_none(), "{plain}");

        // a retired one: its notes (typed) and what the folder left out
        let r = slide(&mut h, Some("pic")).unwrap();
        assert_ne!(r["png"], plain["png"], "the template's background picture is its photo's file");
        let e = &r["earlierTemplates"];
        assert_eq!(e["used"], "Pic", "{r}");
        assert!(e["notes"].to_string().contains("TemplateDescription"), "{e}");
        assert!(!e["notes"].to_string().contains("BackgroundImage"), "the photo was found: {e}");
        let problems = e["folder"]["problems"].to_string();
        assert!(problems.contains("broken.json"), "{e}");
        // one whose photo is not in the library: drawn without it, and the note says so
        let r = slide(&mut h, Some("Lost")).unwrap();
        assert!(r["earlierTemplates"]["notes"].to_string().contains("424242"), "{r}");
        // the export says the same, and so does the status of the last export
        let jpegs = dir.join("jpegs");
        let r =
            exec(&mut h, "slideshow.export", json!({"format": "jpeg", "path": jpegs.to_string_lossy(), "ids": [id], "size": 64, "template": "Pic"}))
                .unwrap();
        assert_eq!(r["earlierTemplates"]["used"], "Pic", "{r}");
        let st = exec(&mut h, "slideshow.exportStatus", json!({})).unwrap();
        assert_eq!(st["earlierTemplates"]["used"], "Pic", "{st}");
    }

    /// The listing is the shared one with this host's words: every parameter row the parsers' list needs
    /// is in it, text for text, and so is what is host-specific.
    #[test]
    fn the_listing_is_the_shared_one_with_this_hosts_words() {
        let list = super::commands();
        let doc_of = |id: &str| list.iter().find(|c| c.0 == id).map(|c| c.2.clone()).unwrap();
        let export = doc_of("slideshow.export");
        for (_, text) in request::export_doc_rows(&super::HOST_WORDS) {
            assert!(export.contains(&text), "slideshow.export's listing does not hold `{text}`");
        }
        let slide = doc_of("slideshow.renderSlide");
        for (_, text) in request::slide_doc_rows(&super::HOST_WORDS) {
            assert!(slide.contains(&text), "slideshow.renderSlide's listing does not hold `{text}`");
        }
        assert!(export.contains("the photos in view") && export.contains("retired templates folder"), "{export}");
        assert!(doc_of("slideshow.exportStatus").contains("running"));
        let ids: Vec<&str> = list.iter().map(|c| c.0).collect();
        assert_eq!(ids, ["slideshow.export", "slideshow.exportStatus", "slideshow.renderSlide"]);
    }
}
