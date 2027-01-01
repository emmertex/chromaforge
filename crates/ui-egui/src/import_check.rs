//! The import review's background work ([`lcc_engine::import::check`]) as the window sees it:
//! started when the review opens, its results put into the review each frame, stopped when the
//! review closes or the import starts. The browser build has no threads: there the review still
//! reads every file before it opens.

use lcc_engine::import::{ImportCandidate, ScanInput, ScanOutput, ScanProgress};

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::*;
#[cfg(target_arch = "wasm32")]
pub(crate) use web::*;

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::*;
    use crate::LccApp;
    use crate::import::ImportDialog;
    use crate::state::Dialog;
    use lcc_engine::import::check::{CheckPlan, CheckProgress, Checker, Found};
    use lcc_engine::media::PreviewLoader;

    /// What a scan leaves to check.
    pub(crate) type Pending = CheckPlan;

    /// The running (or finished) check of the review's files.
    pub(crate) struct ImportCheck {
        checker: Checker,
        /// The check's row in the activity stack, until it has finished.
        row: Option<lcc_engine::activity::TaskGuard>,
        /// The library the files are compared with.
        library: u64,
    }

    /// The review's candidates from the file list, and what is left to check.
    pub(crate) fn scan(input: ScanInput, paths: &[String], progress: &ScanProgress, subfolders: bool) -> (ScanOutput, Option<Pending>) {
        let (out, plan) = lcc_engine::import::check::list_with(input, paths, progress, subfolders);
        (out, Some(plan))
    }

    pub(crate) fn start(app: &mut LccApp, pending: Option<Pending>) {
        app.import_check = pending.map(|p| {
            // (only reads: quitting never waits for it or asks)
            let cut = lcc_engine::activity::Cancel::Drop("reads the files to import; writes nothing");
            let row = Some(app.session.activity.start("scan", "Scanning folder", cut));
            ImportCheck { checker: Checker::start(p), row, library: app.session.library_generation() }
        });
    }

    /// Stop the check, keeping the whole reads it made for the import.
    pub(crate) fn stop(app: &mut LccApp) {
        let Some(check) = app.import_check.take() else { return };
        for found in check.checker.take() {
            if let Found::Probe { path, info, .. } = found
                && check.library == app.session.library_generation()
            {
                app.session.import_probes.insert(path, *info);
            }
        }
    }

    /// Put what the check found into the review (called every frame).
    pub(crate) fn poll(app: &mut LccApp, ctx: &egui::Context) {
        let Some(check) = app.import_check.as_mut() else { return };
        // closed, or another library: the reads stop after their current file
        if (app.ui.dialog.is_none() && app.review_pending.is_none()) || check.library != app.session.library_generation() {
            app.import_check = None;
            return;
        }
        let p = check.checker.progress();
        if p.finished {
            check.row = None;
        } else {
            if let Some(row) = &check.row {
                row.progress((p.heads_done + p.full_done) as u64, (p.heads_total + p.full_total) as u64);
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        // (under another dialog the results wait in the checker)
        // (no thumbnails are waited for while the review isn't drawn)
        if !matches!(app.ui.dialog, Some(Dialog::Import { .. })) {
            check.checker.hold(false);
        }
        let slot = if matches!(app.ui.dialog, Some(Dialog::Import { .. })) { &mut app.ui.dialog } else { &mut app.review_pending };
        let Some(Dialog::Import { opts: d }) = slot else { return };
        let found = check.checker.take();
        if found.is_empty() {
            return;
        }
        ctx.request_repaint();
        apply(d, found, &app.session.catalog, &mut app.session.import_probes);
    }

    /// [`poll`] on the review itself.
    pub(crate) fn apply(
        d: &mut ImportDialog,
        found: Vec<Found>,
        catalog: &lcc_catalog::Catalog,
        probes: &mut std::collections::HashMap<String, lcc_engine::media::ProbeInfo>,
    ) {
        let mut pairs_changed = false;
        for f in found {
            let i = f.index();
            let Some(c) = d.candidates.get_mut(i) else { continue };
            f.fill(c);
            match f {
                Found::Head { .. } => {}
                Found::Probe { path, info, .. } => {
                    probes.insert(path, *info);
                }
                Found::Unreadable { .. } => pairs_changed = true,
                Found::Duplicate { existing, .. } => {
                    let trashed = existing.is_some_and(|id| catalog.photo(lcc_catalog::PhotoId(id)).is_some_and(|p| p.deleted));
                    d.confirm_duplicate(i, existing, trashed);
                    pairs_changed = true;
                }
            }
        }
        // a raw that turned out to be a duplicate releases its JPEG
        if pairs_changed && d.candidates.iter().any(|c| c.companion_of.is_some()) {
            let were: Vec<bool> = d.candidates.iter().map(|c| c.companion_of.is_some()).collect();
            lcc_engine::import::mark_companions(catalog, &mut d.candidates);
            d.release_companions(&were);
        }
    }

    /// Whether the check still has work, or results the open review hasn't taken.
    pub(crate) fn busy(app: &LccApp) -> bool {
        app.import_check.as_ref().is_some_and(|c| c.checker.busy(matches!(app.ui.dialog, Some(Dialog::Import { .. }))))
    }

    pub(crate) fn progress(app: &LccApp) -> Option<CheckProgress> {
        app.import_check.as_ref().map(|c| c.checker.progress())
    }

    pub(crate) fn hold(app: &LccApp, on: bool) {
        if let Some(c) = &app.import_check {
            c.checker.hold(on);
        }
    }

    /// The loader of candidate `i`'s thumbnail when it comes out of the one small read (a NEF).
    pub(crate) fn thumb_loader(app: &LccApp, i: usize, c: &ImportCandidate, whole: &PreviewLoader) -> Option<PreviewLoader> {
        let check = app.import_check.as_ref()?;
        let nef = std::path::Path::new(&c.path).extension().is_some_and(|e| e.eq_ignore_ascii_case("nef"));
        nef.then(|| check.checker.thumb_loader(i, whole.clone()))
    }

    /// Whether candidate `i`'s capture time and camera are still to be read.
    pub(crate) fn facts_pending(app: &LccApp, i: usize) -> bool {
        app.import_check.as_ref().is_some_and(|c| c.checker.facts_pending(i))
    }

    pub(crate) fn meta(app: &LccApp, i: usize) -> Option<lcc_catalog::Meta> {
        app.import_check.as_ref()?.checker.meta(i)
    }
}

#[cfg(target_arch = "wasm32")]
mod web {
    use super::*;
    use crate::LccApp;
    use lcc_engine::media::PreviewLoader;

    pub(crate) type Pending = std::convert::Infallible;
    pub(crate) type ImportCheck = std::convert::Infallible;

    #[derive(Clone, Copy)]
    pub(crate) struct CheckProgress {
        pub heads_done: usize,
        pub heads_total: usize,
        pub full_done: usize,
        pub full_total: usize,
        pub finished: bool,
        pub not_checked: Option<usize>,
    }

    pub(crate) fn scan(input: ScanInput, paths: &[String], progress: &ScanProgress, subfolders: bool) -> (ScanOutput, Option<Pending>) {
        (lcc_engine::import::scan_with_subfolders(input, paths, progress, subfolders), None)
    }
    pub(crate) fn start(_: &mut LccApp, _: Option<Pending>) {}
    pub(crate) fn stop(_: &mut LccApp) {}
    pub(crate) fn poll(_: &mut LccApp, _: &egui::Context) {}
    pub(crate) fn busy(_: &LccApp) -> bool {
        false
    }
    pub(crate) fn progress(_: &LccApp) -> Option<CheckProgress> {
        None
    }
    pub(crate) fn hold(_: &LccApp, _: bool) {}
    pub(crate) fn thumb_loader(_: &LccApp, _: usize, _: &ImportCandidate, _: &PreviewLoader) -> Option<PreviewLoader> {
        None
    }
    pub(crate) fn facts_pending(_: &LccApp, _: usize) -> bool {
        false
    }
    pub(crate) fn meta(_: &LccApp, _: usize) -> Option<lcc_catalog::Meta> {
        None
    }
}
