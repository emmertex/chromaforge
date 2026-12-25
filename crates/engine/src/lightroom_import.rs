//! The commands that import a Lightroom (or Capture One) catalog, take an import back, and give up taking one back:
//! `library.importLightroom`, `library.startOverImport` and `library.forgetImport`.
//!
//! Here is what a call says ([`Request`]) and which importer it goes to. A Lightroom catalog goes, in a library that is kept
//! in a folder, through the streamed import ([`run`]), which can be continued and taken back. A Capture One catalog, and any
//! catalog in a session without a library folder, goes through the import in one step ([`crate::lightroom_job`]); it can be
//! neither, so a call that says something about it is refused and not half obeyed.

#[cfg(not(target_arch = "wasm32"))]
pub mod job;
#[cfg(not(target_arch = "wasm32"))]
pub mod report;
#[cfg(not(target_arch = "wasm32"))]
mod run;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests;

use std::path::{Path, PathBuf};

use lcc_catalog::imports::{ImportId, ImportKind, Phase};
use serde_json::Value;

use crate::cmd::bad;
use crate::{Result, Session};

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use run::refuse_while_unfinished;

pub const IMPORT: &str = "library.importLightroom";
pub const START_OVER: &str = "library.startOverImport";
pub const FORGET: &str = "library.forgetImport";

/// Whether running `command` with `params` ends an unfinished import for good: it removes the photos the import added, with
/// whatever was done to them since, or gives up that they can still be taken out. Only a person decides that, so MCP and
/// action playback refuse it.
pub fn decides_an_unfinished_import(command: &str, params: &Value) -> bool {
    match command {
        START_OVER | FORGET => true,
        IMPORT => params.get("onInterrupted").and_then(Value::as_str) == Some("startOver"),
        _ => false,
    }
}

/// What to do when an import of the same catalog is not finished.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OnInterrupted {
    /// Ask ([`crate::import_question::ImportQuestion::Unfinished`]).
    #[default]
    Ask,
    /// Go on with it.
    Continue,
    /// Take it back, then begin a new one.
    StartOver,
}

/// The parameters of [`IMPORT`], read strictly: a value of the wrong kind or an unknown word is an error, never the default,
/// which would run something else than was asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub path: PathBuf,
    /// `None`: not said. A new import then updates nothing it finds edited; one that is continued goes on as it began.
    pub update_existing: Option<bool>,
    pub read_originals_later: bool,
    pub on_interrupted: OnInterrupted,
    /// Leave out every record the library refuses, instead of stopping at it.
    pub skip_rejected: bool,
    /// Leave out this one, if it is refused again.
    pub skip_record: Option<(Phase, i64)>,
    pub confirm_discard: bool,
    pub confirm_source_changed: bool,
    pub confirm_not_live: bool,
    pub confirm_import: bool,
}

/// The parameters that only the streamed import has.
const STREAMED_ONLY: [&str; 7] =
    ["onInterrupted", "onRejected", "skipRecord", "confirmDiscard", "confirmSourceChanged", "confirmNotLive", "confirmImport"];

fn given<'a>(p: &'a Value, key: &str) -> Option<&'a Value> {
    p.get(key).filter(|v| !v.is_null())
}

/// A parameter in `p` that an import in one step does not have.
fn streamed_only(p: &Value) -> Option<&'static str> {
    STREAMED_ONLY.iter().find(|key| given(p, key).is_some()).copied()
}

fn flag(cmd: &str, p: &Value, key: &str) -> Result<Option<bool>> {
    given(p, key).map(|v| v.as_bool().ok_or_else(|| bad(cmd, format!("`{key}` must be true or false, got {v}")))).transpose()
}

/// The one of `words` that `key` says.
fn word<T: Copy>(cmd: &str, p: &Value, key: &str, words: &[(&str, T)]) -> Result<Option<T>> {
    let Some(v) = given(p, key) else { return Ok(None) };
    let found = v.as_str().and_then(|s| words.iter().find(|(w, _)| *w == s)).map(|(_, t)| *t);
    found.map(Some).ok_or_else(|| {
        let all: Vec<String> = words.iter().map(|(w, _)| format!("\"{w}\"")).collect();
        bad(cmd, format!("`{key}` must be one of {}, got {v}", all.join(", ")))
    })
}

fn skip_record(p: &Value) -> Result<Option<(Phase, i64)>> {
    let Some(v) = given(p, "skipRecord") else { return Ok(None) };
    let phase = v.get("phase").and_then(|phase| serde_json::from_value::<Phase>(phase.clone()).ok()).filter(|p| p.kind() == ImportKind::Import);
    let source_id = v.get("sourceId").and_then(Value::as_i64);
    match (phase, source_id) {
        (Some(phase), Some(id)) => Ok(Some((phase, id))),
        _ => Err(bad(
            IMPORT,
            format!(
                "`skipRecord` must be the record the import stopped at: {{phase: masters | copies | albums | stacks, sourceId: whole number}}, got {v}"
            ),
        )),
    }
}

impl Request {
    pub fn parse(p: &Value) -> Result<Request> {
        let path = given(p, "path").and_then(Value::as_str).filter(|path| !path.is_empty()).ok_or_else(|| bad(IMPORT, "missing path"))?;
        let yes = |key| flag(IMPORT, p, key).map(|v| v.unwrap_or(false));
        let interrupted = [("ask", OnInterrupted::Ask), ("continue", OnInterrupted::Continue), ("startOver", OnInterrupted::StartOver)];
        Ok(Request {
            path: PathBuf::from(path),
            update_existing: flag(IMPORT, p, "updateExisting")?,
            read_originals_later: yes("readOriginalsLater")?,
            on_interrupted: word(IMPORT, p, "onInterrupted", &interrupted)?.unwrap_or_default(),
            skip_rejected: word(IMPORT, p, "onRejected", &[("stop", false), ("skip", true)])?.unwrap_or(false),
            skip_record: skip_record(p)?,
            confirm_discard: yes("confirmDiscard")?,
            confirm_source_changed: yes("confirmSourceChanged")?,
            confirm_not_live: yes("confirmNotLive")?,
            confirm_import: yes("confirmImport")?,
        })
    }
}

/// Why the catalog at `path` goes through the import in one step in this session. `None`: it is streamed.
fn in_one_step(s: &Session, path: &Path) -> Option<&'static str> {
    if crate::capture_one_catalog::is_capture_one(path) {
        return Some("a Capture One catalog is imported in one step");
    }
    #[cfg(not(target_arch = "wasm32"))]
    if s.catalog_dir().is_some() {
        return None;
    }
    let _ = s;
    Some("a session without a catalog folder imports in one step")
}

/// Which importer a call goes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// [`crate::lightroom_job`].
    OneStep,
    /// [`job`].
    Streamed,
}

/// What the call says, and the importer it goes to. A call for the import in one step that says something only the streamed
/// one can do is refused.
pub fn route(s: &Session, p: &Value) -> Result<(Request, Route)> {
    let request = Request::parse(p)?;
    let Some(why) = in_one_step(s, &request.path) else { return Ok((request, Route::Streamed)) };
    match streamed_only(p) {
        Some(key) => Err(bad(IMPORT, format!("`{key}` can't be given here: {why}, which can't be continued or taken back"))),
        None => Ok((request, Route::OneStep)),
    }
}

/// The imports of the library that are not over, oldest first.
#[cfg(not(target_arch = "wasm32"))]
pub fn unfinished(s: &Session) -> Vec<crate::import_question::UnfinishedImport> {
    s.unfinished_imports().iter().map(crate::import_question::UnfinishedImport::from).collect()
}

/// [`IMPORT`].
pub(crate) fn import(s: &mut Session, p: &Value) -> Result<Value> {
    let (request, route) = route(s, p)?;
    if route == Route::OneStep {
        let update = request.update_existing.unwrap_or(false);
        return crate::lightroom_catalog::import_with(s, &request.path, update, request.read_originals_later);
    }
    #[cfg(not(target_arch = "wasm32"))]
    return run::import(s, request);
    #[cfg(target_arch = "wasm32")]
    Err(crate::EngineError::Other("a catalog can't be imported in the browser".into()))
}

/// For tests of the crates above: a library whose import of a catalog is not finished.
#[cfg(all(any(test, feature = "test-support"), not(target_arch = "wasm32")))]
pub mod test_support {
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    use lcc_catalog::imports::ImportId;

    use super::job::Preparation;
    use crate::Session;
    use crate::import_run::{BeginSource, RunOptions, Step};
    use crate::import_turn::TurnHost;

    /// From here on, the library refuses the record of this image (on this thread; there must be a photo already).
    pub fn refuse_image(id: Option<i64>) {
        crate::lightroom_stream::refused::IMAGE.set(id);
    }

    /// Begin the import of the Lightroom catalog at `path` and leave it once the library has a record of it, as a crash would.
    pub fn leave_unfinished(s: &mut Session, path: &Path, update_existing: bool) -> Result<ImportId, String> {
        let prepared = Preparation::of(s, path).run(&AtomicBool::new(false), &AtomicUsize::new(0), &AtomicUsize::new(0));
        let mut prepared = prepared.map_err(|e| e.to_string())?;
        let begin = BeginSource { source: path.to_string_lossy().into(), stamp: prepared.stamp, update_existing, started: prepared.started };
        let mut run = s.begin_import(begin, RunOptions::default()).map_err(|why| format!("{why:?}"))?;
        while s.catalog.import(run.import()).is_none() {
            match run.step(s, TurnHost::Frame, &mut prepared.stream) {
                Step::Progress(_) | Step::NeedsUnits => {}
                step => return Err(format!("{step:?}")),
            }
        }
        Ok(run.import())
    }
}

/// The import a call names.
fn import_id(cmd: &str, p: &Value) -> Result<ImportId> {
    let v = given(p, "import").ok_or_else(|| bad(cmd, "missing `import`: the id of an import that is not finished"))?;
    v.as_str().and_then(ImportId::from_hex).ok_or_else(|| bad(cmd, format!("`import` must be the id of an import (32 hex digits), got {v}")))
}

/// The parameters of [`START_OVER`], read as strictly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartOverRequest {
    pub import: ImportId,
    pub confirm_discard: bool,
    pub confirm_not_live: bool,
}

impl StartOverRequest {
    pub fn parse(p: &Value) -> Result<StartOverRequest> {
        let yes = |key| flag(START_OVER, p, key).map(|v| v.unwrap_or(false));
        Ok(StartOverRequest { import: import_id(START_OVER, p)?, confirm_discard: yes("confirmDiscard")?, confirm_not_live: yes("confirmNotLive")? })
    }
}

/// [`START_OVER`].
pub(crate) fn start_over(s: &mut Session, p: &Value) -> Result<Value> {
    let StartOverRequest { import, confirm_discard: discard, confirm_not_live: not_live } = StartOverRequest::parse(p)?;
    #[cfg(not(target_arch = "wasm32"))]
    return run::start_over(s, import, discard, not_live);
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (s, import, discard, not_live);
        Err(crate::EngineError::Other("imports can't be taken back in the browser".into()))
    }
}

/// [`FORGET`].
pub(crate) fn forget(s: &mut Session, p: &Value) -> Result<Value> {
    let import = import_id(FORGET, p)?;
    let not_live = flag(FORGET, p, "confirmNotLive")?.unwrap_or(false);
    #[cfg(not(target_arch = "wasm32"))]
    return run::forget(s, import, not_live);
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (s, import, not_live);
        Err(crate::EngineError::Other("imports can't be forgotten in the browser".into()))
    }
}
