//! The host side of `host.call`: every request a plug-in makes, checked against its effective
//! capabilities before anything happens.
//!
//! | method                | capability                  | effect                                  |
//! |-----------------------|-----------------------------|-----------------------------------------|
//! | `catalog.query`, `photo.inspect`, `catalog.stats`, `keyword.list` | `catalog` | [`HostApi::catalog`] |
//! | `metadata.setStandard`| `metadataWrite`             | [`HostApi::set_metadata`]               |
//! | `library.add`         | `libraryAdd`                | [`HostApi::library_add`]                |
//! | `library.remove`      | `libraryRemove`             | [`HostApi::library_remove`]             |
//! | `library.import`      | `libraryImport`; each path readable (writable to move) | [`HostApi::library_import`] |
//! | `photo.pixels`        | `pixels`                    | [`HostApi::photo_pixels`]               |
//! | `develop.setCrop`     | `crop`                      | [`HostApi::set_crop`]                   |
//! | `photo.virtualCopy`   | `virtualCopy`               | [`HostApi::virtual_copy`]               |
//! | `ns.get`, `ns.set`, `ns.photos` | always (own namespace) | [`NamespaceStore`]               |
//! | `settings.get`, `settings.set` | always (own settings) | [`SettingsStore`], checked against the manifest's `settings` |
//! | `fs.readText`, `fs.list`, `fs.exists` | a readable root | std::fs                           |
//! | `fs.writeText`        | a writable root (or a file lent for this call) | std::fs              |
//! | `fs.readBytes`, `fs.writeBytes` | as the text calls; contents as base64 | std::fs              |
//! | `fs.remove`           | a file below a writable root (never a lent file) | std::fs            |
//! | `fs.stat`, `fs.read`, `fs.freeSpace` | as `fs.readText` | std::fs, `lcc_sysmem::free_disk_space` |
//! | `fs.mkdir`, `fs.rename` | a writable root (never a lent file) | std::fs                         |
//! | `fs.writeBegin`, `fs.writeChunk`, `fs.writeEnd` | as `fs.writeText` | [`crate::safe_io::ChunkedWrite`] |
//! | `fs.copy`             | `from` as `fs.readText`, `to` as `fs.writeText` | [`HostApi::copy_file`] |
//! | `secrets.get`, `secrets.set`, `secrets.delete` | `secrets` | [`HostApi::secret`], the plug-in's own secrets only |
//! | `http.request`        | the URL's host in `network`; `bodyFile`, `multipart` files readable, `saveTo` writable; a certificate no authority vouches for trusted by the user | `lcc-net` (native only) |
//! | `program.list`        | none (declared programs only) | [`HostApi::find_program`]             |
//! | `program.start`       | the program in `programs`   | [`HostApi::start_program`] (native only; not in a job) |
//! | `program.run`         | the program in `programs` (in a job: one with `hooks: true`) | [`HostApi::run_program`] (native only) |
//! | `convert.toDng`       | `path` as `fs.readText`, `out` as `fs.writeText` | [`HostApi::write_dng`] (native only) |
//! | `job.spawn`           | `hooks.job` in the manifest | [`HostApi::spawn_job`]                  |
//! | `sftp.hostKey`, `sftp.stat`, `sftp.list`, `sftp.mkdir`, `sftp.rename`, `sftp.remove`, `sftp.upload`, `sftp.download` | the server's host in `sftp`; its host key trusted; `upload`'s file readable, `download`'s writable | [`HostApi::sftp_open`], [`crate::sftp`] |
//! | `print.printers`, `print.info`, `print.send`, `print.status` | `print`; the printer on the local network or a `network` host; `send`'s file readable; an untrusted `ipps://` certificate trusted by the app or the user | [`HostApi::print_send`], [`crate::print`] |
//! | `watch.start`         | `hooks.watch`; a command's call; `path` a folder below a readable root | [`crate::background`], kept with the plug-in |
//! | `timer.start`         | `hooks.timer`; a command's call | [`crate::background`], kept with the plug-in |
//! | `watch.stop`, `watch.list`, `timer.stop` | none (its own background work) | [`crate::background`] |
//! | `job.progress`, `job.detail`, `job.itemDone`, `job.itemFailed`, `job.cancelled`, `job.stopReason` | a job only | [`JobReporter`] |
//!
//! In a job, `library.remove`, `library.import`, `develop.setCrop` and `photo.virtualCopy` are refused (its host holds
//! `metadata.setStandard` and `library.add` until the job ends), and once the job is cancelled every call but
//! `job.cancelled` and `job.stopReason` fails with "cancelled" ("shutting down" when the app is quitting). `job.spawn` works in any call but a prepare step, a job's included.

use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use serde_json::{Value, json};

use crate::manifest::Field;
use crate::permissions::{Group, MAX_CALL_PATH_BYTES, Permissions, Request};
use crate::settings::SettingsStore;
use crate::store::NamespaceStore;

/// The host calls a job is refused: the catalog writes its host does not hold, and `program.start`.
pub const REFUSED_IN_A_JOB: [&str; 5] = ["library.remove", "library.import", "develop.setCrop", "photo.virtualCopy", "program.start"];

/// What a job is told when `method` is refused in it: the one wording, for the plug-in's call and
/// for the hosts behind it.
pub fn refused_in_a_job(method: &str) -> String {
    if method == "program.start" {
        "program.start is not available in a job; start the program from a command that isn't a job".into()
    } else {
        format!("{method}: writes to the catalog aren't available in a job yet")
    }
}

/// Largest file `fs.readText` returns / `fs.writeText` writes, and largest HTTP body.
pub const MAX_IO_BYTES: usize = 8 << 20;
/// Most entries `fs.list` returns.
pub const MAX_LIST: usize = 10_000;
/// Most lines one call adds to the plug-in's log about what the host did for it.
pub const MAX_NOTES: usize = 20;
/// Long edge `photo.pixels` gives when the plug-in names none.
pub const PIXELS_DEFAULT_EDGE: u32 = 1024;
/// Smallest and largest long edge `photo.pixels` gives: at the largest, a square photo's 8-bit RGB
/// as base64 stays well inside the 16 MiB message cap.
pub const PIXELS_MIN_EDGE: u32 = 64;
pub const PIXELS_MAX_EDGE: u32 = 1536;
/// Most paths one `library.import` call takes.
pub const MAX_IMPORT_PATHS: usize = 1000;
/// Longest name `photo.virtualCopy` takes for a copy, in characters.
pub const MAX_COPY_NAME: usize = 256;
/// Most chunked writes (`fs.writeBegin`) one call may have open at once.
pub const MAX_OPEN_WRITES: usize = 16;
/// How often `fs.copy` reports its bytes to the job's row and looks at its cancel.
pub const COPY_TICK: std::time::Duration = std::time::Duration::from_millis(100);
/// Longest secret value `secrets.set` keeps, in bytes.
pub const MAX_SECRET_BYTES: usize = 16 * 1024;
/// Most secret values a plug-in's log hides ([`crate::redact`]); the oldest goes first.
pub const MAX_SEEN_SECRETS: usize = 64;
/// Shortest secret value its log hides: a shorter one would hide ordinary words.
pub const MIN_REDACTED_BYTES: usize = 4;
/// Most work items one plug-in may have queued with `job.spawn` at once (the one running
/// included).
pub const MAX_SPAWNED: usize = 256;
/// Longest label `job.spawn` takes, in characters.
pub const MAX_JOB_LABEL: usize = 128;
/// How often `program.run` looks at its program and at the call's cancel and budget.
pub const RUN_TICK: std::time::Duration = std::time::Duration::from_millis(50);
/// Longest `timeout` `http.request` takes: how long the server may go without answering, in
/// seconds.
pub const MAX_HTTP_TIMEOUT_SECS: f64 = 3600.0;
/// Most parts one `http.request` `multipart` form has.
pub const MAX_FORM_PARTS: usize = 64;
/// Longest name, file name or content type of a `multipart` part, in characters.
pub const MAX_FORM_NAME: usize = 256;
/// Most response headers `http.request` gives back.
pub const MAX_RESPONSE_HEADERS: usize = 128;

/// What `job.spawn` asks the host to queue ([`HostApi::spawn_job`]), checked: the plug-in has a
/// job handler (`hooks.job`), `label` is 1-[`MAX_JOB_LABEL`] characters, and the request the
/// handler gets fits a message.
#[derive(Clone, Debug, PartialEq)]
pub struct SpawnRequest {
    /// The plug-in.
    pub plugin: String,
    /// Its display name (the manifest's `name`), for the activity row.
    pub plugin_name: String,
    /// What the row calls the work.
    pub label: String,
    /// What the job handler is called with: `{"hook": "job", "label", "state"}`.
    pub request: Value,
}

/// What `convert.toDng` asks the host to write ([`HostApi::write_dng`]): `from` is a regular file the
/// plug-in may read, `out` a new `.dng` file where it may write (nothing is there yet, its folder
/// is), both resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DngRequest {
    pub from: PathBuf,
    pub out: PathBuf,
}

/// What a `secrets.*` call asks of the app's secret store ([`HostApi::secret`]).
#[derive(Clone, PartialEq, Eq)]
pub enum SecretOp {
    Get,
    Set(String),
    Delete,
}

/// A `secrets.*` call: plug-in `plugin`'s secret `name` (checked: 1-64 characters of
/// `A-Z a-z 0-9 . _ -`), kept under the store key `("plugin:<plugin>", name)`
/// ([`SecretRequest::service`]).
#[derive(Clone, PartialEq, Eq)]
pub struct SecretRequest {
    pub plugin: String,
    pub name: String,
    pub op: SecretOp,
}

impl SecretRequest {
    /// The service the store keeps the plug-in's secrets under: `plugin:<id>`.
    pub fn service(&self) -> String {
        secret_service(&self.plugin)
    }
}

/// The service plug-in `id`'s secrets are kept under in the app's secret store: `plugin:<id>`.
pub fn secret_service(id: &str) -> String {
    format!("plugin:{id}")
}

// never shows the value
impl std::fmt::Debug for SecretRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let op = match self.op {
            SecretOp::Get => "get",
            SecretOp::Set(_) => "set",
            SecretOp::Delete => "delete",
        };
        write!(f, "SecretRequest({op} {}/{})", self.plugin, self.name)
    }
}

/// Notes `value` in a plug-in's secrets seen ([`MAX_SEEN_SECRETS`], from [`MIN_REDACTED_BYTES`]).
pub(crate) fn remember_secret(seen: &Mutex<Vec<String>>, value: &str) {
    if value.len() < MIN_REDACTED_BYTES {
        return;
    }
    let mut seen = seen.lock().unwrap_or_else(PoisonError::into_inner);
    if seen.iter().any(|s| s == value) {
        return;
    }
    if seen.len() >= MAX_SEEN_SECRETS {
        seen.remove(0);
    }
    seen.push(value.to_string());
}

/// What `fs.copy` asks the host to copy ([`HostApi::copy_file`]); both paths are checked against the
/// plug-in's roots already, `from` is a regular file and `to` is free (or `overwrite`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopyRequest {
    pub from: PathBuf,
    pub to: PathBuf,
    /// The source's expected content hash (32 hex digits, a photo's `contentHash`): the copy is
    /// checked against it instead of against the source byte for byte.
    pub expect_hash: Option<String>,
    /// Replace a file already at `to` (the copy is made beside it, then renamed over it).
    pub overwrite: bool,
}

/// Catalog access the application provides. The default methods refuse, so a host without a
/// catalog (tests, the CLI before a library is open) only implements what it has.
pub trait HostApi {
    /// A read-only catalog request: `method` is one of `catalog.query`, `photo.inspect`,
    /// `catalog.stats`, `keyword.list`, with that engine command's parameters.
    fn catalog(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        let _ = params;
        Err(format!("{method}: no catalog is available"))
    }
    /// Writes standard metadata: `{ids: [photo ids], title?, caption?, keywords?: [..], …}`.
    fn set_metadata(&mut self, params: &Value) -> Result<Value, String> {
        let _ = params;
        Err("metadata.setStandard: not available".into())
    }
    /// Adds a file a tool made to the library: `{path, from: photo id, stack?: bool, album?: id}`
    /// → `{photo, added, reloaded}`. The host checks everything (the file is in the folder of
    /// `from`'s original or below it, the album holds `from`) before it changes anything.
    fn library_add(&mut self, params: &Value) -> Result<Value, String> {
        let _ = params;
        Err("library.add: not available".into())
    }
    /// Removes photos from the library: `{ids: [photo ids]}` → `{removed, skipped}`. Soft-delete
    /// into Recently Deleted, one undo step; the files on disk are never touched. Ids already
    /// deleted are skipped; ids the library doesn't know are an error.
    fn library_remove(&mut self, params: &Value) -> Result<Value, String> {
        let _ = params;
        Err("library.remove: not available".into())
    }
    /// Imports files or folders into the library: `{paths: [resolved absolute paths the plug-in
    /// may read (to move: write)], mode: "add" | "copy" | "move", album?: album id}` (checked) →
    /// `{imported: [photo ids], restored: [photo ids], duplicates, failed: [{path, error}],
    /// skipped}`. As the user's own import, one undo step, without any plug-in's import hooks;
    /// the user's selection is left as it was.
    fn library_import(&mut self, params: &Value) -> Result<Value, String> {
        let _ = params;
        Err("library.import: not available".into())
    }
    /// A downsized copy of photo `photo`'s pixels: the whole frame as the crop tool shows it
    /// (orientation, lens and perspective applied, no crop, no straighten), long edge at most
    /// `long_edge` (already clamped to [`PIXELS_MIN_EDGE`]..=[`PIXELS_MAX_EDGE`]), 8-bit sRGB.
    /// → `{width, height, channels: 3, encoding: "srgb8", data: base64 of interleaved RGB rows}`.
    /// Its coordinates are the ones [`HostApi::set_crop`] takes, normalized.
    fn photo_pixels(&mut self, photo: &str, long_edge: u32) -> Result<Value, String> {
        let _ = (photo, long_edge);
        Err("photo.pixels: not available".into())
    }
    /// Sets photo `photo`'s crop: `rect` `[x0, y0, x1, y1]` normalized in the frame
    /// [`HostApi::photo_pixels`] gives turned by `angle` (degrees, none: 0) about its centre. One History
    /// step; the user adjusts it afterwards in the crop tool like any crop. → the crop as set,
    /// `{rect: [x0, y0, x1, y1], angle}` (the host may fit it inside the photo).
    fn set_crop(&mut self, photo: &str, rect: [f64; 4], angle: Option<f64>) -> Result<Value, String> {
        let _ = (photo, rect, angle);
        Err("develop.setCrop: not available".into())
    }
    /// Makes a virtual copy of photo `photo`: a new catalog entry sharing its file, with a copy of
    /// its settings and metadata, stacked right after it and in the albums that hold it, named
    /// `name` or "Copy N". One History step; the selection stays as it was. → `{photo}`, the
    /// copy's id as a decimal string.
    fn virtual_copy(&mut self, photo: &str, name: Option<&str>) -> Result<Value, String> {
        let _ = (photo, name);
        Err("photo.virtualCopy: not available".into())
    }

    /// Where `program` is installed on this system (none: not installed). Read-only; never
    /// starts anything.
    fn find_program(&mut self, program: &crate::ProgramDecl) -> Vec<crate::Found> {
        let _ = program;
        Vec::new()
    }

    /// Starts a run ([`crate::StartRequest`]: the program's arguments and folder are ready) and
    /// watches it: when it exits, or the user stops waiting, the host calls the plug-in's
    /// `program.end` ([`crate::Manager::program_end_call`]), drops the reservation, and deletes
    /// the folder once the program has exited (by dropping the request). An error means nothing
    /// started, and the dropped request has deleted the folder.
    fn start_program(&mut self, _run: crate::StartRequest) -> Result<(), String> {
        Err("starting programs is not available here".into())
    }

    /// Copies a file for `fs.copy`: into a new file, synced and verified (against
    /// [`CopyRequest::expect_hash`] when given, else the source), never leaving a partial copy at
    /// `to`. No size cap. `tick(bytes copied so far)` is called every [`COPY_TICK`] or so, on this
    /// thread; when it returns `false` the copy stops ("cancelled"). → the bytes copied.
    ///
    /// The paths were checked, but a link may be swapped in after that: the host opens `from` with
    /// [`crate::open_checked`] and copies from that open file, and checks that the file it creates
    /// (the copy, or the temp file renamed over `to`) is in `to`'s very folder before anything is
    /// written or renamed, so nothing outside the plug-in's roots is read, created or replaced.
    fn copy_file(&mut self, req: &CopyRequest, tick: &mut dyn FnMut(u64) -> bool) -> Result<u64, String> {
        let _ = (req, tick);
        Err("fs.copy: not available here".into())
    }

    /// The plug-in's secret store, for `secrets.*` ([`SecretRequest`], already checked): `Get` →
    /// the value, or null when none is kept; `Set` → null; `Delete` → whether one was there. A
    /// store that is locked or missing is an error saying what to do (unlock it, or set up the
    /// encrypted credentials file in Settings).
    fn secret(&mut self, req: &SecretRequest) -> Result<Value, String> {
        let _ = req;
        Err("secrets: no secret store is available here".into())
    }

    /// Queues work for the plug-in's job handler ([`SpawnRequest`], checked): it runs after the
    /// plug-in's earlier queued work, on a worker, as a job with an activity row and cancel. →
    /// `{job: the row's id, queued: how many items were ahead of it}`. At most [`MAX_SPAWNED`]
    /// items per plug-in; past that, an error.
    fn spawn_job(&mut self, req: SpawnRequest) -> Result<Value, String> {
        let _ = req;
        Err("job.spawn: not available here".into())
    }

    /// Runs a program to its end for `program.run` ([`crate::StartRequest`]: the program's
    /// arguments and folder are ready) and gives the folder back with its exit code
    /// ([`crate::programs::Ran`]). `stop()` is asked every [`RUN_TICK`] or so, on this thread; when
    /// it returns `true` the host stops waiting (an error; the program goes on, and its folder
    /// stays until it exits). Where the call runs decides which programs may run: from a command
    /// any granted one, from a hook or a job only one whose entry says `hooks: true`
    /// (`run.program.hooks`). An error means the program didn't run to its end here.
    fn run_program(&mut self, run: crate::StartRequest, stop: &mut dyn FnMut() -> bool) -> Result<crate::programs::Ran, String> {
        let _ = (run, stop);
        Err("program.run is not available here".into())
    }

    /// Writes raw file `req.from` as a lossless DNG at `req.out` for `convert.toDng` (checked: the
    /// DNG decodes to the same raw data; written beside `out` and renamed into place, never over
    /// a file). → its size in bytes.
    fn write_dng(&mut self, req: &DngRequest) -> Result<u64, String> {
        let _ = req;
        Err("convert.toDng: not available here".into())
    }

    /// Called while the host waits for the plug-in to be free (a hook waiting for a spawned job's
    /// slice to end): a host on the session's thread answers the requests that calls on workers
    /// relayed to it meanwhile.
    fn waiting(&mut self) {}

    /// The SHA-256 fingerprint (`SHA256:...`) of the SSH host key of `host`:`port`, for
    /// `sftp.hostKey`: connects without logging in, sends no credentials. `host` is one the
    /// plug-in may reach.
    fn sftp_host_key(&mut self, host: &str, port: u16) -> Result<String, String> {
        let _ = (host, port);
        Err("SFTP is not available here".into())
    }

    /// Logs in to `target` over SFTP ([`crate::sftp::SftpTarget`], checked) when its host key is one
    /// of `target.pins`; otherwise sends nothing and names the key
    /// ([`crate::sftp::SftpOpenError::HostKey`]). The connection is held for the rest of the
    /// plug-in call, on the caller's thread. A build without SFTP answers
    /// [`crate::sftp::SftpOpenError::Failed`].
    fn sftp_open(&mut self, target: &crate::sftp::SftpTarget) -> Result<Box<dyn crate::sftp::SftpConn>, crate::sftp::SftpOpenError> {
        let _ = target;
        Err(crate::sftp::SftpOpenError::Failed("SFTP is not available here".into()))
    }

    /// The upload server the user saved as `name` (`web.saveServer`; names compare ignoring case):
    /// where it is, its folder, its pinned host key and, with `login`, its login, read from the
    /// app's secret store or key file (without, nothing is read from there). Never shown to the
    /// plug-in.
    fn sftp_server(&mut self, name: &str, login: bool) -> Result<crate::sftp::SavedServer, String> {
        let _ = (name, login);
        Err("saved upload servers are not available here".into())
    }

    /// The printers the CUPS server `server` (`host[:port]`, checked: one the plug-in may reach)
    /// shares, for `print.printers`: `[{name, uri, info}]`.
    fn print_printers(&mut self, server: &str) -> Result<Value, String> {
        let _ = server;
        Err("printing is not available here".into())
    }

    /// What the printer says about itself (Get-Printer-Attributes), for `print.info`: `{name,
    /// state, stateCode, formats, media: [{name, width, height, margins}], mediaDefault, options}`.
    fn print_info(&mut self, printer: &crate::print::PrintTarget) -> Result<Value, crate::print::PrintFailure> {
        let _ = printer;
        Err(crate::print::PrintFailure::Failed("printing is not available here".into()))
    }

    /// Sends `job` (checked: a PDF or JPEG the plug-in may read) to `printer` as it is, for
    /// `print.send`: `{job: the printer's job number, warnings}`.
    fn print_send(&mut self, printer: &crate::print::PrintTarget, job: &crate::print::PrintJob) -> Result<Value, crate::print::PrintFailure> {
        let _ = (printer, job);
        Err(crate::print::PrintFailure::Failed("printing is not available here".into()))
    }

    /// The state of job `job` on `printer` (Get-Job-Attributes), for `print.status`: `{job, state,
    /// stateCode, final, reasons, message}`.
    fn print_status(&mut self, printer: &crate::print::PrintTarget, job: i32) -> Result<Value, crate::print::PrintFailure> {
        let _ = (printer, job);
        Err(crate::print::PrintFailure::Failed("printing is not available here".into()))
    }
}

/// A host with no catalog.
pub struct NoHost;
impl HostApi for NoHost {}

/// How a job words its progress: "3 of 25", "12 of 340 MB", "40 %".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JobUnit {
    #[default]
    Count,
    Bytes,
    Percent,
}

/// Where a job's `job.*` host calls go: the app's activity row for it. Calls on the job's
/// thread; the row may be read and cancelled from others.
pub trait JobReporter {
    /// `done` of `total` (0: not known, the bar sweeps).
    fn progress(&self, done: u64, total: u64, unit: JobUnit);
    /// What the job is working on (a name, not a sentence).
    fn detail(&self, text: &str);
    /// One item (photo) finished: the row counts as a batch from now on.
    fn item_done(&self);
    /// One item failed, `why` naming it and the reason.
    fn item_failed(&self, why: &str);
    /// Whether the user (or an agent) asked the job to stop, or the app is quitting.
    fn cancelled(&self) -> bool;
    /// The job was stopped because the app is quitting ([`JobReporter::cancelled`] is true too).
    fn shutting_down(&self) -> bool {
        false
    }
    /// The job was stopped because another catalog is being opened and its own is closing
    /// ([`JobReporter::cancelled`] is true too).
    fn switching_catalogs(&self) -> bool {
        false
    }
}

/// The error of a host call made after `job` was stopped.
pub(crate) fn stopped(job: &dyn JobReporter) -> String {
    if job.shutting_down() {
        "shutting down".into()
    } else if job.switching_catalogs() {
        "switching catalogs".into()
    } else {
        "cancelled".into()
    }
}

/// A job nobody watches (a job run as a plain call: tests, [`crate::Manager::run_command`]): it
/// reports nowhere and is never cancelled.
pub struct Unwatched;
impl JobReporter for Unwatched {
    fn progress(&self, _: u64, _: u64, _: JobUnit) {}
    fn detail(&self, _: &str) {}
    fn item_done(&self) {}
    fn item_failed(&self, _: &str) {}
    fn cancelled(&self) -> bool {
        false
    }
}

/// Everything one plug-in call may reach.
pub(crate) struct CallContext<'a> {
    /// The plug-in's id.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub plugin: &'a str,
    /// Its display name (the manifest's `name`).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub plugin_name: &'a str,
    /// What its manifest asks for (`program.list` answers for declared programs).
    pub requested: &'a Permissions,
    /// What it may do (granted ∩ requested).
    pub perms: &'a Permissions,
    /// Files lent for this call only (read and write), e.g. the exported file a hook post-processes.
    pub lent: &'a [PathBuf],
    /// Files lent for this call only, for reading (the file a `beforeImport` hook is asked about).
    pub lent_read: &'a [PathBuf],
    /// Folders lent for this call only, for reading (a program run's folder in `program.end`).
    pub lent_dirs: &'a [PathBuf],
    /// Folders lent for this call only, for reading and writing below them (a `beforeImport`
    /// hook's `tmpDir`).
    pub lent_dirs_rw: &'a [PathBuf],
    /// Where `program.start` makes run folders (`None`: [`crate::programs::runs_root`]).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub runs_root: Option<&'a std::path::Path>,
    pub host: &'a mut dyn HostApi,
    pub store: &'a mut NamespaceStore,
    /// Lines for the plug-in's log about what the host did for it (a program that didn't start).
    pub notes: Vec<String>,
    /// The plug-in's settings (shared: the Plug-in Manager may read them while a call runs).
    pub settings: &'a Mutex<SettingsStore>,
    /// The settings the manifest declares.
    pub fields: &'a [Field],
    /// A prepare step (`command.prepare`, `settings.prepare`): it may read, never write.
    pub read_only: bool,
    /// The job this call is part of (`None`: not a job; the `job.*` calls are refused).
    pub job: Option<&'a dyn JobReporter>,
    /// Stops a non-job call ([`crate::PendingCall::run_stoppable`]: a background hook at app quit): once cancelled,
    /// host calls fail as a stopped job's do and long waits end. `job.*` calls stay refused.
    pub stop: Option<&'a dyn JobReporter>,
    /// What the user may be asked to allow: the manifest's request, less what no one may grant.
    pub askable: &'a Permissions,
    /// What the user said no to: refused quietly.
    pub denied: &'a [Request],
    /// The user can be asked: a request never asked about goes in `needs`.
    pub asking: bool,
    /// What calls were refused for that the user was never asked about.
    pub needs: &'a mut Vec<Request>,
    /// Chunked writes open in this call, by handle (`fs.writeBegin`); dropping the context drops
    /// them, removing their temp files.
    pub writes: Vec<(u64, crate::safe_io::ChunkedWrite)>,
    /// The handle the next `fs.writeBegin` gets.
    pub next_write: u64,
    /// Time spent in host work that doesn't count against the call's wall-clock budget (`fs.copy`
    /// in a job) since the runtime last took it.
    pub paused: std::time::Duration,
    /// When the call's wall-clock budget runs out (set by the runtime before each host call;
    /// `None`: no limit known). A long host call outside a job stops there.
    pub deadline: Option<std::time::Instant>,
    /// Secret values the plug-in handled ([`remember_secret`]): its log hides them.
    pub seen_secrets: &'a Mutex<Vec<String>>,
    /// The plug-in has a job handler (`hooks.job`): `job.spawn` queues work for it.
    pub job_handler: bool,
    /// Largest message the plug-in may be sent (a spawned job's request must fit).
    pub max_message: usize,
    /// The folders of the runs `program.run` waited for in this call, lent to the rest of it for
    /// reading; dropping the context deletes them.
    pub run_dirs: Vec<crate::programs::RunDir>,
    /// The SFTP connections this call opened (`sftp.*`), by server and login; dropping the context
    /// closes them.
    pub sftp: Vec<(String, Box<dyn crate::sftp::SftpConn>)>,
    /// The plug-in's background work (`watch.*`, `timer.*`; shared with its manager entry).
    pub background: &'a Mutex<crate::background::Background>,
    /// Set once a call here changed `background` (the manager saves it when the call ends).
    pub background_changed: bool,
    /// The call runs a command the user chose (`{"hook": "command"}`): background work may start.
    pub user_command: bool,
    /// The manifest's hooks (`watch.start` needs `watch`, `timer.start` needs `timer`).
    pub hooks: &'a crate::Hooks,
}

/// Why `watch.start` / `timer.start` refuse outside a command the user runs.
const START_FROM_COMMAND: &str =
    "background work starts from a command the user runs (not from a hook or queued work); the user stops it in the Plug-in Manager";

/// `path` as text, for a record that keeps it as text: a path that isn't valid UTF-8 would come
/// back as another one, so it is refused.
pub(crate) fn utf8_path(method: &str, path: &std::path::Path) -> Result<String, String> {
    path.to_str()
        .map(str::to_string)
        .ok_or_else(|| format!("{method}: {}: the folder's name isn't valid text, which a watch can't keep", path.display()))
}

/// What stops a long host call (`fs.copy`, `program.run`, `http.request`, `sftp.*`): the job's
/// cancel; outside a job the call's stop (a background hook at app quit) or its wall-clock budget.
/// One rule, so a change to it is made once.
pub(crate) struct Stopper<'a> {
    job: Option<&'a dyn JobReporter>,
    halt: Option<&'a dyn JobReporter>,
    deadline: Option<std::time::Instant>,
    out_of_time: std::sync::atomic::AtomicBool,
}

impl<'a> Stopper<'a> {
    pub(crate) fn new(job: Option<&'a dyn JobReporter>, halt: Option<&'a dyn JobReporter>, deadline: Option<std::time::Instant>) -> Self {
        Stopper { job, halt, deadline, out_of_time: std::sync::atomic::AtomicBool::new(false) }
    }

    /// Whether the call should stop now (and, when the budget is why, remembers it).
    pub(crate) fn should_stop(&self) -> bool {
        match self.job {
            Some(j) => j.cancelled(),
            None if self.halt.is_some_and(|s| s.cancelled()) => true,
            None => {
                let late = self.deadline.is_some_and(|d| std::time::Instant::now() >= d);
                self.out_of_time.store(late, std::sync::atomic::Ordering::Relaxed);
                late
            }
        }
    }

    /// The call's budget ran out at the last [`Stopper::should_stop`].
    pub(crate) fn out_of_time(&self) -> bool {
        self.out_of_time.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The stop that ended a call that `failed` (outside a job): the one to name in its error.
    pub(crate) fn halted(&self, failed: bool) -> Option<&'a dyn JobReporter> {
        self.halt.filter(|s| failed && s.cancelled())
    }
}

/// The error of a transfer outside a job that the call's wall-clock budget cut short.
pub(crate) fn budget_ran_out(verb: &str) -> String {
    format!("the call's time budget ran out (a command declared as a job (\"job\": true) may {verb} for as long as it takes)")
}

/// Whether host call `method` with `p` changes something: refused in a read-only call.
fn writes(method: &str, p: &Value) -> bool {
    // (the `sftp.*` methods say for themselves: one table, [`crate::sftp::Method`])
    if let Some(m) = crate::sftp::Method::parse(method) {
        return m.writes();
    }
    match method {
        "metadata.setStandard"
        | "library.add"
        | "library.remove"
        | "library.import"
        | "develop.setCrop"
        | "photo.virtualCopy"
        | "ns.set"
        | "settings.set"
        | "fs.writeText"
        | "fs.writeBytes"
        | "fs.remove"
        | "fs.mkdir"
        | "fs.rename"
        | "fs.writeBegin"
        | "fs.writeChunk"
        | "fs.writeEnd"
        | "fs.copy"
        | "secrets.set"
        | "secrets.delete"
        | "program.start"
        | "program.run"
        | "convert.toDng"
        | "job.spawn"
        | "print.send"
        | "watch.start"
        | "watch.stop"
        | "timer.start"
        | "timer.stop" => true,
        // a request that may change something on the server, or that saves its answer to a file
        "http.request" => {
            let m = p.get("method").and_then(Value::as_str).unwrap_or("GET");
            (!m.eq_ignore_ascii_case("GET") && !m.eq_ignore_ascii_case("HEAD")) || p.get("saveTo").is_some_and(|v| !v.is_null())
        }
        _ => false,
    }
}

/// Whole number `key` (none: `None`); anything else (negative, fractional, text) is an error.
pub(crate) fn u64_opt(p: &Value, method: &str, key: &str) -> Result<Option<u64>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or_else(|| format!("{method}: `{key}` must be a whole number 0 or more")),
    }
}

/// [`u64_opt`], `default` when left out.
fn u64_arg(p: &Value, method: &str, key: &str, default: u64) -> Result<u64, String> {
    Ok(u64_opt(p, method, key)?.unwrap_or(default))
}

/// `true`/`false` `key` (none: `false`).
pub(crate) fn bool_arg(p: &Value, method: &str, key: &str) -> Result<bool, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("{method}: `{key}` must be true or false")),
    }
}

/// When `m` was last modified, in whole seconds since 1970-01-01 UTC (before it: negative); `None`
/// when the system can't tell.
fn mtime(m: &std::fs::Metadata) -> Option<i64> {
    let t = m.modified().ok()?;
    match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).ok(),
        Err(e) => i64::try_from(e.duration().as_secs()).ok().map(|s| -s),
    }
}

/// Bytes free for this user on the drive that holds `path`.
#[cfg(not(target_arch = "wasm32"))]
fn free_space(path: &std::path::Path) -> Option<u64> {
    lcc_sysmem::free_disk_space(path)
}

#[cfg(target_arch = "wasm32")]
fn free_space(_: &std::path::Path) -> Option<u64> {
    None
}

/// `rect` of `develop.setCrop`: four finite numbers in 0..=1, ordered `x0 < x1`, `y0 < y1`.
fn crop_rect(p: &Value) -> Result<[f64; 4], String> {
    const E: &str = "develop.setCrop: `rect` must be [x0, y0, x1, y1], normalized (0..1), with x0 < x1 and y0 < y1";
    let a = p.get("rect").and_then(Value::as_array).filter(|a| a.len() == 4).ok_or(E)?;
    let v: Vec<f64> = a.iter().filter_map(Value::as_f64).filter(|v| v.is_finite() && (0.0..=1.0).contains(v)).collect();
    match v[..] {
        [x0, y0, x1, y1] if x0 < x1 && y0 < y1 => Ok([x0, y0, x1, y1]),
        _ => Err(E.into()),
    }
}

/// A response's headers as `http.request` gives them: names in lower case, a repeated header's
/// values joined by `, ` (`set-cookie` by line breaks), at most [`MAX_RESPONSE_HEADERS`] names.
#[cfg(not(target_arch = "wasm32"))]
fn response_headers(headers: &[(String, String)]) -> Value {
    let mut out = serde_json::Map::new();
    for (k, v) in headers {
        let k = k.to_ascii_lowercase();
        let full = out.len() >= MAX_RESPONSE_HEADERS;
        match out.get_mut(&k) {
            Some(Value::String(have)) => {
                have.push_str(if k == "set-cookie" { "\n" } else { ", " });
                have.push_str(v);
            }
            Some(_) => {}
            None if full => {}
            None => {
                out.insert(k, Value::from(v.as_str()));
            }
        }
    }
    Value::Object(out)
}

pub(crate) fn str_arg<'v>(p: &'v Value, key: &str) -> Result<&'v str, String> {
    p.get(key).and_then(Value::as_str).ok_or_else(|| format!("missing string `{key}`"))
}

impl CallContext<'_> {
    /// Adds a line for the plug-in's log, up to [`MAX_NOTES`] per call (a plug-in that fails in a
    /// loop can't flood it).
    pub(crate) fn note(&mut self, line: String) {
        match self.notes.len() {
            n if n < MAX_NOTES => self.notes.push(line),
            n if n == MAX_NOTES => self.notes.push("more of the same in this call are left out".into()),
            _ => {}
        }
    }

    /// The error for a call that needs `r`, which isn't granted. Denied: refused quietly. Never
    /// asked, with the user there to ask: noted in `needs`, for the host to ask once the call
    /// ends. Never asked, with nobody to ask (a headless run, a job, an agent's request): the
    /// error says where to allow it.
    pub(crate) fn refuse(&mut self, r: Request) -> String {
        if self.denied.contains(&r) {
            return denied(&r);
        }
        if self.asking {
            if !self.needs.contains(&r) {
                self.needs.push(r.clone());
            }
            return denied(&r);
        }
        format!("needs `{r}`, not granted to this plug-in; allow it in the Plug-in Manager (File ▸ Plug-ins ▸ Plug-in Manager…)")
    }

    /// `path` resolved for reading (or writing) under a granted folder, a folder lent read/write
    /// for this call (anything below it), or a file (`lent`: and a folder) lent for this call.
    /// Outside them, a folder the manifest asks for that holds it is what the call needs
    /// ([`CallContext::refuse`]).
    pub(crate) fn path(&mut self, path: &str, write: bool, lent: bool) -> Result<PathBuf, String> {
        let real = self.path_unchecked(path, write, lent)?;
        // under a granted folder that has gone: name it, not the open error the path would give
        match self.perms.missing_root(&real, write) {
            Some(root) => {
                Err(format!("{path}: the folder {root} this plug-in was granted is not there; put it back, or choose another in the Plug-in Manager"))
            }
            None => Ok(real),
        }
    }

    /// [`CallContext::path`] without the check that the granted folder is still there.
    fn path_unchecked(&mut self, path: &str, write: bool, lent: bool) -> Result<PathBuf, String> {
        let readable: Vec<PathBuf>;
        let readable_dirs: Vec<PathBuf>;
        let (files, dirs): (&[PathBuf], &[PathBuf]) = match (lent, write) {
            (false, _) => (&[], &[]),
            (true, true) => (self.lent, &[]),
            (true, false) => {
                readable = self.lent.iter().chain(self.lent_read).cloned().collect();
                readable_dirs = self.lent_dirs.iter().cloned().chain(self.run_dirs.iter().map(|d| d.path().to_path_buf())).collect();
                (&readable, &readable_dirs)
            }
        };
        let e = match self.perms.check_path_lent(path, write, files, dirs, self.lent_dirs_rw) {
            Ok(p) => return Ok(p),
            Err(e) => e,
        };
        let root = self
            .askable
            .fs
            .iter()
            .find(|r| Permissions { fs: vec![(*r).clone()], ..Default::default() }.check_path(path, write, &[]).is_ok())
            .map(|r| r.path.clone());
        Err(match root {
            Some(root) => format!("{path}: {}", self.refuse(Request::value(Group::Fs, root))),
            None => e,
        })
    }

    pub fn dispatch(&mut self, method: &str, p: &Value) -> Result<Value, String> {
        if self.read_only && writes(method, p) {
            return Err(format!("{method}: a prepare step can only read"));
        }
        if method.starts_with("job.") && method != "job.spawn" {
            return self.job_call(method, p);
        }
        if let Some(halt) = self.stop.filter(|s| s.cancelled()) {
            return Err(stopped(halt));
        }
        if let Some(job) = self.job {
            if job.cancelled() {
                return Err(stopped(job));
            }
            if REFUSED_IN_A_JOB.contains(&method) {
                return Err(refused_in_a_job(method));
            }
        }
        match method {
            "catalog.query" | "photo.inspect" | "catalog.stats" | "keyword.list" => {
                if !self.perms.catalog {
                    return Err(self.refuse(Request::group(Group::Catalog)));
                }
                self.host.catalog(method, p)
            }
            "metadata.setStandard" => {
                if !self.perms.metadata_write {
                    return Err(self.refuse(Request::group(Group::MetadataWrite)));
                }
                self.host.set_metadata(p)
            }
            "library.add" => {
                if !self.perms.library_add {
                    return Err(self.refuse(Request::group(Group::LibraryAdd)));
                }
                if !p.is_object() {
                    return Err("library.add: params must be {path, from, stack?, album?}".into());
                }
                // before the host looks at it, or holds it: a plug-in may send a path as long as a message
                if let Some(n) = p.get("path").and_then(Value::as_str).map(str::len).filter(|n| *n > MAX_CALL_PATH_BYTES) {
                    return Err(format!("library.add: the path is {n} bytes, more than the {MAX_CALL_PATH_BYTES} a path may have"));
                }
                self.host.library_add(p)
            }
            "library.remove" => {
                if !self.perms.library_remove {
                    return Err(self.refuse(Request::group(Group::LibraryRemove)));
                }
                let ids = p.get("ids").and_then(Value::as_array).ok_or("library.remove: params must be {ids: [photo ids]}")?;
                if ids.iter().any(|i| i.as_str().is_none()) {
                    return Err("library.remove: `ids` must be photo ids (strings)".into());
                }
                self.host.library_remove(p)
            }
            "library.import" => self.library_import(p),
            "photo.pixels" => {
                if !self.perms.pixels {
                    return Err(self.refuse(Request::group(Group::Pixels)));
                }
                let photo = str_arg(p, "photo")?;
                let edge = match p.get("longEdge") {
                    None | Some(Value::Null) => PIXELS_DEFAULT_EDGE,
                    Some(v) => v
                        .as_f64()
                        .filter(|e| e.is_finite())
                        .ok_or("photo.pixels: `longEdge` must be a number")?
                        .round()
                        .clamp(f64::from(PIXELS_MIN_EDGE), f64::from(PIXELS_MAX_EDGE)) as u32,
                };
                self.host.photo_pixels(photo, edge)
            }
            "develop.setCrop" => {
                if !self.perms.crop {
                    return Err(self.refuse(Request::group(Group::Crop)));
                }
                let photo = str_arg(p, "photo")?;
                let rect = crop_rect(p)?;
                let angle = match p.get("angle") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(v.as_f64().filter(|a| a.is_finite()).ok_or("develop.setCrop: `angle` must be a number of degrees")?),
                };
                self.host.set_crop(photo, rect, angle)
            }
            "photo.virtualCopy" => {
                if !self.perms.virtual_copy {
                    return Err(self.refuse(Request::group(Group::VirtualCopy)));
                }
                let photo = str_arg(p, "photo")?;
                let name = match p.get("name") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(n)) if n.chars().count() <= MAX_COPY_NAME => Some(n.trim()).filter(|n| !n.is_empty()),
                    Some(_) => return Err(format!("photo.virtualCopy: `name` must be text of at most {MAX_COPY_NAME} characters")),
                };
                self.host.virtual_copy(photo, name)
            }
            "ns.get" => Ok(self.store.get(str_arg(p, "photo")?)),
            "ns.set" => {
                self.store.set(str_arg(p, "photo")?, str_arg(p, "key")?, p.get("value").cloned().unwrap_or(Value::Null))?;
                Ok(Value::Null)
            }
            "ns.photos" => Ok(json!(self.store.photos())),
            "settings.get" => Ok(Value::Object(self.settings.lock().unwrap_or_else(PoisonError::into_inner).values(self.fields))),
            "settings.set" => {
                let key = str_arg(p, "key")?;
                let f = self.fields.iter().find(|f| f.key == key).ok_or_else(|| format!("no setting {key:?} in the manifest"))?;
                // a chosen folder or host is granted: only the user chooses one (clearing is fine)
                if f.settings_only() && (p.get("value").is_some_and(|v| !v.is_null()) || f.kind == crate::FieldKind::Secret) {
                    return Err(format!("settings.set: {key:?} is {}", crate::manager::user_only(f)));
                }
                let v = match p.get("value") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(f.coerce(v)?),
                };
                let mut s = self.settings.lock().unwrap_or_else(PoisonError::into_inner);
                s.set(key, v.clone()).map_err(|e| e.to_string())?;
                s.save().map_err(|e| e.to_string())?;
                Ok(v.unwrap_or_else(|| f.default_value()))
            }
            "fs.readText" => {
                let path = self.path(str_arg(p, "path")?, false, true)?;
                let bytes = crate::safe_io::read_checked(&path, MAX_IO_BYTES as u64).map_err(|e| format!("{e} ({})", crate::paths::shown(&path)))?;
                String::from_utf8(bytes).map(Value::from).map_err(|_| format!("{}: not UTF-8 text", crate::paths::shown(&path)))
            }
            "fs.writeText" => {
                let path = self.path(str_arg(p, "path")?, true, true)?;
                let text = str_arg(p, "text")?;
                if text.len() > MAX_IO_BYTES {
                    return Err(format!("larger than {MAX_IO_BYTES} bytes"));
                }
                crate::safe_io::write_checked(&path, text.as_bytes())
                    .map(|_| Value::Null)
                    .map_err(|e| format!("{e} ({})", crate::paths::shown(&path)))
            }
            "fs.readBytes" => {
                let path = self.path(str_arg(p, "path")?, false, true)?;
                crate::safe_io::read_checked(&path, MAX_IO_BYTES as u64)
                    .map(|b| Value::from(crate::b64::encode(&b)))
                    .map_err(|e| format!("{e} ({})", crate::paths::shown(&path)))
            }
            "fs.writeBytes" => {
                let path = self.path(str_arg(p, "path")?, true, true)?;
                let text = str_arg(p, "base64")?;
                if text.len() > MAX_IO_BYTES / 3 * 4 + 4 {
                    return Err(format!("larger than {MAX_IO_BYTES} bytes"));
                }
                let bytes = crate::b64::decode(text)?;
                crate::safe_io::write_checked(&path, &bytes).map(|_| Value::Null).map_err(|e| format!("{e} ({})", crate::paths::shown(&path)))
            }
            "fs.remove" => {
                let path = self.path(str_arg(p, "path")?, true, false)?;
                if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
                    return Err(format!("{}: not a file", crate::paths::shown(&path)));
                }
                std::fs::remove_file(&path).map(|_| Value::Null).map_err(|e| format!("{e} ({})", crate::paths::shown(&path)))
            }
            "fs.exists" => {
                let path = self.path_unchecked(str_arg(p, "path")?, false, true)?;
                Ok(Value::from(path.exists()))
            }
            "fs.list" => {
                let path = self.path(str_arg(p, "path")?, false, true)?;
                let rd = std::fs::read_dir(&path).map_err(|e| format!("{e} ({})", crate::paths::shown(&path)))?;
                let mut names: Vec<Value> = rd
                    .filter_map(|e| e.ok())
                    .take(MAX_LIST)
                    .map(|e| json!({"name": e.file_name().to_string_lossy(), "dir": e.file_type().is_ok_and(|t| t.is_dir())}))
                    .collect();
                names.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
                Ok(Value::Array(names))
            }
            "fs.stat" | "fs.read" | "fs.freeSpace" | "fs.mkdir" | "fs.rename" | "fs.writeBegin" | "fs.writeChunk" | "fs.writeEnd" => {
                self.fs_files(method, p)
            }
            "fs.copy" => self.fs_copy(p),
            "secrets.get" | "secrets.set" | "secrets.delete" => self.secrets(method, p),
            "http.request" => self.http(p),
            "program.list" => Ok(self.program_list()),
            "program.start" => {
                let r = self.program_start(p);
                if let Err(e) = &r {
                    self.note(format!("program.start failed: {e}"));
                }
                r
            }
            "program.run" => {
                let r = self.program_run(p);
                if let Err(e) = &r {
                    self.note(format!("program.run failed: {e}"));
                }
                r
            }
            "convert.toDng" => self.convert_dng(p),
            "job.spawn" => self.job_spawn(p),
            _ if crate::sftp::Method::parse(method).is_some() => self.sftp_call(method, p),
            "print.printers" | "print.info" | "print.send" | "print.status" => self.print_call(method, p),
            "watch.start" | "watch.stop" | "watch.list" | "timer.start" | "timer.stop" => self.background_call(method, p),
            _ => Err(format!("unknown host method {method:?}")),
        }
    }

    /// `library.import {paths, mode?, album?}`: every path checked (readable; writable to move) and
    /// resolved before the host imports anything.
    fn library_import(&mut self, p: &Value) -> Result<Value, String> {
        const M: &str = "library.import";
        if !self.perms.library_import {
            return Err(self.refuse(Request::group(Group::LibraryImport)));
        }
        let mode = match p.get("mode") {
            None | Some(Value::Null) => "add",
            Some(Value::String(m)) if matches!(m.as_str(), "add" | "copy" | "move") => m.as_str(),
            Some(_) => return Err(format!("{M}: `mode` must be \"add\", \"copy\" or \"move\"")),
        };
        let album = match p.get("album") {
            None | Some(Value::Null) => None,
            Some(Value::String(a)) if !a.is_empty() && a.len() <= 20 && a.bytes().all(|b| b.is_ascii_digit()) => {
                Some(a.parse::<u64>().map_err(|_| format!("{M}: `album` is not an album id"))?)
            }
            Some(v) if v.as_u64().is_some() => v.as_u64(),
            Some(_) => return Err(format!("{M}: `album` must be an album id")),
        };
        let paths =
            p.get("paths").and_then(Value::as_array).ok_or_else(|| format!("{M}: params must be {{paths: [absolute paths], mode?, album?}}"))?;
        if paths.is_empty() {
            return Err(format!("{M}: `paths` is empty"));
        }
        if paths.len() > MAX_IMPORT_PATHS {
            return Err(format!("{M}: at most {MAX_IMPORT_PATHS} paths per call (a folder counts as one)"));
        }
        let mut resolved = Vec::with_capacity(paths.len());
        for v in paths {
            let path = v.as_str().ok_or_else(|| format!("{M}: `paths` must be text"))?;
            // a move removes the source: only from where the plug-in may write
            let real = self.path(path, mode == "move", true)?;
            if !real.exists() {
                return Err(format!("{M}: {} can't be found", crate::paths::shown(&real)));
            }
            // plain: the library records it, and shows it
            resolved.push(Value::from(crate::paths::shown(&real)));
        }
        let mut params = json!({"paths": resolved, "mode": mode});
        if let Some(a) = album {
            params["album"] = json!(a);
        }
        self.host.library_import(&params)
    }

    /// `watch.start`, `watch.stop`, `watch.list`, `timer.start`, `timer.stop`: the plug-in's
    /// background work ([`crate::background`]), kept with its manager entry; the app runs it.
    fn background_call(&mut self, method: &str, p: &Value) -> Result<Value, String> {
        use crate::background::{MAX_TIMER_SECONDS, MIN_TIMER_SECONDS, TimerSpec, WatchSpec, check_patterns};
        let id = || match p.get("id") {
            Some(Value::String(s)) if crate::manifest::valid_id(s) => Ok(s.clone()),
            _ => Err(format!("{method}: `id` must be 1-64 characters of A-Z a-z 0-9 . _ - (the plug-in's name for it)")),
        };
        let lock =
            |b: &Mutex<crate::background::Background>| -> Result<Value, String> { Ok(b.lock().unwrap_or_else(PoisonError::into_inner).list()) };
        match method {
            "watch.list" => lock(self.background),
            "watch.stop" | "timer.stop" => {
                let id = id()?;
                let stopped = self.background.lock().unwrap_or_else(PoisonError::into_inner).stop(method == "timer.stop", &id);
                self.background_changed |= stopped;
                Ok(json!({"stopped": stopped}))
            }
            "watch.start" => {
                if !self.hooks.watch {
                    return Err(format!("{method}: this plug-in has no watch hook (`\"hooks\": {{\"watch\": true}}` in its manifest)"));
                }
                if !self.user_command {
                    return Err(format!("{method}: {START_FROM_COMMAND}"));
                }
                let id = id()?;
                let path = self.path(str_arg(p, "path").map_err(|e| format!("{method}: {e}"))?, false, false)?;
                match std::fs::metadata(&path) {
                    Ok(m) if m.is_dir() => {}
                    Ok(_) => return Err(format!("{method}: {}: not a folder", path.display())),
                    Err(e) => return Err(format!("{method}: {}: {e}", path.display())),
                }
                let recursive = bool_arg(p, method, "recursive")?;
                let patterns = match p.get("patterns") {
                    None | Some(Value::Null) => Vec::new(),
                    Some(Value::Array(a)) => a
                        .iter()
                        .map(|v| v.as_str().map(str::to_string).ok_or_else(|| format!("{method}: `patterns` must be a list of text")))
                        .collect::<Result<Vec<_>, _>>()?,
                    Some(_) => return Err(format!("{method}: `patterns` must be a list of file-name patterns (\"*.cr3\")")),
                };
                check_patterns(&patterns).map_err(|e| format!("{method}: {e}"))?;
                let spec = WatchSpec { id, path: utf8_path(method, &path)?, recursive, patterns };
                self.background.lock().unwrap_or_else(PoisonError::into_inner).start_watch(spec.clone()).map_err(|e| format!("{method}: {e}"))?;
                self.background_changed = true;
                Ok(json!({"id": spec.id, "path": spec.path, "recursive": spec.recursive, "patterns": spec.patterns}))
            }
            "timer.start" => {
                if !self.hooks.timer {
                    return Err(format!("{method}: this plug-in has no timer hook (`\"hooks\": {{\"timer\": true}}` in its manifest)"));
                }
                if !self.user_command {
                    return Err(format!("{method}: {START_FROM_COMMAND}"));
                }
                let id = id()?;
                let every = match p.get("everySeconds").and_then(Value::as_f64) {
                    Some(v) if v.is_finite() && v > 0.0 && v <= MAX_TIMER_SECONDS as f64 => v,
                    _ => return Err(format!("{method}: `everySeconds` must be a number of seconds, more than 0 and at most {MAX_TIMER_SECONDS}")),
                };
                // whole seconds, never below the floor
                let every_seconds = (every.ceil() as u64).clamp(MIN_TIMER_SECONDS, MAX_TIMER_SECONDS);
                let spec = TimerSpec { id, every_seconds };
                self.background.lock().unwrap_or_else(PoisonError::into_inner).start_timer(spec.clone()).map_err(|e| format!("{method}: {e}"))?;
                self.background_changed = true;
                Ok(json!({"id": spec.id, "everySeconds": spec.every_seconds}))
            }
            _ => Err(format!("unknown host method {method:?}")),
        }
    }

    /// `job.spawn {label, state?}` → `{job, queued}`: work queued for the plug-in's job handler.
    fn job_spawn(&mut self, p: &Value) -> Result<Value, String> {
        const M: &str = "job.spawn";
        if !self.job_handler {
            return Err(format!("{M}: this plug-in has no job handler (`\"hooks\": {{\"job\": true}}` in its manifest)"));
        }
        let label = match p.get("label") {
            Some(Value::String(l)) if !l.trim().is_empty() && l.chars().count() <= MAX_JOB_LABEL && !l.chars().any(char::is_control) => {
                l.trim().to_string()
            }
            _ => return Err(format!("{M}: `label` must be 1-{MAX_JOB_LABEL} characters of text (what the activity row shows)")),
        };
        let state = p.get("state").cloned().unwrap_or(Value::Null);
        let request = json!({"hook": "job", "label": label, "state": state});
        let size = serde_json::to_vec(&request).map_or(usize::MAX, |b| b.len());
        if size > self.max_message {
            return Err(format!(
                "{M}: with its state the job's request would be {size} bytes, more than the {} a message may have",
                self.max_message
            ));
        }
        let req = SpawnRequest { plugin: self.plugin.to_string(), plugin_name: self.plugin_name.to_string(), label, request };
        self.host.spawn_job(req).map_err(|e| format!("{M}: {e}"))
    }

    /// `convert.toDng {path, out}` → `{path: out, size}`: the app's DNG converter. In a job its
    /// time doesn't count against the call's wall-clock budget.
    #[cfg(not(target_arch = "wasm32"))]
    fn convert_dng(&mut self, p: &Value) -> Result<Value, String> {
        const M: &str = "convert.toDng";
        let from = self.path(str_arg(p, "path").map_err(|e| format!("{M}: {e}"))?, false, true)?;
        let out = self.path(str_arg(p, "out").map_err(|e| format!("{M}: {e}"))?, true, true)?;
        match std::fs::symlink_metadata(&from) {
            Ok(m) if m.is_file() => {}
            Ok(_) => return Err(format!("{M}: {}: not a file", crate::paths::shown(&from))),
            Err(e) => return Err(format!("{M}: {e} ({})", crate::paths::shown(&from))),
        }
        if !out.extension().is_some_and(|x| x.eq_ignore_ascii_case("dng")) {
            return Err(format!("{M}: {}: `out` must name a .dng file", crate::paths::shown(&out)));
        }
        if std::fs::symlink_metadata(&out).is_ok() {
            return Err(format!("{M}: {}: a file is there already (a DNG is never written over one)", crate::paths::shown(&out)));
        }
        if !out.parent().is_some_and(std::path::Path::is_dir) {
            return Err(format!("{M}: {}: its folder doesn't exist (make it with fs.mkdir)", crate::paths::shown(&out)));
        }
        let req = DngRequest { from, out };
        let started = std::time::Instant::now();
        let r = self.host.write_dng(&req);
        if self.job.is_some() {
            self.paused = self.paused.saturating_add(started.elapsed());
        }
        let size = r.map_err(|e| format!("{M}: {e}"))?;
        Ok(json!({"path": crate::paths::shown(&req.out), "size": size}))
    }

    #[cfg(target_arch = "wasm32")]
    fn convert_dng(&mut self, _: &Value) -> Result<Value, String> {
        Err("convert.toDng is not available in the web build".into())
    }

    /// The `fsFiles` calls but `fs.copy`: stat, ranged reads, free space, folders, renames and
    /// chunked writes.
    fn fs_files(&mut self, method: &str, p: &Value) -> Result<Value, String> {
        let at = |path: &std::path::Path| {
            let shown = crate::paths::shown(path);
            move |e: std::io::Error| format!("{e} ({shown})")
        };
        match method {
            "fs.stat" => {
                let path = self.path(str_arg(p, "path")?, false, true)?;
                match std::fs::metadata(&path) {
                    Ok(m) => Ok(json!({"size": if m.is_dir() { 0 } else { m.len() }, "mtime": mtime(&m), "dir": m.is_dir()})),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::Null),
                    Err(e) => Err(at(&path)(e)),
                }
            }
            "fs.read" => {
                let path = self.path(str_arg(p, "path")?, false, true)?;
                let offset = u64_arg(p, method, "offset", 0)?;
                let length = u64_arg(p, method, "length", MAX_IO_BYTES as u64)?;
                if length > MAX_IO_BYTES as u64 {
                    return Err(format!("fs.read: `length` is at most {MAX_IO_BYTES} bytes per call"));
                }
                let (bytes, size) = crate::safe_io::read_range_checked(&path, offset, length).map_err(at(&path))?;
                let eof = offset.saturating_add(bytes.len() as u64) >= size;
                Ok(json!({"data": crate::b64::encode(&bytes), "size": size, "eof": eof}))
            }
            "fs.freeSpace" => {
                let path = self.path(str_arg(p, "path")?, false, true)?;
                Ok(free_space(&path).map_or(Value::Null, Value::from))
            }
            "fs.mkdir" => {
                let path = self.path(str_arg(p, "path")?, true, false)?;
                if std::fs::symlink_metadata(&path).is_ok_and(|m| !m.is_dir()) {
                    return Err(format!("{}: a file is there", crate::paths::shown(&path)));
                }
                std::fs::create_dir_all(&path).map_err(at(&path))?;
                if let Some(parent) = path.parent() {
                    crate::safe_io::sync_dir(parent);
                }
                Ok(Value::Null)
            }
            "fs.rename" => {
                let from = self.path(str_arg(p, "from")?, true, false)?;
                let to = self.path(str_arg(p, "to")?, true, false)?;
                let overwrite = bool_arg(p, method, "overwrite")?;
                std::fs::symlink_metadata(&from).map_err(at(&from))?;
                if self.perms.is_root(&from) {
                    return Err(format!("{}: a folder this plug-in was granted can't be renamed", crate::paths::shown(&from)));
                }
                if from == to {
                    return Ok(Value::Null);
                }
                if to.starts_with(&from) {
                    return Err(format!("{}: can't move a folder into itself", crate::paths::shown(&from)));
                }
                crate::safe_io::exists_check(&to, overwrite).map_err(at(&to))?;
                std::fs::rename(&from, &to).map_err(at(&from))?;
                for dir in [from.parent(), to.parent()].into_iter().flatten() {
                    crate::safe_io::sync_dir(dir);
                }
                Ok(Value::Null)
            }
            "fs.writeBegin" => {
                let path = self.path(str_arg(p, "path")?, true, true)?;
                let overwrite = bool_arg(p, method, "overwrite")?;
                if self.writes.len() >= MAX_OPEN_WRITES {
                    return Err(format!("fs.writeBegin: at most {MAX_OPEN_WRITES} writes may be open at once; end one with fs.writeEnd"));
                }
                let w = crate::safe_io::ChunkedWrite::begin(&path, overwrite).map_err(at(&path))?;
                let handle = self.next_write;
                self.next_write = self.next_write.saturating_add(1);
                self.writes.push((handle, w));
                Ok(json!({"handle": handle}))
            }
            "fs.writeChunk" => {
                let handle = u64_opt(p, method, "handle")?.ok_or_else(|| format!("{method} needs `handle`, from fs.writeBegin"))?;
                let text = str_arg(p, "base64")?;
                if text.len() > MAX_IO_BYTES / 3 * 4 + 4 {
                    return Err(format!("fs.writeChunk: a chunk is at most {MAX_IO_BYTES} bytes"));
                }
                let bytes = crate::b64::decode(text)?;
                let i = self.write_index(handle)?;
                let w = self.writes.get_mut(i).map(|(_, w)| w).ok_or("fs.writeChunk: no such write")?;
                match w.write(&bytes) {
                    Ok(n) => Ok(json!({"written": n})),
                    Err(e) => {
                        // a failed write is over: its temp file goes
                        self.writes.remove(i);
                        Err(format!("fs.writeChunk: {e}"))
                    }
                }
            }
            "fs.writeEnd" => {
                let handle = u64_opt(p, method, "handle")?.ok_or_else(|| format!("{method} needs `handle`, from fs.writeBegin"))?;
                let i = self.write_index(handle)?;
                let (_, w) = self.writes.remove(i);
                w.finish().map(|n| json!({"size": n})).map_err(|e| format!("fs.writeEnd: {e}"))
            }
            _ => Err(format!("unknown host method {method:?}")),
        }
    }

    /// `secrets.get {name}` → the value or null, `secrets.set {name, value}`, `secrets.delete
    /// {name}` → whether one was kept: the plug-in's own secrets in the app's secret store.
    fn secrets(&mut self, method: &str, p: &Value) -> Result<Value, String> {
        if !self.perms.secrets {
            return Err(self.refuse(Request::group(Group::Secrets)));
        }
        let name = match p.get("name") {
            Some(Value::String(n)) if crate::manifest::valid_id(n) => n.clone(),
            _ => return Err(format!("{method}: `name` must be 1-64 characters of A-Z a-z 0-9 . _ -")),
        };
        let op = match method {
            "secrets.get" => SecretOp::Get,
            "secrets.delete" => SecretOp::Delete,
            _ => match p.get("value") {
                Some(Value::String(v)) if !v.is_empty() && v.len() <= MAX_SECRET_BYTES => SecretOp::Set(v.clone()),
                Some(Value::String(v)) if v.is_empty() => return Err("secrets.set: `value` is empty; use secrets.delete to remove a secret".into()),
                _ => return Err(format!("secrets.set: `value` must be text of at most {MAX_SECRET_BYTES} bytes")),
            },
        };
        if let SecretOp::Set(v) = &op {
            remember_secret(self.seen_secrets, v);
        }
        let req = SecretRequest { plugin: self.plugin.to_string(), name, op };
        let r = self.host.secret(&req).map_err(|e| format!("{method} {}: {e}", req.name))?;
        if let Some(v) = r.as_str().filter(|_| req.op == SecretOp::Get) {
            remember_secret(self.seen_secrets, v);
        }
        Ok(r)
    }

    /// Where open write `handle` is in [`CallContext::writes`].
    fn write_index(&self, handle: u64) -> Result<usize, String> {
        self.writes
            .iter()
            .position(|(h, _)| *h == handle)
            .ok_or_else(|| format!("no open write with handle {handle} (writes end with their call, or at fs.writeEnd)"))
    }

    /// `fs.copy {from, to, expectHash?, overwrite?}` → `{size}`: the host's verified copy
    /// ([`HostApi::copy_file`]). In a job its time doesn't count against the call's wall-clock
    /// budget, it reports its bytes to the row and it stops when the job is cancelled. Outside a job
    /// (which nothing can cancel) it counts, and the copy stops when the budget runs out.
    #[cfg(not(target_arch = "wasm32"))]
    fn fs_copy(&mut self, p: &Value) -> Result<Value, String> {
        let from = self.path(str_arg(p, "from")?, false, true)?;
        let to = self.path(str_arg(p, "to")?, true, true)?;
        let overwrite = bool_arg(p, "fs.copy", "overwrite")?;
        let expect_hash = match p.get("expectHash") {
            None | Some(Value::Null) => None,
            Some(Value::String(h)) if h.len() == 32 && h.bytes().all(|b| b.is_ascii_hexdigit()) => Some(h.to_ascii_lowercase()),
            Some(_) => return Err("fs.copy: `expectHash` must be a content hash (32 hex digits)".into()),
        };
        let size = match std::fs::symlink_metadata(&from) {
            Ok(m) if m.is_file() => m.len(),
            Ok(_) => return Err(format!("{}: not a file", crate::paths::shown(&from))),
            Err(e) => return Err(format!("{e} ({})", crate::paths::shown(&from))),
        };
        if from == to {
            return Err(format!("{}: can't copy a file onto itself", crate::paths::shown(&from)));
        }
        crate::safe_io::exists_check(&to, overwrite).map_err(|e| format!("{e} ({})", crate::paths::shown(&to)))?;
        let req = CopyRequest { from, to, expect_hash, overwrite };
        let (job, stop) = (self.job, Stopper::new(self.job, self.stop, self.deadline));
        let mut tick = |done: u64| {
            if let Some(j) = job {
                j.progress(done, size, JobUnit::Bytes);
            }
            !stop.should_stop()
        };
        let started = std::time::Instant::now();
        let r = self.host.copy_file(&req, &mut tick);
        if job.is_some() {
            self.paused = self.paused.saturating_add(started.elapsed());
        }
        if let Some(halt) = stop.halted(r.is_err()) {
            return Err(format!("fs.copy: {} (copying {})", stopped(halt), crate::paths::shown(&req.from)));
        }
        if stop.out_of_time() && r.is_err() {
            return Err(format!(
                "fs.copy: the call's time budget ran out (a command declared as a job (\"job\": true) may copy for as long as it takes; copying {})",
                crate::paths::shown(&req.from)
            ));
        }
        let n = r.map_err(|e| format!("fs.copy failed: {e} (copying {})", crate::paths::shown(&req.from)))?;
        Ok(json!({"size": n}))
    }

    #[cfg(target_arch = "wasm32")]
    fn fs_copy(&mut self, _: &Value) -> Result<Value, String> {
        Err("fs.copy is not available in the web build".into())
    }

    /// A `job.*` call: reported to the job's row; refused outside a job.
    fn job_call(&mut self, method: &str, p: &Value) -> Result<Value, String> {
        let Some(job) = self.job else {
            return Err(format!("{method}: only a command declared as a job (\"job\": true) can report progress"));
        };
        if method == "job.cancelled" {
            return Ok(Value::from(job.cancelled()));
        }
        if method == "job.stopReason" {
            return Ok(match (job.cancelled(), job.shutting_down(), job.switching_catalogs()) {
                (false, _, _) => Value::Null,
                (true, true, _) => Value::from("shutdown"),
                (true, false, true) => Value::from("switch"),
                (true, false, false) => Value::from("user"),
            });
        }
        if job.cancelled() {
            return Err(stopped(job));
        }
        let count = |key: &str| p.get(key).and_then(Value::as_u64).ok_or_else(|| format!("{method} needs `{key}`, a whole number 0 or more"));
        match method {
            "job.progress" => {
                let (done, total) = (count("done")?, count("total")?);
                let unit = match p.get("unit") {
                    None | Some(Value::Null) => JobUnit::Count,
                    Some(u) => match u.as_str() {
                        Some("count") => JobUnit::Count,
                        Some("bytes") => JobUnit::Bytes,
                        Some("percent") => JobUnit::Percent,
                        _ => return Err(format!("job.progress: `unit` is {u}; it takes \"count\", \"bytes\" or \"percent\"")),
                    },
                };
                job.progress(done, total, unit);
            }
            "job.detail" => job.detail(str_arg(p, "text")?),
            "job.itemDone" => job.item_done(),
            "job.itemFailed" => job.item_failed(str_arg(p, "why")?),
            _ => return Err(format!("unknown host method {method:?}")),
        }
        Ok(Value::Null)
    }

    /// Each declared program: `{program, name, granted, installed: [{bundleId?, path?, version?}]}`,
    /// `path` only once the program is granted (before, the plug-in learns what is installed, not
    /// where).
    fn program_list(&mut self) -> Value {
        let list: Vec<Value> = self
            .requested
            .programs
            .iter()
            .map(|d| {
                let granted = self.perms.program(&d.id).is_some();
                let installed: Vec<Value> = installs(d, self.host.find_program(d))
                    .into_iter()
                    .map(|f| json!({"bundleId": f.bundle_id, "path": granted.then_some(f.path), "version": f.version}))
                    .map(|mut f| {
                        if let Some(o) = f.as_object_mut() {
                            o.retain(|_, v| !v.is_null());
                        }
                        f
                    })
                    .collect();
                json!({"program": d.id, "name": d.name, "granted": granted, "installed": installed})
            })
            .collect();
        Value::Array(list)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn program_start(&mut self, p: &Value) -> Result<Value, String> {
        let req = self.prepare_run(p)?;
        let tmp = req.dir.path().to_path_buf();
        let run_id = req.run().to_string();
        self.host.start_program(req)?;
        Ok(json!({"run": run_id, "tmpDir": tmp}))
    }

    /// What `program.start` and `program.run` share: the request checked, the program found and
    /// reserved, its folder made with the plug-in's files in it, `{tmpDir}` replaced.
    #[cfg(not(target_arch = "wasm32"))]
    fn prepare_run(&mut self, p: &Value) -> Result<crate::StartRequest, String> {
        use crate::programs::{Found, Reservation, RunDir, StartRequest, expand_args, runs_root};
        let id = str_arg(p, "program")?;
        if self.requested.program(id).is_none() {
            return Err(format!("{id:?} is not one of this plug-in's programs"));
        }
        let Some(decl) = self.perms.program(id).cloned() else { return Err(self.refuse(Request::value(Group::Programs, id))) };
        let files = match p.get("files") {
            None | Some(Value::Null) => serde_json::Map::new(),
            Some(Value::Object(m)) => m.clone(),
            Some(_) => return Err("`files` must be an object {name: text}".into()),
        };
        // everything the plug-in sent is checked before a folder is made or a program looked up
        crate::programs::checked_files(&files)?;
        expand_args(p.get("args").unwrap_or(&Value::Null), std::path::Path::new(""))?;
        let wanted = match p.get("bundleId") {
            None | Some(Value::Null) => None,
            Some(Value::String(b)) if !cfg!(target_os = "macos") => return Err(format!("bundleId {b:?}: bundle ids are for macOS only")),
            Some(Value::String(b)) if !decl.mac_bundle_ids.contains(b) => return Err(format!("bundleId {b:?} is not one of {id}'s")),
            Some(Value::String(b)) => Some(b.clone()),
            Some(_) => return Err("`bundleId` must be a string".into()),
        };
        let found: Vec<Found> = installs(&decl, self.host.find_program(&decl));
        let found = match &wanted {
            Some(b) => found.into_iter().find(|f| f.bundle_id.as_deref() == Some(b)),
            None => found.into_iter().next(),
        }
        .ok_or_else(|| format!("{} is not installed{}", decl.name, wanted.as_deref().map(|b| format!(" ({b})")).unwrap_or_default()))?;
        let reservation = Reservation::take(self.plugin, id)?;
        let dir = RunDir::create(&self.runs_root.map_or_else(runs_root, std::path::Path::to_path_buf))?;
        // on an error from here on, dropping `dir` deletes the folder
        dir.write_files(&files)?;
        let args = expand_args(p.get("args").unwrap_or(&Value::Null), dir.path())?;
        Ok(StartRequest { plugin: self.plugin.to_string(), plugin_name: self.plugin_name.to_string(), program: decl, found, args, dir, reservation })
    }

    #[cfg(target_arch = "wasm32")]
    fn program_start(&mut self, _: &Value) -> Result<Value, String> {
        Err("program.start is not available in the web build".into())
    }

    /// `program.run {program, args?, files?, bundleId?}` → `{code, tmpDir}`: as `program.start`,
    /// then waits for the program to exit; its folder is lent for reading until the call ends.
    /// In a job only a program whose entry says `hooks: true` runs, its time doesn't count
    /// against the call's budget and a cancel stops the wait; elsewhere the wait stops when the
    /// budget runs out.
    #[cfg(not(target_arch = "wasm32"))]
    fn program_run(&mut self, p: &Value) -> Result<Value, String> {
        let id = str_arg(p, "program")?;
        if self.job.is_some() && self.perms.program(id).is_some_and(|d| !d.hooks) {
            return Err(format!(
                "{id}: program.run in a job needs `\"hooks\": true` on the program's entry in the manifest (the user grants that once)"
            ));
        }
        let req = self.prepare_run(p)?;
        let (job, stopper) = (self.job, Stopper::new(self.job, self.stop, self.deadline));
        let mut stop = || stopper.should_stop();
        let started = std::time::Instant::now();
        let r = self.host.run_program(req, &mut stop);
        if job.is_some() {
            self.paused = self.paused.saturating_add(started.elapsed());
        }
        if let Some(halt) = stopper.halted(r.is_err()) {
            return Err(format!("{id}: {}; it goes on, and what it makes won't come back to this call", stopped(halt)));
        }
        if stopper.out_of_time() && r.is_err() {
            return Err(format!(
                "{id}: the call's time budget ran out while waiting for it (it goes on); a job may wait for as long as it takes, for a program with `hooks: true`"
            ));
        }
        let ran = r?;
        let tmp = ran.dir.path().to_path_buf();
        self.run_dirs.push(ran.dir);
        Ok(json!({"code": ran.code, "tmpDir": tmp}))
    }

    #[cfg(target_arch = "wasm32")]
    fn program_run(&mut self, _: &Value) -> Result<Value, String> {
        Err("program.run is not available in the web build".into())
    }

    /// `http.request {url, method?, headers?, body? | bodyBase64? | bodyFile? | multipart?,
    /// contentType?, saveTo?, overwrite?, responseBase64?, timeout?}` → `{status, contentType,
    /// location, headers, body | bodyBase64, saved?, size?}`. The URL's host must be granted; a
    /// file sent or saved is checked as the `fs` calls check it. A server certificate no public
    /// authority vouches for is reached only once the user trusted it ([`Group::Certificate`]). In
    /// a job the transfer's time doesn't count against the call's wall-clock budget, it shows its
    /// bytes on the row and a cancel stops it; elsewhere it stops when the budget runs out.
    #[cfg(not(target_arch = "wasm32"))]
    fn http(&mut self, p: &Value) -> Result<Value, String> {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        use lcc_net::{Client, ClientConfig, Fingerprint, Method, Trust, Url};
        const M: &str = "http.request";
        let url = str_arg(p, "url")?;
        let parsed = Url::parse(url).map_err(|e| e.to_string())?;
        if !self.perms.allows_host(&parsed.host) {
            let asked =
                self.askable.network.iter().find(|h| Permissions { network: vec![(*h).clone()], ..Default::default() }.allows_host(&parsed.host));
            return Err(match asked.cloned() {
                Some(h) => format!("{}: {}", parsed.host, self.refuse(Request::value(Group::Network, h))),
                None => format!("{}: not one of the `network` hosts this plug-in asks for", parsed.host),
            });
        }
        let method = match p.get("method").and_then(Value::as_str).unwrap_or("GET").to_ascii_uppercase().as_str() {
            "GET" => Method::Get,
            "HEAD" => Method::Head,
            "POST" => Method::Post,
            "PUT" => Method::Put,
            "PATCH" => Method::Patch,
            "DELETE" => Method::Delete,
            m => return Err(format!("unsupported HTTP method {m}")),
        };
        let response_b64 = bool_arg(p, M, "responseBase64")?;
        let overwrite = bool_arg(p, M, "overwrite")?;
        let timeout = match p.get("timeout") {
            None | Some(Value::Null) => None,
            Some(v) => Some(
                v.as_f64()
                    .filter(|t| t.is_finite() && *t > 0.0 && *t <= MAX_HTTP_TIMEOUT_SECS)
                    .map(std::time::Duration::from_secs_f64)
                    .ok_or_else(|| format!("{M}: `timeout` must be a number of seconds above 0, at most {MAX_HTTP_TIMEOUT_SECS}"))?,
            ),
        };
        // where the answer goes, checked (and nothing written) before anything is sent
        let save_to = match p.get("saveTo") {
            None | Some(Value::Null) => None,
            Some(Value::String(path)) => {
                let path = self.path(path, true, true)?;
                crate::safe_io::exists_check(&path, overwrite).map_err(|e| format!("{M}: {}: {e}", path.display()))?;
                if !path.parent().is_some_and(std::path::Path::is_dir) {
                    return Err(format!("{M}: {}: its folder doesn't exist (make it with fs.mkdir)", path.display()));
                }
                Some(path)
            }
            Some(_) => return Err(format!("{M}: `saveTo` must be a path")),
        };
        let bodies = ["body", "bodyBase64", "bodyFile", "multipart"].iter().filter(|k| p.get(**k).is_some_and(|v| !v.is_null())).count();
        if bodies > 1 {
            return Err(format!("{M}: give one of `body`, `bodyBase64`, `bodyFile` and `multipart`"));
        }
        let content_type = match p.get("contentType") {
            None | Some(Value::Null) => None,
            Some(Value::String(c)) => Some(c.as_str()),
            Some(_) => return Err(format!("{M}: `contentType` must be text")),
        };
        // the request body: everything read (and every file opened) before connecting
        enum Body {
            None,
            Bytes(Vec<u8>, String),
            File(std::fs::File, u64, String),
            Form(lcc_net::Multipart),
        }
        let body = if let Some(text) = p.get("body").and_then(Value::as_str) {
            if text.len() > MAX_IO_BYTES {
                return Err(format!("request body larger than {MAX_IO_BYTES} bytes"));
            }
            Body::Bytes(text.as_bytes().to_vec(), content_type.unwrap_or("application/json").to_string())
        } else if let Some(b64) = p.get("bodyBase64").and_then(Value::as_str) {
            if b64.len() > MAX_IO_BYTES / 3 * 4 + 4 {
                return Err(format!("request body larger than {MAX_IO_BYTES} bytes"));
            }
            Body::Bytes(crate::b64::decode(b64)?, content_type.unwrap_or("application/octet-stream").to_string())
        } else if let Some(v) = p.get("bodyFile").filter(|v| !v.is_null()) {
            let path = v.as_str().ok_or_else(|| format!("{M}: `bodyFile` must be a path"))?;
            let path = self.path(path, false, true)?;
            let (f, len) = crate::safe_io::open_checked(&path).map_err(|e| format!("{M}: {}: {e}", path.display()))?;
            Body::File(f, len, content_type.unwrap_or("application/octet-stream").to_string())
        } else if let Some(v) = p.get("multipart").filter(|v| !v.is_null()) {
            Body::Form(self.multipart(v)?)
        } else {
            match p.get("body") {
                None | Some(Value::Null) => Body::None,
                Some(_) => return Err(format!("{M}: `body` must be text (binary bodies go as `bodyBase64` or `bodyFile`)")),
            }
        };
        // the user's trust in a server certificate no public authority vouches for; any other
        // the hook notes (and refuses), so the user can be asked about it
        let host = parsed.host.to_ascii_lowercase();
        let mut trust = Trust::new();
        for fp in self.perms.certificates_for(&host) {
            if let Some(f) = Fingerprint::parse(&fp) {
                trust = trust.with_pinned(f);
            }
        }
        let met: Arc<std::sync::Mutex<Option<(String, String)>>> = Arc::default();
        let seen = met.clone();
        trust = trust.with_tofu(Arc::new(move |info: &lcc_net::CertInfo| {
            *seen.lock().unwrap_or_else(PoisonError::into_inner) = Some((info.fingerprint.to_string(), info.reason.clone()));
            false
        }));
        // No automatic redirects: a redirect to another host must be a new, checked request.
        let mut config = ClientConfig { max_redirects: 0, max_body: MAX_IO_BYTES as u64, trust, ..ClientConfig::default() };
        if let Some(t) = timeout {
            config.connect_timeout = config.connect_timeout.min(t);
            config.stall_timeout = t;
        }
        let client = Client::new(config).map_err(|e| e.to_string())?;
        let cancel = Arc::new(AtomicBool::new(false));
        let mut req = client.request(method, url).cancel(cancel.clone());
        if let Some(h) = p.get("headers").and_then(Value::as_object) {
            for (k, v) in h.iter().take(64) {
                if let Some(v) = v.as_str() {
                    req = req.secret_header(k, v);
                }
            }
        }
        req = match body {
            Body::None => req,
            Body::Bytes(data, ct) => req.body(&ct, data),
            Body::File(f, len, ct) => req.body_reader(&ct, Box::new(f), len),
            Body::Form(form) => req.multipart(form),
        };
        // stops the transfer once the job is cancelled or (outside a job) the budget runs out;
        // in a job, its bytes go to the row
        let (job, halt) = (self.job, self.stop);
        let stopper = Stopper::new(self.job, self.stop, self.deadline);
        let stop = || {
            let stop = stopper.should_stop();
            if stop {
                cancel.store(true, Ordering::Relaxed);
            }
            stop
        };
        let mut shown = std::time::Instant::now();
        let mut report = |done: u64, total: u64| {
            if let Some(j) = job.filter(|_| shown.elapsed() >= COPY_TICK) {
                j.progress(done, total, JobUnit::Bytes);
                shown = std::time::Instant::now();
            }
        };
        let started = std::time::Instant::now();
        let mut sent = |done: u64, total: Option<u64>| {
            report(done, total.unwrap_or(0));
            stop();
        };
        let r = req.progress(&mut sent).send().and_then(|resp| {
            let status = resp.status;
            let total = resp.header("content-length").and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0);
            let mut out = json!({
                "status": status,
                "contentType": resp.header("content-type"),
                "location": resp.header("location"),
                "headers": response_headers(&resp.headers),
            });
            let mut resp = resp;
            let mut buf = vec![0u8; 64 * 1024];
            let mut got = 0u64;
            // a file for a success, else the answer inline (the server's error, for the plug-in)
            let mut file = match &save_to {
                Some(path) if (200..300).contains(&status) => Some(
                    crate::safe_io::ChunkedWrite::begin(path, overwrite).map_err(|e| lcc_net::NetError::Io(format!("{}: {e}", path.display())))?,
                ),
                _ => None,
            };
            let mut inline = Vec::new();
            loop {
                if stop() {
                    return Err(lcc_net::NetError::Cancelled);
                }
                let n = std::io::Read::read(&mut resp, &mut buf)?;
                if n == 0 {
                    break;
                }
                let chunk = buf.get(..n).unwrap_or_default();
                got = got.saturating_add(n as u64);
                match &mut file {
                    Some(w) => {
                        w.write(chunk).map_err(|e| lcc_net::NetError::Io(e.to_string()))?;
                    }
                    None if inline.len().saturating_add(n) > MAX_IO_BYTES => return Err(lcc_net::NetError::TooLarge(MAX_IO_BYTES as u64)),
                    None => inline.extend_from_slice(chunk),
                }
                report(got, total);
            }
            if save_to.is_some() {
                // nothing saved unless the answer was a success
                out["saved"] = Value::Null;
            }
            match file {
                Some(w) => {
                    let size = w.finish().map_err(|e| lcc_net::NetError::Io(e.to_string()))?;
                    out["saved"] = json!(save_to);
                    out["size"] = json!(size);
                }
                None if response_b64 => out["bodyBase64"] = json!(crate::b64::encode(&inline)),
                None => out["body"] = json!(String::from_utf8_lossy(&inline)),
            }
            Ok(out)
        });
        if job.is_some() {
            self.paused = self.paused.saturating_add(started.elapsed());
        }
        match r {
            Ok(v) => Ok(v),
            Err(lcc_net::NetError::Cancelled) if stopper.out_of_time() => Err(format!("{M} {host}: {}", budget_ran_out("transfer"))),
            Err(lcc_net::NetError::Cancelled) => Err(job.or(halt).map_or_else(|| "cancelled".into(), stopped)),
            Err(lcc_net::NetError::UntrustedCertificate { .. }) => {
                let (fp, why) = met.lock().unwrap_or_else(PoisonError::into_inner).clone().unwrap_or_default();
                Err(self.untrusted(&host, &fp, &why))
            }
            Err(e) => Err(e.to_string()),
        }
    }

    /// The error for a server certificate of `host` (fingerprint `fp`) the user never trusted:
    /// with the user there to ask, noted for the prompt ([`CallContext::refuse`]); else it names
    /// the fingerprint and how the user gets asked.
    #[cfg(not(target_arch = "wasm32"))]
    fn untrusted(&mut self, host: &str, fp: &str, why: &str) -> String {
        let shown = format!("the certificate of {host} (SHA-256 {fp}) is not one a public authority vouches for ({why})");
        match crate::permissions::cert_key(host, fp) {
            Some(key) if self.asking || self.denied.contains(&Request::value(Group::Certificate, key.clone())) => {
                format!("{shown}: {}", self.refuse(Request::value(Group::Certificate, key)))
            }
            _ => format!("{shown}, and the user hasn't trusted it; they are asked when a command they start from the plug-in's menu meets it"),
        }
    }

    /// `multipart: [{name, text} | {name, file, filename?, contentType?} | {name, base64,
    /// filename?, contentType?}]`: the form, its files opened (checked as `fs.readBytes` checks
    /// them) and its inline parts at most [`MAX_IO_BYTES`] together.
    #[cfg(not(target_arch = "wasm32"))]
    fn multipart(&mut self, v: &Value) -> Result<lcc_net::Multipart, String> {
        const E: &str = "http.request: `multipart` must be a list of {name, text} | {name, file, filename?, contentType?} | {name, base64, filename?, contentType?}";
        let parts = v.as_array().ok_or(E)?;
        if parts.len() > MAX_FORM_PARTS {
            return Err(format!("http.request: at most {MAX_FORM_PARTS} `multipart` parts"));
        }
        let mut form = lcc_net::Multipart::new();
        let mut inline = 0usize;
        for part in parts {
            let text = |k: &str| match part.get(k) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(s)) if s.chars().count() <= MAX_FORM_NAME => Ok(Some(s.as_str())),
                Some(_) => Err(format!("http.request: a part's `{k}` must be text of at most {MAX_FORM_NAME} characters")),
            };
            let name = text("name")?.filter(|n| !n.is_empty()).ok_or(E)?;
            let ct = text("contentType")?.unwrap_or("application/octet-stream");
            if let Some(value) = part.get("text") {
                let value = value.as_str().ok_or(E)?;
                inline = inline.saturating_add(value.len());
                form = form.text(name, value);
            } else if let Some(b64) = part.get("base64") {
                let b64 = b64.as_str().ok_or(E)?;
                if b64.len() > MAX_IO_BYTES / 3 * 4 + 4 {
                    return Err(format!("http.request: a part larger than {MAX_IO_BYTES} bytes (send a file as `file`)"));
                }
                let data = crate::b64::decode(b64)?;
                inline = inline.saturating_add(data.len());
                form = form.bytes(name, text("filename")?.unwrap_or("file"), ct, data);
            } else if let Some(path) = part.get("file") {
                let path = self.path(path.as_str().ok_or(E)?, false, true)?;
                let (f, len) = crate::safe_io::open_checked(&path).map_err(|e| format!("http.request: {}: {e}", path.display()))?;
                let shown = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
                form = form.reader(name, text("filename")?.unwrap_or(&shown), ct, Box::new(f), len);
            } else {
                return Err(E.into());
            }
            if inline > MAX_IO_BYTES {
                return Err(format!("http.request: the form's text and base64 parts are larger than {MAX_IO_BYTES} bytes (send files as `file`)"));
            }
        }
        Ok(form)
    }

    #[cfg(target_arch = "wasm32")]
    fn http(&mut self, _: &Value) -> Result<Value, String> {
        Err("http.request is not available in the web build".into())
    }
}

/// What the app found of `decl`, in the entry's order: on macOS by bundle id, and only the
/// entry's bundle ids.
fn installs(decl: &crate::ProgramDecl, mut found: Vec<crate::Found>) -> Vec<crate::Found> {
    if !decl.mac_bundle_ids.is_empty() && found.iter().any(|f| f.bundle_id.is_some()) {
        found.retain(|f| f.bundle_id.as_ref().is_some_and(|b| decl.mac_bundle_ids.contains(b)));
        found.sort_by_key(|f| decl.mac_bundle_ids.iter().position(|b| Some(b) == f.bundle_id.as_ref()));
    }
    found
}

fn denied(r: &Request) -> String {
    format!("permission `{r}` not granted to this plug-in")
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    /// A folder whose name isn't text is refused where a watch would keep it as another folder's name.
    #[test]
    fn a_watched_folder_must_be_kept_as_the_folder_it_is() {
        let plain = std::path::Path::new("/photos/\u{e9}t\u{e9}");
        assert_eq!(utf8_path("watch.start", plain).as_deref(), Ok("/photos/\u{e9}t\u{e9}"));
        let not_text = std::path::Path::new(std::ffi::OsStr::from_bytes(b"/photos/a\xffb"));
        let e = utf8_path("watch.start", not_text).unwrap_err();
        assert!(e.starts_with("watch.start: ") && e.contains("isn't valid text"), "{e}");
        let at_end = std::path::Path::new(std::ffi::OsStr::from_bytes(b"/photos/\xc3"));
        assert!(utf8_path("watch.start", at_end).is_err(), "a cut-off character");
    }
}
