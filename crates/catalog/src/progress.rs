//! Process-wide progress for v3→v4 migration and v4 format bumps (`crate::library`).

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
