//! Catalog writes a plug-in job holds: `metadata.setStandard` and `library.add` made inside a job
//! are kept in a [`Held`] list instead of reaching the catalog, and applied when the job ends, as
//! one undo step named after the command and the plug-in. A job that is cancelled or fails drops
//! them.
//!
//! The job's later calls still see what it holds: a `photo.inspect` (and the `title` and `keywords`
//! of a `catalog.query` row) shows a photo's metadata with the held edits made. A photo is held
//! with the metadata it had when the job first wrote it; at the end, a photo whose metadata is no
//! longer that (the user edited it meanwhile, or it left the library) is skipped and named.
//! Nothing a job holds is checked against the catalog until then, beyond the call's own shape.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use lcc_catalog::{Meta, PhotoId};
use lcc_plugins::HostApi;
use serde_json::{Value, json};

use super::library::{edit_meta, meta_edit_args};
use super::plugin_library::id_of;
use super::steps_since;
use crate::Session;

/// Most photo edits and added files one job may hold: a call that would pass it fails.
pub(super) const MAX_HELD_WRITES: usize = 10_000;
/// Most bytes of call parameters one job may hold.
pub(super) const MAX_HELD_BYTES: usize = 8 << 20;

#[derive(Clone, Debug)]
enum Op {
    /// `metadata.setStandard`, as `photo.setMeta` takes it (`ids` are numbers).
    Meta { ids: Vec<u64>, params: Value },
    /// `library.add`, as `plugin_library::add` takes it.
    Add(Value),
}

/// A job's held writes, in the order they were made.
#[derive(Clone, Debug, Default)]
pub(super) struct Held {
    ops: Vec<Op>,
    /// Photo edits and added files held ([`MAX_HELD_WRITES`]).
    writes: usize,
    bytes: usize,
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

    fn room(&self, writes: usize, params: &Value) -> Result<usize, String> {
        let bytes = self.bytes.saturating_add(params.to_string().len());
        if self.writes.saturating_add(writes) > MAX_HELD_WRITES {
            return Err(format!("a job can hold at most {MAX_HELD_WRITES} catalog writes; nothing was applied"));
        }
        if bytes > MAX_HELD_BYTES {
            return Err(format!("a job can hold at most {} MB of catalog writes; nothing was applied", MAX_HELD_BYTES >> 20));
        }
        Ok(bytes)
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
pub(super) struct Holding<H> {
    pub(super) inner: H,
    pub(super) held: Held,
}

impl<H: HostApi> Holding<H> {
    pub(super) fn new(inner: H) -> Self {
        Holding { inner, held: Held::default() }
    }
}

impl<H: HostApi> HostApi for Holding<H> {
    fn catalog(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        let mut reply = self.inner.catalog(method, params)?;
        self.held.overlay(method, &mut reply);
        Ok(reply)
    }

    fn set_metadata(&mut self, params: &Value) -> Result<Value, String> {
        let params = super::plugins::standard_params(params)?;
        let args = meta_edit_args(&params).map_err(|e| e.to_string())?;
        let ids: Vec<u64> = params.get("ids").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64).collect();
        let bytes = self.held.room(ids.len(), &params)?;
        // a photo is held as it is now: the end checks the user hasn't changed it since
        let mut base: Vec<(u64, Meta)> = Vec::new();
        let mut seen_now = std::collections::HashSet::new();
        for id in &ids {
            if self.held.base.contains_key(id) || !seen_now.insert(*id) {
                continue;
            }
            let seen = self.inner.catalog("photo.inspect", &json!({"id": id}))?;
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
        self.held.bytes = bytes;
        self.held.ops.push(Op::Meta { ids: ids.clone(), params });
        Ok(json!({"changed": ids.len(), "held": true}))
    }

    fn library_add(&mut self, params: &Value) -> Result<Value, String> {
        params.get("path").and_then(Value::as_str).filter(|t| !t.is_empty()).ok_or("library.add: missing `path`")?;
        id_of(params.get("from"), "from").map_err(|e| format!("library.add: {e}"))?;
        let bytes = self.held.room(1, params)?;
        self.held.writes += 1;
        self.held.bytes = bytes;
        self.held.ops.push(Op::Add(params.clone()));
        Ok(json!({"held": true}))
    }

    fn library_remove(&mut self, params: &Value) -> Result<Value, String> {
        self.inner.library_remove(params)
    }

    fn photo_pixels(&mut self, photo: &str, long_edge: u32) -> Result<Value, String> {
        self.inner.photo_pixels(photo, long_edge)
    }

    fn set_crop(&mut self, photo: &str, rect: [f64; 4], angle: Option<f64>) -> Result<Value, String> {
        self.inner.set_crop(photo, rect, angle)
    }

    fn virtual_copy(&mut self, photo: &str, name: Option<&str>) -> Result<Value, String> {
        self.inner.virtual_copy(photo, name)
    }

    fn find_program(&mut self, program: &lcc_plugins::ProgramDecl) -> Vec<lcc_plugins::Found> {
        self.inner.find_program(program)
    }

    fn start_program(&mut self, run: lcc_plugins::StartRequest) -> Result<(), String> {
        self.inner.start_program(run)
    }

    // everything else is the job's own host's, as without the hold

    fn library_import(&mut self, params: &Value) -> Result<Value, String> {
        self.inner.library_import(params)
    }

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

/// Applies `held` to `s` as one undo step named `label`. A photo changed since the job first wrote
/// it is skipped, and a write that fails doesn't stop the others. → `{applied, skipped: [{photo,
/// why}], failed: [text], note}`
pub(super) fn apply(s: &mut Session, held: Held, label: &str) -> Value {
    let changed: Vec<u64> = held
        .base
        .iter()
        .filter(|(id, seen)| s.catalog.photo(PhotoId(**id)).is_none_or(|ph| !ph.in_library() || ph.meta != **seen))
        .map(|(id, _)| *id)
        .collect();
    let mark = s.undo_mark();
    let (mut applied, mut skipped, mut failed) = (0usize, Vec::<Value>::new(), Vec::<String>::new());
    let skip = |id: u64, skipped: &mut Vec<Value>| {
        if !skipped.iter().any(|v| v["photo"] == id) {
            skipped.push(json!({"photo": id.to_string(), "why": "it changed after the job first wrote it"}));
        }
    };
    for op in held.ops {
        match op {
            Op::Meta { ids, params, .. } => {
                let (keep, left): (Vec<u64>, Vec<u64>) = ids.into_iter().partition(|id| !changed.contains(id));
                for id in left {
                    skip(id, &mut skipped);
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
                if changed.contains(&from) {
                    skip(from, &mut skipped);
                    continue;
                }
                match super::plugin_library::add(s, &p) {
                    Ok(_) => applied += 1,
                    Err(e) => failed.push(format!("library.add: {e}")),
                }
            }
        }
    }
    match steps_since(s, mark) {
        0 | 1 => {
            if steps_since(s, mark) == 1
                && let Some(e) = s.undo.last_mut()
            {
                e.label = label.to_string();
            }
        }
        n => s.merge_undo(n, label),
    }
    let mut note = format!("{applied} held catalog write{} applied", if applied == 1 { "" } else { "s" });
    if !skipped.is_empty() {
        let names: Vec<String> = skipped.iter().filter_map(|v| v["photo"].as_str().map(str::to_string)).collect();
        note.push_str(&format!("; skipped {} changed photo{} ({})", names.len(), if names.len() == 1 { "" } else { "s" }, names.join(", ")));
    }
    if !failed.is_empty() {
        note.push_str(&format!("; {} failed: {}", failed.len(), failed.join("; ")));
    }
    json!({"applied": applied, "skipped": skipped, "failed": failed, "note": note})
}

/// What a job that ends without applying says about the writes it held (`n` of them).
pub(super) fn discarded(n: usize) -> Value {
    json!({"applied": 0, "discarded": n, "note": format!("{n} held catalog write{} not applied", if n == 1 { " was" } else { "s were" })})
}
