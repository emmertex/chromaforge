//! Catalog writes a plug-in job holds: `metadata.setStandard` and `library.add` made inside a job
//! are kept in a [`Held`] list instead of reaching the catalog, and applied when the job ends, as
//! one undo step named after the command and the plug-in. A job that is cancelled or fails drops
//! them.
//!
//! The job's later calls still see what it holds: a `photo.inspect` (and the `title` and `keywords`
//! of a `catalog.query` row) shows a photo's metadata with the held edits made. A photo is held
//! with the metadata it had when the job first wrote it; at the end, a photo whose metadata is no
//! longer that (the user edited it meanwhile, or it left the library) is skipped and named.
//! A held edit reads each photo it names when it is held (`photo.inspect`, so a photo the job can't
//! read fails the call), to keep the metadata it is held against; the writes themselves are
//! checked against the catalog only at the end.
//!
//! Every other catalog write (`library.remove`, `library.import`, `develop.setCrop`,
//! `photo.virtualCopy`) and `program.start` is refused here ([`Holding`]), whatever host the job's
//! calls otherwise go to: the held list is the only way a job changes the catalog.
//!
//! What is held is bounded in memory: [`MAX_HELD_WRITES`] writes, [`MAX_HELD_BYTES`] of call
//! parameters, and [`MAX_HELD_TEXT_BYTES`] of text across the photos a held edit will write it to.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use lcc_catalog::{Meta, PhotoId};
#[cfg(test)]
use lcc_plugins::REFUSED_IN_A_JOB;
use lcc_plugins::{HostApi, refused_in_a_job};
use serde_json::{Value, json};

use super::library::{edit_meta, meta_edit_args};
use super::plugin_library::id_of;
use super::steps_since;
use crate::Session;

/// Most photo edits and added files one job may hold: a call that would pass it fails.
pub(super) const MAX_HELD_WRITES: usize = 10_000;
/// Most bytes of call parameters one job may hold.
pub(super) const MAX_HELD_BYTES: usize = 8 << 20;
/// Most bytes of text one job's held edits may write across photos: each photo a call names gets
/// its own copy of the call's text (a held edit keeps a full `Meta` per photo), so a call counts
/// its photos times the bytes of its fields other than `ids`. Well above real use (10,000 photos
/// with about 6 KB of text each); a caption of several MB for thousands of photos is refused.
pub(super) const MAX_HELD_TEXT_BYTES: usize = 64 << 20;

/// The bytes `v` serializes to, counted without building the text (`usize::MAX` if it can't be
/// serialized, which is then refused as too big).
fn json_len(v: &Value) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(b.len());
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut c = Count(0);
    serde_json::to_writer(&mut c, v).map_or(usize::MAX, |()| c.0)
}

/// The bytes of the fields of a `metadata.setStandard` call other than `ids`: what each photo of
/// the call is given.
fn text_per_photo(params: &Value) -> usize {
    params
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(k, _)| k.as_str() != "ids")
        .fold(0usize, |n, (k, v)| n.saturating_add(k.len()).saturating_add(json_len(v)))
}

/// `s` for a count other than one.
fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// Names the undo steps `s` made since `mark` as one step, `label`: none leave it be, one is
/// renamed, more are folded together. (`plugin_library::add` does the same for its own steps.)
pub(super) fn name_undo_steps(s: &mut Session, mark: u64, label: &str) {
    match steps_since(s, mark) {
        0 => {}
        1 => {
            if let Some(e) = s.undo.last_mut() {
                e.label = label.to_string();
            }
        }
        n => s.merge_undo(n, label),
    }
}

#[derive(Clone, Debug)]
enum Op {
    /// `metadata.setStandard`, as `photo.setMeta` takes it (`ids` are numbers; `params` keeps the
    /// fields, the ids are in `ids`).
    Meta { ids: Vec<u64>, params: Value },
    /// `library.add`, as `plugin_library::add` takes it.
    Add(Value),
}

/// What the held writes add up to ([`Held::room`]).
struct Totals {
    bytes: usize,
    text: usize,
}

/// A job's held writes, in the order they were made.
#[derive(Clone, Debug, Default)]
pub(super) struct Held {
    ops: Vec<Op>,
    /// Photo edits and added files held ([`MAX_HELD_WRITES`]).
    writes: usize,
    /// Bytes of call parameters held ([`MAX_HELD_BYTES`]).
    bytes: usize,
    /// Bytes of text the held edits write across photos ([`MAX_HELD_TEXT_BYTES`]).
    text: usize,
    /// Each edited photo's metadata when the job first wrote it.
    base: HashMap<u64, Meta>,
    /// Each edited photo's metadata with every held edit made: what the job's reads show.
    now: HashMap<u64, Meta>,
}

impl Held {
    /// How many writes are held.
    pub(super) fn len(&self) -> usize {
        self.writes
    }

    /// What holding `writes` more writes made with `params` would bring the totals to, or why not.
    /// `per_write`: the bytes of text each write puts on a photo (see [`MAX_HELD_TEXT_BYTES`]).
    fn room(&self, writes: usize, params: &Value, per_write: usize) -> Result<Totals, String> {
        let bytes = self.bytes.saturating_add(json_len(params));
        let text = self.text.saturating_add(writes.saturating_mul(per_write));
        if self.writes.saturating_add(writes) > MAX_HELD_WRITES {
            return Err(format!("a job can hold at most {MAX_HELD_WRITES} catalog writes; nothing was applied"));
        }
        if bytes > MAX_HELD_BYTES {
            return Err(format!("a job can hold at most {} MB of catalog writes; nothing was applied", MAX_HELD_BYTES >> 20));
        }
        if text > MAX_HELD_TEXT_BYTES {
            return Err(format!(
                "a job can hold at most {} MB of text across the photos it edits (this call would add {writes} photos x {per_write} bytes); \
                 use shorter text or edit fewer photos in one call; nothing was applied",
                MAX_HELD_TEXT_BYTES >> 20
            ));
        }
        Ok(Totals { bytes, text })
    }

    /// The metadata of photo `id` with the held edits made, if the job has edited it.
    fn current(&self, id: u64) -> Option<&Meta> {
        self.now.get(&id)
    }

    /// Shows the held edits in `reply`, the answer to a catalog read.
    fn overlay(&self, method: &str, reply: &mut Value) {
        if self.base.is_empty() {
            return;
        }
        match method {
            "photo.inspect" => {
                if let Some(m) = reply.get("id").and_then(Value::as_u64).and_then(|id| self.current(id))
                    && let Ok(v) = serde_json::to_value(m)
                {
                    reply["meta"] = v;
                }
            }
            "catalog.query" => {
                for row in reply.get_mut("photos").and_then(Value::as_array_mut).into_iter().flatten() {
                    if let Some(m) = row.get("id").and_then(Value::as_u64).and_then(|id| self.current(id)) {
                        row["title"] = json!(m.title);
                        row["keywords"] = json!(m.keywords);
                    }
                }
            }
            _ => {}
        }
    }
}

/// A host that holds its job's catalog writes, over the host `H` the job's calls otherwise go to.
/// It holds `metadata.setStandard` and `library.add` and refuses the other catalog writes and
/// `program.start` itself ([`lcc_plugins::REFUSED_IN_A_JOB`]), so the rule doesn't depend on
/// which host `H` is (the session's, for `wait: true`, or the job's own). Every [`HostApi`] method
/// is written out (the lint below), so one added later has to be forwarded or refused here.
pub(super) struct Holding<H> {
    pub(super) inner: H,
    pub(super) held: Held,
}

impl<H: HostApi> Holding<H> {
    pub(super) fn new(inner: H) -> Self {
        Holding { inner, held: Held::default() }
    }
}

#[deny(clippy::missing_trait_methods)]
impl<H: HostApi> HostApi for Holding<H> {
    fn catalog(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        let mut reply = self.inner.catalog(method, params)?;
        self.held.overlay(method, &mut reply);
        Ok(reply)
    }

    fn set_metadata(&mut self, params: &Value) -> Result<Value, String> {
        let mut params = super::plugins::standard_params(params)?;
        let args = meta_edit_args(&params).map_err(|e| e.to_string())?;
        let ids: Vec<u64> = params.get("ids").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64).collect();
        let totals = self.held.room(ids.len(), &params, text_per_photo(&params))?;
        // a photo is held as it is now: the end checks the user hasn't changed it since
        let mut base: Vec<(u64, Meta)> = Vec::new();
        let mut seen_now = std::collections::HashSet::new();
        for id in &ids {
            if self.held.base.contains_key(id) || !seen_now.insert(*id) {
                continue;
            }
            let seen = self
                .inner
                .catalog("photo.inspect", &json!({"id": id}))
                .map_err(|e| format!("metadata.setStandard: photo {id} can't be read, so its edit can't be held ({e})"))?;
            let meta = serde_json::from_value::<Meta>(seen.get("meta").cloned().unwrap_or_default())
                .map_err(|e| format!("metadata.setStandard: photo {id}'s metadata can't be read ({e})"))?;
            base.push((*id, meta));
        }
        for (id, meta) in base {
            self.held.now.insert(id, meta.clone());
            self.held.base.insert(id, meta);
        }
        for id in &ids {
            if let Some(m) = self.held.now.get_mut(id) {
                edit_meta(m, &params, args);
            }
        }
        self.held.writes += ids.len();
        self.held.bytes = totals.bytes;
        self.held.text = totals.text;
        // the ids are kept once, as numbers (the end writes the photos it keeps)
        if let Some(o) = params.as_object_mut() {
            o.remove("ids");
        }
        let changed = ids.len();
        self.held.ops.push(Op::Meta { ids, params });
        Ok(json!({"changed": changed, "held": true}))
    }

    fn library_add(&mut self, params: &Value) -> Result<Value, String> {
        params.get("path").and_then(Value::as_str).filter(|t| !t.is_empty()).ok_or("library.add: missing `path`")?;
        id_of(params.get("from"), "from").map_err(|e| format!("library.add: {e}"))?;
        let totals = self.held.room(1, params, 0)?;
        self.held.writes += 1;
        self.held.bytes = totals.bytes;
        self.held.ops.push(Op::Add(params.clone()));
        Ok(json!({"held": true}))
    }

    // the catalog writes a job doesn't hold, and program.start: refused here, not forwarded

    fn library_remove(&mut self, _: &Value) -> Result<Value, String> {
        Err(refused_in_a_job("library.remove"))
    }

    fn library_import(&mut self, _: &Value) -> Result<Value, String> {
        Err(refused_in_a_job("library.import"))
    }

    fn photo_pixels(&mut self, photo: &str, long_edge: u32) -> Result<Value, String> {
        self.inner.photo_pixels(photo, long_edge)
    }

    fn set_crop(&mut self, _: &str, _: [f64; 4], _: Option<f64>) -> Result<Value, String> {
        Err(refused_in_a_job("develop.setCrop"))
    }

    fn virtual_copy(&mut self, _: &str, _: Option<&str>) -> Result<Value, String> {
        Err(refused_in_a_job("photo.virtualCopy"))
    }

    fn find_program(&mut self, program: &lcc_plugins::ProgramDecl) -> Vec<lcc_plugins::Found> {
        self.inner.find_program(program)
    }

    fn start_program(&mut self, _: lcc_plugins::StartRequest) -> Result<(), String> {
        Err(refused_in_a_job("program.start"))
    }

    // everything else is the job's own host's, as without the hold

    fn copy_file(&mut self, req: &lcc_plugins::CopyRequest, tick: &mut dyn FnMut(u64) -> bool) -> Result<u64, String> {
        self.inner.copy_file(req, tick)
    }

    fn secret(&mut self, req: &lcc_plugins::SecretRequest) -> Result<Value, String> {
        self.inner.secret(req)
    }

    fn spawn_job(&mut self, req: lcc_plugins::SpawnRequest) -> Result<Value, String> {
        self.inner.spawn_job(req)
    }

    fn run_program(&mut self, run: lcc_plugins::StartRequest, stop: &mut dyn FnMut() -> bool) -> Result<lcc_plugins::Ran, String> {
        self.inner.run_program(run, stop)
    }

    fn write_dng(&mut self, req: &lcc_plugins::DngRequest) -> Result<u64, String> {
        self.inner.write_dng(req)
    }

    fn waiting(&mut self) {
        self.inner.waiting();
    }

    fn sftp_host_key(&mut self, host: &str, port: u16) -> Result<String, String> {
        self.inner.sftp_host_key(host, port)
    }

    fn sftp_open(
        &mut self,
        target: &lcc_plugins::sftp::SftpTarget,
    ) -> Result<Box<dyn lcc_plugins::sftp::SftpConn>, lcc_plugins::sftp::SftpOpenError> {
        self.inner.sftp_open(target)
    }

    fn sftp_server(&mut self, name: &str, login: bool) -> Result<lcc_plugins::sftp::SavedServer, String> {
        self.inner.sftp_server(name, login)
    }

    fn print_printers(&mut self, server: &str) -> Result<Value, String> {
        self.inner.print_printers(server)
    }

    fn print_info(&mut self, printer: &lcc_plugins::print::PrintTarget) -> Result<Value, lcc_plugins::print::PrintFailure> {
        self.inner.print_info(printer)
    }

    fn print_send(
        &mut self,
        printer: &lcc_plugins::print::PrintTarget,
        job: &lcc_plugins::print::PrintJob,
    ) -> Result<Value, lcc_plugins::print::PrintFailure> {
        self.inner.print_send(printer, job)
    }

    fn print_status(&mut self, printer: &lcc_plugins::print::PrintTarget, job: i32) -> Result<Value, lcc_plugins::print::PrintFailure> {
        self.inner.print_status(printer, job)
    }
}

/// Held writes on their way to the session's thread ([`super::plugins::Relayed::ApplyHeld`]).
pub(super) type Handoff = Arc<Mutex<Option<(Held, String)>>>;

pub(super) fn handoff(held: Held, label: String) -> Handoff {
    Arc::new(Mutex::new(Some((held, label))))
}

/// Applies the writes in `slot` to `s`, as [`apply`] does.
pub(super) fn apply_handoff(s: &mut Session, slot: &Handoff) -> Result<Value, String> {
    let taken = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
    let (held, label) = taken.ok_or("the held writes were already applied")?;
    Ok(apply(s, held, &label))
}

/// Why a held write to a photo is not applied.
const CHANGED: &str = "it changed after the job first wrote it";
const LEFT: &str = "it is no longer in the library";

/// The photos the end skipped, each once, with why.
#[derive(Default)]
struct Skipped {
    seen: HashSet<u64>,
    rows: Vec<Value>,
}

impl Skipped {
    fn add(&mut self, id: u64, why: &str) {
        if self.seen.insert(id) {
            self.rows.push(json!({"photo": id.to_string(), "why": why}));
        }
    }
}

/// Applies `held` to `s` as one undo step named `label`. A photo changed since the job first wrote
/// it, or gone from the library, is skipped, and a write that fails doesn't stop the others (the
/// undo step is one, the writes are not all-or-nothing). → `{applied, skipped: [{photo, why}],
/// failed: [text], note}`
pub(super) fn apply(s: &mut Session, held: Held, label: &str) -> Value {
    // photos to leave alone, with why
    let left_alone: HashMap<u64, &str> = held
        .base
        .iter()
        .filter_map(|(id, seen)| match s.catalog.photo(PhotoId(*id)) {
            None => Some((*id, LEFT)),
            Some(ph) if !ph.in_library() => Some((*id, LEFT)),
            Some(ph) if ph.meta != *seen => Some((*id, CHANGED)),
            Some(_) => None,
        })
        .collect();
    let mark = s.undo_mark();
    let (mut applied, mut failed) = (0usize, Vec::<String>::new());
    let mut skipped = Skipped::default();
    for op in held.ops {
        match op {
            Op::Meta { ids, params } => {
                let (keep, left): (Vec<u64>, Vec<u64>) = ids.into_iter().partition(|id| !left_alone.contains_key(id));
                for id in left {
                    skipped.add(id, left_alone.get(&id).copied().unwrap_or(CHANGED));
                }
                if keep.is_empty() {
                    continue;
                }
                let mut p = params;
                p["ids"] = json!(keep);
                match s.execute("photo.setMeta", &p) {
                    Ok(_) => applied += keep.len(),
                    Err(e) => failed.push(format!("metadata.setStandard: {e}")),
                }
            }
            Op::Add(p) => {
                let from = id_of(p.get("from"), "from").unwrap_or(0);
                if let Some(why) = left_alone.get(&from) {
                    skipped.add(from, why);
                    continue;
                }
                match super::plugin_library::add(s, &p) {
                    Ok(_) => applied += 1,
                    Err(e) => failed.push(format!("library.add: {e}")),
                }
            }
        }
    }
    name_undo_steps(s, mark, label);
    let mut note = format!("{applied} held catalog write{} applied", plural(applied));
    if !skipped.rows.is_empty() {
        let names: Vec<String> = skipped.rows.iter().filter_map(|v| v["photo"].as_str().map(str::to_string)).collect();
        note.push_str(&format!("; skipped {} photo{} that changed or left the library ({})", names.len(), plural(names.len()), names.join(", ")));
    }
    if !failed.is_empty() {
        note.push_str(&format!("; {} failed: {}", failed.len(), failed.join("; ")));
    }
    json!({"applied": applied, "skipped": skipped.rows, "failed": failed, "note": note})
}

/// What a job that ends without applying says about the writes it held (`n` of them).
pub(super) fn discarded(n: usize) -> Value {
    json!({"applied": 0, "discarded": n, "note": format!("{n} held catalog write{} not applied", if n == 1 { " was" } else { "s were" })})
}

/// Calls each catalog write and program start a job is refused ([`lcc_plugins::REFUSED_IN_A_JOB`]) on `host`,
/// with arguments that would succeed if they got through: `(method, the host's answer)`. `start`
/// is a run for `program.start` ([`start_request`]). For the tests of every host a job's calls go to.
#[cfg(test)]
pub(super) fn refused_calls(host: &mut dyn HostApi, start: lcc_plugins::StartRequest) -> Vec<(&'static str, Result<(), String>)> {
    let mut start = Some(start);
    REFUSED_IN_A_JOB
        .iter()
        .map(|m| {
            let r = match *m {
                "library.remove" => host.library_remove(&json!({"ids": ["1"]})).map(|_| ()),
                "library.import" => host.library_import(&json!({"paths": ["/nowhere/a.jpg"]})).map(|_| ()),
                "develop.setCrop" => host.set_crop("1", [0.0, 0.0, 1.0, 1.0], None).map(|_| ()),
                "photo.virtualCopy" => host.virtual_copy("1", None).map(|_| ()),
                "program.start" => match start.take() {
                    Some(req) => host.start_program(req),
                    None => Err("no run left to start".into()),
                },
                other => Err(format!("REFUSED_IN_A_JOB names {other}, which refused_calls doesn't call")),
            };
            (*m, r)
        })
        .collect()
}

/// A run of a program the session's (recording) desktop finds, in a folder under `root`, as
/// `program.start` is asked for it (tests).
#[cfg(test)]
pub(super) fn start_request(s: &mut Session, root: &std::path::Path, plugin: &str) -> lcc_plugins::StartRequest {
    let decl: lcc_plugins::ProgramDecl = serde_json::from_value(
        json!({"id": "conv", "name": "Converter", "linuxExe": "conv", "windowsExe": "conv.exe", "macBundleIds": ["org.example.conv"]}),
    )
    .unwrap();
    s.desktop = std::sync::Arc::new(crate::desktop::Recorder::default());
    let found = super::plugins::SessionHost(s).find_program(&decl).remove(0);
    lcc_plugins::StartRequest {
        plugin: plugin.into(),
        plugin_name: "Test held".into(),
        program: decl,
        found,
        args: vec![],
        dir: lcc_plugins::RunDir::create(root).unwrap(),
        reservation: lcc_plugins::Reservation::take(plugin, "conv").unwrap(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::plugins::{SessionHost, standard_params};
    use super::*;

    fn holding(s: &mut Session) -> Holding<SessionHost<'_>> {
        Holding::new(SessionHost(s))
    }

    fn first_ids(s: &mut Session, n: usize) -> Vec<u64> {
        s.visible_cloned().iter().take(n).map(|p| p.0).collect()
    }

    fn title_of(s: &Session, id: u64) -> String {
        s.catalog.photo(PhotoId(id)).map(|p| p.meta.title.clone()).unwrap_or_default()
    }

    /// Every host method answers `Ok` and records that it was reached, so a write that gets
    /// through a [`Holding`] shows.
    #[derive(Default)]
    struct Probe {
        calls: Vec<&'static str>,
    }

    impl HostApi for Probe {
        fn catalog(&mut self, _: &str, _: &Value) -> Result<Value, String> {
            self.calls.push("catalog");
            Ok(json!({}))
        }
        fn set_metadata(&mut self, _: &Value) -> Result<Value, String> {
            self.calls.push("set_metadata");
            Ok(json!({}))
        }
        fn library_add(&mut self, _: &Value) -> Result<Value, String> {
            self.calls.push("library_add");
            Ok(json!({}))
        }
        fn library_remove(&mut self, _: &Value) -> Result<Value, String> {
            self.calls.push("library_remove");
            Ok(json!({}))
        }
        fn library_import(&mut self, _: &Value) -> Result<Value, String> {
            self.calls.push("library_import");
            Ok(json!({}))
        }
        fn photo_pixels(&mut self, _: &str, _: u32) -> Result<Value, String> {
            self.calls.push("photo_pixels");
            Ok(json!({}))
        }
        fn set_crop(&mut self, _: &str, _: [f64; 4], _: Option<f64>) -> Result<Value, String> {
            self.calls.push("set_crop");
            Ok(json!({}))
        }
        fn virtual_copy(&mut self, _: &str, _: Option<&str>) -> Result<Value, String> {
            self.calls.push("virtual_copy");
            Ok(json!({}))
        }
        fn find_program(&mut self, _: &lcc_plugins::ProgramDecl) -> Vec<lcc_plugins::Found> {
            self.calls.push("find_program");
            vec![]
        }
        fn start_program(&mut self, _: lcc_plugins::StartRequest) -> Result<(), String> {
            self.calls.push("start_program");
            Ok(())
        }
        fn copy_file(&mut self, _: &lcc_plugins::CopyRequest, _: &mut dyn FnMut(u64) -> bool) -> Result<u64, String> {
            self.calls.push("copy_file");
            Ok(0)
        }
        fn secret(&mut self, _: &lcc_plugins::SecretRequest) -> Result<Value, String> {
            self.calls.push("secret");
            Ok(Value::Null)
        }
        fn spawn_job(&mut self, _: lcc_plugins::SpawnRequest) -> Result<Value, String> {
            self.calls.push("spawn_job");
            Ok(json!({}))
        }
        fn run_program(&mut self, _: lcc_plugins::StartRequest, _: &mut dyn FnMut() -> bool) -> Result<lcc_plugins::Ran, String> {
            self.calls.push("run_program");
            Err("probe: no run".into())
        }
        fn write_dng(&mut self, _: &lcc_plugins::DngRequest) -> Result<u64, String> {
            self.calls.push("write_dng");
            Ok(0)
        }
        fn waiting(&mut self) {
            self.calls.push("waiting");
        }
        fn sftp_host_key(&mut self, _: &str, _: u16) -> Result<String, String> {
            self.calls.push("sftp_host_key");
            Ok(String::new())
        }
        fn sftp_open(&mut self, _: &lcc_plugins::sftp::SftpTarget) -> Result<Box<dyn lcc_plugins::sftp::SftpConn>, lcc_plugins::sftp::SftpOpenError> {
            self.calls.push("sftp_open");
            Err(lcc_plugins::sftp::SftpOpenError::Failed("probe".into()))
        }
        fn sftp_server(&mut self, _: &str, _: bool) -> Result<lcc_plugins::sftp::SavedServer, String> {
            self.calls.push("sftp_server");
            Err("probe".into())
        }
        fn print_printers(&mut self, _: &str) -> Result<Value, String> {
            self.calls.push("print_printers");
            Ok(json!({}))
        }
        fn print_info(&mut self, _: &lcc_plugins::print::PrintTarget) -> Result<Value, lcc_plugins::print::PrintFailure> {
            self.calls.push("print_info");
            Ok(json!({}))
        }
        fn print_send(
            &mut self,
            _: &lcc_plugins::print::PrintTarget,
            _: &lcc_plugins::print::PrintJob,
        ) -> Result<Value, lcc_plugins::print::PrintFailure> {
            self.calls.push("print_send");
            Ok(json!({}))
        }
        fn print_status(&mut self, _: &lcc_plugins::print::PrintTarget, _: i32) -> Result<Value, lcc_plugins::print::PrintFailure> {
            self.calls.push("print_status");
            Ok(json!({}))
        }
    }

    /// A call's text is written to every photo it names, so the held text counts photos times
    /// bytes: 10,000 photos and a 2 MB caption (20 GB once held) is refused before anything is
    /// read or copied, while the same caption for a few photos is held. The cap is crossed exactly
    /// at [`MAX_HELD_TEXT_BYTES`], and counts across calls.
    #[test]
    fn a_held_edits_text_is_counted_for_every_photo_it_names() {
        let mut s = Session::with_demo();
        let id = first_ids(&mut s, 1)[0];
        let mut h = holding(&mut s);
        let e = h.set_metadata(&json!({"ids": vec![id; MAX_HELD_WRITES], "caption": "x".repeat(2 << 20)})).unwrap_err();
        assert!(e.contains("MB of text") && e.contains("nothing was applied"), "{e}");
        assert_eq!((h.held.len(), h.held.text, h.held.bytes), (0, 0, 0), "a refused call holds nothing");
        assert!(h.held.base.is_empty() && h.held.now.is_empty(), "and read nothing");
        // a few photos with the same caption are fine: 4 x 2 MB
        h.set_metadata(&json!({"ids": vec![id; 4], "caption": "x".repeat(2 << 20)})).unwrap();

        // exactly at the cap: 64 photos x 1 MiB (the key and the quotes are part of the 1 MiB)
        let per = MAX_HELD_TEXT_BYTES / 64;
        let caption = |n: usize| "x".repeat(per - "caption".len() - 2 + n);
        let mut h = holding(&mut s);
        h.set_metadata(&json!({"ids": vec![id; 64], "caption": caption(0)})).unwrap();
        assert_eq!(h.held.text, MAX_HELD_TEXT_BYTES);
        // across calls: one more photo's few bytes is over
        let e = h.set_metadata(&json!({"ids": [id], "title": "t"})).unwrap_err();
        assert!(e.contains("MB of text"), "{e}");
        let mut h = holding(&mut s);
        // one byte more per photo is over
        let e = h.set_metadata(&json!({"ids": vec![id; 64], "caption": caption(1)})).unwrap_err();
        assert!(e.contains("MB of text"), "{e}");
        assert_eq!(h.held.len(), 0);
    }

    /// The write and parameter caps are crossed at exactly their value: that many is held, one more
    /// is not.
    #[test]
    fn the_write_and_parameter_caps_hold_at_their_value_and_refuse_one_past_it() {
        let mut s = Session::with_demo();
        let id = first_ids(&mut s, 1)[0];
        let mut h = holding(&mut s);
        h.set_metadata(&json!({"ids": vec![id; MAX_HELD_WRITES], "title": "x"})).unwrap();
        assert_eq!(h.held.len(), MAX_HELD_WRITES);
        let e = h.set_metadata(&json!({"ids": [id], "title": "y"})).unwrap_err();
        assert!(e.contains("at most") && e.contains("writes"), "{e}");
        assert_eq!(h.held.len(), MAX_HELD_WRITES, "the refused call added nothing");

        // the parameters: a call whose serialized form is exactly MAX_HELD_BYTES
        let empty = standard_params(&json!({"ids": [id], "caption": ""})).unwrap();
        let room = MAX_HELD_BYTES - json_len(&empty);
        let mut h = holding(&mut s);
        h.set_metadata(&json!({"ids": [id], "caption": "x".repeat(room)})).unwrap();
        assert_eq!(h.held.bytes, MAX_HELD_BYTES);
        let mut h = holding(&mut s);
        let e = h.set_metadata(&json!({"ids": [id], "caption": "x".repeat(room + 1)})).unwrap_err();
        assert!(e.contains("at most") && e.contains("MB of catalog writes"), "{e}");
        assert_eq!(h.held.len(), 0);
    }

    /// A value `photo.setMeta` would drop without saying so is refused, naming the field; `null`
    /// and the right types pass.
    #[test]
    fn a_standard_field_of_the_wrong_type_is_refused() {
        for (field, value) in
            [("title", json!(5)), ("caption", json!(["a"])), ("keywords", json!(7)), ("addKeywords", json!(["a", 7])), ("removeKeywords", json!({}))]
        {
            let mut p = json!({"ids": [1]});
            p[field] = value;
            let e = standard_params(&p).unwrap_err();
            assert!(e.contains(field), "{e}");
        }
        assert!(standard_params(&json!({"ids": [1], "title": null, "keywords": "a, b", "addKeywords": ["c"], "gps": [1.0, 2.0]})).is_ok());
    }

    /// A photo that left the library (Recently Deleted, or purged) before the job ended is skipped
    /// and named, and its held write is not applied; the others are.
    #[test]
    fn a_photo_that_left_the_library_is_skipped_and_named() {
        let mut s = Session::with_demo();
        let ids = first_ids(&mut s, 3);
        let mut h = holding(&mut s);
        h.set_metadata(&json!({"ids": ids.iter().map(u64::to_string).collect::<Vec<_>>(), "title": "From the job"})).unwrap();
        let held = h.held;
        s.execute("photo.delete", &json!({"ids": [ids[0]]})).unwrap();
        let purge = s.catalog.delete_photos_permanently_ops(&[PhotoId(ids[1])]);
        s.commit("Purge", purge).unwrap();
        assert!(s.catalog.photo(PhotoId(ids[1])).is_none(), "the second photo is gone altogether");
        let r = apply(&mut s, held, "Go Far (Job Test)");
        assert_eq!(r["applied"], 1, "{r}");
        let named: Vec<&str> = r["skipped"].as_array().unwrap().iter().filter_map(|v| v["photo"].as_str()).collect();
        assert_eq!(named, [ids[0].to_string(), ids[1].to_string()].iter().map(String::as_str).collect::<Vec<_>>(), "{r}");
        assert!(r["skipped"][0]["why"].as_str().is_some_and(|w| w.contains("library")), "{r}");
        assert_ne!(title_of(&s, ids[0]), "From the job", "a photo in Recently Deleted is left alone");
        assert_eq!(title_of(&s, ids[2]), "From the job");
    }

    /// A photo written by several held calls and then changed by the user is skipped, and named,
    /// once.
    #[test]
    fn a_photo_written_twice_and_then_changed_is_named_once() {
        let mut s = Session::with_demo();
        let ids = first_ids(&mut s, 2);
        let mut h = holding(&mut s);
        for t in ["one", "two", "three"] {
            h.set_metadata(&json!({"ids": [ids[0].to_string(), ids[1].to_string()], "title": t})).unwrap();
        }
        let held = h.held;
        s.execute("photo.setMeta", &json!({"ids": [ids[0]], "caption": "The user's own"})).unwrap();
        let r = apply(&mut s, held, "Go Far (Job Test)");
        assert_eq!(r["skipped"].as_array().map(Vec::len), Some(1), "{r}");
        assert_eq!(r["applied"], 3, "the other photo, three times: {r}");
        assert!(r["note"].as_str().is_some_and(|n| n.contains("skipped 1 photo ")), "{r}");
    }

    /// A held `library.add` from a photo the user changed is skipped with that photo's edits, not
    /// attempted.
    #[test]
    fn a_held_add_from_a_changed_photo_is_skipped() {
        let mut s = Session::with_demo();
        let ids = first_ids(&mut s, 1);
        let mut h = holding(&mut s);
        h.set_metadata(&json!({"ids": [ids[0].to_string()], "title": "From the job"})).unwrap();
        h.library_add(&json!({"path": "/a/b.jpg", "from": ids[0].to_string()})).unwrap();
        let held = h.held;
        s.execute("photo.setMeta", &json!({"ids": [ids[0]], "caption": "The user's own"})).unwrap();
        let r = apply(&mut s, held, "Go Far (Job Test)");
        assert_eq!((r["applied"].clone(), r["failed"].clone()), (json!(0), json!([])), "{r}");
        assert_eq!(r["skipped"].as_array().map(Vec::len), Some(1), "{r}");
    }

    /// The job's host refuses the catalog writes it doesn't hold, and `program.start`, whichever
    /// host it is over: the session's (`wait: true`) or any other. What a plug-in is told names the
    /// method.
    #[test]
    fn a_holding_host_refuses_every_write_it_doesnt_hold_whatever_it_is_over() {
        let mut s = Session::with_demo();
        let root = lcc_testkit::TempDir::new("lcc-engine-held-refuse");
        let id = first_ids(&mut s, 1)[0];
        let before = s.catalog.photos().filter(|p| p.in_library()).count();

        let start = start_request(&mut s, &root, "test.held.probe");
        let mut over_a_probe = Holding::new(Probe::default());
        let answers = refused_calls(&mut over_a_probe, start);
        assert_eq!(answers.iter().map(|(m, _)| *m).collect::<Vec<_>>(), REFUSED_IN_A_JOB);
        for (m, r) in &answers {
            assert_eq!(r.as_ref().err(), Some(&refused_in_a_job(m)), "{m}: the same words as the plug-in's own call gets");
        }
        assert!(over_a_probe.inner.calls.is_empty(), "none reached the host under the hold: {:?}", over_a_probe.inner.calls);

        let start = start_request(&mut s, &root, "test.held.session");
        let answers = {
            let mut over_the_session = holding(&mut s);
            refused_calls(&mut over_the_session, start)
        };
        for (m, r) in &answers {
            assert!(r.as_ref().err().is_some_and(|e| e.contains(m)), "{m}: {r:?}");
        }
        // with real arguments, on the session's host: the photo is still there
        let mut over_the_session = holding(&mut s);
        let e = over_the_session.library_remove(&json!({"ids": [id.to_string()]})).unwrap_err();
        assert!(e.contains("library.remove"), "{e}");
        assert_eq!(s.catalog.photos().filter(|p| p.in_library()).count(), before, "the catalog is untouched");
        assert!(s.catalog.photo(PhotoId(id)).is_some_and(|p| p.in_library()));
    }

    /// Everything a job's calls use but the held writes goes to the host under the hold, and the two
    /// held writes don't (a missing forward would fall to the trait's "not available").
    #[test]
    fn a_holding_host_forwards_everything_else_and_holds_the_two_writes() {
        use lcc_plugins::{CopyRequest, DngRequest, SecretOp, SecretRequest, SpawnRequest, print, sftp};
        let mut s = Session::with_demo();
        let root = lcc_testkit::TempDir::new("lcc-engine-held-forward");
        let mut h = Holding::new(Probe::default());
        let target = print::PrintTarget { uri: "ipp://p.local/".into(), host: "p.local".into(), pins: vec![] };
        let decl: lcc_plugins::ProgramDecl = serde_json::from_value(json!({"id": "conv", "name": "C", "linuxExe": "conv"})).unwrap();
        let _ = h.catalog("keyword.list", &json!({}));
        let _ = h.photo_pixels("1", 100);
        let _ = h.find_program(&decl);
        let _ = h.copy_file(&CopyRequest { from: "/a".into(), to: "/b".into(), expect_hash: None, overwrite: false }, &mut |_| true);
        let _ = h.secret(&SecretRequest { plugin: "p".into(), name: "n".into(), op: SecretOp::Get });
        let _ = h.spawn_job(SpawnRequest { plugin: "p".into(), plugin_name: "P".into(), label: "l".into(), request: json!({}) });
        let _ = h.run_program(start_request(&mut s, &root, "test.held.forward"), &mut || false);
        let _ = h.write_dng(&DngRequest { from: "/a".into(), out: "/b.dng".into() });
        h.waiting();
        let _ = h.sftp_host_key("h", 22);
        let _ = h.sftp_open(&sftp::SftpTarget {
            host: "h".into(),
            port: 22,
            user: "u".into(),
            login: sftp::SftpLogin::Password("x".into()),
            pins: vec![],
        });
        let _ = h.sftp_server("n", false);
        let _ = h.print_printers("h");
        let _ = h.print_info(&target);
        let job =
            print::PrintJob { name: "j".into(), format: "application/pdf", copies: 1, options: print::PrintOptions::default(), document: vec![] };
        let _ = h.print_send(&target, &job);
        let _ = h.print_status(&target, 1);
        assert_eq!(
            h.inner.calls,
            [
                "catalog",
                "photo_pixels",
                "find_program",
                "copy_file",
                "secret",
                "spawn_job",
                "run_program",
                "write_dng",
                "waiting",
                "sftp_host_key",
                "sftp_open",
                "sftp_server",
                "print_printers",
                "print_info",
                "print_send",
                "print_status"
            ]
        );
        // the held writes stay in the hold: a library.add is held (shape only), a setStandard needs a readable photo
        let mut h = Holding::new(Probe::default());
        h.library_add(&json!({"path": "/a/b.jpg", "from": "1"})).unwrap();
        assert_eq!(h.held.len(), 1);
        assert!(h.inner.calls.is_empty(), "held, not made: {:?}", h.inner.calls);
    }

    /// A held edit of a photo the job can't read fails the call, naming the photo.
    #[test]
    fn a_held_edit_of_an_unknown_photo_fails_naming_it() {
        let mut s = Session::with_demo();
        let mut h = holding(&mut s);
        let e = h.set_metadata(&json!({"ids": ["999999999"], "title": "x"})).unwrap_err();
        assert!(e.contains("999999999") && e.contains("can't be read"), "{e}");
        assert_eq!(h.held.len(), 0);
    }

    /// What the job first saw of a photo (through `photo.inspect`) is equal to the photo as it is,
    /// for every photo of the demo catalog: if a field didn't round-trip, every photo would look
    /// changed and no held write would be applied.
    #[test]
    fn a_photos_metadata_round_trips_through_inspect_so_an_untouched_photo_is_not_skipped() {
        let mut s = Session::with_demo();
        let all: Vec<u64> = s.catalog.photos().map(|p| p.id.0).collect();
        assert!(!all.is_empty());
        for id in all {
            let seen = s.execute("photo.inspect", &json!({"id": id})).unwrap();
            let meta: Meta = serde_json::from_value(seen["meta"].clone()).unwrap();
            assert_eq!(Some(&meta), s.catalog.photo(PhotoId(id)).map(|p| &p.meta), "photo {id}");
        }
    }
}
