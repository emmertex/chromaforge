use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use lcc_engine::cmd::recheck;

use crate::LccApp;

pub const LABEL: &str = lcc_brand::msgid("Checking raw files");

pub fn tick(app: &mut LccApp) {
    let library = app.session.library_generation();
    if app.ui.rechecked_library == Some(library) {
        return;
    }
    app.ui.rechecked_library = Some(library);

    let Some(probe) = recheck::file_probe(&app.session) else { return };
    let stale = recheck::stale(&app.session.catalog, false);
    if stale.is_empty() {
        return;
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = cancel.clone();
    let work = move |task: lcc_engine::activity::TaskHandle| {
        let total = stale.len() as u64;
        task.progress(0, total);
        recheck::probe_cancellable_with_progress(&probe, stale, &worker_cancel, &|done| task.progress(done as u64, total))
    };
    let done = move |app: &mut LccApp, ctx: &egui::Context, results| {
        if app.session.library_generation() != library {
            return;
        }
        match recheck::apply(&mut app.session, results) {
            Ok(r) => {
                let n = r.cleared.len();
                if n == 1 {
                    app.toast(ctx, crate::i18n::tr("1 raw can now be developed from its raw data"));
                } else if n > 1 {
                    app.toast(ctx, crate::i18n::tr_format!("{n} raws can now be developed from their raw data", n = n));
                }
            }
            Err(e) => log::warn!("recheck of preview-only raws: {e}"),
        }
    };
    if let Err(e) = crate::tasks::spawn_tracked(app, LABEL, "recheck", cancel, work, done) {
        log::warn!("{e}");
    }
}
