use crate::json_ext::JsonExt as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};

use lcc_engine::activity::{Cancel, TaskGuard};
use lcc_engine::render_dng::{self, Rendered};
use serde_json::{Value, json};

use crate::LccApp;

pub struct RenderDngTask {
    pub total: usize,
    done: Arc<AtomicUsize>,
    rx: Receiver<(Vec<Rendered>, bool)>,
    guard: TaskGuard,
    library_generation: u64,
}

pub fn start(app: &mut LccApp, p: &Value) -> Option<Result<Value, String>> {
    // (a host with no writer of its own has no disk to write a DNG to)
    app.services.write_shared.as_ref()?;
    if app.render_dng.is_some() {
        return Some(Err("Render to DNG is already running".into()));
    }
    let library_generation = app.session.library_generation();
    let job = match render_dng::prepare(&mut app.session, p) {
        Ok(j) => j,
        Err(e) => return Some(Err(e.to_string())),
    };
    let total = job.len();
    let cancel = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicUsize::new(0));
    let guard = app.session.activity.start("renderDng", "Rendering to DNG", Cancel::Flag(cancel.clone()));
    guard.progress(0, total as u64);
    let (tx, rx) = channel();
    let (c, d) = (cancel, done.clone());
    let work = move || {
        let run = || {
            // the same durable writer as the command's: the DNG becomes a library photo as soon as it is written
            job.run(render_dng::DngWriter::durable(), &mut |i| {
                d.store(i, Ordering::Relaxed);
                !c.load(Ordering::Relaxed)
            })
        };

        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).unwrap_or_else(|_| (Vec::new(), true));
        let _ = tx.send(r);
    };
    #[cfg(not(target_arch = "wasm32"))]
    if let Err(e) = std::thread::Builder::new().name("render-dng".into()).spawn(work) {
        return Some(Err(e.to_string()));
    }
    #[cfg(target_arch = "wasm32")]
    work();
    app.render_dng = Some(RenderDngTask { total, done, rx, guard, library_generation });
    Some(Ok(json!({"background": true, "total": total})))
}

/// The notice for a Render to DNG that ended: how many were rendered, the first failure, whether it was cancelled, and
/// what the renders left out without failing ([`crate::export_task::warnings_note`]). `r` is [`render_dng::finish`]'s result.
pub(crate) fn finished_message(r: &Value, total: usize, cancelled: bool) -> String {
    let ok = r.field("copies").as_array().map_or(0, Vec::len);
    let mut m = crate::i18n::tr_format!("Rendered {ok} of {total} to DNG", ok = ok, total = total);
    if let Some(first) = r.field("failed").as_array().and_then(|f| f.first()) {
        m += &format!(" · {}", first["error"].as_str().unwrap_or("error"));
    }
    if cancelled {
        m += " · cancelled";
    }
    m + &crate::export_task::warnings_note(&lcc_engine::export_warnings::warnings_of(r))
}

pub fn poll(app: &mut LccApp, ctx: &egui::Context) {
    let Some(task) = &app.render_dng else { return };
    match task.rx.try_recv() {
        Ok((done, cancelled)) => {
            let (total, generation) = (task.total, task.library_generation);
            app.render_dng = None;
            if app.session.library_generation() != generation {
                app.toast(ctx, crate::i18n::tr("Render to DNG finished in a different catalog; DNGs were not imported"));
                return;
            }
            let msg = match render_dng::finish(&mut app.session, done, cancelled) {
                Ok(r) => {
                    let m = finished_message(&r, total, cancelled);
                    app.last_render_dng = Some(r);
                    m
                }
                Err(e) => return app.toast_error(ctx, e.to_string()),
            };
            app.toast(ctx, msg);
        }
        Err(std::sync::mpsc::TryRecvError::Empty) => {
            task.guard.progress(task.done.load(Ordering::Relaxed) as u64, task.total as u64);
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
            app.render_dng = None;
            app.toast_error(ctx, crate::i18n::tr("Render to DNG stopped unexpectedly"));
        }
    }
}

#[cfg(test)]
mod worker_died_tests {
    use super::*;

    #[test]
    fn a_render_that_fails_says_so_as_an_error() {
        let mut app = crate::LccApp::new(lcc_engine::Session::with_demo(), crate::Services::default());
        let ctx = egui::Context::default();
        let (tx, rx) = std::sync::mpsc::channel::<(Vec<Rendered>, bool)>();
        let original = lcc_catalog::PhotoId(1);
        tx.send((vec![Rendered { original, result: Err("the raw could not be read".into()), warnings: Vec::new() }], false)).unwrap();
        let guard = app.session.activity.start("renderDng", "Rendering to DNG", Cancel::Flag(Arc::new(AtomicBool::new(false))));
        let library_generation = app.session.library_generation();
        app.render_dng = Some(RenderDngTask { total: 1, done: Arc::new(AtomicUsize::new(0)), rx, guard, library_generation });
        poll(&mut app, &ctx);
        let toast = app.ui.toast();
        assert!(matches!(toast.map(|t| t.kind), Some(crate::ToastKind::Error)), "a failed render is an error message: {:?}", app.ui.toasts);
    }

    #[test]
    fn a_render_whose_worker_died_says_so_as_an_error() {
        let mut app = crate::LccApp::new(lcc_engine::Session::with_demo(), crate::Services::default());
        let ctx = egui::Context::default();
        let (tx, rx) = std::sync::mpsc::channel::<(Vec<Rendered>, bool)>();
        drop(tx);
        let guard = app.session.activity.start("renderDng", "Rendering to DNG", Cancel::Flag(Arc::new(AtomicBool::new(false))));
        let library_generation = app.session.library_generation();
        app.render_dng = Some(RenderDngTask { total: 1, done: Arc::new(AtomicUsize::new(0)), rx, guard, library_generation });
        poll(&mut app, &ctx);
        assert!(app.render_dng.is_none());
        assert!(matches!(app.ui.toast().map(|t| t.kind), Some(crate::ToastKind::Error)), "a failure is an error message: {:?}", app.ui.toasts);
    }
}

#[cfg(test)]
mod warnings_tests {
    use super::*;

    /// What the renders left out without failing is on the notice a Render to DNG ends with: one warning, several (how many,
    /// and the first), none (nothing added).
    #[test]
    fn the_notice_of_a_render_to_dng_says_what_the_renders_left_out() {
        let result = |warnings: &[&str]| {
            let warnings: Vec<String> = warnings.iter().map(|w| w.to_string()).collect();
            lcc_engine::export_warnings::with_warnings(json!({"copies": [{"path": "/p/a.dng"}], "failed": [], "cancelled": false}), &warnings)
        };
        assert_eq!(finished_message(&result(&[]), 1, false), "Rendered 1 of 1 to DNG");
        assert_eq!(finished_message(&result(&["a.jpg: cut"]), 1, false), "Rendered 1 of 1 to DNG · 1 warning: a.jpg: cut");
        assert_eq!(
            finished_message(&result(&["a.jpg: cut", "b.jpg: cut", "c.jpg: cut"]), 3, true),
            "Rendered 1 of 3 to DNG · cancelled · 3 warnings: a.jpg: cut"
        );
    }

    /// The same, through the poll that ends the task: the toast the person sees carries the warnings of every photo.
    #[test]
    fn a_render_to_dng_that_ends_shows_the_warnings_of_all_its_photos() {
        let mut app = crate::LccApp::new(lcc_engine::Session::with_demo(), crate::Services::default());
        let ctx = egui::Context::default();
        let (tx, rx) = std::sync::mpsc::channel::<(Vec<Rendered>, bool)>();
        let rendered = |id: u64, warnings: &[&str]| Rendered {
            original: lcc_catalog::PhotoId(id),
            result: Err("the raw could not be read".into()),
            warnings: warnings.iter().map(|w| w.to_string()).collect(),
        };
        tx.send((vec![rendered(1, &["one: cut", "one: also"]), rendered(2, &["two: cut"])], false)).unwrap();
        let guard = app.session.activity.start("renderDng", "Rendering to DNG", Cancel::Flag(Arc::new(AtomicBool::new(false))));
        let library_generation = app.session.library_generation();
        app.render_dng = Some(RenderDngTask { total: 2, done: Arc::new(AtomicUsize::new(0)), rx, guard, library_generation });
        poll(&mut app, &ctx);
        let toast = app.ui.take_toast().expect("a notice").text;
        assert_eq!(toast, "Rendered 0 of 2 to DNG · the raw could not be read · 3 warnings: one: cut", "{toast}");
        let kept = app.last_render_dng.as_ref().map(lcc_engine::export_warnings::warnings_of);
        assert_eq!(kept.as_deref(), Some(&["one: cut".to_string(), "one: also".into(), "two: cut".into()][..]), "the result keeps every warning");
    }
}
