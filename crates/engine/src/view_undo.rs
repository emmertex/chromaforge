//! Navigation on the undo stack: choosing another source, changing the filter and changing the
//! selection are undo steps, so Undo never reverts a photo the person can't see.
//!
//! A step holds the view before and after ([`ViewState`]); Undo puts the first back, Redo the
//! second. It changes nothing in the catalog and writes nothing to the library's log.
//! [`Session::run_command`] records one when a command left the view changed and committed no
//! step of its own (an import that selects its photos is one step, not two).

use std::sync::Arc;

use lcc_catalog::{Filter, Op, PhotoId};

use crate::view::{Browse, LibrarySource, Selection, UnionMember};
use crate::{Session, UndoEntry};

/// What the grid shows and what is selected: everything a navigation step puts back.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewState {
    pub source: LibrarySource,
    /// The selected date when the source is Memories; part of the view and Undo state.
    pub memories_day: String,
    pub browse: Option<Browse>,
    pub library_folder: Option<String>,
    pub folder_subfolders: bool,
    /// The sources shown together ([`Session::union`]); empty for one.
    pub union: Vec<UnionMember>,
    pub filter: Filter,
    pub selection: Selection,
    /// The module on screen (the key of `ui-egui`'s module: `library`, `develop`…), which the app
    /// reports ([`Session::module_switched`]) and follows after an Undo or Redo
    /// ([`Session::take_module_request`]).
    pub module: String,
}

/// The two ends of a navigation step. `apply` is what this entry puts back when it is taken;
/// `inverse` is what the entry for the opposite stack puts back.
#[derive(Clone, Debug)]
pub(crate) struct ViewStep {
    pub apply: Arc<ViewState>,
    pub inverse: Arc<ViewState>,
    /// The step is a text filter being typed: the next keystroke extends it, until
    /// [`Session::end_typing`].
    pub typing: bool,
}

/// The selection an edit was made on: what Undo puts back (`restore`), and what the opposite stack's entry
/// puts back (`other`), so Undo shows the photos the edit changed even when the view moved on since.
#[derive(Clone, Debug)]
pub(crate) struct SelectionMemo {
    pub restore: Arc<Selection>,
    pub other: Arc<Selection>,
}

impl SelectionMemo {
    #[cfg(test)]
    pub(crate) fn new(restore: Selection, other: Selection) -> Self {
        SelectionMemo { restore: Arc::new(restore), other: Arc::new(other) }
    }

    pub(crate) fn reversed(&self) -> Self {
        SelectionMemo { restore: self.other.clone(), other: self.restore.clone() }
    }

    fn weight(&self) -> usize {
        self.restore.ids.len().saturating_add(self.other.ids.len())
    }
}

impl UndoEntry {
    /// Selected photos this step keeps in memory, for the navigation budget.
    pub(crate) fn held_ids(&self) -> usize {
        let view = self.view.as_ref().map_or(0, ViewStep::weight);
        view.saturating_add(self.selection.as_ref().map_or(0, SelectionMemo::weight))
    }

    /// Whether this step only moves the view (a source, filter, selection or module): it changes nothing in the catalog.
    pub fn is_navigation(&self) -> bool {
        self.view.is_some()
    }
}

impl ViewStep {
    pub(crate) fn reversed(&self) -> ViewStep {
        ViewStep { apply: self.inverse.clone(), inverse: self.apply.clone(), typing: false }
    }

    /// Selected photos this step keeps in memory.
    fn weight(&self) -> usize {
        self.apply.selection.ids.len().saturating_add(self.inverse.selection.ids.len())
    }
}

/// Photo ids the navigation steps may hold between them (selecting everything in a very large
/// library is one step, and a thousand of them must not cost gigabytes): the oldest go first.
const VIEW_ID_BUDGET: usize = 2_000_000;

impl Session {
    pub fn view_state(&self) -> ViewState {
        ViewState {
            source: self.source,
            memories_day: self.memories_day.clone(),
            browse: self.browse.clone(),
            library_folder: self.library_folder.clone(),
            folder_subfolders: self.folder_subfolders,
            union: self.union().map(<[UnionMember]>::to_vec).unwrap_or_default(),
            filter: self.filter.clone(),
            selection: self.selection.clone(),
            module: self.module.clone(),
        }
    }

    /// Show `v` again. What no longer exists (a deleted collection, a removed photo) is dropped
    /// the way a command's own result is ([`Session::reconcile_view`]).
    pub(crate) fn apply_view_state(&mut self, v: &ViewState) {
        let active = self.selection.active;
        self.source = v.source;
        self.memories_day = v.memories_day.clone();
        self.browse = v.browse.clone();
        self.library_folder = v.library_folder.clone();
        self.folder_subfolders = v.folder_subfolders;
        self.source_union = crate::UnionMember::checked(v.union.clone());
        self.union_checked = None;
        self.filter = v.filter.clone();
        self.selection = v.selection.clone();
        if self.module != v.module {
            self.module = v.module.clone();
            self.module_request = Some(v.module.clone());
        }
        let catalog = &self.catalog;
        self.selection.ids.retain(|&id| catalog.photo(id).is_some());
        if self.selection.active.is_some_and(|a| !self.selection.ids.contains(&a)) {
            self.selection.active = self.selection.ids.first().copied();
        }
        if self.selection.active != active {
            self.active_mask = None;
            self.active_spot = None;
        }
        self.shelved_filter = None;
        self.reconcile_view();
    }

    /// The command that just ran left the view different from `before`: record it as one step,
    /// unless it committed (or undid) a step itself.
    pub(crate) fn view_changed(&mut self, id: &str, before: ViewState) {
        if !self.record_view_steps {
            return;
        }
        let after = self.view_state();
        if after == before {
            return;
        }
        let (label, text_only) = label_for(id, &before, &after);
        // typing: the next keystroke of the same word extends the step the last one made
        if text_only
            && let Some(top) = self.undo.last_mut()
            && let Some(step) = top.view.as_mut().filter(|s| s.typing && *s.inverse == before)
        {
            step.inverse = Arc::new(after);
            return;
        }
        let step = ViewStep { apply: Arc::new(before), inverse: Arc::new(after), typing: text_only };
        self.undo.push(UndoEntry {
            label: label.to_string(),
            op: Op::Batch { ops: Vec::new() },
            folder: None,
            profile: None,
            retry_inverse: Vec::new(),
            retry_sidecars: Vec::new(),
            moves_companions: false,
            repointed: Vec::new(),
            kept_sidecars: Vec::new(),
            view: Some(step),
            selection: None,
        });
        self.trim_view_steps();
        // navigation is the cheap part of the history: past the cap it goes before the person's edits do
        if self.undo.len() > crate::UNDO_STEPS
            && self.undo_hold.strong_count() == 0
            && let Some(i) = self.undo.iter().position(UndoEntry::is_navigation)
        {
            self.undo.remove(i);
            self.undo_dropped = self.undo_dropped.wrapping_add(1);
        }
        self.trim_undo();
        // a new step ends the Redo chain, as an edit does
        for mut dropped in self.redo.drain(..) {
            self.pending_sidecar_repairs.append(&mut dropped.retry_sidecars);
        }
    }

    /// Change the view by hand (no command does it) as one step: what `f` changes in the source,
    /// filter or selection is taken back by Undo, as for a command.
    pub fn navigating<R>(&mut self, f: impl FnOnce(&mut Session) -> R) -> R {
        let before = self.view_state();
        let r = f(self);
        self.view_changed("library.select", before);
        r
    }

    /// Take the navigation steps off the top of the undo stack and return them, oldest first: what a
    /// person did to the view after their last edit. Give them back with
    /// [`Session::restore_navigation`], so a change to that edit can replace its step in place.
    pub fn set_aside_navigation(&mut self) -> Vec<UndoEntry> {
        let keep = self.undo.iter().rposition(|e| !e.is_navigation()).map_or(0, |i| i + 1);
        self.undo.split_off(keep)
    }

    /// Put the steps [`Session::set_aside_navigation`] returned back on top of the undo stack.
    pub fn restore_navigation(&mut self, held: Vec<UndoEntry>) {
        self.undo.extend(held);
        self.trim_undo();
    }

    /// Whether changes of the view are steps; returns what it was. Off, the app moves the view by itself (an
    /// import showing the photos it brought in), which is not the person's navigation.
    pub fn record_navigation(&mut self, on: bool) -> bool {
        std::mem::replace(&mut self.record_view_steps, on)
    }

    /// The app switched to module `to` (`library`, `develop`…): one step, unless the session
    /// already knows it (an Undo or a Redo brought it here).
    pub fn module_switched(&mut self, to: &str) {
        if self.module == to {
            return;
        }
        let before = self.view_state();
        self.module = to.to_string();
        self.view_changed("module.switch", before);
    }

    /// The module on screen changed some way that is no step (a start-up, a flow that restores
    /// its own): the session follows, so the next switch is measured from here.
    pub fn follow_module(&mut self, to: &str) {
        if self.module != to && self.module_request.is_none() {
            self.module = to.to_string();
        }
    }

    /// The module an Undo or Redo brought back, for the app to switch to (once).
    pub fn take_module_request(&mut self) -> Option<String> {
        self.module_request.take()
    }

    /// The word being typed into the filter is finished (Enter, or the field lost focus): the
    /// next keystroke starts a new step.
    pub fn end_typing(&mut self) {
        if let Some(step) = self.undo.last_mut().and_then(|e| e.view.as_mut()) {
            step.typing = false;
        }
    }

    /// Take a navigation step off `from` (Undo: the undo stack) and put its view on screen; the
    /// reverse goes on the other stack.
    pub(crate) fn take_view_step(&mut self, mut e: UndoEntry, undoing: bool) -> String {
        let Some(step) = e.view.take() else { return e.label };
        self.apply_view_state(&step.apply);
        let back = UndoEntry { view: Some(step.reversed()), ..e.clone() };
        if undoing {
            self.redo.push(back);
        } else {
            self.undo.push(back);
        }
        e.label
    }

    fn trim_view_steps(&mut self) {
        let mut total: usize = self.undo.iter().map(UndoEntry::held_ids).fold(0, usize::saturating_add);
        if total <= VIEW_ID_BUDGET {
            return;
        }
        // the newest step always stays: it is what the person just did. A navigation step goes whole; an edit stays,
        // and only forgets the selection it was made on
        let mut i = 0;
        while total > VIEW_ID_BUDGET && i + 1 < self.undo.len() {
            let Some(e) = self.undo.get_mut(i) else { break };
            let w = e.held_ids();
            if e.view.is_some() {
                self.undo.remove(i);
                self.undo_dropped = self.undo_dropped.wrapping_add(1);
                total = total.saturating_sub(w);
            } else {
                e.selection = None;
                total = total.saturating_sub(w);
                i += 1;
            }
        }
    }

    /// The command that ran at `mark` of the history left new edits on it: each remembers `before`, the selection it
    /// was made on, and the selection it ended with (what Redo shows).
    pub(crate) fn remember_selection(&mut self, before: &Selection, mark: u64) {
        let new = self.undo_mark().wrapping_sub(mark);
        let Ok(new) = usize::try_from(new) else { return };
        if new == 0 || new > self.undo.len() {
            return;
        }
        let (before, after) = (Arc::new(before.clone()), Arc::new(self.selection.clone()));
        let from = self.undo.len() - new;
        for e in self.undo.iter_mut().skip(from).filter(|e| e.view.is_none() && e.selection.is_none()) {
            e.selection = Some(SelectionMemo { restore: before.clone(), other: after.clone() });
        }
        self.trim_view_steps();
    }

    /// Put back the selection a taken step remembers: the photos still in the library and in the view (what the step
    /// brought back is in it again), the active one among them. Returns false when there is nothing to put back, so
    /// the caller shows the photo the step changed instead.
    pub(crate) fn restore_selection(&mut self, memo: Option<&SelectionMemo>, changed: Option<PhotoId>) -> bool {
        let Some(memo) = memo else { return false };
        let visible: std::collections::HashSet<_> = self.visible().iter().copied().collect();
        let catalog = &self.catalog;
        let ids: Vec<_> = memo.restore.ids.iter().copied().filter(|id| visible.contains(id) && catalog.photo(*id).is_some()).collect();
        // an edit made on a photo that wasn't selected (a command given its ids, a menu on another photo) shows that photo
        if ids.is_empty() || changed.is_some_and(|p| !ids.contains(&p)) {
            return false;
        }
        let active = memo.restore.active.filter(|a| ids.contains(a)).or_else(|| ids.first().copied());
        if self.selection.active != active {
            self.active_mask = None;
            self.active_spot = None;
        }
        self.selection = Selection { ids, active };
        true
    }
}

/// The step's name (Lightroom's: Change Source, Go to Next Photo, Selection…), and whether
/// only the filter's text changed (typing).
fn label_for(id: &str, before: &ViewState, after: &ViewState) -> (&'static str, bool) {
    let module_changed = before.module != after.module;
    // another day of On This Day is another view of it, as another folder is
    let source_changed = before.source != after.source
        || before.memories_day != after.memories_day
        || before.browse != after.browse
        || before.library_folder != after.library_folder
        || before.folder_subfolders != after.folder_subfolders;
    let text_only = !module_changed && !source_changed && before.selection == after.selection && {
        // the word typed into the search box: its text, or its description for the semantic search
        let mut a = after.filter.clone();
        a.text = before.filter.text.clone();
        a.semantic = before.filter.semantic.clone();
        a == before.filter && (after.filter.text != before.filter.text || after.filter.semantic != before.filter.semantic)
    };
    let label = if module_changed {
        "Module Change"
    } else if source_changed {
        "Change Source"
    } else if before.filter != after.filter {
        "Change Filter"
    } else {
        match id {
            "library.next" | "library.down" => "Go to Next Photo",
            "library.previous" | "library.up" => "Go to Previous Photo",
            _ => "Selection",
        }
    };
    (label, text_only)
}
