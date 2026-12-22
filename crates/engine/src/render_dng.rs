//! Render to DNG (Lightroom Classic 15.5), split so the desktop app can run the heavy part off the
//! UI thread: [`prepare`] (on the session: checks the params and sets each photo's render up),
//! [`RenderDngJob::run`] (no session: renders, encodes and writes each DNG next to its original),
//! [`finish`] (on the session: adds each DNG to the library stacked on top of its original and
//! selects them). `photo.renderToDng` runs all three in a row; the desktop app hands `run` to a
//! worker with a row in the activity stack.

use std::path::Path;

use lcc_catalog::{PhotoId, Source};
use serde_json::{Value, json};

use crate::export::{Conflict, Destination, ExportFormat, ExportOptions, NewFileWrite, PreparedExport, run_batch};
use crate::{EngineError, Result, Session};

pub const COMMAND: &str = "photo.renderToDng";

/// Most photos one Render to DNG takes (each becomes a full-size float DNG and a library photo).
pub const MAX_PHOTOS: usize = 500;

fn bad(msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: COMMAND.into(), msg: msg.into() }
}

/// How a Render to DNG writes its files: as new files, each synced and read back before it is a library photo
/// ([`crate::export::write_file_new_durable`]): a DNG that is added to the library the moment it is written can't simply
/// be rendered again after a crash or a power cut, and one that appears at its name during the render is never replaced.
/// [`RenderDngJob::run`] takes one, never a missing or a plain writer, and there is one way to make one
/// ([`Self::durable`]): the command and the desktop app's background task both use it.
#[derive(Clone, Copy)]
pub struct DngWriter(NewFileWrite);

impl DngWriter {
    /// The writer of every Render to DNG.
    pub fn durable() -> Self {
        Self(crate::export::write_file_new_durable)
    }

    /// A stand-in writer, for a test that makes a file appear while the render runs.
    #[cfg(test)]
    pub(crate) fn with(write: NewFileWrite) -> Self {
        Self(write)
    }
}

/// The renders of one Render to DNG, set up from the session ([`prepare`]).
pub struct RenderDngJob {
    /// Per photo: its id, the folder its DNG goes to, its prepared render.
    items: Vec<(PhotoId, String, PreparedExport)>,
    opts: ExportOptions,
}

/// What [`RenderDngJob::run`] did with one photo: the DNG's path, or why there is none.
#[derive(Clone, Debug)]
pub struct Rendered {
    pub original: PhotoId,
    pub result: std::result::Result<String, String>,
    /// What the render reported without failing (a plug-in filter skipped, a file name cut).
    pub warnings: Vec<String>,
}

/// Check `p` (`ids?`, `colorSpace?`, `dir?`) and set up each target photo's render.
pub fn prepare(s: &mut Session, p: &Value) -> Result<RenderDngJob> {
    let mut ids = s.targets(p)?;
    ids.dedup();
    if ids.is_empty() {
        return Err(bad("no active photo"));
    }
    if ids.len() > MAX_PHOTOS {
        return Err(bad(format!("{} photos selected: render at most {MAX_PHOTOS} at a time", ids.len())));
    }
    use lcc_pipeline::OutputSpace as S;
    let space = match p.get("colorSpace").and_then(Value::as_str).unwrap_or("proPhoto") {
        "srgb" => S::Srgb,
        "displayP3" => S::DisplayP3,
        "adobeRgb" => S::AdobeRgb,
        "rec2020" => S::Rec2020,
        "prophoto" | "proPhoto" => S::ProPhoto,
        c => return Err(bad(format!("colorSpace {c:?}: use proPhoto, rec2020, adobeRgb, displayP3 or srgb"))),
    };
    let opts = ExportOptions {
        format: ExportFormat::RenderedDng,
        color_space: space,
        naming: "{name}-Rendered".into(),
        conflict: Conflict::Unique,
        hdr: true,
        ..Default::default()
    };
    let mut items = Vec::with_capacity(ids.len());
    for id in ids {
        let ph = s.catalog.photo(id).ok_or_else(|| bad(format!("no photo {}", id.0)))?;
        let dir = match &ph.source {
            Source::File { path } => Path::new(path).parent().map(|d| d.to_string_lossy().to_string()).unwrap_or_default(),
            Source::Demo { .. } => match p.get("dir").and_then(Value::as_str) {
                Some(d) => d.to_string(),
                None => return Err(bad("a generated demo photo has no folder: give `dir`")),
            },
        };
        let item = crate::export::prepare_export(s, id, &opts, 1).map_err(bad)?;
        items.push((id, dir, item));
    }
    Ok(RenderDngJob { items, opts })
}

impl RenderDngJob {
    pub fn len(&self) -> usize {
        self.items.len()
    }
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Render and write each DNG with `writer` ([`DngWriter`]: never over an existing file, also not one that appears
    /// during the render). `progress(done)` is asked before each photo; `false` stops there (cancelled). Returns the
    /// outcomes and whether it was cancelled.
    pub fn run(self, writer: DngWriter, progress: &mut dyn FnMut(usize) -> bool) -> (Vec<Rendered>, bool) {
        // (every name is written as a new file: this one is only the batch's plain writer, which a Unique run never asks)
        let mut replace = |path: &str, _: &[u8]| Err(format!("{path}: a rendered DNG is only written as a new file"));
        let mut out = Vec::with_capacity(self.items.len());
        for (i, (original, dir, item)) in self.items.into_iter().enumerate() {
            if !progress(i) {
                return (out, true);
            }
            let to = Destination { dir, exact: None, write_new: Some(writer.0), ..Default::default() };
            let files = run_batch(vec![item], &self.opts, &to, &mut replace, &|path| Path::new(path).exists(), true, &mut |_, _| true);
            let warnings = files.iter().flatten().filter_map(|f| f.get("warnings").and_then(Value::as_array));
            let warnings = warnings.flatten().filter_map(|w| w.as_str().map(str::to_string)).collect();
            let result = files.and_then(|files| {
                let f = files.first().ok_or("nothing was written")?;
                written_dng(f)
            });
            out.push(Rendered { original, result, warnings });
        }
        (out, false)
    }
}

/// The DNG an export result `f` says was written, or why there is none.
pub(crate) fn written_dng(f: &Value) -> std::result::Result<String, String> {
    match crate::export::FileOutcome::of(f) {
        crate::export::FileOutcome::Failed { error, .. } => Err(error.to_string()),
        crate::export::FileOutcome::Written { path, .. } if path.ends_with(".dng") => Ok(path.to_string()),
        _ => Err("nothing was written".to_string()),
    }
}

/// Add each written DNG to the library stacked (expanded) on top of its original and select them →
/// `{copies: [{path, id, original}], failed: [{id, error}], warnings: [text], cancelled}`. A single photo that failed
/// is an error.
pub fn finish(s: &mut Session, done: Vec<Rendered>, cancelled: bool) -> Result<Value> {
    let single = done.len() == 1 && !cancelled;
    let mut copies = Vec::new();
    let mut failed = Vec::new();
    let mut warnings = Vec::new();
    for r in done {
        warnings.extend(r.warnings);
        let added = r.result.and_then(|path| {
            let imported = s.execute("library.import", &json!({"paths": [path]})).map_err(|e| e.to_string())?;
            let new = imported["imported"].get(0).and_then(Value::as_u64).ok_or("the DNG could not be added")?;
            let _ = s.execute("stack.group", &json!({"ids": [new, r.original.0], "top": new, "collapsed": false}));
            Ok(json!({"path": path, "id": new, "original": r.original.0}))
        });
        match added {
            Ok(c) => copies.push(c),
            Err(e) if single => return Err(bad(e)),
            Err(e) => failed.push(json!({"id": r.original.0, "error": e})),
        }
    }
    let new: Vec<PhotoId> = copies.iter().filter_map(|c| c["id"].as_u64()).map(PhotoId).collect();
    if !new.is_empty() {
        s.selection = crate::Selection { active: new.first().copied(), ids: new };
    }
    Ok(json!({"copies": copies, "failed": failed, "warnings": warnings, "cancelled": cancelled}))
}
