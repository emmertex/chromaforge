//! Process-wide progress for v3→v4 migration and v4 format bumps (`crate::library`), and for a
//! catalog's load from its store ([`opening`], `crate::db`).

use std::sync::{Mutex, PoisonError};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MigrationKind {
    V3ToV4,
    FormatBump,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MigrationPhase {
    Backup,
    Reading,
    Encoding,
    Writing,
    Finishing,
}

impl MigrationPhase {
    pub fn label(self) -> &'static str {
        match self {
            MigrationPhase::Backup => "Backing up the catalog",
            MigrationPhase::Reading => "Reading the catalog",
            MigrationPhase::Encoding => "Preparing photo records",
            MigrationPhase::Writing => "Writing photo records",
            MigrationPhase::Finishing => "Finishing",
        }
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationProgress {
    pub library: String,
    pub kind: MigrationKind,
    pub phase: MigrationPhase,
    /// Bytes copied (`Backup`) or photos written (`Writing`); 0 otherwise.
    pub done: u64,
    pub total: u64,
}

impl MigrationProgress {
    pub fn fraction(&self) -> f32 {
        let within = if self.total == 0 { 0.0 } else { (self.done as f64 / self.total as f64).clamp(0.0, 1.0) as f32 };
        match self.kind {
            MigrationKind::V3ToV4 => match self.phase {
                MigrationPhase::Backup => 0.05 * within,
                MigrationPhase::Reading => 0.05,
                MigrationPhase::Encoding => 0.45,
                MigrationPhase::Writing => 0.6 + 0.35 * within,
                MigrationPhase::Finishing => 0.95,
            },
            MigrationKind::FormatBump => match self.phase {
                MigrationPhase::Backup => 0.95 * within,
                _ => 0.95,
            },
        }
    }

    pub fn describe(&self) -> String {
        let pct = (self.fraction() * 100.0).round();
        match self.phase {
            MigrationPhase::Writing => format!("{}… {} of {} ({pct} %)", self.phase.label(), self.done, self.total),
            _ => format!("{}… ({pct} %)", self.phase.label()),
        }
    }
}

static CURRENT: Mutex<Option<(u64, MigrationProgress)>> = Mutex::new(None);

/// Per-`Running` id so parallel test migrations don't clobber each other.
static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

std::thread_local! {
    static HERE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub fn migration() -> Option<MigrationProgress> {
    CURRENT.lock().unwrap_or_else(PoisonError::into_inner).clone().map(|(_, p)| p)
}

pub(crate) fn phase(phase: MigrationPhase, done: u64, total: u64) {
    let mut cur = CURRENT.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((id, p)) = cur.as_mut()
        && *id == HERE.get()
    {
        p.phase = phase;
        p.done = done;
        p.total = total;
    }
}

pub(crate) fn bytes(done: u64, total: u64) {
    let mut cur = CURRENT.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((id, p)) = cur.as_mut()
        && *id == HERE.get()
        && p.phase == MigrationPhase::Backup
    {
        p.done = done;
        p.total = total;
    }
}

pub(crate) fn active() -> bool {
    let here = HERE.get();
    here != 0 && CURRENT.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|(id, _)| *id == here)
}

pub(crate) struct Running(u64);

impl Running {
    pub(crate) fn start(kind: MigrationKind, library: String) -> Running {
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        HERE.set(id);
        *CURRENT.lock().unwrap_or_else(PoisonError::into_inner) =
            Some((id, MigrationProgress { library, kind, phase: MigrationPhase::Backup, done: 0, total: 0 }));
        Running(id)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        HERE.set(0);
        let mut cur = CURRENT.lock().unwrap_or_else(PoisonError::into_inner);
        if cur.as_ref().is_some_and(|(id, _)| *id == self.0) {
            *cur = None;
        }
    }
}

/// What a catalog's open is doing while it reads the store ([`opening`]): the store's bytes read
/// into memory first (a store that fits), then its photo records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum OpenPhase {
    /// The store file read into memory: `done` of `total` bytes.
    Reading,
    /// The photo records read and decoded: `done` of `total` photos.
    Photos,
    /// What follows the photos (albums, stacks, previews and the rest): not counted.
    Rest,
}

impl OpenPhase {
    pub fn label(self) -> &'static str {
        match self {
            OpenPhase::Reading => "Reading the catalog",
            OpenPhase::Photos => "Reading photo records",
            OpenPhase::Rest => "Reading albums and the rest of the catalog",
        }
    }
}

/// How far the open of a catalog has come (see [`opening`]).
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenProgress {
    pub library: String,
    pub phase: OpenPhase,
    pub done: u64,
    pub total: u64,
    /// The store was read into memory first ([`OpenPhase::Reading`]): that part has its own share of the bar.
    pub read_first: bool,
}

impl OpenProgress {
    /// Whether [`OpenProgress::fraction`] measures anything now. Not while a store read in pieces is opened and its
    /// first tables read (nothing to count until the photos: `Reading` with no total), nor after the photos: a bar
    /// that stood still at the start or the end there looked like a stopped open (issue #2244).
    pub fn measured(&self) -> bool {
        match self.phase {
            OpenPhase::Reading => self.total > 0,
            OpenPhase::Photos => true,
            OpenPhase::Rest => false,
        }
    }

    /// 0..=1 over the whole load: the bytes read into memory take the first half when the store was read that way, the
    /// photo records the rest (or all of it, for a store read from the file a piece at a time).
    pub fn fraction(&self) -> f32 {
        let within = if self.total == 0 { 0.0 } else { (self.done as f64 / self.total as f64).clamp(0.0, 1.0) as f32 };
        match (self.phase, self.read_first) {
            (OpenPhase::Reading, _) => 0.5 * within,
            (OpenPhase::Photos, true) => 0.5 + 0.5 * within,
            (OpenPhase::Photos, false) => within,
            (OpenPhase::Rest, _) => 1.0,
        }
    }
}

static OPENING: Mutex<Option<(u64, OpenProgress)>> = Mutex::new(None);

/// How far the catalog being opened has come while its store is read (from any thread); `None` otherwise.
pub fn opening() -> Option<OpenProgress> {
    OPENING.lock().unwrap_or_else(PoisonError::into_inner).clone().map(|(_, p)| p)
}

/// One load's report in [`opening`], taken away when it is dropped (however the load ends).
pub(crate) struct Opening(u64);

impl Opening {
    pub(crate) fn start(library: String) -> Opening {
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        *OPENING.lock().unwrap_or_else(PoisonError::into_inner) =
            Some((id, OpenProgress { library, phase: OpenPhase::Reading, done: 0, total: 0, read_first: false }));
        Opening(id)
    }

    /// Where the load is now (only while this load's report is the one shown).
    pub(crate) fn set(&self, phase: OpenPhase, done: u64, total: u64) {
        let mut cur = OPENING.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((id, p)) = cur.as_mut()
            && *id == self.0
        {
            p.read_first |= phase == OpenPhase::Reading && total > 0;
            p.phase = phase;
            p.done = done.min(total);
            p.total = total;
        }
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        let mut cur = OPENING.lock().unwrap_or_else(PoisonError::into_inner);
        if cur.as_ref().is_some_and(|(id, _)| *id == self.0) {
            *cur = None;
        }
    }
}

#[cfg(test)]
mod open_tests {
    use super::*;

    fn at(phase: OpenPhase, done: u64, total: u64, read_first: bool) -> f32 {
        OpenProgress { library: String::new(), phase, done, total, read_first }.fraction()
    }

    #[test]
    fn the_open_bar_moves_forward_through_both_phases_and_stays_in_range() {
        // read into memory first: bytes, then photos, and the bar never goes back
        let steps = [
            at(OpenPhase::Reading, 0, 100, true),
            at(OpenPhase::Reading, 50, 100, true),
            at(OpenPhase::Reading, 100, 100, true),
            at(OpenPhase::Photos, 0, 10, true),
            at(OpenPhase::Photos, 10, 10, true),
        ];
        assert!(steps.windows(2).all(|w| w[0] <= w[1]), "{steps:?}");
        assert_eq!(steps[4], 1.0);
        // read a piece at a time: nothing measured until the photos, which are the whole bar, nor after them
        assert!(!OpenProgress { library: String::new(), phase: OpenPhase::Reading, done: 0, total: 0, read_first: false }.measured());
        assert!(!OpenProgress { library: String::new(), phase: OpenPhase::Rest, done: 0, total: 0, read_first: true }.measured());
        assert!(OpenProgress { library: String::new(), phase: OpenPhase::Photos, done: 0, total: 0, read_first: false }.measured());
        assert_eq!(at(OpenPhase::Photos, 5, 10, false), 0.5);
        // hostile counts: nothing past the ends, no NaN
        for (d, t) in [(0, 0), (u64::MAX, 1), (1, u64::MAX), (u64::MAX, u64::MAX)] {
            for p in [OpenPhase::Reading, OpenPhase::Photos, OpenPhase::Rest] {
                for r in [true, false] {
                    let f = at(p, d, t, r);
                    assert!((0.0..=1.0).contains(&f), "{p:?} {d}/{t}: {f}");
                }
            }
        }
    }

    #[test]
    fn a_load_report_is_its_own_and_goes_with_it() {
        let a = Opening::start("a".into());
        a.set(OpenPhase::Reading, 5, 10);
        a.set(OpenPhase::Photos, 3, 4);
        // (another test's load may have replaced it meanwhile: then it is that one's)
        if let Some(p) = opening().filter(|p| p.library == "a") {
            assert_eq!((p.phase, p.done, p.total, p.read_first), (OpenPhase::Photos, 3, 4, true));
        }
        let b = Opening::start("b".into());
        a.set(OpenPhase::Photos, 4, 4);
        assert!(opening().is_none_or(|p| p.library != "a"), "a load that is no longer shown doesn't write over the one that is");
        drop(a);
        assert!(opening().is_none_or(|p| p.library != "a"));
        drop(b);
        assert!(opening().is_none_or(|p| p.library != "b"), "dropped with its load");
    }
}
