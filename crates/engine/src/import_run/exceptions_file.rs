//! The exceptions file of an import: `Interop/lightroom-import-<id>.exceptions.jsonl`.
//!
//! It is **made from the stored rows** (the exceptions of every chunk of the journal) when an import completes, is cancelled
//! or fails, and by Forget. It is a derived report, never read by anything, and may be made again. One JSON object a line,
//! each with a closed `type`:
//!
//! | `type` | fields |
//! |---|---|
//! | `warning` | `text`: something about the source as a whole, first in the file (only of the run that wrote the file) |
//! | `exception` | `kind`, `sourceId`, `name`, `reason` (the reason is for the reader; it can hold numbers that differ from run to run) |
//! | `counter` | `kind`, `field`, `count`, `examples` |
//! | `overflow` | `chunk`, `count`: counted under keys past the caps of the chunk, which have no counter of their own |
//! | `missing` | `chunk`: the exceptions of this chunk could not be read when the library was opened, so its lines are missing |
//!
//! It is written to a temporary file in the same folder and renamed over the old one ([`lcc_catalog::safe_file`]), a line at a
//! time (the journal's exceptions are never one string), so a file is whole or not there. Names can hold anything: they are
//! written as JSON strings.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};

use lcc_catalog::imports::{ChunkNo, FailKind, ImportId, ImportRecord};
use serde::Serialize;

/// The folder of the exceptions files in a library.
const FOLDER: &str = "Interop";

/// Where the exceptions file of `import` is in the library `dir`.
pub fn exceptions_path(dir: &Path, import: ImportId) -> PathBuf {
    dir.join(FOLDER).join(format!("lightroom-import-{import}.exceptions.jsonl"))
}

/// What a file holds, in lines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Written {
    /// Lines about the source as a whole.
    pub warnings: u64,
    pub exceptions: u64,
    pub counters: u64,
    /// Lines for counts that went into an overflow.
    pub overflows: u64,
    /// Lines that say that a chunk's exceptions could not be read.
    pub missing: u64,
}

impl Written {
    pub fn lines(&self) -> u64 {
        let Written { warnings, exceptions, counters, overflows, missing } = *self;
        [exceptions, counters, overflows, missing].iter().fold(warnings, |all, n| all.saturating_add(*n))
    }
}

/// Why the file was not written: [`FailKind::DiskFull`] for a full drive, [`FailKind::Internal`] for anything else.
#[derive(Debug)]
pub struct FileError {
    pub kind: FailKind,
    pub source: std::io::Error,
}

impl std::fmt::Display for FileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the exceptions file could not be written: {}", self.source)
    }
}

fn file_error(source: std::io::Error) -> FileError {
    let kind = if matches!(source.kind(), std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded) {
        FailKind::DiskFull
    } else {
        FailKind::Internal
    };
    FileError { kind, source }
}

/// A fault point of the write (only with `test-support`).
fn point(name: &'static str) -> std::io::Result<()> {
    #[cfg(any(test, feature = "test-support"))]
    return lcc_catalog::fault::io(name);
    #[cfg(not(any(test, feature = "test-support")))]
    {
        let _ = name;
        Ok(())
    }
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum Line<'a> {
    Warning {
        text: &'a str,
    },
    Exception {
        kind: lcc_catalog::imports::ExceptionKind,
        #[serde(rename = "sourceId")]
        source_id: i64,
        name: &'a str,
        reason: &'a str,
    },
    Counter {
        kind: lcc_catalog::imports::ExceptionKind,
        field: &'a str,
        count: u64,
        examples: &'a [String],
    },
    Overflow {
        chunk: ChunkNo,
        count: u64,
    },
    Missing {
        chunk: ChunkNo,
    },
}

fn put(w: &mut dyn Write, line: &Line<'_>) -> std::io::Result<()> {
    serde_json::to_writer(&mut *w, line).map_err(std::io::Error::from)?;
    w.write_all(b"\n")
}

/// Write the exceptions file of `rec` into the library `dir`. `unread`: the chunks whose exceptions could not be read when
/// the library was opened ([`lcc_catalog::Catalog::import_unread_exceptions`]). `warnings`: about the source as a whole.
pub fn write_exceptions_file(
    dir: &Path,
    import: ImportId,
    rec: &ImportRecord,
    unread: &BTreeSet<ChunkNo>,
    warnings: &[String],
) -> Result<Written, FileError> {
    let folder = dir.join(FOLDER);
    // (a linked folder would send the file somewhere else: refused, as the import index is)
    match std::fs::symlink_metadata(&folder) {
        Ok(m) if m.file_type().is_symlink() => {
            return Err(file_error(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("{} is a link", folder.display()))));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::fs::create_dir_all(&folder).map_err(file_error)?,
        Err(e) => return Err(file_error(e)),
    }
    point("exceptions.before").map_err(file_error)?;
    let mut written = Written::default();
    lcc_catalog::safe_file::write_atomic_with(&exceptions_path(dir, import), &mut |w| {
        written = Written::default();
        point("exceptions.write")?;
        for text in warnings {
            put(w, &Line::Warning { text })?;
            written.warnings = written.warnings.saturating_add(1);
        }
        let chunks: BTreeSet<ChunkNo> = rec.exceptions.keys().chain(unread.iter()).copied().collect();
        for no in chunks {
            if unread.contains(&no) {
                put(w, &Line::Missing { chunk: no })?;
                written.missing = written.missing.saturating_add(1);
            }
            let Some(x) = rec.exceptions.get(&no) else { continue };
            for l in &x.lines {
                put(w, &Line::Exception { kind: l.kind, source_id: l.source_id, name: &l.name, reason: &l.reason })?;
                written.exceptions = written.exceptions.saturating_add(1);
            }
            for c in &x.counters {
                put(w, &Line::Counter { kind: c.kind, field: &c.field, count: c.count, examples: &c.examples })?;
                written.counters = written.counters.saturating_add(1);
            }
            if x.overflow > 0 {
                put(w, &Line::Overflow { chunk: no, count: x.overflow })?;
                written.overflows = written.overflows.saturating_add(1);
            }
        }
        point("exceptions.written")
    })
    .map_err(file_error)?;
    point("exceptions.renamed").map_err(file_error)?;
    Ok(written)
}
