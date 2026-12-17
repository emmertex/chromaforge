//! Background results never overwrite edits (ported from OneSlips 1c785da00, test notes 2026-10-24 note 18, "the
//! edit on top is queued, never dropped"): what an AI mask recompute, a Retouch parts analysis or a Smooth Skin
//! analysis finds is MERGED into the photo's settings as they are when it arrives, only into its own fields, and
//! only where what it was computed for is still there. It also goes into every undo and redo step, a running
//! interaction's starting points and the photo's History steps that hold the same thing, so an Undo, a cancelled
//! drag or a click on a History step made while it ran doesn't drop it, and History keeps matching the settings.
//! (The models' own findings, a Smooth Skin or Retouch analysis, are the exception: [`Session::merge_derived`] leaves
//! them out of the History, which holds no analyses at all, so no step carries a copy.)

use std::sync::Arc;

use lcc_catalog::{HistoryStep, Op, PhotoId};
use lcc_develop::DevelopSettings;

use crate::Session;

/// Deepest nesting of batches walked.
const MAX_DEPTH: usize = 16;

/// `patch` on a settings value held in an `Arc`, cloned only when it changes something.
fn patch_arc(s: &mut Arc<DevelopSettings>, patch: &dyn Fn(&mut DevelopSettings) -> bool) -> bool {
    let mut d = (**s).clone();
    if patch(&mut d) {
        *s = Arc::new(d);
        true
    } else {
        false
    }
}

fn patch_steps(steps: &mut [HistoryStep], patch: &dyn Fn(&mut DevelopSettings) -> bool) -> bool {
    let mut any = false;
    for st in steps {
        any |= patch_arc(&mut st.settings, patch);
    }
    any
}

/// `patch` on every settings value of photo `id` in `op` (its develop settings, the History steps it pushes or puts
/// back).
fn patch_op(op: &mut Op, id: PhotoId, patch: &dyn Fn(&mut DevelopSettings) -> bool, depth: usize) {
    match op {
        Op::SetDevelop { id: p, settings, .. } if *p == id => {
            patch_arc(settings, patch);
        }
        Op::PushHistory { id: p, step } if *p == id => {
            patch_arc(&mut step.settings, patch);
        }
        Op::SetHistory { id: p, history } if *p == id => {
            patch_steps(history, patch);
        }
        Op::Batch { ops } if depth < MAX_DEPTH => {
            for o in ops {
                patch_op(o, id, patch, depth.saturating_add(1));
            }
        }
        _ => {}
    }
}

impl Session {
    /// Give photo `id` a background result: `patch` puts it into a settings value and says whether it changed
    /// anything (it touches only its own fields, and only where what it was computed for is still there). Into the
    /// current settings (edits made meanwhile are kept), every undo and redo step, a running interaction's starting
    /// points and the photo's History steps; no undo step of its own (saved and written to the sidecar like any
    /// change). `touch_edited`: the photo counts as edited now (an AI mask's selection; an analysis isn't an edit). →
    /// whether the current settings changed.
    #[cfg_attr(not(feature = "sam"), allow(dead_code))] // only the AI masks (`sam`) and the tests merge into History
    pub(crate) fn merge_background(
        &mut self,
        id: PhotoId,
        label: &str,
        touch_edited: bool,
        patch: &dyn Fn(&mut DevelopSettings) -> bool,
    ) -> crate::Result<bool> {
        self.merge_into(id, label, touch_edited, true, patch)
    }

    /// [`Session::merge_background`] for what the models find about a photo (a Smooth Skin or Retouch analysis): data
    /// recomputed whenever it is missing, which goes into the current settings and the in-memory undo and redo steps but
    /// **not** into the History: every step holding its own copy made each stored result write 30 to 50 copies of it
    /// (3.5 MB a record; the catalog of 748 photos grew from 106 MB to 852 MB in 25 minutes). Going to a History step
    /// keeps the photo's analysis while it fits ([`DevelopSettings::lean`]).
    pub(crate) fn merge_derived(&mut self, id: PhotoId, label: &str, patch: &dyn Fn(&mut DevelopSettings) -> bool) -> crate::Result<bool> {
        self.merge_into(id, label, false, false, patch)
    }

    fn merge_into(
        &mut self,
        id: PhotoId,
        label: &str,
        touch_edited: bool,
        into_history: bool,
        patch: &dyn Fn(&mut DevelopSettings) -> bool,
    ) -> crate::Result<bool> {
        for e in self.undo.iter_mut().chain(self.redo.iter_mut()) {
            patch_op(&mut e.op, id, patch, 0);
        }
        if let Some(i) = self.interaction.as_mut() {
            if i.photo == id {
                patch_arc(&mut i.original, patch);
            }
            for (o, d) in i.others.iter_mut().chain(i.along.iter_mut()) {
                if *o == id {
                    patch_arc(d, patch);
                }
            }
        }
        let Some(p) = self.catalog.photo(id) else { return Ok(false) };
        let mut history = if into_history { p.history.clone() } else { Vec::new() };
        let edited = if touch_edited { Some((self.clock)()) } else { p.edited.clone() };
        let mut d = (*p.develop).clone();
        let changed = patch(&mut d);
        if into_history
            && patch_steps(&mut history, patch)
            && let Err(e) = self.apply_unrecorded(Op::SetHistory { id, history })
        {
            log::warn!("{label}: photo {}: the History steps were not updated: {e}", id.0);
        }
        if !changed {
            return Ok(false);
        }
        self.apply_unrecorded(Op::SetDevelop { id, settings: Arc::new(d), label: label.into(), edited })?;
        Ok(true)
    }
}
