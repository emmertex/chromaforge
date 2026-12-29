//! Finishing an import survives a restart (ported from OneSlips' LR-IMP-WINDOW): what
//! [`Session::finish_import`] was asked to do (the photos, and which previews) is kept in the
//! library (`import-finishing.json`) until its work is done. A library opened with a plan left in
//! it (the app quit or crashed part-way through a large import) takes it up again with the next
//! [`Session::finishing_tick`]: the AI masks still missing are queued, Smooth Skin looks for the
//! skin it hasn't found, and the previews are built (those already built are quick to skip). A
//! finish the user stops (the ✕ on its preview row) is not taken up again.
//!
//! Driven by [`Session::finishing_tick`]: every frame in the app; cheap when there's nothing to do.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde::{Deserialize, Serialize};

use crate::Session;
use crate::cmd::previews::PreviewBuild;

/// The library file that keeps an unfinished plan across restarts.
pub const FILE: &str = lcc_catalog::library_files::IMPORT_FINISHING_FILE;

/// What an import asked to be finished.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FinishPlan {
    pub ids: Vec<u64>,
    /// `none` | `standard` | `full` (1:1), as `library.finishImport` takes it.
    pub previews: String,
}

/// A finish at work: its plan, and the preview build it started (if it asked for previews).
#[derive(Debug)]
pub struct Finishing {
    pub plan: FinishPlan,
    build: Option<Arc<PreviewBuild>>,
    /// The plan's photos, looked up by every frame's [`Session::finishing_tick`] (a plan can name 300,000).
    ids: std::collections::HashSet<u64>,
}

impl Session {
    /// Keep `plan` as the library's unfinished finish (joined with one at work, whose photos it
    /// takes along), with `build` its preview build. Called by [`Session::finish_import`] once
    /// its stages have started.
    pub(crate) fn finishing_started(&mut self, mut plan: FinishPlan, build: Option<Arc<PreviewBuild>>) {
        if let Some(old) = self.finishing.take() {
            let known: std::collections::HashSet<u64> = plan.ids.iter().copied().collect();
            plan.ids.extend(old.plan.ids.into_iter().filter(|id| !known.contains(id)));
        }
        self.finish_pending = None;
        self.save_finishing(Some(&plan));
        let ids = plan.ids.iter().copied().collect();
        self.finishing = Some(Finishing { plan, build, ids });
    }

    /// Advance the finish (cheap; call every frame): take up a plan the library kept, and forget
    /// the plan once its work is done or the user stopped it. → whether a finish is at work.
    pub fn finishing_tick(&mut self) -> bool {
        self.poll_smart_scan();
        if self.finishing.is_none() && self.finish_pending.is_some() {
            // someone else's preview build: wait for it, then build ours
            if self.preview_build.as_ref().is_some_and(|b| !b.finished.load(Ordering::Relaxed)) {
                return true;
            }
            if let Some(plan) = self.finish_pending.take() {
                log::info!("resuming the unfinished import of {} photo(s)", plan.ids.len());
                match self.finish_import(&plan.ids, &plan.previews) {
                    // nothing was left to do: the plan is spent
                    Ok(_) if self.finishing.is_none() => self.save_finishing(None),
                    Ok(_) => {}
                    Err(e) => {
                        log::warn!("finishing import: {e}");
                        self.save_finishing(None);
                    }
                }
            }
        }
        let Some(f) = &self.finishing else { return false };
        // stopped from any of its rows (the previews', the AI masks', the skin queue's ✕, or Stop all)
        let stopped = f.build.as_ref().is_some_and(|b| b.cancel.load(Ordering::Relaxed)) | self.segmenter.stopped_by_user();
        let built = f.build.as_ref().is_none_or(|b| b.finished.load(Ordering::Relaxed));
        if !stopped && !(built && !self.finishing_analyses(&f.ids)) {
            return true;
        }
        if stopped {
            log::info!("finishing import: stopped; not taken up again");
        }
        self.finishing = None;
        self.save_finishing(None);
        false
    }

    /// Stop every background action at once (Stop all, `activity.cancel` with `all`): the import finish (previews, AI
    /// masks, skin), every analysis queue and every other cancellable task. What waits is dropped now, what runs stops
    /// at its next photo or step. A stopped finish is forgotten in memory and in the library's file (a restart doesn't
    /// resume it). Never waits for the work: only sets flags and empties queues. → how many tasks and requests were
    /// stopped.
    pub fn stop_background(&mut self) -> usize {
        let mut n = self.stop_finishing();
        n += self.segmenter.stop_queues();
        // the scans that keep their queue (the face scan, search indexing) stop by pausing: Resume picks them up
        for t in self.activity.list() {
            if let Ok(Some(c)) = self.activity.controls(t.id)
                && !c.paused
                && self.execute(c.pause, &serde_json::json!({})).is_ok()
            {
                n += 1;
            }
        }
        n + self.activity.cancel_all()
    }

    /// Forget the finish at work or waiting to be taken up, and stop its preview build. → 1 if there was one.
    fn stop_finishing(&mut self) -> usize {
        let had = self.finishing.is_some() || self.finish_pending.is_some();
        if let Some(f) = self.finishing.take()
            && let Some(b) = &f.build
        {
            b.cancel.store(true, Ordering::Relaxed);
        }
        self.finish_pending = None;
        if had {
            log::info!("finishing import: stopped by Stop all; not taken up again");
            self.save_finishing(None);
        }
        usize::from(had)
    }

    /// Whether the AI masks or the Smooth Skin analysis of photos `ids` are still being worked out.
    /// (by the skin requests waiting, a few: not by the plan's photos, which every frame would walk)
    fn finishing_analyses(&self, ids: &std::collections::HashSet<u64>) -> bool {
        self.segmenter.recomputing() || self.segmenter.skin.pending.iter().any(|k| ids.contains(&k.photo.0))
    }

    /// Keep (`Some`) or clear the plan in the library, for a restart. (Cleared by an empty plan: the
    /// library's store has no remove.)
    fn save_finishing(&mut self, plan: Option<&FinishPlan>) {
        let Some(lib) = self.library.as_mut() else { return };
        let empty = FinishPlan::default();
        let plan = plan.unwrap_or(&empty);
        // nothing kept and nothing to keep: no file is written
        if plan.ids.is_empty() && !matches!(lib.files.read(FILE), Ok(Some(b)) if !b.is_empty()) {
            return;
        }
        let bytes = match serde_json::to_vec_pretty(plan) {
            Ok(b) => b,
            Err(e) => {
                log::warn!("finishing import: {FILE}: {e}");
                return;
            }
        };
        if let Err(e) = lib.files.write_atomic(FILE, &bytes) {
            log::warn!("finishing import: {FILE}: {e}");
        }
    }

    /// When a library opens: an unfinished plan it kept, taken up by the next tick. An unreadable
    /// file is left alone (and said so in the log), never a failed open.
    pub(crate) fn load_finishing(&mut self) {
        self.finishing = None;
        self.finish_pending = None;
        let Some(lib) = self.library.as_mut() else { return };
        let Ok(Some(bytes)) = lib.files.read(FILE) else { return };
        if bytes.is_empty() {
            return;
        }
        match serde_json::from_slice::<FinishPlan>(&bytes) {
            Ok(mut plan) => {
                // only the catalog's own photos, once each: a damaged file can't name more than there are, and a
                // large import is finished whole (no count of its own cuts it)
                let mut seen = std::collections::HashSet::new();
                plan.ids.retain(|&id| self.catalog.photo(lcc_catalog::PhotoId(id)).is_some() && seen.insert(id));
                // (opening a library writes nothing: a plan with none of its photos left stays as it is on disk,
                // and is taken up again if they come back)
                if !plan.ids.is_empty() {
                    self.finish_pending = Some(plan);
                }
            }
            Err(e) => log::warn!("finishing import: {FILE} unreadable, left alone: {e}"),
        }
    }
}
