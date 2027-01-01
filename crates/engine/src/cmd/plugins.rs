//! Plug-in commands (P4.3): [`lcc_plugins::Manager`] behind engine commands (docs/plugins.md).
//! Process-wide manager in `<PREFIX>_PLUGINS` or `<settings>/plugins`; [`SessionHost`] gates catalog access.

/// The most files or selected photos one plug-in call is given (the interface says when more were left out).
pub use lcc_plugins::MAX_BATCH;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use lcc_plugins::{Begun, HostApi, Manager, Permissions};
use serde_json::{Value, json};

/// Lower-cased host of a plug-in's About link, or `None` if hidden.
pub use lcc_plugins::about::link_host;
/// A trusted server certificate's `"<host> <fingerprint>"`, checked: the Plug-in Manager names one with it.
pub use lcc_plugins::cert_value;
/// A trusted SSH host key's `"<host>:<port> SHA256:…"`, checked: the Plug-in Manager names one with it.
pub use lcc_plugins::host_key_value;

use super::{CommandSpec, always, bad, bool_or, cmd, str_param};
use crate::{Result, Session};

static MANAGER: Mutex<Option<Manager>> = Mutex::new(None);

/// Held in tests while installing/importing with plug-ins active (process-wide manager).
#[cfg(test)]
pub(crate) static TEST_PLUGINS: Mutex<()> = Mutex::new(());

/// Where plug-ins are installed: `<PREFIX>_PLUGINS`, else `<settings>/plugins`.
pub fn plugins_dir() -> Option<PathBuf> {
    lcc_brand::env_os("PLUGINS").filter(|v| !v.is_empty()).map(PathBuf::from).or_else(|| crate::config::config_dir().map(|d| d.join("plugins")))
}

/// A catalog was restored over the open one. Plug-ins keep their values outside it, by catalog and photo number, and the
/// numbers from the restored catalog's counter on will be given to other photos: those values move aside under the
/// restore's stamp. → what to tell the person, if there is anything to.
pub(crate) fn set_aside_values(library: &str, from: u64, stamp: &str) -> Option<String> {
    let (moved, failed) = manager().as_mut()?.set_aside_photo_data(library, from, stamp);
    values_note(
        (moved > 0).then(|| {
            format!("Plug-in fields of {moved} photos that the restored catalog does not have were set aside, so that new photos don't get them.")
        }),
        failed,
    )
}

/// The restore of `stamp` was undone: the plug-in values it moved aside are the catalog's again.
pub(crate) fn bring_back_values(library: &str, stamp: &str) {
    if let Some(m) = manager().as_mut() {
        let (_, failed) = m.bring_back_photo_data(library, stamp);
        for why in failed {
            log::warn!("restore: plug-in values can't be brought back: {why}");
        }
    }
}

fn values_note(moved: Option<String>, failed: Vec<String>) -> Option<String> {
    for why in &failed {
        log::warn!("restore: plug-in values: {why}");
    }
    let failed = (!failed.is_empty()).then(|| {
        format!("Some plug-in fields could not be set aside, so photos imported from now on may show another photo's: {}", failed.join("; "))
    });
    let said: Vec<String> = moved.into_iter().chain(failed).collect();
    (!said.is_empty()).then(|| said.join(" "))
}

/// Process-wide manager; open failure leaves an in-memory manager with `failed` populated.
pub fn manager() -> MutexGuard<'static, Option<Manager>> {
    let mut g = manager_slot();
    if g.is_none() {
        let dir = if cfg!(test) { None } else { plugins_dir() };
        *g = Some(match dir {
            Some(d) => match Manager::open(&d) {
                Ok(mut m) => {
                    // no plug-in may be granted a folder holding the settings (its own grant)
                    m.set_protected(crate::config::config_dir().into_iter().collect());
                    crate::filter_plugins::settle_shared_ids(&mut m, crate::filter_plugins::registry());
                    m
                }
                Err(e) => {
                    let mut m = Manager::in_memory();
                    m.failed.push(lcc_plugins::Failed::new(d.display().to_string(), e.to_string()));
                    m
                }
            },
            None => Manager::in_memory(),
        });
    }
    g
}

/// Puts `m` in the place of the process-wide manager and hands back what was there.
/// Hold [`tests::turn`] until it is back; a test that also holds [`TEST_PLUGINS`] takes that first.
#[cfg(test)]
pub(crate) fn swap_manager_for_test(m: Option<Manager>) -> Option<Manager> {
    std::mem::replace(&mut *manager_slot(), m)
}

/// Forces in-memory plug-in manager for tests (if not yet opened).
pub fn use_in_memory_manager() {
    manager_slot().get_or_insert_with(Manager::in_memory);
}

fn manager_slot() -> MutexGuard<'static, Option<Manager>> {
    MANAGER.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Process-wide manager pointed at `library` (plug-in data is per-library).
pub(super) fn manager_for(library: &str) -> MutexGuard<'static, Option<Manager>> {
    let mut g = manager();
    if let Some(m) = g.as_mut()
        && m.library() != library
    {
        m.set_library(library);
    }
    g
}

fn with_manager<R>(f: impl FnOnce(&mut Manager) -> Result<R>) -> Result<R> {
    let mut g = manager();
    let m = g.get_or_insert_with(Manager::in_memory);
    f(m)
}

fn with_library<R>(library: &str, f: impl FnOnce(&mut Manager) -> Result<R>) -> Result<R> {
    let mut g = manager_for(library);
    let m = g.get_or_insert_with(Manager::in_memory);
    f(m)
}

/// Which plug-ins of `ids` are gone, when the installed ones may have changed since `seen`. One that is disabled or didn't
/// load is installed, and while the plug-ins folder can't be read none is known to be gone. It never waits: nothing is said
/// until the manager is open, or while it is in use, and `seen` stays, so that the next call looks.
pub fn gone_since(seen: &mut Option<u64>, ids: &[String]) -> Vec<String> {
    let g = match MANAGER.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return Vec::new(),
    };
    gone_from(g.as_ref(), lcc_plugins::background::generation(), seen, ids)
}

/// [`gone_since`] for the manager `m` (none: not open yet) at generation `now`.
fn gone_from(m: Option<&Manager>, now: u64, seen: &mut Option<u64>, ids: &[String]) -> Vec<String> {
    match m {
        Some(m) if *seen != Some(now) => {
            *seen = Some(now);
            let unread = m.dir().is_none() && !m.failed.is_empty();
            ids.iter().filter(|id| !unread && !m.knows(id)).cloned().collect()
        }
        _ => Vec::new(),
    }
}

pub struct SessionHost<'a>(pub &'a mut Session);

const STANDARD_FIELDS: &[&str] = &[
    "title",
    "caption",
    "altText",
    "extendedDescription",
    "copyright",
    "creator",
    "location",
    "city",
    "state",
    "country",
    "gps",
    "keywords",
    "addKeywords",
    "removeKeywords",
];

/// One photo id from a plug-in: a number, or the decimal string the SDK hands out in `selection`.
fn photo_id(v: &Value) -> std::result::Result<Value, String> {
    v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok())).map(Value::from).ok_or_else(|| format!("{v} is not a photo id"))
}

/// `id` / `ids` as the engine reads them (numbers). Plug-ins get ids as strings, and an id the
/// engine can't read must be an error: it would otherwise fall back to the app's current selection.
fn engine_ids(params: &Value) -> std::result::Result<Value, String> {
    let mut p = params.clone();
    if let Some(id) = params.get("id") {
        p["id"] = photo_id(id)?;
    }
    if let Some(ids) = params.get("ids") {
        let a = ids.as_array().ok_or("`ids` must be a list")?;
        p["ids"] = Value::Array(a.iter().map(photo_id).collect::<std::result::Result<_, _>>()?);
    }
    Ok(p)
}

/// Refuses a value `photo.setMeta` would leave out without saying so: a text field takes a string, a
/// keyword field a comma-separated string or a list of strings; `null` leaves the field as it is.
/// (`gps` is read, and refused, by `photo.setMeta` itself, where `null` removes the location.)
fn standard_value(field: &str, v: &Value) -> std::result::Result<(), String> {
    let (ok, wants) = match field {
        "gps" => (true, ""),
        "keywords" | "addKeywords" | "removeKeywords" => {
            (v.is_string() || v.as_array().is_some_and(|a| a.iter().all(Value::is_string)), "a list of strings or a comma-separated string")
        }
        _ => (v.is_string(), "a string"),
    };
    if ok || v.is_null() { Ok(()) } else { Err(format!("metadata.setStandard: `{field}` must be {wants}")) }
}

/// `metadata.setStandard`'s params as `photo.setMeta` takes them: ids as numbers, only the standard fields.
pub(super) fn standard_params(params: &Value) -> std::result::Result<Value, String> {
    let params = &engine_ids(params)?;
    let ids = params.get("ids").and_then(Value::as_array).filter(|a| !a.is_empty()).ok_or("metadata.setStandard needs `ids`")?;
    let mut p = serde_json::Map::new();
    p.insert("ids".into(), Value::Array(ids.clone()));
    for (k, v) in params.as_object().into_iter().flatten() {
        if STANDARD_FIELDS.contains(&k.as_str()) {
            standard_value(k, v)?;
            p.insert(k.clone(), v.clone());
        } else if k != "ids" {
            return Err(format!("metadata.setStandard: `{k}` is not a standard field"));
        }
    }
    Ok(Value::Object(p))
}

// (each method written out: one added to the trait must not fall to its refusing default unseen)
#[deny(clippy::missing_trait_methods)]
impl HostApi for SessionHost<'_> {
    fn catalog(&mut self, method: &str, params: &Value) -> std::result::Result<Value, String> {
        // lcc-plugins only forwards the read-only methods; check again: this is the boundary
        if !matches!(method, "catalog.query" | "photo.inspect" | "catalog.stats" | "keyword.list") {
            return Err(format!("{method} is not a catalog read"));
        }
        let params = if params.is_object() { engine_ids(params)? } else { params.clone() };
        self.0.execute(method, &params).map_err(|e| e.to_string())
    }

    fn set_metadata(&mut self, params: &Value) -> std::result::Result<Value, String> {
        let p = standard_params(params)?;
        self.0.execute("photo.setMeta", &p).map_err(|e| e.to_string())
    }

    fn library_add(&mut self, params: &Value) -> std::result::Result<Value, String> {
        super::plugin_library::add(self.0, params)
    }

    fn library_remove(&mut self, params: &Value) -> std::result::Result<Value, String> {
        super::plugin_library::remove(self.0, params)
    }

    fn library_import(&mut self, params: &Value) -> std::result::Result<Value, String> {
        super::plugin_library::import(self.0, params)
    }

    fn photo_pixels(&mut self, photo: &str, long_edge: u32) -> std::result::Result<Value, String> {
        super::plugin_develop::pixels(self.0, photo, long_edge)
    }

    fn set_crop(&mut self, photo: &str, rect: [f64; 4], angle: Option<f64>) -> std::result::Result<Value, String> {
        super::plugin_develop::set_crop(self.0, photo, rect, angle)
    }

    fn virtual_copy(&mut self, photo: &str, name: Option<&str>) -> std::result::Result<Value, String> {
        super::plugin_develop::virtual_copy(self.0, photo, name)
    }

    fn find_program(&mut self, program: &lcc_plugins::ProgramDecl) -> Vec<lcc_plugins::Found> {
        self.0.desktop.find_program(program)
    }

    fn start_program(&mut self, run: lcc_plugins::StartRequest) -> std::result::Result<(), String> {
        super::plugin_programs::start(self.0, run)
    }
    fn copy_file(&mut self, req: &lcc_plugins::CopyRequest, tick: &mut dyn FnMut(u64) -> bool) -> std::result::Result<u64, String> {
        super::plugin_fs::copy_file(req, tick)
    }
    fn secret(&mut self, req: &lcc_plugins::SecretRequest) -> std::result::Result<Value, String> {
        super::plugin_secrets::run(self.0, req)
    }
    fn spawn_job(&mut self, req: lcc_plugins::SpawnRequest) -> std::result::Result<Value, String> {
        RelayHost::new(super::plugin_programs::relay_sender(), self.0).spawn_job(req)
    }
    fn run_program(&mut self, run: lcc_plugins::StartRequest, stop: &mut dyn FnMut() -> bool) -> std::result::Result<lcc_plugins::Ran, String> {
        super::plugin_programs::run_now(self.0.desktop.as_ref(), run, stop)
    }
    /// On the session's thread: the memory work gate is waited for only briefly
    /// ([`super::plugin_fs::SESSION_GATE_WAIT`]); a long conversion belongs in queued work.
    fn write_dng(&mut self, req: &lcc_plugins::DngRequest) -> std::result::Result<u64, String> {
        super::plugin_fs::to_dng(req, Some(super::plugin_fs::SESSION_GATE_WAIT))
    }
    fn waiting(&mut self) {
        super::plugin_programs::answer_pending(self.0);
    }
    fn sftp_host_key(&mut self, host: &str, port: u16) -> std::result::Result<String, String> {
        super::plugin_sftp::host_key(host, port)
    }
    fn sftp_open(
        &mut self,
        target: &lcc_plugins::sftp::SftpTarget,
    ) -> std::result::Result<Box<dyn lcc_plugins::sftp::SftpConn>, lcc_plugins::sftp::SftpOpenError> {
        super::plugin_sftp::open(target)
    }
    fn sftp_server(&mut self, name: &str, login: bool) -> std::result::Result<lcc_plugins::sftp::SavedServer, String> {
        super::plugin_sftp::saved(self.0, name, login)
    }
    fn print_printers(&mut self, server: &str) -> std::result::Result<Value, String> {
        super::plugin_print::printers(server)
    }
    fn print_info(&mut self, printer: &lcc_plugins::print::PrintTarget) -> std::result::Result<Value, lcc_plugins::print::PrintFailure> {
        super::plugin_print::info(printer)
    }
    fn print_send(
        &mut self,
        printer: &lcc_plugins::print::PrintTarget,
        job: &lcc_plugins::print::PrintJob,
    ) -> std::result::Result<Value, lcc_plugins::print::PrintFailure> {
        super::plugin_print::send(printer, job)
    }
    fn print_status(&mut self, printer: &lcc_plugins::print::PrintTarget, job: i32) -> std::result::Result<Value, lcc_plugins::print::PrintFailure> {
        super::plugin_print::status(printer, job)
    }
}

pub(crate) fn plugin_err(cmd: &str, e: lcc_plugins::Error) -> crate::EngineError {
    bad(cmd, e.to_string())
}

/// The keys of plug-in `id`'s `secret` settings.
pub(super) fn secret_keys(id: &str) -> Vec<String> {
    with_manager(|m| Ok(m.secret_keys(id))).unwrap_or_default()
}

/// Adds `line` to plug-in `id`'s log.
pub(super) fn plugin_log(id: &str, line: &str) {
    let _ = with_manager(|m| {
        m.log_line(id, line.to_string());
        Ok(())
    });
}

/// Notes a secret the user typed for plug-in `id`: its log hides it.
pub(super) fn note_secret(id: &str, value: &str) {
    let _ = with_manager(|m| {
        m.note_secret(id, value);
        Ok(())
    });
}

/// The user's choice for plug-in `id`'s `folder` / `host` setting `key` ([`Manager::set_chosen_by_user`]).
pub(super) fn choose(id: &str, key: &str, value: Option<&str>) -> std::result::Result<Permissions, lcc_plugins::Error> {
    let mut g = manager();
    let m = g.get_or_insert_with(Manager::in_memory);
    m.set_chosen_by_user(id, key, value)
}

fn id_param<'a>(p: &'a Value, cmd: &str) -> Result<&'a str> {
    str_param(p, "id").or_else(|| str_param(p, "plugin")).ok_or_else(|| bad(cmd, "missing `id`"))
}

fn grant_param(p: &Value, cmd: &str) -> Result<Option<Permissions>> {
    match p.get("grant") {
        None | Some(Value::Null) => Ok(None),
        Some(g) => serde_json::from_value(g.clone()).map(Some).map_err(|e| bad(cmd, format!("grant: {e}"))),
    }
}

/// Plug-in `updates` JSON with `checkedAgo` seconds (negative if clock went back).
fn updates_json(p: &lcc_plugins::Installed, features: &[String]) -> Value {
    let mut v = p.updates_info(features);
    if let Some(at) = v["checkedAt"].as_i64() {
        v["checkedAgo"] = json!(chrono::Utc::now().timestamp().saturating_sub(at));
    }
    v
}

fn list(s: &mut Session, _: &Value) -> Result<Value> {
    let mut listing = with_manager(|m| {
        let mut plugins: Vec<Value> = m
            .list()
            .map(|p| {
                let mut v = p.info();
                v["previousVersion"] = json!(m.previous_version(&p.plugin.manifest().id));
                v["updates"] = updates_json(p, m.features());
                v
            })
            .collect();
        // pixel-filter plug-ins (kind "filter"); the manager can't load their modules
        plugins.extend(crate::filter_plugins::registry().list().iter().map(|f| crate::filter_plugins::info(f)));
        let filter_files = crate::filter_plugins::sources();
        let failed: Vec<Value> = m
            .failed
            .iter()
            .filter(|f| !filter_files.contains(&f.file))
            .map(|f| {
                // its kind, so the Plug-in Manager lists it in its section: a module the filter
                // registry recognises is a pixel filter, and the registry's error says why it
                // didn't load (the plug-in manager's would say it isn't a plug-in)
                use crate::filter_plugins::{FilterFile, filter_file_cached};
                let path = f.path.clone().or_else(|| m.dir().map(|d| d.join(&f.file)));
                let what = path.map_or(FilterFile::No, |p| filter_file_cached(&p));
                let error = match &what {
                    FilterFile::Refused(e) => e.as_str(),
                    _ => f.error.as_str(),
                };
                let kind = if what == FilterFile::No { "plugin" } else { "filter" };
                // a filter module another one with its id stands in for: its own id, and why
                let (id, error) = match crate::filter_plugins::duplicate(&f.file) {
                    Some((id, why)) => (id, why),
                    None => (f.id.clone(), error.to_string()),
                };
                let mut v = json!({"file": f.file, "error": error, "kind": kind});
                if !f.missing.is_empty() {
                    v["missing"] = json!(f.missing);
                }
                if !id.is_empty() {
                    v["id"] = json!(id);
                }
                // an entry whose module file is gone: what it had been granted stays visible
                if f.file_missing() {
                    v["fileMissing"] = json!(true);
                    v["granted"] =
                        json!(m.kept_grant(&f.id).map(|g| g.requests().iter().map(|r| r.describe()).collect::<Vec<_>>()).unwrap_or_default());
                }
                v
            })
            .collect();
        let host = json!({"abi": lcc_plugins::ABI_VERSION, "features": m.features()});
        // past the most the folder loads: neither kind looked at them
        let skipped = m.skipped.iter().filter(|p| !filter_files.contains(&p.display().to_string())).count();
        Ok(json!({"dir": m.dir(), "host": host, "plugins": plugins, "failed": failed, "skipped": skipped}))
    })?;
    // each declared program: is it installed here (left out while the desktop is still looking)
    if let Some(rows) = listing["plugins"].as_array_mut() {
        for p in rows.iter_mut() {
            let decls = p["requested"]["programs"].as_array().cloned().unwrap_or_default();
            for r in p["requests"].as_array_mut().into_iter().flatten().filter(|r| r["group"] == "programs") {
                let Some(decl) = decls.iter().find(|d| d["id"] == r["value"]) else { continue };
                if let Some(found) = find_program(s, decl) {
                    r["installed"] = json!(!found.is_empty());
                }
            }
        }
    }
    // the index and the marketplace's store are read with the manager's lock released
    if let Some(rows) = listing["plugins"].as_array_mut() {
        super::marketplace::annotate_updates(rows);
    }
    Ok(listing)
}

fn install(s: &mut Session, p: &Value) -> Result<Value> {
    install_as(s, p, false)
}

/// UI-only install (not a command): preserves user-allowed programs across updates.
pub fn install_by_user(s: &mut Session, p: &Value) -> Result<Value> {
    install_as(s, p, true)
}

/// Pending permission prompt (`Session::plugin_asks`): Allow reruns `rerun`, Deny remembers.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginAsk {
    pub plugin: String,
    pub plugin_name: String,
    pub request: lcc_plugins::Request,
    pub rerun: Value,
    /// If true, restart from menu item (`plugin.prepare`) instead of `rerun` once allowed.
    pub prepare: bool,
}

fn request_param(p: &Value, cmd: &str) -> Result<lcc_plugins::Request> {
    let group = str_param(p, "group").ok_or_else(|| bad(cmd, "missing `group`"))?;
    let group = lcc_plugins::Group::parse(group).ok_or_else(|| {
        let names: Vec<&str> = lcc_plugins::Group::ALL.iter().map(|g| g.name()).collect();
        bad(cmd, format!("unknown group {group:?} (one of {})", names.join(", ")))
    })?;
    match p.get("value") {
        None | Some(Value::Null) => Ok(lcc_plugins::Request::group(group)),
        Some(Value::String(v)) if group.has_values() => Ok(lcc_plugins::Request::value(group, v.clone())),
        Some(Value::String(_)) => Err(bad(cmd, format!("`{}` takes no value", group.name()))),
        Some(_) => Err(bad(cmd, "`value` must be a string")),
    }
}

/// UI-only (and tests): allow a plug-in permission request.
pub fn allow_by_user(_: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "plugin.allow";
    let id = id_param(p, C)?;
    let r = request_param(p, C)?;
    with_manager(|m| m.allow_by_user(id, &r).map(|g| json!({"id": id, "granted": g})).map_err(|e| plugin_err(C, e)))
}

pub fn deny_by_user(_: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "plugin.deny";
    let id = id_param(p, C)?;
    let r = request_param(p, C)?;
    let today = chrono::Local::now().date_naive().format("%Y-%m-%d").to_string();
    with_manager(|m| m.deny_by_user(id, &r, &today).map(|()| json!({"id": id})).map_err(|e| plugin_err(C, e)))
}

fn revoke(_: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "plugin.revoke";
    let id = id_param(p, C)?;
    let r = request_param(p, C)?;
    with_manager(|m| m.revoke(id, &r).map(|g| json!({"id": id, "granted": g})).map_err(|e| plugin_err(C, e)))
}

/// Tests only: sets a plug-in's whole grant at once.
#[cfg(test)]
pub fn grant_by_user(_: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "plugin.grant";
    let id = id_param(p, C)?;
    let grant = grant_param(p, C)?.ok_or_else(|| bad(C, "missing `grant`"))?;
    with_manager(|m| m.set_grant_by_user(id, grant).map(|g| json!({"id": id, "granted": g})).map_err(|e| plugin_err(C, e)))
}

/// Non-blocking lookup of a plug-in's declared program; returns `None` while the first lookup runs in background.
pub fn find_program(s: &Session, program: &Value) -> Option<Vec<Value>> {
    let Ok(decl) = serde_json::from_value::<lcc_plugins::ProgramDecl>(program.clone()) else { return Some(Vec::new()) };
    if decl.validate().is_err() {
        return Some(Vec::new());
    }
    Some(s.desktop.find_program_soon(&decl)?.iter().filter_map(|f| serde_json::to_value(f).ok()).collect())
}

fn install_as(s: &mut Session, p: &Value, by_user: bool) -> Result<Value> {
    const C: &str = "plugin.install";
    let path = str_param(p, "path").ok_or_else(|| bad(C, "missing `path` (a .wasm file)"))?;
    // the install dialog grants nothing: the user allows each permission when it's asked for
    let grant = if by_user { None } else { grant_param(p, C)? };
    let allow_downgrade = bool_or(p, "allowDowngrade", false);
    let signer = signer_answer(p, C)?;
    let bytes = lcc_plugins::read_module(std::path::Path::new(path), &lcc_plugins::Limits::default()).map_err(|e| plugin_err(C, e))?;
    install_module(s, C, &bytes, grant, allow_downgrade, by_user, &signer, &|_| Ok(()))
}

/// A module loaded for installing, before anything is written: what [`install_module`]'s check
/// looks at.
pub(crate) enum Loaded<'a> {
    Plugin(&'a Manager, &'a lcc_plugins::Plugin),
    Filter(&'a lcc_filters::Filter),
}

/// Installs a module from its bytes, a plug-in or a pixel filter, as `plugin.install` does
/// (command `cmd` in errors). `check` sees the loaded module first, under the manager's lock, and
/// its error stops the install with nothing written (the marketplace: is this the plug-in and
/// version its entry names?).
#[allow(clippy::too_many_arguments)]
pub(crate) fn install_module(
    s: &mut Session,
    cmd: &str,
    bytes: &[u8],
    grant: Option<Permissions>,
    allow_downgrade: bool,
    by_user: bool,
    signer: &lcc_plugins::SignerAnswer,
    check: &dyn Fn(Loaded<'_>) -> std::result::Result<(), String>,
) -> Result<Value> {
    if lcc_filters::is_filter_module(bytes) {
        // a pixel filter: no capabilities to grant, nothing for the manager
        let f = lcc_filters::Filter::load(bytes, lcc_filters::Limits::default()).map_err(|e| bad(cmd, e.to_string()))?;
        // checked and installed under the manager's lock, so a plug-in install can't take the id meanwhile
        let (f, unknown) = with_manager(|m| {
            if let Some(e) = plugin_has_id(m, f.id()) {
                return Err(bad(cmd, e));
            }
            if let Some(e) = filter_downgrade(&f)
                && !allow_downgrade
            {
                return Err(bad(cmd, e.to_string()));
            }
            check(Loaded::Filter(&f)).map_err(|e| bad(cmd, e))?;
            let unknown = crate::filter_plugins::unknown_fields(&f);
            if !unknown.is_empty() {
                // a filter has no log of its own
                log::warn!("pixel filter {}: unknown manifest fields: {}", f.id(), unknown.join(", "));
            }
            for d in &f.manifest().dropped {
                log::warn!("pixel filter {}: manifest value dropped: {d}", f.id());
            }
            Ok((crate::filter_plugins::install_loaded(f, bytes).map_err(|e| bad(cmd, e))?, unknown))
        })?;
        let mut info = crate::filter_plugins::info(&f);
        info["unknownFields"] = json!(unknown);
        return Ok(info);
    }
    let lib = s.plugin_library.clone();
    let r = with_library(&lib, |m| {
        let plugin = m.load(bytes).map_err(|e| plugin_err(cmd, e))?;
        if let Some(e) = filter_has_id(m, plugin.id()) {
            return Err(bad(cmd, e));
        }
        check(Loaded::Plugin(m, &plugin)).map_err(|e| bad(cmd, e))?;
        m.install_loaded_as(plugin, bytes, grant, allow_downgrade, by_user, signer).map(|i| i.info()).map_err(|e| plugin_err(cmd, e))
    })?;
    sync_fields(s);
    Ok(r)
}

fn set_auto_update(_: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "plugin.setAutoUpdate";
    let id = id_param(p, C)?;
    let on = match p.get("on") {
        Some(Value::Bool(b)) => *b,
        _ => return Err(bad(C, "missing `on`: true or false")),
    };
    if crate::filter_plugins::registry().get(id).is_some() {
        return Err(bad(C, format!("{id:?} is a pixel filter: pixel filters update only when you press Update")));
    }
    with_manager(|m| {
        m.set_auto_update(id, on).map_err(|e| plugin_err(C, e))?;
        Ok(json!({"id": id, "autoUpdate": on}))
    })
}

/// Checks plug-ins' update feeds: plug-in `id` on request, else every plug-in that has a feed,
/// only those whose last check is a day old when `due` (the Plug-in Manager opening, the automatic pass). The feeds are fetched off the manager's lock, so it may run on a
/// worker. → `{checked: [ids], plugins: [{id, name, version, updates}]}` for the plug-ins checked.
pub fn check_updates(id: Option<&str>, due: bool) -> lcc_plugins::Result<Value> {
    check_updates_until(id, due, &|| false)
}

/// [`check_updates`] that stops between feeds once `stopped()` says so (its activity row's ✕, Quit): the feeds
/// not fetched keep their last check, so they are due again (`stopped: true` in the result).
pub fn check_updates_until(id: Option<&str>, due: bool, stopped: &dyn Fn() -> bool) -> lcc_plugins::Result<Value> {
    let now = chrono::Utc::now().timestamp();
    let (checks, fetcher) = {
        let mut g = manager();
        let m = g.get_or_insert_with(Manager::in_memory);
        (m.update_checks(id, due.then_some(now))?, m.fetcher())
    };
    let mut plugins = Vec::new();
    let mut checked = Vec::new();
    for c in &checks {
        if stopped() {
            break;
        }
        checked.push(c.id.as_str());
        let fetched = fetcher.get(&c.url, lcc_plugins::updates::MAX_FEED_BYTES);
        let mut g = manager();
        let m = g.get_or_insert_with(Manager::in_memory);
        m.record_check(c, now, fetched)?;
        if let Some(i) = m.get(&c.id) {
            let man = i.plugin.manifest();
            plugins.push(json!({"id": man.id, "name": man.name, "version": man.version, "updates": updates_json(i, m.features())}));
        }
    }
    Ok(json!({"stopped": checked.len() < checks.len(), "checked": checked, "plugins": plugins}))
}

/// Downloads the update plug-in `id`'s last check found (first half of an update from its feed), off the
/// manager's lock, so it may run on a worker. Refused when there is none, or it needs host
/// features this version lacks.
pub fn download_update(id: &str) -> lcc_plugins::Result<Vec<u8>> {
    let (offer, fetcher, max) = {
        let mut g = manager();
        let m = g.get_or_insert_with(Manager::in_memory);
        (m.update_offer(id)?, m.fetcher(), m.limits().max_module_bytes as u64)
    };
    fetcher.get(&offer.url, max).map_err(|e| lcc_plugins::Error::Update(format!("the download failed: {e}")))
}

/// Installs a downloaded update (second half of an update from its feed; `by_user` as for an install from
/// the Plug-in Manager) → `{updated: true, plugin}`, or, when the file asks for permission groups
/// its feed didn't declare and `accept_undeclared` isn't set, `{updated: false, reason, undeclared:
/// [groups], requests: [{group, value?}]}` with nothing installed.
pub fn install_update(s: &mut Session, id: &str, bytes: &[u8], accept_undeclared: bool, by_user: bool, auto: bool) -> Result<Value> {
    const C: &str = "marketplace.updateAll";
    let lib = s.plugin_library.clone();
    let r = with_library(&lib, |m| match m.install_update_as(id, bytes, accept_undeclared, by_user, auto) {
        Ok(i) => Ok(json!({"updated": true, "plugin": i.info()})),
        Err(e @ lcc_plugins::Error::Undeclared { .. }) => {
            let reason = e.to_string();
            let lcc_plugins::Error::Undeclared { groups, requests } = e else { return Err(bad(C, reason)) };
            Ok(json!({"updated": false, "reason": reason, "undeclared": groups, "requests": requests}))
        }
        Err(e) => Err(plugin_err(C, e)),
    })?;
    if r["updated"] == json!(true) {
        sync_fields(s);
    }
    Ok(r)
}

/// `acceptSigner: "<fingerprint>"` or `acceptUnsigned: true`: the user's yes to a file that isn't
/// signed by the key pinned for its plug-in.
pub(crate) fn signer_answer(p: &Value, cmd: &str) -> Result<lcc_plugins::SignerAnswer> {
    let unsigned = bool_or(p, "acceptUnsigned", false);
    match (p.get("acceptSigner"), unsigned) {
        (None | Some(Value::Null), false) => Ok(lcc_plugins::SignerAnswer::None),
        (None | Some(Value::Null), true) => Ok(lcc_plugins::SignerAnswer::Unsigned),
        (Some(Value::String(f)), false) => Ok(lcc_plugins::SignerAnswer::Signer(f.clone())),
        (Some(Value::String(_)), true) => Err(bad(cmd, "give acceptSigner or acceptUnsigned, not both")),
        (Some(_), _) => Err(bad(cmd, "`acceptSigner` must be a string: the file's signerKey or fingerprint (plugin.inspectFile)")),
    }
}

/// Whether a command installs a file signed as `signature` over `pin` with no `acceptSigner` /
/// `acceptUnsigned`: signed exactly as the pin says (by its key, or not at all). A signed file
/// over a plug-in installed unsigned is not: only the user's own click installs that unasked.
pub(super) fn signed_as_pinned(pin: &lcc_plugins::Pin, signature: &lcc_plugins::Signature) -> bool {
    match pin {
        lcc_plugins::Pin::None => signature.signer().is_none(),
        lcc_plugins::Pin::Key(k) => signature.signer() == Some(*k),
        lcc_plugins::Pin::Unreadable(_) => false,
    }
}

/// Plug-ins and pixel filters share the folder's `<id>.wasm` names: why a filter with `id` can't be
/// installed while plug-in `id` is (loaded, or a plug-in module in the folder that didn't load:
/// it needs features this version lacks, can't be read, or a filter with its id came first).
fn plugin_has_id(m: &Manager, id: &str) -> Option<String> {
    use crate::filter_plugins::{FilterFile, filter_file_cached};
    let failed = || m.failed.iter().any(|f| f.id == id && f.path.as_deref().is_some_and(|p| filter_file_cached(p) == FilterFile::No));
    let name = match (m.get(id), m.unloaded(id).is_some() || failed()) {
        (Some(p), _) => p.plugin.manifest().name.clone(),
        (None, true) => id.to_string(),
        (None, false) => return None,
    };
    Some(format!("{id:?} is the id of the installed plug-in \"{name}\"; a pixel filter can't share it (remove the plug-in first)"))
}

/// [`plugin_has_id`] the other way round: why a plug-in with `id` can't be installed. A filter
/// with its id is installed, or a filter module (one the registry refused too) is the file the
/// plug-in would be written to, `<id>.wasm`. A refused module with the id elsewhere in the folder
/// stays: it holds no id and nothing is written over it.
fn filter_has_id(m: &Manager, id: &str) -> Option<String> {
    if let Some(f) = crate::filter_plugins::registry().get(id) {
        return Some(format!(
            "{id:?} is the id of the installed pixel filter \"{}\"; a plug-in can't share it (remove the filter first)",
            f.manifest().name
        ));
    }
    let file = m.dir()?.join(format!("{id}.wasm"));
    (crate::filter_plugins::filter_file_cached(&file) != crate::filter_plugins::FilterFile::No)
        .then(|| format!("{} is a pixel filter module; installing the plug-in {id:?} would replace it (remove the filter first)", file.display()))
}

/// Filter `f` is older than the installed filter with its id: the error installing it without
/// `allowDowngrade` gives (the same as a plug-in's).
fn filter_downgrade(f: &lcc_filters::Filter) -> Option<lcc_plugins::Error> {
    let installed = crate::filter_plugins::registry().get(f.id())?;
    let (new, old) = (&f.manifest().version, &installed.manifest().version);
    crate::filter_plugins::is_older(new, old).then(|| lcc_plugins::Error::Downgrade { installed: old.clone(), new: new.clone() })
}

/// A manifest's pictures as `inspectFile` gives them (the SVG text, unlike the booleans of
/// `plugin.list`), so the install dialog can show them before anything is installed.
fn set_pictures(manifest: &mut Value, icon: Option<&str>, header: Option<(Option<&str>, Option<&str>)>) {
    if let Some(o) = manifest.as_object_mut() {
        o.insert("icon".into(), json!(icon));
        o.insert("header".into(), json!(header.map(|(dark, light)| json!({"dark": dark, "light": light}))));
    }
}

fn inspect_file(_: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "plugin.inspectFile";
    let path = str_param(p, "path").ok_or_else(|| bad(C, "missing `path`"))?;
    // as install reads it: a file over the size limit is refused before it is read
    let bytes = lcc_plugins::read_module(std::path::Path::new(path), &lcc_plugins::Limits::default()).map_err(|e| plugin_err(C, e))?;
    if lcc_filters::is_filter_module(&bytes) {
        let f = lcc_filters::Filter::load(&bytes, lcc_filters::Limits::default()).map_err(|e| bad(C, e.to_string()))?;
        let installed = crate::filter_plugins::registry().get(f.id()).map(|i| {
            let same = i.manifest().version == f.manifest().version && i.module_hash() == f.module_hash();
            json!({"version": i.manifest().version, "moduleHash": i.module_hash(), "same": same})
        });
        let conflict = with_manager(|m| Ok(plugin_has_id(m, f.id())))?;
        let downgrade = filter_downgrade(&f).is_some();
        let unknown = crate::filter_plugins::unknown_fields(&f);
        let mut manifest = crate::filter_plugins::info(&f);
        let m = f.manifest();
        set_pictures(&mut manifest, m.icon.as_deref(), m.header.as_ref().map(|h| (h.dark.as_deref(), h.light.as_deref())));
        return Ok(json!({
            "manifest": manifest, "installed": installed, "downgrade": downgrade, "conflict": conflict,
            "unknownFields": unknown, "dropped": f.manifest().dropped,
        }));
    }
    // a stamped file is read from its section without running it, unless `verify` asks for lcc_manifest
    let inspected =
        lcc_plugins::Plugin::inspect(&bytes, lcc_plugins::Limits::default(), bool_or(p, "verify", false)).map_err(|e| plugin_err(C, e))?;
    let (source, verified, digest, plugin_manifest) = (inspected.source.as_str(), inspected.verified(), inspected.digest, inspected.manifest);
    let signature = inspected.signature;
    let mut manifest = serde_json::to_value(&plugin_manifest).map_err(|e| bad(C, e.to_string()))?;
    if let Some(o) = manifest.as_object_mut() {
        o.insert("about".into(), plugin_manifest.about.info());
    }
    let header = plugin_manifest.header.as_ref().map(|h| (h.dark.as_deref(), h.light.as_deref()));
    set_pictures(&mut manifest, plugin_manifest.icon.as_deref(), header);
    // an update: what is granted now, so the dialog can show what the new version adds; and what
    // would stop the install, so the dialog can say so before the user approves anything
    with_manager(|m| {
        // one that stopped loading counts too: installing over it replaces it
        let id = plugin_manifest.id.as_str();
        let installed = m
            .get(id)
            .map(|i| {
                let same = i.plugin.manifest().version == plugin_manifest.version && i.plugin.digest() == &digest;
                json!({"version": i.plugin.manifest().version, "granted": i.effective(), "same": same})
            })
            .or_else(|| m.unloaded(id).map(|(version, grant)| json!({"version": version, "granted": grant, "loaded": false})));
        let (missing, version_error, downgrade) = m.install_check(&plugin_manifest);
        let conflict = filter_has_id(m, id);
        let (unknown, dropped) = (&plugin_manifest.unknown_fields, &plugin_manifest.dropped);
        // who signed it, and whether that's the key pinned for the installed plug-in
        let pin = m.pin(id);
        let pinned =
            pin.as_ref().map(|p| json!({"signer": p.signer().map(|s| s.fingerprint()), "readable": !matches!(p, lcc_plugins::Pin::Unreadable(_))}));
        let matches_pin = pin.map(|p| signed_as_pinned(&p, &signature));
        let invalid = match &signature {
            lcc_plugins::Signature::Invalid(why) => Some(why.clone()),
            _ => None,
        };
        Ok(json!({
            "manifest": manifest, "installed": installed, "missing": missing, "versionError": version_error,
            "downgrade": downgrade.is_some(), "conflict": conflict, "unknownFields": unknown, "dropped": dropped,
            "source": source, "verified": verified,
            "signature": signature.as_str(), "signer": signature.signer().map(|s| s.fingerprint()),
            "signerKey": signature.signer().map(|s| s.to_base64()), "signatureError": invalid,
            "pinned": pinned, "matchesPin": matches_pin,
        }))
    })
}

fn uninstall(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "plugin.uninstall";
    let keep_data = bool_or(p, "keepData", false);
    if let Some(file) = str_param(p, "file") {
        return uninstall_file(s, file, keep_data);
    }
    let id = id_param(p, C)?;
    let lib = s.plugin_library.clone();
    // a filter and a plug-in with one id (copied into the folder): by id, which would it be? neither
    if let Some(filter) = crate::filter_plugins::registry().get(id) {
        let plugin_file = with_library(&lib, |m| Ok(plugin_has_id(m, id).map(|_| plugin_file(m, id))))?;
        if let Some(plugin_file) = plugin_file {
            let filter_file = filter.source().map_or_else(|| "(no file)".to_string(), str::to_string);
            return Err(bad(
                C,
                format!(
                    "{id:?} is the id of both the pixel filter {filter_file} and the plug-in {plugin_file}; nothing was removed. Remove one by its file: plugin.uninstall {{file}}"
                ),
            ));
        }
    }
    if crate::filter_plugins::uninstall(id).map_err(|e| bad(C, e))? {
        return Ok(Value::Null);
    }
    let filter_files = crate::filter_plugins::sources();
    let secrets = with_library(&lib, |m| {
        // a pixel filter's module fails to load here too: it's only removed through the filter registry
        if m.failed.iter().any(|f| f.id == id && filter_files.contains(&f.file)) {
            return Err(bad(C, format!("{id:?} is a pixel filter module, not a plug-in; remove it by its filter id")));
        }
        // nor a filter module that didn't load (a duplicate): removing by id would delete it too
        let filter_row = m.failed.iter().find(|f| {
            use crate::filter_plugins::{FilterFile, filter_file_cached};
            f.id == id && f.path.as_deref().is_some_and(|p| filter_file_cached(p) != FilterFile::No)
        });
        if let Some(f) = filter_row {
            return Err(bad(C, format!("{} is a pixel filter module with the id {id:?}; remove that file first (by `file`)", f.file)));
        }
        // its secrets go with its data (the store isn't the plug-in folder: removed here), the
        // `secret` settings and every name it set itself
        let secrets = (!keep_data).then(|| m.secret_keys(id));
        m.uninstall_with(id, keep_data).map(|_| secrets).map_err(|e| plugin_err(C, e))
    })?;
    if let Some(keys) = secrets {
        super::plugin_secrets::forget(s, id, &keys);
    }
    sync_fields(s);
    Ok(Value::Null)
}

/// The module file of plug-in `id`, as a message names it.
fn plugin_file(m: &Manager, id: &str) -> String {
    let loaded = m.get(id).and_then(|i| i.path().map(|p| p.display().to_string()));
    loaded.or_else(|| m.failed.iter().find(|f| f.id == id).map(|f| f.file.clone())).unwrap_or_else(|| format!("{id}.wasm"))
}

/// `plugin.uninstall {file}`: a pixel filter's file removes that filter. Otherwise a module that
/// didn't load: another module with its id loaded (or stands in for it): only this file goes.
/// Otherwise it is the plug-in's only module, and the plug-in is removed as by its id, data and all.
fn uninstall_file(s: &mut Session, file: &str, keep_data: bool) -> Result<Value> {
    const C: &str = "plugin.uninstall";
    let lib = s.plugin_library.clone();
    if let Some(f) = crate::filter_plugins::registry().list().iter().find(|f| f.source() == Some(file)) {
        crate::filter_plugins::uninstall(f.id()).map_err(|e| bad(C, e))?;
        return Ok(Value::Null);
    }
    let removed = with_library(&lib, |m| {
        let Some(row) = m.failed.iter().find(|f| f.file == file).cloned() else {
            return Err(bad(C, format!("{file}: no module that didn't load is listed with this file")));
        };
        let id = crate::filter_plugins::duplicate(file).map_or(row.id.clone(), |(id, _)| id);
        let others =
            m.get(&id).is_some() || crate::filter_plugins::registry().get(&id).is_some() || m.failed.iter().any(|f| f.file != file && f.id == id);
        // a pixel filter module that didn't load has no plug-in data: only its file goes
        let filter = row.path.as_deref().is_some_and(|p| crate::filter_plugins::filter_file_cached(p) != crate::filter_plugins::FilterFile::No);
        if others || filter || crate::filter_plugins::duplicate(file).is_some() {
            m.remove_failed_module(file).map_err(|e| plugin_err(C, e))?;
            crate::filter_plugins::forget_duplicate(file);
            return Ok(None);
        }
        m.uninstall_with(&id, keep_data).map(|()| Some(id)).map_err(|e| plugin_err(C, e))
    })?;
    // removed with its data: every secret it kept goes too (its manifest didn't load: its
    // `secret` settings are unknown, the names it set are listed)
    if let Some(id) = removed.filter(|_| !keep_data) {
        super::plugin_secrets::forget(s, &id, &[]);
    }
    sync_fields(s);
    Ok(Value::Null)
}

fn rollback(s: &mut Session, p: &Value) -> Result<Value> {
    rollback_as(s, p, false)
}

/// Goes back to a plug-in's previous version as the user asked on its page (`{id}`, as
/// `plugin.rollback`): it keeps the programs granted, which a command's rollback drops. The
/// plug-in page's button only; never registered as a command.
pub fn rollback_by_user(s: &mut Session, p: &Value) -> Result<Value> {
    rollback_as(s, p, true)
}

fn rollback_as(s: &mut Session, p: &Value, by_user: bool) -> Result<Value> {
    const C: &str = "plugin.rollback";
    let id = id_param(p, C)?;
    if crate::filter_plugins::registry().get(id).is_some() {
        return Err(bad(C, format!("{id:?} is a pixel filter: pixel filters keep no previous version")));
    }
    let answer = signer_answer(p, C)?;
    let lib = s.plugin_library.clone();
    let r = with_library(&lib, |m| {
        let back = m.rollback_as(id, by_user, &answer);
        back.map(|i| i.info()).map_err(|e| plugin_err(C, e))
    })?;
    sync_fields(s);
    Ok(r)
}

fn enable(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "plugin.enable";
    let id = id_param(p, C)?;
    let on = bool_or(p, "enabled", true);
    if crate::filter_plugins::registry().get(id).is_some() {
        return Err(bad(C, format!("{id:?} is a pixel filter: pixel filters can't be turned off, only removed")));
    }
    let lib = s.plugin_library.clone();
    let r = with_library(&lib, |m| m.set_enabled(id, on).map(|_| json!({"id": id, "enabled": on})).map_err(|e| plugin_err(C, e)))?;
    sync_fields(s);
    Ok(r)
}

fn stop_background(_: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "plugin.stopBackground";
    let id = id_param(p, C)?;
    let timer = match str_param(p, "kind") {
        Some("watch") => false,
        Some("timer") => true,
        _ => return Err(bad(C, "`kind` must be \"watch\" or \"timer\"")),
    };
    let name = str_param(p, "name").ok_or_else(|| bad(C, "missing `name` (the watch's or timer's id)"))?;
    with_manager(|m| m.stop_background(id, timer, name).map(|stopped| json!({"stopped": stopped})).map_err(|e| plugin_err(C, e)))
}

fn set_grant(_: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "plugin.grant";
    let id = id_param(p, C)?;
    let grant = grant_param(p, C)?.ok_or_else(|| bad(C, "missing `grant`"))?;
    with_manager(|m| m.set_grant(id, grant).map(|g| json!({"id": id, "granted": g})).map_err(|e| plugin_err(C, e)))
}

fn log(_: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "plugin.log";
    let id = id_param(p, C)?;
    with_manager(|m| {
        m.get(id).map(|i| json!(i.log.iter().map(|l| l.json()).collect::<Vec<_>>())).ok_or_else(|| bad(C, format!("no plug-in {id:?} is installed")))
    })
}

fn picture(_: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "plugin.picture";
    let id = id_param(p, C)?;
    let dark = match str_param(p, "theme") {
        None | Some("dark") => true,
        Some("light") => false,
        Some(t) => return Err(bad(C, format!("`theme` must be dark or light, not {t:?}"))),
    };
    let header = match str_param(p, "picture") {
        None | Some("header") => true,
        Some("icon") => false,
        Some(k) => return Err(bad(C, format!("`picture` must be header or icon, not {k:?}"))),
    };
    // a pixel filter's, else a plug-in's: both manifests carry the same two pictures
    let svg = if let Some(f) = crate::filter_plugins::registry().get(id) {
        let m = f.manifest();
        if header { m.header.as_ref().map(|h| h.for_theme(dark).to_string()) } else { m.icon.clone() }
    } else {
        with_manager(|m| {
            let i = m.get(id).ok_or_else(|| bad(C, format!("no plug-in {id:?} is installed")))?;
            let m = i.plugin.manifest();
            Ok(if header { m.header.as_ref().map(|h| h.for_theme(dark).to_string()) } else { m.icon.clone() })
        })?
    };
    Ok(json!({"svg": svg}))
}

fn run(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "plugin.run";
    let id = id_param(p, C)?;
    let command = str_param(p, "command").ok_or_else(|| bad(C, "missing `command`"))?;
    let args = p.get("args").cloned().unwrap_or(Value::Null);
    let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(false);
    let ids: Vec<u64> = s.targets(p)?.iter().map(|i| i.0).collect();
    let selection: Vec<String> = ids.iter().map(u64::to_string).collect();
    let source = source_param(s, p, C)?;
    let lib = s.plugin_library.clone();
    let begun = {
        let mut host = SessionHost(s);
        with_library(&lib, |m| m.begin_command(id, command, &args, &selection, &source, &mut host).map_err(|e| plugin_err(C, e)))?
    };
    let r = match begun {
        Begun::Message(m) => return Ok(noting_left_out(json!({"message": m, "ran": false}), ids.len())),
        Begun::Call(call) if call.is_job() => {
            return super::plugin_jobs::run(s, *call, wait).map(|v| noting_left_out(v, ids.len())).map_err(|e| plugin_err(C, e));
        }
        Begun::Call(mut call) => {
            if s.plugin_ask_user {
                call.ask_user();
            }
            let outcome = call.run(&mut SessionHost(s));
            let needs = call.take_needs();
            let name = call.plugin_name().to_string();
            let r = with_library(&lib, |m| m.end(*call, Some(outcome)).map_err(|e| plugin_err(C, e)));
            // the user is asked about each, once the command has ended (Allow runs it again)
            for request in needs {
                let mut rerun = json!({"plugin": id, "command": command, "args": args, "source": source});
                // the same photos (the selection may have changed by then)
                if !ids.is_empty() {
                    rerun["ids"] = json!(ids);
                }
                let ask = PluginAsk { plugin: id.to_string(), plugin_name: name.clone(), request, rerun, prepare: false };
                if !s.plugin_asks.contains(&ask) {
                    s.plugin_asks.push(ask);
                }
            }
            r
        }
    };
    // the command may have written the plug-in's own fields
    sync_fields(s);
    r.map(|v| noting_left_out(v, ids.len()))
}

/// A command's reply, with `selectionLeftOut` when the selection was larger than the plug-in was given.
fn noting_left_out(mut reply: Value, selected: usize) -> Value {
    let left_out = selected.saturating_sub(lcc_plugins::MAX_BATCH);
    if left_out == 0 {
        return reply;
    }
    // (a plug-in may answer any JSON: what is not an object is kept beside the note, as `result`)
    reply = match reply {
        Value::Object(o) => Value::Object(o),
        Value::Null => json!({}),
        other => json!({"result": other}),
    };
    if let Some(o) = reply.as_object_mut() {
        o.insert("selectionLeftOut".into(), json!(left_out));
    }
    reply
}

/// The `source` a command gets: the one in `p`, checked, else the Library source `s` shows.
fn source_param(s: &Session, p: &Value, cmd: &str) -> Result<Value> {
    match p.get("source") {
        None | Some(Value::Null) => Ok(super::plugin_library::source(s)),
        Some(v) => super::plugin_library::checked_source(v).map_err(|e| bad(cmd, e)),
    }
}

fn commands(_: &mut Session, _: &Value) -> Result<Value> {
    with_manager(|m| {
        let m: &Manager = m;
        let v: Vec<Value> = m
            .list()
            .filter(|p| p.enabled)
            .flat_map(|p| {
                let pm = p.plugin.manifest();
                pm.commands.iter().map(move |c| {
                    let values = m.command_values(&pm.id, &c.id, &c.dialog);
                    json!({"plugin": pm.id, "pluginName": pm.name, "command": c.id, "label": c.label, "menu": c.menu, "dialog": c.dialog,
                        "dialogKeeps": c.dialog_keeps, "prepare": c.prepare, "quickAction": c.quick_action, "values": values})
                })
            })
            .collect();
        Ok(Value::Array(v))
    })
}

/// Fields as JSON, each with its `value` from `values`.
fn fields_with_values(fields: &[lcc_plugins::Field], values: &serde_json::Map<String, Value>) -> Vec<Value> {
    fields
        .iter()
        .map(|f| {
            let mut v = serde_json::to_value(f).unwrap_or(Value::Null);
            v["value"] = values.get(&f.key).cloned().unwrap_or(Value::Null);
            v
        })
        .collect()
}

fn prepare(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "plugin.prepare";
    let id = id_param(p, C)?;
    let command = str_param(p, "command").ok_or_else(|| bad(C, "missing `command`"))?;
    let selection: Vec<String> = s.targets(p)?.iter().map(|i| i.0.to_string()).collect();
    let source = source_param(s, p, C)?;
    let lib = s.plugin_library.clone();
    let asking = s.plugin_ask_user;
    let mut needs = Vec::new();
    let mut name = String::new();
    let r = {
        let mut host = SessionHost(s);
        with_library(&lib, |m| {
            let prepared = if asking {
                m.prepare_command_asking(id, command, &selection, &source, &mut host, &mut needs)
            } else {
                m.prepare_command_from(id, command, &selection, &source, &mut host)
            };
            if let Some(p) = m.get(id) {
                name.clone_from(&p.plugin.manifest().name);
            }
            Ok(match prepared.map_err(|e| plugin_err(C, e))? {
                lcc_plugins::Prepared::Dialog { fields, error } => {
                    let values = m.command_values(id, command, &fields);
                    json!({"dialog": fields_with_values(&fields, &values), "error": error})
                }
                lcc_plugins::Prepared::Run(args) => json!({"run": args}),
                // (nothing runs: the message may rest on the part of the selection the plug-in was given)
                lcc_plugins::Prepared::Message(message) => noting_left_out(json!({"message": message}), selection.len()),
            })
        })
    };
    // the user is asked about each, whether the prepare step failed or not (Allow starts the
    // command again)
    for request in needs {
        let ask =
            PluginAsk { plugin: id.to_string(), plugin_name: name.clone(), request, rerun: json!({"plugin": id, "command": command}), prepare: true };
        if !s.plugin_asks.contains(&ask) {
            s.plugin_asks.push(ask);
        }
    }
    r
}

fn settings(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "plugin.settings";
    let id = id_param(p, C)?;
    let lib = s.plugin_library.clone();
    let mut host = SessionHost(s);
    let mut v = with_library(&lib, |m| {
        let lcc_plugins::SettingsView { fields, values, error } = m.settings(id, &mut host).map_err(|e| plugin_err(C, e))?;
        Ok(json!({"id": id, "fields": fields_with_values(&fields, &values), "values": values, "error": error}))
    })?;
    // a secret setting says whether one is kept, never what it is
    let keys: Vec<String> = v["fields"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| f["type"] == "secret")
        .filter_map(|f| f["key"].as_str().map(str::to_string))
        .collect();
    if !keys.is_empty() {
        let stored = super::plugin_secrets::stored(s, id, &keys);
        for f in v["fields"].as_array_mut().into_iter().flatten().filter(|f| f["type"] == "secret") {
            match &stored {
                Ok(m) => f["stored"] = m.get(f["key"].as_str().unwrap_or_default()).cloned().unwrap_or(Value::Null),
                Err(e) => {
                    f["stored"] = Value::Null;
                    f["storeError"] = json!(e);
                }
            }
        }
    }
    Ok(v)
}

fn set_settings(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "plugin.setSettings";
    let id = id_param(p, C)?;
    let values = p.get("values").ok_or_else(|| bad(C, "missing `values: {key: value}`"))?;
    let lib = s.plugin_library.clone();
    let mut host = SessionHost(s);
    with_library(&lib, |m| m.set_settings(id, values, &mut host).map(|v| json!({"id": id, "values": v})).map_err(|e| plugin_err(C, e)))
}

/// Most photos one metadata-suggestion call is asked about.
const MAX_SUGGEST_PHOTOS: usize = 1000;

fn suggest(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "plugin.suggestMetadata";
    let ids = s.targets(p)?;
    if ids.len() > MAX_SUGGEST_PHOTOS {
        return Err(bad(C, format!("suggestions are made for at most {MAX_SUGGEST_PHOTOS} photos at a time ({} given): select fewer", ids.len())));
    }
    let mut photos = Vec::new();
    for id in &ids {
        let mut v = s.execute("photo.inspect", &json!({"id": id.0})).map_err(|e| bad(C, e.to_string()))?;
        if v.get("id").is_none() {
            v["id"] = json!(id.0.to_string());
        }
        photos.push(v);
    }
    let lib = s.plugin_library.clone();
    let mut host = HookSession::plain(SessionHost(s));
    with_library(&lib, |m| Ok(Value::Array(m.suggest_metadata(&photos, &mut host))))
}

/// A plug-in call takes at most [`lcc_plugins::MAX_BATCH`] files: more are refused, never cut.
fn check_batch(files: &[Value], cmd: &str) -> Result<()> {
    let n = files.len();
    if n > lcc_plugins::MAX_BATCH {
        return Err(bad(cmd, format!("a plug-in takes at most {} files at a time ({n} given): pass them in parts", lcc_plugins::MAX_BATCH)));
    }
    Ok(())
}

fn post_export(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "plugin.postExport";
    let files = p.get("files").and_then(Value::as_array).ok_or_else(|| bad(C, "missing `files: [{path, photo?}]`"))?;
    check_batch(files, C)?;
    let lib = s.plugin_library.clone();
    let mut host = HookSession::plain(SessionHost(s));
    let r = with_library(&lib, |m| Ok(Value::Array(m.post_export(files, &mut host))));
    sync_fields(s);
    r
}

fn services(_: &mut Session, _: &Value) -> Result<Value> {
    with_manager(|m| {
        Ok(Value::Array(
            m.publish_services()
                .into_iter()
                .map(|(plugin, s)| json!({"kind": format!("{KIND_PREFIX}{plugin}"), "plugin": plugin, "id": s.id, "name": s.name, "comments": s.comments}))
                .collect(),
        ))
    })
}

/// Publish-service kinds of plug-ins: `plugin:<plugin id>`.
pub const KIND_PREFIX: &str = "plugin:";

/// Is `kind` an installed, enabled plug-in publish service?
pub fn is_plugin_kind(kind: &str) -> bool {
    kind.strip_prefix(KIND_PREFIX).is_some_and(|id| manager().as_ref().is_some_and(|m| m.publish_services().iter().any(|(p, _)| p == id)))
}

/// A photo's title, caption and keywords, sent with its upload.
#[derive(Clone, Debug, Default)]
pub struct PhotoMeta {
    pub title: String,
    pub caption: String,
    pub keywords: Vec<String>,
}

/// The [`lcc_plugins::publish::PublishTarget`] of a service's collection: the user's service and
/// the collection, named `name` (the album's name, or its folder when the album is gone).
pub fn publish_target(svc: &lcc_publish::ServiceConfig, coll: &lcc_publish::CollectionConfig, name: &str) -> lcc_plugins::publish::PublishTarget {
    lcc_plugins::publish::PublishTarget {
        account: json!({"id": svc.id, "name": svc.name, "settings": svc.settings}),
        collection: json!({"album": coll.album.0, "name": name, "folder": coll.folder}),
    }
}

/// Opens a `plugin:<id>` service; `None` for other kinds (the built-in ones). Without a session
/// the collection is named by its folder and uploads carry no title, caption or keywords; a
/// publish run opens it with them ([`open_plugin_service_with`]).
pub fn open_plugin_service(
    svc: &lcc_publish::ServiceConfig,
    coll: &lcc_publish::CollectionConfig,
) -> Option<std::result::Result<Box<dyn lcc_publish::PublishService>, lcc_publish::PublishError>> {
    open_plugin_service_with(svc, publish_target(svc, coll, &coll.folder), std::collections::HashMap::new())
}

/// [`open_plugin_service`] with the collection's target and the photos' metadata.
pub fn open_plugin_service_with(
    svc: &lcc_publish::ServiceConfig,
    target: lcc_plugins::publish::PublishTarget,
    meta: std::collections::HashMap<lcc_catalog::PhotoId, PhotoMeta>,
) -> Option<std::result::Result<Box<dyn lcc_publish::PublishService>, lcc_publish::PublishError>> {
    let id = svc.kind.strip_prefix(KIND_PREFIX)?;
    if !is_plugin_kind(&svc.kind) {
        return Some(Err(lcc_publish::PublishError::Config(format!("plug-in {id} is not installed, enabled, or a publish service"))));
    }
    let comments = plugin_service_comments(id);
    let batch = manager().as_ref().is_some_and(|m| m.publish_services().iter().any(|(p, s)| p == id && s.batch));
    let dir =
        std::env::temp_dir().join(format!("plugin-publish-{}-{}", std::process::id(), svc.id.replace(|c: char| !c.is_ascii_alphanumeric(), "_")));
    Some(Ok(Box::new(PluginService { plugin: id.to_string(), dir, target, meta, comments, batch, context: None })))
}

/// Whether plug-in `plugin`'s publish service declares remote comments.
pub fn plugin_service_comments(plugin: &str) -> bool {
    manager().as_ref().is_some_and(|m| m.publish_services().iter().any(|(p, s)| p == plugin && s.comments))
}

/// A plug-in's publish service as a [`lcc_publish::PublishService`]: each rendered photo is
/// written to a private temporary file, lent to the plug-in's `publish.upload` call, then deleted.
pub struct PluginService {
    plugin: String,
    dir: PathBuf,
    target: lcc_plugins::publish::PublishTarget,
    meta: std::collections::HashMap<lcc_catalog::PhotoId, PhotoMeta>,
    comments: bool,
    /// The service is told when a run begins and ends (`batch: true`, `publishBatch`).
    batch: bool,
    /// What its `publish.begin` answered, sent with each call of the run.
    context: Option<Value>,
}

/// The host a publish service's calls run against: `fs.copy` (the same verified copy every
/// other host gives), so a plug-in can copy the render it is lent. It holds no session: a publish
/// runs on a worker, and [`PluginService::with_publisher`] holds the manager lock.
struct PublishHost;

impl HostApi for PublishHost {
    fn copy_file(&mut self, req: &lcc_plugins::CopyRequest, tick: &mut dyn FnMut(u64) -> bool) -> std::result::Result<u64, String> {
        super::plugin_fs::copy_file(req, tick)
    }
}

fn pub_err(e: lcc_plugins::Error) -> lcc_publish::PublishError {
    lcc_publish::PublishError::Service(e.to_string())
}

impl PluginService {
    fn with_publisher<T>(
        &self,
        f: impl FnOnce(&mut lcc_plugins::publish::PluginPublisher<'_>) -> lcc_plugins::Result<T>,
    ) -> std::result::Result<T, lcc_publish::PublishError> {
        let mut g = manager();
        let m = g.get_or_insert_with(Manager::in_memory);
        lcc_plugins::publish::PluginPublisher::new(m, &self.plugin)
            .map(|p| p.with_target(self.target.clone()).with_context(self.context.clone()))
            .and_then(|mut p| f(&mut p))
            .map_err(pub_err)
    }
}

impl lcc_publish::PublishService for PluginService {
    fn kind(&self) -> &'static str {
        "plugin"
    }

    fn capabilities(&self) -> lcc_publish::Capabilities {
        lcc_publish::Capabilities { comments: self.comments, likes: false }
    }

    fn publish(&mut self, up: &lcc_publish::Upload<'_>) -> std::result::Result<lcc_publish::Published, lcc_publish::PublishError> {
        use lcc_plugins::publish::{PublishItem, PublishProvider};
        let io = |e: std::io::Error| lcc_publish::PublishError::Io(e.to_string());
        std::fs::create_dir_all(&self.dir).map_err(io)?;
        // only the file name, never a path the export settings could smuggle in
        let name: String = up.file_name.rsplit(['/', '\\']).next().unwrap_or("photo").chars().filter(|c| !c.is_control()).take(200).collect();
        let name = if name.is_empty() || name == "." || name == ".." { "photo".to_string() } else { name };
        let path = self.dir.join(name);
        std::fs::write(&path, up.bytes).map_err(io)?;
        let meta = self.meta.get(&up.photo).cloned().unwrap_or_default();
        let item = PublishItem {
            path: path.display().to_string(),
            photo: up.photo.0.to_string(),
            title: meta.title,
            caption: meta.caption,
            keywords: meta.keywords,
            remote_id: up.previous.map(str::to_string),
        };
        let r = self.with_publisher(|p| p.upload(&mut PublishHost, &item));
        let _ = std::fs::remove_file(&path);
        r.map(|r| lcc_publish::Published::new(r.remote_id))
    }

    fn remove(&mut self, remote_id: &str) -> std::result::Result<(), lcc_publish::PublishError> {
        use lcc_plugins::publish::PublishProvider;
        self.with_publisher(|p| p.delete(&mut PublishHost, remote_id))
    }

    fn comments(&mut self, remote_id: &str) -> std::result::Result<Vec<lcc_publish::Comment>, lcc_publish::PublishError> {
        use lcc_plugins::publish::PublishProvider;
        if !self.comments {
            return Ok(Vec::new());
        }
        let list = self.with_publisher(|p| p.comments(&mut PublishHost, remote_id))?;
        Ok(list.into_iter().map(|c| lcc_publish::Comment { author: c.author, text: c.text, date: c.date }).collect())
    }

    fn begin(&mut self, run: &lcc_publish::RunInfo) -> std::result::Result<(), lcc_publish::PublishError> {
        use lcc_plugins::publish::{PublishProvider, RunCounts};
        self.context = None;
        if !self.batch {
            return Ok(());
        }
        let counts = RunCounts { new: run.new, update: run.update, remove: run.remove };
        self.context = self.with_publisher(|p| p.begin(&mut PublishHost, &counts))?;
        Ok(())
    }

    fn finish(&mut self, summary: &lcc_publish::RunSummary) -> std::result::Result<Option<String>, lcc_publish::PublishError> {
        use lcc_plugins::publish::{PublishProvider, RunResult};
        if !self.batch {
            return Ok(None);
        }
        let results: Vec<RunResult> = summary
            .results
            .iter()
            .map(|r| RunResult { photo: r.photo.0.to_string(), remote_id: r.remote_id.clone(), removed: r.removed, error: r.error.clone() })
            .collect();
        let url = self.with_publisher(|p| p.end(&mut PublishHost, &results, summary.cancelled));
        self.context = None;
        url
    }
}

impl Drop for PluginService {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// After an export finished: runs the enabled export hooks on the written files (`[{path, …}]`),
/// then, when the export named one (`pluginDestination: {plugin, destination, args?}`), hands
/// the files to that plug-in export destination (its result is the last entry, with
/// `destination` set). `None` when nothing ran. Runs here, on the caller's thread; the app runs
/// the same calls on a worker ([`export_hooks`], [`ExportHooks::run`]).
pub fn after_export(s: &mut Session, files: &[Value], destination: Option<&Value>) -> Option<Vec<Value>> {
    let mut hooks = export_hooks(&s.plugin_library, files, destination)?;
    // on the session's thread: a plug-in busy with its queued work is waited for only briefly
    hooks.wait = super::plugin_jobs::SESSION_HOOK_WAIT;
    let r = hooks.run(&mut HookSession::plain(SessionHost(s)), &|| false, &mut |_, _| {});
    // hooks may have written their own fields (a "delivered" mark)
    sync_fields(s);
    Some(r)
}

/// The plug-in calls an export makes ([`after_export`]), planned under the manager's lock and run
/// without it, so a long upload neither blocks the manager nor (on a worker) the window.
pub struct ExportHooks {
    /// The library of the session the export ran in (see [`Session::plugin_library`]).
    library: String,
    #[allow(clippy::type_complexity)]
    calls: Vec<(String, Option<String>, std::result::Result<(Value, Vec<PathBuf>), lcc_plugins::Error>)>,
    /// How long the calls wait in all for plug-ins busy with a slice of their queued work.
    wait: std::time::Duration,
    /// Written files past [`lcc_plugins::MAX_BATCH`], which no plug-in is given: every result says how many.
    files_left_out: usize,
}

/// The results of `files` that wrote a file: what plug-in export hooks are given.
pub(crate) fn written_files(files: &[Value]) -> Vec<Value> {
    files.iter().filter(|f| crate::export::FileOutcome::written_path(f).is_some()).cloned().collect()
}

/// The plug-in calls after an export of `files` to `destination` from a session with `library`
/// open ([`Session::plugin_library`], see [`after_export`]); `None` when there are none.
pub fn export_hooks(library: &str, files: &[Value], destination: Option<&Value>) -> Option<ExportHooks> {
    let files = written_files(files);
    let destination = destination.filter(|d| d.is_object());
    if files.is_empty() {
        return None;
    }
    let dest = destination
        .map(|d| (d["plugin"].as_str().unwrap_or_default(), d["destination"].as_str().unwrap_or_default(), d.get("args").unwrap_or(&Value::Null)));
    // the destination's arguments are remembered for its dialog
    let calls = manager_for(library).as_mut().map(|m| m.export_calls(&files, dest)).unwrap_or_default();
    let files_left_out = files.len().saturating_sub(lcc_plugins::MAX_BATCH);
    if files_left_out > 0 && !calls.is_empty() {
        log::warn!("plug-in export hooks: {files_left_out} of {} files are past the most one call takes and are not given to them", files.len());
    }
    (!calls.is_empty()).then_some(ExportHooks { library: library.to_string(), calls, wait: super::plugin_jobs::HOOK_WAIT, files_left_out })
}

impl ExportHooks {
    /// How many plug-in calls there are.
    pub fn len(&self) -> usize {
        self.calls.len()
    }

    pub fn is_empty(&self) -> bool {
        self.calls.is_empty()
    }

    /// Runs the calls in order, the manager's lock held only to hand each one out and back.
    /// `cancelled` is asked before each call (a running plug-in call can't be interrupted): the
    /// rest are reported as cancelled. `progress(done, plug-in id)` before each. One result per
    /// call: `{plugin, ok | error}`, the destination's with `destination` too.
    pub fn run(self, host: &mut dyn HostApi, cancelled: &dyn Fn() -> bool, progress: &mut dyn FnMut(usize, &str)) -> Vec<Value> {
        let mut out = Vec::with_capacity(self.calls.len());
        let until = std::time::Instant::now() + self.wait;
        for (k, (id, dest, call)) in self.calls.into_iter().enumerate() {
            progress(k, &id);
            let r = if cancelled() {
                Err("cancelled".to_string())
            } else {
                call.map_err(|e| e.to_string()).and_then(|(req, lent)| {
                    let mut pending = super::plugin_jobs::begin_hook(&self.library, &id, host, until, |m| m.begin(&id, req.clone(), lent.clone()))
                        .map_err(|e| e.to_string())?;
                    let outcome = pending.run(host);
                    let mut g = manager_for(&self.library);
                    let m = g.get_or_insert_with(Manager::in_memory);
                    m.end(pending, Some(outcome)).map_err(|e| e.to_string())
                })
            };
            let mut v = match r {
                Ok(v) => json!({"plugin": id, "ok": v}),
                Err(e) => json!({"plugin": id, "error": e}),
            };
            if let Some(d) = dest {
                v["destination"] = json!(d);
            }
            if self.files_left_out > 0 {
                v["filesLeftOut"] = json!(self.files_left_out);
            }
            out.push(v);
        }
        out
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: import hooks run only on a thread that asks for them, so a test's hook plug-in
    /// (the manager is process-wide) never reaches other tests' imports.
    pub(crate) static TEST_IMPORT_HOOKS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether import hooks run here (always, outside tests).
fn import_hooks_on() -> bool {
    #[cfg(test)]
    {
        TEST_IMPORT_HOOKS.with(std::cell::Cell::get)
    }
    #[cfg(not(test))]
    {
        true
    }
}

/// What a plug-in's `beforeImport` hook decided for one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BeforeImportDecision {
    /// Import the file as it is.
    AsIs,
    /// Import `path` instead (checked: absolute, readable, a supported format). `temporary`: the
    /// host deletes it once a copying import has catalogued its copy.
    Replace { path: String, temporary: bool },
    /// Leave the file out of the import.
    Skip,
}

/// What a `beforeImport` call may do with the path its reply names ([`before_import_reply`]),
/// asked of the call before it goes back.
#[derive(Clone, Copy, Debug, Default)]
struct ReplyAccess {
    readable: bool,
    writable: bool,
}

/// The reply a before-import call gives, checked: `{}` (as is), `{"replace": path, "temporary"?:
/// true}` (a valid path only) or `{"skip": true}`. Anything else is an error the caller logs,
/// keeping the file it asked about. `asked`: the file the plug-in was asked about; `original`:
/// the one the import found; `found`: every file the import found (none of them may stand in for
/// another); `scratch`: the import's scratch folder; `mode`: how the import takes
/// the file (one that copies may take a replacement there or a temporary one; one that moves
/// removes it, so only one the plug-in may write); `access`: what the call may do with the
/// replacement's path (it is only imported when the plug-in may read it, and the host deletes or
/// moves it only when the plug-in may write it).
#[allow(clippy::too_many_arguments)]
fn before_import_reply(
    v: &Value,
    asked: &str,
    original: &str,
    found: &FoundFiles,
    scratch: Option<&Path>,
    mode: crate::import::HookMode,
    access: ReplyAccess,
) -> std::result::Result<BeforeImportDecision, String> {
    let copies = mode.copies;
    if v.get("skip").and_then(Value::as_bool) == Some(true) {
        return Ok(BeforeImportDecision::Skip);
    }
    let temporary = match v.get("temporary") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("`temporary` must be true or false".into()),
    };
    match v.get("replace") {
        None | Some(Value::Null) => Ok(BeforeImportDecision::AsIs),
        Some(Value::String(p)) => {
            if Path::new(p) == Path::new(asked) && !temporary {
                return Ok(BeforeImportDecision::AsIs);
            }
            if !Path::new(p).is_absolute() {
                return Err(format!("{p}: not an absolute path"));
            }
            // canonical: every check below compares canonical forms (a plain form is only what
            // goes back, and a long path or an odd name keeps its verbatim one on Windows)
            let real = canonical(p).map_err(|e| format!("{p} can't be found ({e})"))?;
            if !real.is_file() {
                return Err(format!("{p}: not a file"));
            }
            if !crate::import::is_supported(&real) {
                return Err(format!("{p}: the library doesn't import this format"));
            }
            // the file asked about, or the one the import found, under another name
            let same = |f: &str| canonical(f).is_ok_and(|c| c == real);
            if same(asked) || same(original) {
                if temporary {
                    return Err(format!("{p}: the file the import found (or the one asked about) can't be a temporary replacement"));
                }
                if same(asked) {
                    return Ok(BeforeImportDecision::AsIs);
                }
            }
            if found.is_other(&real, asked, original) {
                return Err(format!("{p}: another file this import found can't stand in for this one"));
            }
            if !access.readable {
                return Err(format!("{p}: not a file this plug-in may read"));
            }
            let in_scratch = scratch.and_then(|d| std::fs::canonicalize(d).ok()).is_some_and(|d| real.starts_with(d));
            if mode.name == "move" && !in_scratch && !access.writable {
                return Err(format!(
                    "{p}: this import moves the file it reads, so the replacement must be in tmpDir or in a folder this plug-in may write"
                ));
            }
            if (temporary || in_scratch) && !copies {
                return Err(format!(
                    "{p}: this import adds files where they are, so a temporary replacement (or one in tmpDir) would be gone after it; write it to a folder of your own and leave `temporary` out"
                ));
            }
            if temporary && !in_scratch && !access.writable {
                return Err(format!("{p}: `temporary` needs the replacement in tmpDir or in a folder this plug-in may write"));
            }
            // (lent and recorded plain where that names the same file)
            Ok(BeforeImportDecision::Replace { path: lcc_plugins::paths::shown(&real), temporary })
        }
        Some(_) => Err("`replace` must be a path".into()),
    }
}

/// `p` (as a plug-in wrote it: a lent Windows verbatim path may hold `/`) with links resolved:
/// the canonical form (verbatim on Windows) every containment and identity check compares.
fn canonical(p: &str) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(lcc_plugins::paths::from_plugin(p))
}

/// The files an import found, by lower-case file name, for [`before_import_reply`]: a plug-in may
/// not name one of them as another's replacement (its sidecars, companion JPEG and, as a
/// temporary one, the file itself would go with the file it stood for). Only the few of the same
/// name are looked at on disk.
#[derive(Debug, Default)]
pub(crate) struct FoundFiles(std::collections::HashMap<String, Vec<String>>);

impl FoundFiles {
    /// The index of `files`.
    pub(crate) fn new(files: &[String]) -> FoundFiles {
        let mut by_name: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
        for f in files {
            if let Some(name) = Path::new(f).file_name() {
                by_name.entry(name.to_string_lossy().to_lowercase()).or_default().push(f.clone());
            }
        }
        FoundFiles(by_name)
    }

    /// Whether canonical `real` is one of the files, other than `asked` and `original`.
    fn is_other(&self, real: &Path, asked: &str, original: &str) -> bool {
        let Some(name) = real.file_name() else { return false };
        let Some(same_name) = self.0.get(&name.to_string_lossy().to_lowercase()) else { return false };
        same_name.iter().filter(|f| *f != asked && *f != original).any(|f| std::fs::canonicalize(f).is_ok_and(|c| c == real))
    }
}

/// An import's scratch folder for its `beforeImport` hooks: one private folder under the run
/// folders ([`Manager::runs_root`]), a sub-folder per plug-in lent to it as `tmpDir`, removed
/// with everything in it when the import ends (when this is dropped; after a crash, a later start
/// sweeps it like a program's run folder).
#[derive(Debug)]
pub struct ImportScratch(lcc_plugins::RunDir);

impl ImportScratch {
    /// A new scratch folder (`None`, logged: it couldn't be made, and the hooks get no `tmpDir`).
    fn create(library: &str) -> Option<ImportScratch> {
        let root = manager_for(library).as_ref().map(Manager::runs_root)?;
        lcc_plugins::RunDir::create(&root).map(ImportScratch).inspect_err(|e| log::warn!("beforeImport: no tmpDir: {e}")).ok()
    }

    /// The folder.
    pub fn path(&self) -> &Path {
        self.0.path()
    }

    /// The `n`th plug-in's (`id`) folder in it, made when missing (`None`, logged: it can't be).
    fn dir_for(&self, n: usize, id: &str) -> Option<PathBuf> {
        let d = self.path().join(format!("{n}-{id}"));
        std::fs::create_dir_all(&d).inspect_err(|e| log::warn!("beforeImport: no tmpDir {}: {e}", d.display())).ok()?;
        Some(d)
    }
}

/// What every `beforeImport` hook of one import shares ([`before_import_chain`]).
struct ImportAsk<'a> {
    library: &'a str,
    source: &'a Value,
    scratch: Option<&'a ImportScratch>,
    mode: crate::import::HookMode,
    /// Every file the import found ([`FoundFiles`]).
    found: &'a FoundFiles,
    /// Someone started the import and is there for it (the request's `attended`).
    attended: bool,
    /// Until when a plug-in busy with a slice of its queued work is waited for
    /// ([`super::plugin_jobs::begin_hook`]): one deadline for the whole batch.
    until: std::time::Instant,
}

/// Asks plug-in `id` about `path` (the file the import would read now; `original`: the one it
/// found) on `host`: `Ok(its decision)`; `Err` (logged by the caller, keeping `path`) when it
/// couldn't be asked, the call failed, or the reply was bad.
fn before_import_one(
    ask: &ImportAsk,
    host: &mut dyn HostApi,
    id: &str,
    path: &str,
    original: &str,
    tmp_dir: Option<&Path>,
    previous: Option<Value>,
) -> std::result::Result<BeforeImportDecision, String> {
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let mut call = {
        let req =
            lcc_plugins::BeforeImportAsk { path, original, size, source: ask.source, tmp_dir, mode: ask.mode.name, attended: ask.attended, previous };
        // a plug-in busy with a slice of its queued work is waited for
        super::plugin_jobs::begin_hook(ask.library, id, host, ask.until, |m| m.before_import_call_for(id, &req)).map_err(|e| e.to_string())?
    };
    let outcome = call.run(host);
    // (asked of the call before it goes back: what the plug-in may read and write)
    let access = match outcome.value.as_ref().ok().and_then(|v| v.get("replace")).and_then(Value::as_str) {
        Some(p) => ReplyAccess { readable: call.may_read(p), writable: call.may_write(p) },
        None => ReplyAccess::default(),
    };
    let reply = {
        let mut g = manager_for(ask.library);
        let m = g.get_or_insert_with(Manager::in_memory);
        m.end(call, Some(outcome)).map_err(|e| e.to_string())?
    };
    before_import_reply(&reply, path, original, ask.found, ask.scratch.map(ImportScratch::path), ask.mode, access)
}

/// What the `beforeImport` hooks made of one file ([`before_import_chain`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportChoice {
    /// Import it as it is.
    Keep,
    /// Import another file in its place.
    Replace(crate::import::Replaced),
    /// Leave it out.
    Skip,
}

/// Asks every enabled plug-in with the `beforeImport` hook about `original`, one after another
/// ([`Manager::before_import_plugins`]), each told what the one before answered (`previous`) and
/// asked about the file the import would read by then (its `path`; `original` too once that is a
/// replacement). A failing plug-in is logged and passed over; a skip ends it. A replacement gone
/// before the end (a later plug-in removed it) is passed over too: the file the import found is
/// imported. Temporary replacements nothing imports any more are deleted.
fn before_import_chain(ask: &ImportAsk, host: &mut dyn HostApi, original: &str) -> ImportChoice {
    let ids = manager_for(ask.library).as_ref().map(Manager::before_import_plugins).unwrap_or_default();
    let mut current = original.to_string();
    let mut temporary = false;
    let mut previous: Option<Value> = None;
    // temporary replacements a later answer replaced (deleted at the end)
    let mut dropped: Vec<String> = Vec::new();
    let mut skip = false;
    for (n, id) in ids.iter().enumerate() {
        let tmp = ask.scratch.and_then(|s| s.dir_for(n, id));
        match before_import_one(ask, host, id, &current, original, tmp.as_deref(), previous.take()) {
            Err(e) => {
                // the error stays in the app's log: it may carry the failing plug-in's own text,
                // which the next (another, untrusted) plug-in is not told
                log::warn!("beforeImport {id} {current}: {e}");
                previous = Some(json!({"plugin": id, "failed": true}));
            }
            Ok(BeforeImportDecision::AsIs) => previous = Some(json!({"plugin": id})),
            Ok(BeforeImportDecision::Skip) => {
                skip = true;
                break;
            }
            Ok(BeforeImportDecision::Replace { path, temporary: t }) => {
                previous = Some(json!({"plugin": id, "replace": path, "temporary": t}));
                let before = std::mem::replace(&mut current, path);
                if temporary {
                    dropped.push(before);
                }
                temporary = t;
            }
        }
    }
    let choice = if skip {
        ImportChoice::Skip
    } else if current == original {
        ImportChoice::Keep
    } else if !Path::new(&current).is_file() {
        log::warn!("beforeImport {original}: the replacement {current} is gone; the file itself is imported");
        ImportChoice::Keep
    } else {
        ImportChoice::Replace(crate::import::Replaced { file: current.clone(), original: original.to_string(), temporary })
    };
    // a temporary replacement nothing imports: deleted now (one in the scratch folder goes with it)
    if temporary && !matches!(choice, ImportChoice::Replace(_)) {
        dropped.push(current);
    }
    // never the file the import found, nor the one it imports now (a later plug-in may have
    // named a temporary replacement again)
    let keep = |f: &str| {
        let real = std::fs::canonicalize(f).ok();
        let is = |other: &str| f == other || real.is_some() && std::fs::canonicalize(other).ok() == real;
        is(original) || matches!(&choice, ImportChoice::Replace(r) if is(&r.file))
    };
    for f in dropped.iter().filter(|f| ask.scratch.is_none_or(|s| !Path::new(f).starts_with(s.path())) && !keep(f)) {
        if let Err(e) = std::fs::remove_file(f)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("beforeImport: temporary {f} not deleted: {e}");
        }
    }
    choice
}

/// Runs a batch of files through [`before_import_chain`]: skipped files are counted in `skipped`;
/// returns the files to import, in order, and the replacements among them (each for one file:
/// one named again for another file is passed over, that file imported as it is). Cancel checked per
/// file (once set, the rest go through as they are).
fn before_import_batch(
    ask: &ImportAsk,
    host: &mut dyn HostApi,
    files: Vec<String>,
    cancel: &std::sync::atomic::AtomicBool,
    skipped: &mut usize,
) -> (Vec<String>, Vec<crate::import::Replaced>) {
    use std::sync::atomic::Ordering::Relaxed;
    let mut out = Vec::with_capacity(files.len());
    let mut replaced = Vec::new();
    for f in files {
        if cancel.load(Relaxed) {
            out.push(f);
            continue;
        }
        match before_import_chain(ask, host, &f) {
            ImportChoice::Keep => out.push(f),
            ImportChoice::Skip => *skipped += 1,
            // one replacement stands for one file: the import knows it by its path
            ImportChoice::Replace(r) if replaced.iter().any(|o: &crate::import::Replaced| o.file == r.file) => {
                log::warn!("beforeImport {f}: {} already stands in for another file of this import; the file itself is imported", r.file);
                out.push(f);
            }
            ImportChoice::Replace(r) => {
                out.push(r.file.clone());
                replaced.push(r);
            }
        }
    }
    (out, replaced)
}

/// A before-import hook built for one import: every enabled plug-in with the `beforeImport` hook
/// ([`before_import_chain`]) is asked about each file as it is prepared, its catalog requests
/// relayed to the session's thread ([`super::plugin_programs::answer_requests`]; a session nobody
/// answers for refuses them at once, so the files import as is). Built on the session's thread
/// with [`before_import_hook`]; [`BeforeImportHook::filter`] runs on the thread that prepares the
/// files. `attended`: the import was started by the user, so the hook may start granted programs
/// ([`Relayed::StartProgram`]). It holds the import's scratch folder: dropped with the import.
pub struct BeforeImportHook {
    library: String,
    source: Value,
    host: std::sync::Mutex<RelayHost>,
    scratch: Option<ImportScratch>,
    attended: bool,
}

impl BeforeImportHook {
    /// Filters a batch of files through the hooks on the preparing thread (`mode`: how the import
    /// takes them): `skip`ped files are counted in `skipped`, a failed ask keeps the file. The
    /// files to import and the replacements among them. Cancel checked per file.
    /// `found`: every file of the import (`None`: the batch is all there is to go by).
    pub(crate) fn filter(
        &self,
        files: Vec<String>,
        found: Option<&FoundFiles>,
        mode: crate::import::HookMode,
        cancel: &std::sync::atomic::AtomicBool,
        skipped: &mut usize,
    ) -> (Vec<String>, Vec<crate::import::Replaced>) {
        let mut host = self.host.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let until = std::time::Instant::now() + super::plugin_jobs::HOOK_WAIT;
        let batch;
        let found = match found {
            Some(f) => f,
            None => {
                batch = FoundFiles::new(&files);
                &batch
            }
        };
        let ask =
            ImportAsk { library: &self.library, source: &self.source, scratch: self.scratch.as_ref(), mode, found, attended: self.attended, until };
        before_import_batch(&ask, &mut *host, files, cancel, skipped)
    }
}

/// The Library source the session shows, as a plug-in request gets it (`source`): what
/// [`before_import_hook`] and [`after_import`] send.
pub fn import_source(s: &Session) -> Value {
    super::plugin_library::source(s)
}

/// Whether an enabled plug-in has the `beforeImport` hook (`after`: the `afterImport` one).
fn any_import_hook(library: &str, after: bool) -> bool {
    let mut g = manager_for(library);
    g.as_mut().is_some_and(|m| m.any_hook(|mf| if after { mf.hooks.after_import } else { mf.hooks.before_import }))
}

/// The before-import hook for an import from the session `s` shows ([`Session::plugin_library`]),
/// asking with `source` as its `source`; `None` when no enabled plug-in has the hook. `attended`:
/// the import was started by the user, so the hook may start granted programs. The UI builds it
/// on the session's thread and its worker calls [`BeforeImportHook::filter`]; the `library.import`
/// command filters on the session's thread with [`before_import_files`] instead.
pub fn before_import_hook(s: &Session, source: Value, attended: bool) -> Option<std::sync::Arc<BeforeImportHook>> {
    if !import_hooks_on() {
        return None;
    }
    let library = s.plugin_library.clone();
    if !any_import_hook(&library, false) {
        return None;
    }
    let host = {
        // the process-wide relay pair (a `program.end` hook's and a job's): its requests are
        // answered every frame; a session nobody answers for refuses them at once
        let relay = RelayHost::new(super::plugin_programs::relay_sender(), s);
        if attended { relay.allowing_program_start() } else { relay }
    };
    let scratch = ImportScratch::create(&library);
    Some(std::sync::Arc::new(BeforeImportHook { library, source, host: std::sync::Mutex::new(host), scratch, attended }))
}

/// What [`before_import_files`] made of a batch.
pub(crate) struct HookedFiles {
    /// The files to import, in order.
    pub files: Vec<String>,
    /// The replacements among them.
    pub replaced: Vec<crate::import::Replaced>,
    /// The import's scratch folder, kept until the import has ended: its `afterImport` hooks may
    /// still read from it.
    pub scratch: Option<std::sync::Arc<ImportScratch>>,
}

/// Asks the before-import hooks about each file of a batch on the session's thread (the
/// `library.import` command path, where a relayed call would wait for the very thread it is on):
/// `skip`ped files are counted in `skipped`, a failed ask keeps the file. Cancel checked per file.
/// `attended`: the user started this import ([`crate::import::ImportOptions::attended`]), so the
/// hooks may start granted programs; background and agent-driven imports are not. A plug-in busy
/// with a slice of its queued work is waited for at most [`super::plugin_jobs::SESSION_HOOK_WAIT`]
/// over the whole batch.
pub(crate) fn before_import_files(
    s: &mut Session,
    files: Vec<String>,
    mode: crate::import::HookMode,
    attended: bool,
    cancel: &std::sync::atomic::AtomicBool,
    skipped: &mut usize,
) -> HookedFiles {
    let library = s.plugin_library.clone();
    if !import_hooks_on() || !any_import_hook(&library, false) {
        return HookedFiles { files, replaced: Vec::new(), scratch: None };
    }
    let source = super::plugin_library::source(s);
    let scratch = ImportScratch::create(&library);
    let mut host = HookSession(SessionHost(s), attended);
    let until = std::time::Instant::now() + super::plugin_jobs::SESSION_HOOK_WAIT;
    let found = FoundFiles::new(&files);
    let ask = ImportAsk { library: &library, source: &source, scratch: scratch.as_ref(), mode, found: &found, attended, until };
    let (files, replaced) = before_import_batch(&ask, &mut host, files, cancel, skipped);
    HookedFiles { files, replaced, scratch: scratch.map(std::sync::Arc::new) }
}

/// After an import's batch was committed (`library.import`, the session's thread): each enabled
/// plug-in with the `afterImport` hook gets the imported photos ([`Manager::after_import_calls`],
/// each as `photo.inspect` JSON, as the metadata hook's `photos`, with `import {from,
/// replacedFrom?, replacementFailed?, sidecars, companion}` where `origins` has one) and the import's `source`; the
/// photos' files and those named in `import` are lent for reading. One `{plugin, ok | error}` per
/// plug-in (empty: none). A failing plug-in never fails the import.
pub fn after_import(s: &mut Session, ids: &[u64], origins: &[(u64, crate::import::ImportOrigin)]) -> Vec<Value> {
    if ids.is_empty() || !import_hooks_on() {
        return Vec::new();
    }
    let library = s.plugin_library.clone();
    if !any_import_hook(&library, true) {
        return Vec::new();
    }
    let planned = {
        let mut photos = Vec::new();
        let mut lent: Vec<PathBuf> = Vec::new();
        for id in ids.iter().take(1000) {
            let mut v = match s.execute("photo.inspect", &json!({"id": id})) {
                Ok(v) => v,
                Err(_) => continue,
            };
            if v.get("id").is_none() {
                v["id"] = json!(id.to_string());
            }
            if let Some(lcc_catalog::Source::File { path }) = s.catalog.photo(lcc_catalog::PhotoId(*id)).map(|p| &p.source) {
                lent.push(PathBuf::from(path));
            }
            if let Some((_, o)) = origins.iter().find(|(i, _)| i == id) {
                v["import"] = json!({"from": o.from, "sidecars": o.sidecars, "companion": o.companion});
                if let Some(r) = &o.replaced_from {
                    v["import"]["replacedFrom"] = json!(r);
                }
                // (named, not lent: a temporary one is deleted by now)
                if let Some(r) = &o.replacement_failed {
                    v["import"]["replacementFailed"] = json!(lcc_plugins::paths::shown(r));
                }
                lent.extend(std::iter::once(&o.from).chain(&o.replaced_from).chain(&o.sidecars).chain(&o.companion).map(PathBuf::from));
            }
            photos.push(v);
        }
        if photos.is_empty() {
            return Vec::new();
        }
        let source = super::plugin_library::source(s);
        let ids = manager_for(&library).as_ref().map(Manager::after_import_plugins).unwrap_or_default();
        (ids, photos, source, lent)
    };
    let (ids, photos, source, lent) = planned;
    if ids.is_empty() {
        return Vec::new();
    }
    let mut host = HookSession::plain(SessionHost(s));
    let mut out = Vec::with_capacity(ids.len());
    // (one deadline for every plug-in: this is the session's thread)
    let until = std::time::Instant::now() + super::plugin_jobs::SESSION_HOOK_WAIT;
    for id in ids {
        // a plug-in busy with a slice of its queued work is waited for (its relayed requests
        // answered meanwhile)
        let call = super::plugin_jobs::begin_hook(&library, &id, &mut host, until, |m| m.after_import_call_for(&id, &photos, &source, &lent));
        let r = call.map_err(|e| e.to_string()).and_then(|mut call| {
            let outcome = call.run(&mut host);
            let mut g = manager_for(&library);
            let m = g.get_or_insert_with(Manager::in_memory);
            m.end(call, Some(outcome)).map_err(|e| e.to_string())
        });
        out.push(match r {
            Ok(v) => json!({"plugin": id, "ok": v}),
            Err(e) => json!({"plugin": id, "error": e}),
        });
    }
    // hooks may have written their own fields (a "seen" mark)
    sync_fields(s);
    out
}

/// Whether an import committing now should note where its photos came from
/// ([`crate::import::ImportOrigin`], for [`after_import`]): an enabled plug-in has the
/// `afterImport` hook.
pub(crate) fn wants_import_origins(s: &Session) -> bool {
    import_hooks_on() && any_import_hook(&s.plugin_library, true)
}

/// A catalog request a plug-in made from a worker thread ([`relay_host`]), answered on the thread that owns
/// the session with [`HostRequest::answer`].
pub struct HostRequest {
    /// The host call: a catalog read, `metadata.setStandard`, `library.add`, `photo.pixels`,
    /// `develop.setCrop` or `photo.virtualCopy`.
    method: Relayed,
    params: Value,
    reply: std::sync::mpsc::Sender<std::result::Result<Value, String>>,
    /// The library the call came from ([`Session::library_generation`] when the host was made):
    /// photo ids are per library, so a request is answered only while that library is open
    /// (FX-144).
    library: u64,
    /// Who got to the request first: the session's thread taking it (`TAKEN`) or a caller
    /// that gave up waiting (`ABANDONED`), so a request is never run after its caller was
    /// told it failed.
    state: std::sync::Arc<std::sync::atomic::AtomicU8>,
}

/// A host call [`RelayHost`] hands to the session's thread.
#[derive(Clone, Debug)]
pub(super) enum Relayed {
    /// A catalog read (`catalog.query`, …).
    Catalog(String),
    /// `metadata.setStandard`.
    SetMetadata,
    /// `library.add`.
    LibraryAdd,
    /// `library.remove`.
    LibraryRemove,
    /// `library.import`.
    LibraryImport,
    /// A job's held writes, to apply as one undo step ([`super::plugin_held`]).
    ApplyHeld(super::plugin_held::Handoff),
    /// `photo.pixels`: `{photo, longEdge}`, already checked. The session's thread only finds the
    /// source and leaves it here; the caller decodes it on its own thread.
    Pixels(std::sync::Arc<std::sync::Mutex<Option<super::plugin_develop::PixelsSource>>>),
    /// `develop.setCrop`: `{photo, rect, angle}`, already checked.
    SetCrop,
    /// `photo.virtualCopy`: `{photo, name}`, already checked.
    VirtualCopy,
    /// `program.start` from a `beforeImport` hook on an attended import: the session's thread
    /// starts it ([`super::plugin_programs::start`]) and answers at once (the run is watched on
    /// its own thread; `program.end` comes there later).
    StartProgram(std::sync::Arc<std::sync::Mutex<Option<lcc_plugins::StartRequest>>>),
    /// `secrets.get` / `secrets.set` / `secrets.delete`, already checked: the session's secret
    /// store ([`super::plugin_secrets::run`]). Not tied to the library open.
    Secret(lcc_plugins::SecretRequest),
    /// A saved upload server for `sftp.*` (`{name, login}`): the session's thread reads it (and with
    /// `login` its login, [`super::plugin_sftp::saved`]) and leaves it here. Not tied to the library
    /// open.
    SftpServer(std::sync::Arc<std::sync::Mutex<Option<lcc_plugins::sftp::SavedServer>>>),
}

/// [`Relayed::Pixels`]'s parameters, and back.
pub(super) fn pixels_params(photo: &str, long_edge: u32) -> Value {
    json!({"photo": photo, "longEdge": long_edge})
}

/// [`Relayed::SetCrop`]'s parameters, and back.
pub(super) fn crop_params(photo: &str, rect: [f64; 4], angle: Option<f64>) -> Value {
    json!({"photo": photo, "rect": rect, "angle": angle})
}

/// [`Relayed::VirtualCopy`]'s parameters, and back.
pub(super) fn copy_params(photo: &str, name: Option<&str>) -> Value {
    json!({"photo": photo, "name": name})
}

fn relayed_copy(host: &mut SessionHost<'_>, p: &Value) -> std::result::Result<Value, String> {
    let photo = p["photo"].as_str().ok_or("photo.virtualCopy: missing photo")?;
    host.virtual_copy(photo, p["name"].as_str())
}

fn relayed_pixels(
    s: &mut Session,
    p: &Value,
    slot: &std::sync::Mutex<Option<super::plugin_develop::PixelsSource>>,
) -> std::result::Result<Value, String> {
    let photo = p["photo"].as_str().ok_or("photo.pixels: missing photo")?;
    let edge = p["longEdge"].as_u64().and_then(|e| u32::try_from(e).ok()).ok_or("photo.pixels: missing longEdge")?;
    let source = super::plugin_develop::pixels_source(s, photo, edge)?;
    *slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(source);
    Ok(Value::Null)
}

fn relayed_crop(host: &mut SessionHost<'_>, p: &Value) -> std::result::Result<Value, String> {
    let photo = p["photo"].as_str().ok_or("develop.setCrop: missing photo")?;
    let v: Vec<f64> = p["rect"].as_array().into_iter().flatten().filter_map(Value::as_f64).collect();
    let rect: [f64; 4] = v.try_into().map_err(|_| "develop.setCrop: missing rect")?;
    host.set_crop(photo, rect, p["angle"].as_f64())
}

/// [`Relayed::SftpServer`]: the saved server named `p.name`, left in `slot` (its login never goes
/// through a JSON value).
fn relayed_sftp_server(
    s: &mut Session,
    p: &Value,
    slot: &std::sync::Mutex<Option<lcc_plugins::sftp::SavedServer>>,
) -> std::result::Result<Value, String> {
    let name = p["name"].as_str().ok_or("sftp: missing the server's name")?;
    let saved = super::plugin_sftp::saved(s, name, p["login"].as_bool() == Some(true))?;
    *slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(saved);
    Ok(Value::Null)
}

/// [`Relayed::SftpServer`] for `name` through `ask` (waiting as long as the caller does), then the
/// server the session's thread left.
pub(super) fn sftp_server_via(
    name: &str,
    login: bool,
    ask: impl FnOnce(Relayed, &Value) -> std::result::Result<Value, String>,
) -> std::result::Result<lcc_plugins::sftp::SavedServer, String> {
    let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
    ask(Relayed::SftpServer(slot.clone()), &json!({"name": name, "login": login}))?;
    let saved = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    saved.ok_or_else(|| "sftp: the app gave no saved server".to_string())
}

const WAITING: u8 = 0;
const TAKEN: u8 = 1;
const ABANDONED: u8 = 2;

impl HostRequest {
    /// Answers the request from `s`, with the same checks as a call on the session's thread.
    /// A request its caller gave up on is skipped.
    pub fn answer(self, s: &mut Session) {
        use std::sync::atomic::Ordering;
        if self.state.compare_exchange(WAITING, TAKEN, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return;
        }
        // secrets are the plug-in's, whatever library is open
        if let Relayed::Secret(req) = &self.method {
            let _ = self.reply.send(super::plugin_secrets::run(s, req));
            return;
        }
        // and saved upload servers the user's
        if let Relayed::SftpServer(slot) = &self.method {
            let _ = self.reply.send(relayed_sftp_server(s, &self.params, slot));
            return;
        }
        if self.library != s.library_generation() {
            // another library was opened since the plug-in's call began: the same numbers name
            // other photos there, so nothing is read or written
            let _ = self.reply.send(Err(LIBRARY_CLOSED.into()));
            return;
        }
        let mut host = SessionHost(s);
        let r = match &self.method {
            Relayed::Catalog(m) => host.catalog(m, &self.params),
            Relayed::SetMetadata => host.set_metadata(&self.params),
            Relayed::LibraryAdd => host.library_add(&self.params),
            Relayed::LibraryRemove => host.library_remove(&self.params),
            Relayed::LibraryImport => host.library_import(&self.params),
            Relayed::ApplyHeld(slot) => super::plugin_held::apply_handoff(host.0, slot),
            Relayed::Pixels(slot) => relayed_pixels(host.0, &self.params, slot),
            Relayed::SetCrop => relayed_crop(&mut host, &self.params),
            Relayed::VirtualCopy => relayed_copy(&mut host, &self.params),
            Relayed::StartProgram(run) => {
                let taken = run.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
                match taken {
                    Some(run) => host.start_program(run).map(|_| Value::Null),
                    None => Err("program.start: already answered".into()),
                }
            }
            Relayed::Secret(req) => host.secret(req),
            Relayed::SftpServer(slot) => relayed_sftp_server(host.0, &self.params, slot),
        };
        let _ = self.reply.send(r);
    }
}

/// Why a relayed request was refused after a library switch (FX-144).
pub(super) const LIBRARY_CLOSED: &str =
    "the library this plug-in call started in has been closed: nothing was read or changed in the library open now";

/// Why a hook can't start a program: a run starts from a plug-in command, which the user chose,
/// unless the program's entry says `hooks: true` (a standing grant).
pub(super) const HOOK_NO_START: &str = "program.start is not available in hooks or export destinations; start the program from a command (or give its entry `\"hooks\": true`, which the user grants once)";

/// Why a hook can't run a program (`program.run`): as [`HOOK_NO_START`].
pub(super) const HOOK_NO_RUN: &str = "program.run is not available in hooks or export destinations for this program; run it from a command (or give its entry `\"hooks\": true`, which the user grants once)";

/// Where [`RelayHost::spawn_job`] queues work: the session's library and activity stack.
#[derive(Clone)]
pub(super) struct SpawnTo {
    pub library: String,
    pub activity: crate::activity::Activity,
}

/// What plug-ins running on a worker see of the catalog: each request goes to the session's thread
/// (see [`relay_host`]) and waits for its answer. Programs are looked up through the session's
/// desktop; none is started ([`HOOK_NO_START`]).
/// Its requests carry the library it was made for, and are refused once another is open.
#[derive(Clone)]
pub struct RelayHost(std::sync::mpsc::Sender<HostRequest>, std::sync::Arc<dyn crate::desktop::Desktop>, bool, u64, SpawnTo);

impl RelayHost {
    /// A host for calls of session `s` (its desktop, and the library it has open now) whose
    /// requests go to `tx`.
    pub(super) fn new(tx: std::sync::mpsc::Sender<HostRequest>, s: &Session) -> RelayHost {
        RelayHost(tx, s.desktop.clone(), false, s.library_generation(), SpawnTo { library: s.plugin_library.clone(), activity: s.activity.clone() })
    }

    /// The library generation its requests carry ([`Session::library_generation`] when it was made).
    pub(super) fn library_generation(&self) -> u64 {
        self.3
    }

    /// The host a job queued from this one's calls runs with: requests relayed to the session's
    /// thread like a `program.end` hook's, no program starts.
    pub(super) fn for_job(&self) -> RelayHost {
        RelayHost(super::plugin_programs::relay_sender(), self.1.clone(), false, self.3, self.4.clone())
    }

    /// [`RelayHost`] where `program.start` is relayed to the session's thread (only a
    /// `beforeImport` hook of an attended import gets one; see [`HOOK_NO_START`]).
    pub(super) fn allowing_program_start(mut self) -> RelayHost {
        self.2 = true;
        self
    }

    fn ask(&self, method: Relayed, params: &Value) -> std::result::Result<Value, String> {
        let (reply, rx) = std::sync::mpsc::channel();
        let state = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(WAITING));
        self.0
            .send(HostRequest { method, params: params.clone(), reply, library: self.3, state })
            .map_err(|_| "the catalog is closed".to_string())?;
        super::plugin_programs::wake();
        rx.recv().map_err(|_| "the catalog is closed".to_string())?
    }

    /// `photo.pixels`: the session's thread finds the source ([`Relayed::Pixels`]), and it is
    /// decoded here, on the caller's thread. With a `limit`, as [`RelayHost::ask_within`].
    pub(super) fn pixels_within(&self, photo: &str, long_edge: u32, limit: Option<std::time::Duration>) -> std::result::Result<Value, String> {
        let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
        let method = Relayed::Pixels(slot.clone());
        let params = pixels_params(photo, long_edge);
        match limit {
            Some(limit) => self.ask_within(method, &params, limit)?,
            None => self.ask(method, &params)?,
        };
        let source = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        source.ok_or_else(|| "photo.pixels: the catalog gave no source".to_string())?.decode()
    }

    /// [`RelayHost::ask`], giving up after `limit` unless the session's thread has already taken
    /// the request (then its answer is awaited: it may have written already).
    pub(super) fn ask_within(&self, method: Relayed, params: &Value, limit: std::time::Duration) -> std::result::Result<Value, String> {
        use std::sync::atomic::Ordering;
        let (reply, rx) = std::sync::mpsc::channel();
        let state = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(WAITING));
        let request = HostRequest { method, params: params.clone(), reply, library: self.3, state: state.clone() };
        self.0.send(request).map_err(|_| "the catalog is closed".to_string())?;
        super::plugin_programs::wake();
        match rx.recv_timeout(limit) {
            Ok(r) => r,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err("the catalog is closed".into()),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if state.compare_exchange(WAITING, ABANDONED, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                    return Err("the catalog didn't answer".into());
                }
                rx.recv().map_err(|_| "the catalog is closed".to_string())?
            }
        }
    }
}

#[deny(clippy::missing_trait_methods)]
impl HostApi for RelayHost {
    fn catalog(&mut self, method: &str, params: &Value) -> std::result::Result<Value, String> {
        self.ask(Relayed::Catalog(method.to_string()), params)
    }

    fn set_metadata(&mut self, params: &Value) -> std::result::Result<Value, String> {
        self.ask(Relayed::SetMetadata, params)
    }

    fn library_add(&mut self, params: &Value) -> std::result::Result<Value, String> {
        self.ask(Relayed::LibraryAdd, params)
    }

    fn library_remove(&mut self, params: &Value) -> std::result::Result<Value, String> {
        self.ask(Relayed::LibraryRemove, params)
    }

    fn library_import(&mut self, params: &Value) -> std::result::Result<Value, String> {
        self.ask(Relayed::LibraryImport, params)
    }

    fn photo_pixels(&mut self, photo: &str, long_edge: u32) -> std::result::Result<Value, String> {
        self.pixels_within(photo, long_edge, None)
    }

    fn set_crop(&mut self, photo: &str, rect: [f64; 4], angle: Option<f64>) -> std::result::Result<Value, String> {
        self.ask(Relayed::SetCrop, &crop_params(photo, rect, angle))
    }

    fn virtual_copy(&mut self, photo: &str, name: Option<&str>) -> std::result::Result<Value, String> {
        self.ask(Relayed::VirtualCopy, &copy_params(photo, name))
    }

    fn find_program(&mut self, program: &lcc_plugins::ProgramDecl) -> Vec<lcc_plugins::Found> {
        self.1.find_program(program)
    }

    fn start_program(&mut self, run: lcc_plugins::StartRequest) -> std::result::Result<(), String> {
        if !self.2 && !run.program.hooks {
            return Err(HOOK_NO_START.into());
        }
        self.ask(Relayed::StartProgram(std::sync::Arc::new(std::sync::Mutex::new(Some(run)))), &Value::Null).map(|_| ())
    }
    fn copy_file(&mut self, req: &lcc_plugins::CopyRequest, tick: &mut dyn FnMut(u64) -> bool) -> std::result::Result<u64, String> {
        super::plugin_fs::copy_file(req, tick)
    }
    fn secret(&mut self, req: &lcc_plugins::SecretRequest) -> std::result::Result<Value, String> {
        self.ask(Relayed::Secret(req.clone()), &Value::Null)
    }
    fn spawn_job(&mut self, req: lcc_plugins::SpawnRequest) -> std::result::Result<Value, String> {
        super::plugin_jobs::spawn(&self.4.library, &self.4.activity, self.for_job(), req)
    }
    /// Run here, on the caller's thread (a worker): the program needs no session. Only a program
    /// whose entry says `hooks: true`, attended import or not ([`HOOK_NO_RUN`]).
    fn run_program(&mut self, run: lcc_plugins::StartRequest, stop: &mut dyn FnMut() -> bool) -> std::result::Result<lcc_plugins::Ran, String> {
        if !run.program.hooks {
            return Err(HOOK_NO_RUN.into());
        }
        super::plugin_programs::run_now(self.1.as_ref(), run, stop)
    }
    /// Here, on a worker: waits for the memory work gate as long as it takes.
    fn write_dng(&mut self, req: &lcc_plugins::DngRequest) -> std::result::Result<u64, String> {
        super::plugin_fs::to_dng(req, None)
    }
    /// Nothing to answer meanwhile: this host is on a worker, not the session's thread.
    fn waiting(&mut self) {}
    /// Here, on a worker: the network needs no session.
    fn sftp_host_key(&mut self, host: &str, port: u16) -> std::result::Result<String, String> {
        super::plugin_sftp::host_key(host, port)
    }
    fn sftp_open(
        &mut self,
        target: &lcc_plugins::sftp::SftpTarget,
    ) -> std::result::Result<Box<dyn lcc_plugins::sftp::SftpConn>, lcc_plugins::sftp::SftpOpenError> {
        super::plugin_sftp::open(target)
    }
    fn sftp_server(&mut self, name: &str, login: bool) -> std::result::Result<lcc_plugins::sftp::SavedServer, String> {
        sftp_server_via(name, login, |m, p| self.ask(m, p))
    }
    /// Here, on a worker: the network needs no session.
    fn print_printers(&mut self, server: &str) -> std::result::Result<Value, String> {
        super::plugin_print::printers(server)
    }
    fn print_info(&mut self, printer: &lcc_plugins::print::PrintTarget) -> std::result::Result<Value, lcc_plugins::print::PrintFailure> {
        super::plugin_print::info(printer)
    }
    fn print_send(
        &mut self,
        printer: &lcc_plugins::print::PrintTarget,
        job: &lcc_plugins::print::PrintJob,
    ) -> std::result::Result<Value, lcc_plugins::print::PrintFailure> {
        super::plugin_print::send(printer, job)
    }
    fn print_status(&mut self, printer: &lcc_plugins::print::PrintTarget, job: i32) -> std::result::Result<Value, lcc_plugins::print::PrintFailure> {
        super::plugin_print::status(printer, job)
    }
}

/// A host for plug-in calls of session `s` on a worker, and where its requests arrive for the
/// session's thread to answer.
pub fn relay_host(s: &Session) -> (RelayHost, std::sync::mpsc::Receiver<HostRequest>) {
    let (tx, rx) = std::sync::mpsc::channel();
    (RelayHost::new(tx, s), rx)
}

/// [`SessionHost`] for hooks and export destinations: the same catalog and lookups, no starts
/// ([`HOOK_NO_START`]) — except from a `beforeImport` hook of an attended import (`starts: true`),
/// where a run is what the hook is for, and of a program whose entry says `hooks: true`.
struct HookSession<'a>(SessionHost<'a>, bool);

impl HookSession<'_> {
    fn plain(inner: SessionHost<'_>) -> HookSession<'_> {
        HookSession(inner, false)
    }
}

#[deny(clippy::missing_trait_methods)]
impl HostApi for HookSession<'_> {
    fn catalog(&mut self, method: &str, params: &Value) -> std::result::Result<Value, String> {
        self.0.catalog(method, params)
    }

    fn set_metadata(&mut self, params: &Value) -> std::result::Result<Value, String> {
        self.0.set_metadata(params)
    }

    fn library_add(&mut self, params: &Value) -> std::result::Result<Value, String> {
        self.0.library_add(params)
    }

    fn library_remove(&mut self, params: &Value) -> std::result::Result<Value, String> {
        self.0.library_remove(params)
    }

    fn library_import(&mut self, params: &Value) -> std::result::Result<Value, String> {
        self.0.library_import(params)
    }

    fn photo_pixels(&mut self, photo: &str, long_edge: u32) -> std::result::Result<Value, String> {
        self.0.photo_pixels(photo, long_edge)
    }

    fn set_crop(&mut self, photo: &str, rect: [f64; 4], angle: Option<f64>) -> std::result::Result<Value, String> {
        self.0.set_crop(photo, rect, angle)
    }

    fn virtual_copy(&mut self, photo: &str, name: Option<&str>) -> std::result::Result<Value, String> {
        self.0.virtual_copy(photo, name)
    }

    fn find_program(&mut self, program: &lcc_plugins::ProgramDecl) -> Vec<lcc_plugins::Found> {
        self.0.find_program(program)
    }

    fn start_program(&mut self, run: lcc_plugins::StartRequest) -> std::result::Result<(), String> {
        if !self.1 && !run.program.hooks {
            return Err(HOOK_NO_START.into());
        }
        self.0.start_program(run)
    }
    fn copy_file(&mut self, req: &lcc_plugins::CopyRequest, tick: &mut dyn FnMut(u64) -> bool) -> std::result::Result<u64, String> {
        self.0.copy_file(req, tick)
    }
    fn secret(&mut self, req: &lcc_plugins::SecretRequest) -> std::result::Result<Value, String> {
        self.0.secret(req)
    }
    fn spawn_job(&mut self, req: lcc_plugins::SpawnRequest) -> std::result::Result<Value, String> {
        self.0.spawn_job(req)
    }
    /// Only a program whose entry says `hooks: true`, attended import or not ([`HOOK_NO_RUN`]):
    /// `attended` governs `program.start` alone.
    fn run_program(&mut self, run: lcc_plugins::StartRequest, stop: &mut dyn FnMut() -> bool) -> std::result::Result<lcc_plugins::Ran, String> {
        if !run.program.hooks {
            return Err(HOOK_NO_RUN.into());
        }
        self.0.run_program(run, stop)
    }
    fn write_dng(&mut self, req: &lcc_plugins::DngRequest) -> std::result::Result<u64, String> {
        self.0.write_dng(req)
    }
    fn waiting(&mut self) {
        self.0.waiting();
    }
    fn sftp_host_key(&mut self, host: &str, port: u16) -> std::result::Result<String, String> {
        self.0.sftp_host_key(host, port)
    }
    fn sftp_open(
        &mut self,
        target: &lcc_plugins::sftp::SftpTarget,
    ) -> std::result::Result<Box<dyn lcc_plugins::sftp::SftpConn>, lcc_plugins::sftp::SftpOpenError> {
        self.0.sftp_open(target)
    }
    fn sftp_server(&mut self, name: &str, login: bool) -> std::result::Result<lcc_plugins::sftp::SavedServer, String> {
        self.0.sftp_server(name, login)
    }
    fn print_printers(&mut self, server: &str) -> std::result::Result<Value, String> {
        self.0.print_printers(server)
    }
    fn print_info(&mut self, printer: &lcc_plugins::print::PrintTarget) -> std::result::Result<Value, lcc_plugins::print::PrintFailure> {
        self.0.print_info(printer)
    }
    fn print_send(
        &mut self,
        printer: &lcc_plugins::print::PrintTarget,
        job: &lcc_plugins::print::PrintJob,
    ) -> std::result::Result<Value, lcc_plugins::print::PrintFailure> {
        self.0.print_send(printer, job)
    }
    fn print_status(&mut self, printer: &lcc_plugins::print::PrintTarget, job: i32) -> std::result::Result<Value, lcc_plugins::print::PrintFailure> {
        self.0.print_status(printer, job)
    }
}

fn destinations(_: &mut Session, _: &Value) -> Result<Value> {
    with_manager(|m| {
        let names: std::collections::BTreeMap<String, String> =
            m.list().map(|p| (p.plugin.id().to_string(), p.plugin.manifest().name.clone())).collect();
        Ok(Value::Array(
            m.export_destinations()
                .into_iter()
                .map(|(plugin, d)| {
                    let values = m.destination_values(&plugin, &d.id);
                    json!({"plugin": plugin, "pluginName": names.get(&plugin), "destination": d.id, "name": d.name, "dialog": d.dialog, "values": values})
                })
                .collect(),
        ))
    })
}

fn export_to(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "plugin.exportTo";
    let id = id_param(p, C)?;
    let dest = str_param(p, "destination").ok_or_else(|| bad(C, "missing `destination`"))?;
    let files = p.get("files").and_then(Value::as_array).ok_or_else(|| bad(C, "missing `files: [{path, photo?}]`"))?;
    check_batch(files, C)?;
    let args = p.get("args").cloned().unwrap_or(Value::Null);
    let lib = s.plugin_library.clone();
    let mut host = HookSession::plain(SessionHost(s));
    let r = with_library(&lib, |m| m.export_to(id, dest, &args, files, &mut host).map_err(|e| plugin_err(C, e)));
    sync_fields(s);
    r
}

/// The photo a field command is about: `id`, else the active photo.
fn field_photo(s: &Session, p: &Value, cmd: &str) -> Result<String> {
    match p.get("id").or_else(|| p.get("photo")) {
        Some(v) => photo_id(v).map(|v| v.to_string()).map_err(|e| bad(cmd, e)),
        None => s.active().map(|i| i.0.to_string()).ok_or_else(|| bad(cmd, "no photo (pass `id`)")),
    }
}

/// Most photos one field command reads or writes.
const MAX_FIELD_PHOTOS: usize = 10_000;

/// The photos a field command is about: `ids` (numbers or the decimal strings plug-ins get),
/// else `id`, else the active photo.
fn field_photos(s: &Session, p: &Value, cmd: &str) -> Result<Vec<String>> {
    match p.get("ids").and_then(Value::as_array) {
        Some(a) if a.len() > MAX_FIELD_PHOTOS => {
            Err(bad(cmd, format!("a plug-in field takes at most {MAX_FIELD_PHOTOS} photos at a time ({} given): select fewer", a.len())))
        }
        Some(a) if !a.is_empty() => a.iter().map(|v| photo_id(v).map(|v| v.to_string()).map_err(|e| bad(cmd, e))).collect(),
        _ => field_photo(s, p, cmd).map(|v| vec![v]),
    }
}

fn metadata_fields(s: &mut Session, p: &Value) -> Result<Value> {
    let photos = field_photos(s, p, "plugin.metadataFields")?;
    let lib = s.plugin_library.clone();
    with_library(&lib, |m| {
        let mut merged: Vec<Value> = Vec::new();
        for (n, photo) in photos.iter().enumerate() {
            for (k, plugin) in m.metadata_fields(photo).into_iter().enumerate() {
                let Some(into) = merged.get_mut(k) else {
                    merged.push(plugin);
                    continue;
                };
                // a field whose value differs between the photos is mixed (no value)
                let (Some(have), Some(new)) = (into.get_mut("fields").and_then(Value::as_array_mut), plugin["fields"].as_array()) else { continue };
                for (f, g) in have.iter_mut().zip(new) {
                    if n > 0 && f["value"] != g["value"] {
                        f["value"] = Value::Null;
                        f["mixed"] = json!(true);
                    }
                }
            }
        }
        let shown = if photos.len() == 1 { json!(photos[0]) } else { json!(photos) };
        Ok(json!({"photo": shown, "count": photos.len(), "plugins": merged}))
    })
}

fn set_field(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "plugin.setField";
    let photos = field_photos(s, p, C)?;
    let plugin = str_param(p, "plugin").ok_or_else(|| bad(C, "missing `plugin`"))?;
    let key = str_param(p, "field").ok_or_else(|| bad(C, "missing `field`"))?;
    let value = p.get("value").cloned().unwrap_or(Value::Null);
    let lib = s.plugin_library.clone();
    let set = with_library(&lib, |m| {
        let mut v = Value::Null;
        for photo in &photos {
            v = m.set_metadata_field(plugin, photo, key, &value).map_err(|e| plugin_err(C, e))?;
        }
        Ok(v)
    })?;
    sync_fields(s);
    let shown = if photos.len() == 1 { json!(photos[0]) } else { json!(photos) };
    Ok(json!({"photo": shown, "count": photos.len(), "field": key, "value": set}))
}

/// Plug-in metadata fields read from XMP sidecars (`(photo, [(plug-in id, key, value text)])`) go
/// back into the plug-ins' own data, the source, so a library rebuilt or moved to another machine
/// keeps them. Plug-ins that aren't installed or enabled, unknown fields and values a field doesn't
/// take are skipped (logged); read-only fields are restored too. Returns how many values changed.
pub fn restore_fields(s: &mut Session, items: &[(lcc_catalog::PhotoId, Vec<(String, String, String)>)]) -> usize {
    if items.iter().all(|(_, f)| f.is_empty()) {
        return 0;
    }
    let mut n = 0;
    {
        let mut g = manager_for(&s.plugin_library);
        let Some(m) = g.as_mut() else { return 0 };
        for (id, fields) in items {
            if s.catalog.photo(*id).is_none() {
                continue;
            }
            let photo = id.0.to_string();
            for (plugin, key, text) in fields {
                match m.restore_metadata_field(plugin, &photo, key, text) {
                    Ok(true) => n += 1,
                    Ok(false) => {}
                    Err(e) => log::warn!("plug-in field {plugin}/{key} from XMP: {e}"),
                }
            }
        }
    }
    // the sidecars already say this: only the index is rebuilt (also when the plug-in's data
    // already held the values: these photo records may be new)
    sync_fields_with(s, false);
    n
}

/// The plug-in metadata fields rules can test: `(rule field id, "Plug-in ▸ Field")` of every enabled plug-in.
pub fn rule_fields() -> Vec<(String, String)> {
    let g = manager();
    let Some(m) = g.as_ref() else { return Vec::new() };
    m.list()
        .filter(|p| p.enabled)
        .flat_map(|p| {
            let man = p.plugin.manifest();
            man.metadata_fields
                .iter()
                .map(|f| (lcc_catalog::rules::plugin_field_id(&man.id, &f.key), format!("{} ▸ {}", man.name, f.label)))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Bring the catalog's in-memory index of the plug-ins' metadata fields ([`lcc_catalog::Photo::plugin_fields`],
/// what rules search and sidecars carry) in line with the plug-ins' own data, the source. Nothing is
/// saved with the catalog; with XMP auto-write on, the changed photos' sidecars are written. A plug-in
/// whose data can't be read now keeps its entries. Returns how many photos changed.
pub fn sync_fields(s: &mut Session) -> usize {
    sync_fields_with(s, true)
}

/// [`sync_fields`]; `write_sidecars: false` only builds the index (a library just opened: its
/// sidecars already have what the plug-ins hold).
pub(crate) fn sync_fields_with(s: &mut Session, write_sidecars: bool) -> usize {
    let (values, skipped) = {
        let mut g = manager_for(&s.plugin_library);
        // rules compare number fields as numbers
        if let Some(m) = g.as_ref() {
            lcc_catalog::rules::set_numeric_plugin_fields(m.list().filter(|p| p.enabled).flat_map(|p| {
                let man = p.plugin.manifest();
                man.metadata_fields
                    .iter()
                    .filter(|f| matches!(f.kind, lcc_plugins::FieldKind::Number { .. }))
                    .map(|f| format!("{}/{}", man.id, f.key))
                    .collect::<Vec<_>>()
            }));
        }
        g.as_mut().map(|m| m.field_values()).unwrap_or_default()
    };
    let kept = |k: &str| skipped.iter().any(|p| k.split_once('/').is_some_and(|(id, _)| id == p));
    let mut changes = Vec::new();
    for p in s.catalog.photos() {
        let want_new = values.get(&p.id.0.to_string());
        if p.plugin_fields.is_empty() && want_new.is_none() {
            continue;
        }
        let mut want: std::collections::BTreeMap<String, Value> = want_new.cloned().unwrap_or_default();
        for (k, v) in &p.plugin_fields {
            if kept(k) {
                want.insert(k.clone(), v.clone());
            }
        }
        if want != p.plugin_fields {
            changes.push((p.id, want));
        }
    }
    let ids: Vec<lcc_catalog::PhotoId> = changes.iter().map(|(id, _)| *id).collect();
    for (id, fields) in changes {
        if let Err(e) = s.catalog.set_plugin_fields(id, fields) {
            log::warn!("plug-in fields: {e}");
        }
    }
    let n = ids.len();
    if write_sidecars && s.xmp.auto_write && s.interaction.is_none() {
        s.auto_write_sidecars_of(ids);
    }
    n
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(query "plugin.list", "Plug-ins", [], None, "{} → {dir, host: {abi, features}, plugins: [{id, name, version, requires, enabled, requested, granted, requests: [{group, value?: host, folder or program id, write?: (fs), state: allowed|denied|never|refused, deniedOn?: YYYY-MM-DD, reason?: why a folder can't be granted, exists?: (fs) the folder is there, readHeld?: (fs) the write asked for isn't allowed but reading is still granted, installed?: (programs) it is installed here, absent while the desktop is still looking}, then each server certificate the user trusted for it: {group: certificate, value: \"<host> <fingerprint>\", host, fingerprint, state: allowed}, and each SSH host key: {group: hostKey, value: \"<host>:<port> SHA256:…\", host, port, fingerprint, state: allowed}], commands, hooks, publish, about: {homepage?, repository?, changelog?, license?, issues?: the GitHub repository's issues page}, moduleHash: sha256 of the module, settingsRevision: changes when a setting does, signer: the fingerprint of the author key pinned for it | null (unsigned), previousVersion: the version plugin.rollback goes back to | null, updates: {auto: automatic updates are on, available: it has an update feed, reason: why not | null, source: feed | index | null (where its update comes from: its feed when it has one, else the marketplace), checkedAt?, checkedAgo?, error?: why the last feed check failed, offer: {version, source, url?, sha256?, requires?, permissions?, changelog, notes, adds: permission groups it adds, missing: host features this version lacks} | null, waiting: {version, why} | null: an update the automatic pass left for the user}, background: [{kind: watch, id, path, recursive, patterns, state} | {kind: timer, id, everySeconds, state}]: the folders it watches and timers it runs, state active or why not (disabled, noHook, notGranted), plugin.stopBackground stops one}], failed: [{file, error, id?: to remove it with plugin.uninstall, missing?: features this version lacks, fileMissing?: true when its entry has no module file (file is where it belongs; nothing is loaded, calls fail naming it), granted?: what that entry had been granted}], skipped: modules in the folder past the most it loads (256 plug-ins counting every module, 1,000 pixel filters), not looked at}", always, list),
        cmd!(query "plugin.setAutoUpdate", "Update Plug-in Automatically", [], None, "{id, on: bool}: turns automatic updates on or off for one installed plug-in (off by default; pixel filters have none). With it on for any plug-in, the app checks for updates when it starts and once a day while it runs (marketplace.autoUpdate), and installs one by itself only when it is the file its feed or the marketplace names, asks for nothing the installed version didn't (no new permission, host, folder or program), and is signed as the installed version is (an unsigned plug-in's update is installed with nothing allowed; a signed version of an unsigned plug-in waits); anything else waits for the user on the Installed tab (plugin.list → updates.waiting) → {id, autoUpdate}", always, set_auto_update),
        cmd!(query "plugin.inspectFile", "Inspect Plug-in File", [], None, "{path, verify?: false}: reads a .wasm without installing it. A plug-in stamped with its manifest (a photo-plugin.manifest section) is read from the section without running it: source: \"section\", verified: false (the file's claim; install checks it against lcc_manifest). One without a section, or any plug-in with verify: true, is loaded in the sandbox and read through lcc_manifest (a section that differs is an error naming the fields): source: \"export\", verified: true → {manifest, source, verified, installed: {version, granted, same: the installed version and code are this file's (installing it changes nothing), loaded?: false (it needs features this version lacks)} | null, missing: [features this version lacks], versionError: why `version` isn't semver | null, downgrade: older than the installed version (pixel filters too), conflict: why a module of the other kind (plug-in or pixel filter) with this id stops it | null, unknownFields: manifest fields this version doesn't know, by path (they're ignored; installing still goes ahead), dropped: manifest values this version can't use, each with why (`homepage: not an https:// link`; left out, installing still goes ahead)}; manifest.about: {homepage?, repository?, changelog?, license?, issues?}; plugin.install refuses each of these (a downgrade only without allowDowngrade); signature: \"none\" | \"valid\" | \"invalid\" (the author signature, a photo-plugin.signature section; read without running the module; invalid: install refuses it, signatureError says why), signer: the valid signature's key fingerprint | null, signerKey: that key in base64 (what acceptSigner says yes to exactly) | null, pinned: {signer: the fingerprint pinned for the installed plug-in | null (installed unsigned), readable: false when plugins.json's pin can't be read} | null (not installed), matchesPin: installing this file needs no acceptSigner/acceptUnsigned (false for a signed file over an unsigned plug-in: a command needs acceptSigner then, the user's own click in the Plug-in Manager doesn't ask) | null (not installed). A file over the install size limit is refused as install refuses it. The install dialog inspects with verify: true and lists the permissions it may ask for", always, inspect_file),
        cmd!(query "plugin.install", "Install Plug-in", [], None, "{path: .wasm, grant?: {catalog, metadataWrite, network: [hosts], fs: [{path, write}], programs: [entries as plugin.list gives them]}, allowDowngrade?: bool = false, acceptSigner?: the file's signerKey or its fingerprint, acceptUnsigned?: bool = false}: installs or updates. Nothing is granted: a fresh install has no permissions, and the plug-in asks the user for each as it needs it; what the user allowed was for the code they saw: a file whose module differs from the installed one (or replaces one that stopped loading) keeps none of it, and the folders and hosts chosen in its settings are cleared (its log says so); the same module again keeps it, cut back to what the version asks for. What the user denied stays denied. `grant` may repeat or leave out what the installed version has, never add to it (an error, nothing installed): only the user allows. Refused: features in `requires` this version lacks, a `version` that isn't semver, an older version than the installed one unless allowDowngrade (pixel filters too), an id an installed module of the other kind (plug-in or pixel filter) has; an invalid author signature (a photo-plugin.signature section that doesn't hold up). The first signed install pins its signer (plugin.list `signer`); a later file signed by another key, unsigned, or over a pin plugins.json can't read is refused, naming both signers, unless acceptSigner gives that file's signerKey or fingerprint (pins it) or acceptUnsigned: true for an unsigned file (no pin) → plugin", always, install),
        cmd!(query "plugin.uninstall", "Remove Plug-in", [], None, "{id} | {file}, keepData?: bool = false: removes the module and its data (with keepData its data and settings stay, for a later install of the same id; a pixel filter keeps none); also a plug-in listed under plugin.list → failed (by its id there). With `file` (a plugin.list → failed row's): only that module file when another module has its id (the first by file name loads), else the plug-in as by its id", always, uninstall),
        cmd!(query "plugin.rollback", "Go Back to Previous Plug-in Version", [], None, "{id, acceptSigner?, acceptUnsigned?}: goes back to the version the plug-in's last update replaced (plugin.list → previousVersion), with its settings as they were before that update; one level deep. That file must still be signed as it was when it was replaced (the signer recorded beside it): another key, unsigned or an invalid signature is refused naming both, unless acceptSigner (its signerKey or fingerprint) or acceptUnsigned says yes, as for plugin.install. A grant is for the code the user saw: going back to different code from this command keeps nothing allowed and clears the folders and hosts chosen in its settings (only Go Back, clicked by the user, keeps them, cut back to what that version asks for). An error when no version is kept; nothing changes when the old module can't be written → the plug-in, as plugin.list lists it", always, rollback),
        cmd!(query "plugin.enable", "Enable Plug-in", [], None, "{id, enabled?: bool = true}", always, enable),
        cmd!(query "plugin.grant", "Set Plug-in Permissions", [], None, "{id, grant}: replaces the grant with one that may repeat or leave out what is granted (revoking what it leaves out), never add to it: a permission, host, folder (or its write), program or wider program entry the plug-in doesn't have is an error and changes nothing. Only the user allows, when the plug-in asks or in the Plug-in Manager → granted", always, set_grant),
        cmd!(query "plugin.revoke", "Revoke Plug-in Permission", [], None, "{id, group: catalog|metadataWrite|libraryAdd|libraryRemove|libraryImport|pixels|crop|virtualCopy|secrets|print|network|fs|programs|certificate|sftp|hostKey, value?: the host, folder or program id, a trusted certificate as \"<host> <SHA-256 fingerprint>\" or a trusted SSH host key as \"<host>:<port> SHA256:…\" (none: all of the group)}: takes back one permission (a certificate or host key: the trust in it); the plug-in may ask for it again. A folder or host chosen in one of its settings is cleared there → granted", always, revoke),
        cmd!(query "plugin.stopBackground", "Stop Plug-in Background Work", [], None, "{id, kind: watch|timer, name: the watch's or timer's id}: stops a folder the plug-in watches or a timer it runs (plugin.list → background: [{kind, id, path?, recursive?, patterns?, everySeconds?, state: active|disabled|noHook|notGranted}]), as Stop in the Plug-in Manager does; it doesn't resume at the next start. The plug-in starts it again only from one of its commands → {stopped: whether it was running}", always, stop_background),
        cmd!(query "plugin.picture", "Plug-in Picture", [], None, "{id, picture?: header|icon (header), theme?: dark|light (dark)}: a plug-in's or pixel filter's own picture: its header for that interface theme, or its icon (the manifest's `header` and `icon`) → {svg: SVG text | null}", always, picture),
        cmd!(query "plugin.log", "Plug-in Log", [], None, "{id} → [{source, text}]", always, log),
        cmd!(query "plugin.commands", "Plug-in Commands", [], None, "{} → [{plugin, pluginName, command, label, menu, dialog, dialogKeeps: \"fixed\" | \"untilQuit\" | \"acrossRestarts\" | null, how long its window keeps its size and place, prepare, quickAction, values: what the dialog opens with (the last-run values of fields that remember, else defaults)}] of enabled plug-ins", always, commands),
        cmd!(query "plugin.prepare", "Prepare Plug-in Command", [], None, "{plugin, command, ids?, source?: {kind: album|smartAlbum|folder|allPhotos|other, id?, name?, path?} (default: the Library source shown)}: asks a command with `prepare` how to run on ids / the selection (others: their dialog as declared) → {dialog: [field + value], error: why the plug-in's own options are missing | null} | {run: args} | {message}; runs nothing", always, prepare),
        cmd!(query "plugin.run", "Run Plug-in Command", [], None, "{plugin, command, args?: dialog values, ids?, source?: as plugin.prepare, wait?: a job runs to its end}: runs a plug-in menu command on ids / the selection, telling it the Library source it was started from (`source`, default: the one shown) → its result; args given are remembered for its dialog. A command with `prepare` is asked first: a message → {message, ran: false} and nothing runs; its own args are used when `args` is missing; args are checked against its dialog as prepared. A job (a command with `job`) runs on a worker with a row in the activity stack and returns at once → {job: its activity id (activity.list, activity.cancel), running: true, plugin, command}; with `wait: true` it runs here to its end → its result (a cancelled job is an error). Headless sessions answer a job's catalog reads only with `wait`. A plug-in is given at most 10,000 of the selected photos; the reply says `selectionLeftOut` for the rest", always, run),
        cmd!(query "plugin.settings", "Plug-in Settings", [], None, "{id} → {id, fields: [field + value], values: {key: value}, error: why the plug-in's own options are missing | null}; kept for the whole app, defaults for what was never set. A folder setting's value is its path, a host setting's the host (\"\": none chosen); a secret setting has no value, only stored: whether one is kept (null with storeError when the secret store can't say)", always, settings),
        cmd!(query "plugin.setSettings", "Set Plug-in Settings", [], None, "{id, values: {key: value (null: the default)}}: each value checked against its field (numbers clamped); an unknown key or a value that doesn't fit changes nothing. Folder and host settings are chosen by the user on the plug-in's Settings page (null clears one), secrets are typed there → {id, values}", always, set_settings),
        cmd!(query "plugin.suggestMetadata", "Suggest Metadata (Plug-ins)", [], None, "{ids?}: asks metadata providers about the photos → [{plugin, ok: {suggestions}} | {plugin, error}]; writes nothing", always, suggest),
        cmd!(query "plugin.postExport", "Run Export Hooks", [], None, "{files: [{path, photo?}]}: runs plug-in export post-process hooks on exported files → [{plugin, ok|error}]", always, post_export),
        cmd!(query "plugin.exportDestinations", "Plug-in Export Destinations", [], None, "{} → [{plugin, pluginName, destination, name, dialog, values: what its dialog opens with}] of enabled plug-ins; pass one as app.export {pluginDestination: {plugin, destination, args}} (args are remembered)", always, destinations),
        cmd!(query "plugin.exportTo", "Send to Plug-in Destination", [], None, "{plugin, destination, files: [{path, photo?}], args?: dialog values}: hands exported files to a plug-in export destination → its result", always, export_to),
        cmd!(query "plugin.metadataFields", "Plug-in Metadata Fields", [], None, "{ids?: photos | id?: photo (default the active one)} → {photo, count, plugins: [{plugin, pluginName, fields: [{key, label, type, readOnly, value, mixed?}]} | {plugin, error}]}; with several photos a field whose values differ is `mixed` (value null)", always, metadata_fields),
        cmd!(query "plugin.setField", "Set Plug-in Metadata Field", [], None, "{plugin, field, value (null clears), ids?: photos | id?: photo (default the active one)}: read-only fields and values the field doesn't take are refused → {photo, count, field, value}; the catalog's copy (rules `plugin:<plugin>/<field>`, Any Searchable Text, XMP) follows", always, set_field),
        cmd!(query "plugin.publishServices", "Plug-in Publish Services", [], None, "{} → [{kind: plugin:<id> (a publish.addService kind), plugin, id, name}]", always, services),
    ]
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The manager is process-wide: tests that install plug-ins take turns, so one test's export
    /// hooks never hold another's plug-in busy.
    static TURN: Mutex<()> = Mutex::new(());

    pub(crate) fn turn() -> MutexGuard<'static, ()> {
        TURN.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The caps `docs/plugins.md` tells plug-in authors for a watched folder are the ones the host
    /// enforces: a constant changed without the text (or the text without the constant) fails here.
    #[test]
    fn the_docs_state_the_watch_caps_the_host_enforces() {
        let docs = include_str!("../../../../docs/plugins.md");
        // 1000 -> "1,000"
        let n = |v: usize| {
            let digits = v.to_string();
            let mut out = String::new();
            for (i, c) in digits.chars().enumerate() {
                if i > 0 && (digits.len() - i).is_multiple_of(3) {
                    out.push(',');
                }
                out.push(c);
            }
            out
        };
        assert_eq!(n(1000), "1,000");
        assert_eq!(n(200_000), "200,000");
        assert_eq!(n(999), "999");
        let scan =
            format!("{} matching files or {} entries", n(crate::plugin_background::MAX_SCAN_FILES), n(crate::plugin_background::MAX_SCAN_ENTRIES));
        assert!(docs.contains(&scan), "docs/plugins.md should say: {scan}");
        let batch = format!("Batch at {} files/call", n(lcc_plugins::background::MAX_WATCH_FILES));
        assert!(docs.contains(&batch), "docs/plugins.md should say: {batch}");
    }

    /// A plug-in publish service whose upload answers `{remoteId: "r1"}` and whose export hook
    /// answers `{seen: true}`.
    fn publisher_module() -> Vec<u8> {
        let manifest = r#"{"id":"test.pub","name":"Pub","version":"1.0.0","hooks":{"export":true},"publish":{"id":"p","name":"P"},"exportDestinations":[{"id":"d","name":"D"}],"metadataFields":[{"key":"job","label":"Job","type":"text"},{"key":"ro","label":"RO","type":"bool","readOnly":true}]}"#;
        let reply = r#"{"ok":{"remoteId":"r1","seen":true}}"#;
        let esc = |s: &str| s.replace('"', "\\\"");
        let src = format!(
            r#"(module (memory (export "memory") 2)
  (data (i32.const 16) "{m}") (data (i32.const 8192) "{r}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param i32 i32) (result i64) (i64.or (i64.shl (i64.const {rl}) (i64.const 32)) (i64.const 8192))))"#,
            m = esc(manifest),
            r = esc(reply),
            ml = manifest.len(),
            rl = reply.len()
        );
        wat::parse_str(&src).unwrap()
    }

    #[test]
    fn plugin_publish_service_and_export_hook() {
        let _turn = turn();
        manager().get_or_insert_with(Manager::in_memory).install_bytes(&publisher_module(), None, false).unwrap();
        assert!(is_plugin_kind("plugin:test.pub"));
        assert!(!is_plugin_kind("plugin:nope") && !is_plugin_kind("hardDrive"));
        let svc: lcc_publish::ServiceConfig = serde_json::from_value(json!({"id": "svc-9", "kind": "plugin:test.pub", "name": "P"})).unwrap();
        let coll = lcc_publish::CollectionConfig { album: lcc_catalog::AlbumId(1), folder: "Web".into(), sidecars: Default::default() };
        let mut service = open_plugin_service(&svc, &coll).unwrap().unwrap();
        let up = lcc_publish::Upload { photo: lcc_catalog::PhotoId(7), file_name: "../evil/a.jpg", bytes: b"jpeg", sidecars: &[], previous: None };
        assert_eq!(service.publish(&up).unwrap().remote_id, "r1");
        service.remove("r1").unwrap();
        let mut s = Session::with_demo();
        let r = after_export(&mut s, &[json!({"path": "/tmp/x.jpg"})], None).unwrap();
        assert!(r.iter().any(|v| v["plugin"] == "test.pub" && v["ok"]["seen"] == true), "{r:?}");
        assert!(after_export(&mut s, &[json!({"error": "failed"})], None).is_none(), "no written files, no hooks");
        // an export destination named by the export runs after the hooks
        let d = json!({"plugin": "test.pub", "destination": "d"});
        let r = after_export(&mut s, &[json!({"path": "/tmp/x.jpg"})], Some(&d)).unwrap();
        assert_eq!(r.last().unwrap()["destination"], "d", "{r:?}");
        let bad = json!({"plugin": "test.pub", "destination": "nope"});
        assert!(after_export(&mut s, &[json!({"path": "/tmp/x.jpg"})], Some(&bad)).unwrap().last().unwrap()["error"].is_string());
        let l = s.execute("plugin.exportDestinations", &json!({})).unwrap();
        assert!(l.as_array().unwrap().iter().any(|x| x["plugin"] == "test.pub" && x["destination"] == "d" && x["pluginName"] == "Pub"), "{l}");
        assert!(s.execute("plugin.exportTo", &json!({"plugin": "test.pub", "destination": "d"})).is_err(), "files required");
        // export validation accepts a well-formed destination only
        assert!(crate::export::ExportOptions::validate("app.export", &json!({"pluginDestination": d})).is_ok());
        assert!(crate::export::ExportOptions::validate("app.export", &json!({"pluginDestination": "d"})).is_err());

        // custom metadata fields: listed for a photo, edited, read-only refused
        let id = s.visible_cloned()[0].0;
        let field = |s: &mut Session, id: Value| {
            let f = s.execute("plugin.metadataFields", &json!({"id": id})).unwrap();
            f["plugins"].as_array().unwrap().iter().find(|p| p["plugin"] == "test.pub").cloned().unwrap()["fields"][0].clone()
        };
        assert_eq!(field(&mut s, json!(id))["key"], "job");
        s.execute("plugin.setField", &json!({"plugin": "test.pub", "field": "job", "value": "J-9", "id": id})).unwrap();
        assert_eq!(field(&mut s, json!(id.to_string()))["value"], "J-9");
        assert!(s.execute("plugin.setField", &json!({"plugin": "test.pub", "field": "ro", "value": true, "id": id})).is_err());
        assert!(s.execute("plugin.setField", &json!({"plugin": "test.pub", "field": "job", "value": 5, "id": id})).is_err());
        assert!(s.execute("plugin.setField", &json!({"plugin": "test.pub", "field": "job", "value": "x", "id": "bogus"})).is_err());

        // past one call's most, nothing is cut without saying so
        let batch = lcc_plugins::MAX_BATCH;
        let files = |n: usize| vec![json!({"path": "/tmp/x.jpg"}); n];
        let r = after_export(&mut s, &files(batch), Some(&d)).unwrap();
        assert!(r.iter().all(|v| v.get("filesLeftOut").is_none()), "{:?}", r.first());
        let r = after_export(&mut s, &files(batch + 1), Some(&d)).unwrap();
        assert!(r.len() >= 2 && r.iter().all(|v| v["filesLeftOut"] == 1), "the hooks and the destination both say it");
        // (the whole batch is checked here: the test module's memory is too small to be handed one by a command)
        assert!(check_batch(&files(batch), "plugin.postExport").is_ok());
        for (cmd, mut params) in [("plugin.postExport", json!({})), ("plugin.exportTo", json!({"plugin": "test.pub", "destination": "d"}))] {
            params["files"] = json!(files(batch + 1));
            let e = s.execute(cmd, &params).unwrap_err().to_string();
            assert!(e.contains("at most 10000 files") && e.contains("10001 given"), "{cmd}: {e}");
        }
        // a field on more photos than one call takes is set on none of them
        let ids: Vec<u64> = std::iter::once(id).chain(1..=batch as u64).collect();
        let many = json!({"plugin": "test.pub", "field": "job", "value": "J-10", "ids": ids});
        let e = s.execute("plugin.setField", &many).unwrap_err().to_string();
        assert!(e.contains("at most 10000 photos") && e.contains("10001 given") && e.contains("select fewer"), "{e}");
        assert_eq!(field(&mut s, json!(id))["value"], "J-9", "nothing written");
        assert!(s.execute("plugin.metadataFields", &json!({"ids": ids})).is_err());
        s.execute("plugin.setField", &json!({"plugin": "test.pub", "field": "job", "value": "J-9", "ids": [id]})).unwrap();
        let e = s.execute("plugin.suggestMetadata", &json!({"ids": ids.get(..MAX_SUGGEST_PHOTOS + 1).unwrap()})).unwrap_err().to_string();
        assert!(e.contains("at most 1000 photos") && e.contains("1001 given"), "{e}");
        // a command is told how much of the selection its plug-in wasn't given
        assert_eq!(noting_left_out(json!({"message": "m"}), batch), json!({"message": "m"}));
        assert_eq!(noting_left_out(json!({"message": "m"}), batch + 1), json!({"message": "m", "selectionLeftOut": 1}));
        assert_eq!(noting_left_out(json!(null), batch + 1), json!({"selectionLeftOut": 1}));
        assert_eq!(noting_left_out(json!(null), batch), json!(null));
        assert_eq!(noting_left_out(json!("done"), batch), json!("done"));
        assert_eq!(noting_left_out(json!([1, 2]), batch + 1), json!({"result": [1, 2], "selectionLeftOut": 1}));
        manager().get_or_insert_with(Manager::in_memory).uninstall("test.pub").unwrap();
    }

    /// An export hook plug-in `id` that answers `{seen: true}` (no catalog access).
    pub(crate) fn hook_module(id: &str) -> Vec<u8> {
        let manifest =
            format!(r#"{{"id":"{id}","name":"Hook","version":"1.0.0","hooks":{{"export":true}},"exportDestinations":[{{"id":"d","name":"D"}}]}}"#);
        let reply = r#"{"ok":{"seen":true}}"#;
        let esc = |s: &str| s.replace('"', "\\\"");
        let src = format!(
            r#"(module (memory (export "memory") 2)
  (data (i32.const 16) "{m}") (data (i32.const 8192) "{r}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param i32 i32) (result i64) (i64.or (i64.shl (i64.const {rl}) (i64.const 32)) (i64.const 8192))))"#,
            m = esc(&manifest),
            r = esc(reply),
            ml = manifest.len(),
            rl = reply.len()
        );
        wat::parse_str(&src).unwrap()
    }

    /// Export hooks planned on one thread run on another, the manager's lock free between the
    /// calls; the catalog reaches them through the relay; cancelling skips the calls not yet made.
    #[test]
    fn export_hooks_run_on_a_worker_and_relay_catalog_requests() {
        let _test_plugins = super::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = turn();
        manager().get_or_insert_with(Manager::in_memory).install_bytes(&hook_module("test.relay"), None, false).unwrap();
        let files = [json!({"path": "/tmp/x.jpg"})];
        let d = json!({"plugin": "test.relay", "destination": "d"});
        let hooks = export_hooks("", &files, Some(&d)).unwrap();
        let mut s = Session::with_demo();
        let (mut host, requests) = relay_host(&s);
        let worker = std::thread::spawn(move || {
            // a catalog read from the worker waits for the session's thread to answer it
            let stats = host.catalog("catalog.stats", &json!({}));
            let r = hooks.run(&mut host, &|| false, &mut |_, _| {});
            (stats, r)
        });
        requests.recv_timeout(std::time::Duration::from_secs(20)).unwrap().answer(&mut s);
        let (stats, r) = worker.join().unwrap();
        assert!(stats.unwrap().is_object());
        let mine: Vec<&Value> = r.iter().filter(|v| v["plugin"] == "test.relay").collect();
        assert!(mine.iter().any(|v| v["ok"]["seen"] == true && v.get("destination").is_none()), "{r:?}");
        assert_eq!(mine.last().unwrap()["destination"], "d", "{r:?}");
        // the relay with nobody answering: an error, not a hang
        let (mut host, requests) = relay_host(&s);
        drop(requests);
        assert!(host.catalog("catalog.stats", &json!({})).is_err());
        // cancelled before they start: no plug-in runs, none stays busy
        let r = export_hooks("", &files, None).unwrap().run(&mut lcc_plugins::NoHost, &|| true, &mut |_, _| {});
        assert!(r.iter().all(|v| v["error"] == "cancelled"), "{r:?}");
        // a plug-in whose call is out (on a worker) is busy for others until it comes back
        let call = with_manager(|m| m.begin("test.relay", json!({"hook": "export", "files": []}), vec![]).map_err(|e| plugin_err("t", e))).unwrap();
        let busy = after_export(&mut s, &files, None).unwrap();
        assert!(busy.iter().any(|v| v["plugin"] == "test.relay" && v["error"].as_str().is_some_and(|e| e.contains("busy"))), "{busy:?}");
        assert!(with_manager(|m| m.end(call, None).map_err(|e| plugin_err("t", e))).is_err(), "never ran: reported as cancelled");
        let again = after_export(&mut s, &files, None).unwrap();
        assert!(again.iter().any(|v| v["plugin"] == "test.relay" && v["ok"]["seen"] == true), "{again:?}");
        manager().get_or_insert_with(Manager::in_memory).uninstall("test.relay").unwrap();
    }

    /// A plug-in with custom metadata fields `job` (text), `ok` (bool) and `n` (number) and no code to speak of.
    fn fields_module(id: &str) -> Vec<u8> {
        let manifest = format!(
            r#"{{"id":"{id}","name":"Jobs","version":"1.0.0","metadataFields":[{{"key":"job","label":"Job","type":"text"}},{{"key":"ok","label":"OK","type":"bool"}},{{"key":"n","label":"N","type":"number","min":0,"max":1000,"default":0}}]}}"#
        );
        let reply = r#"{"ok":{}}"#;
        let esc = |s: &str| s.replace('"', "\\\"");
        let src = format!(
            r#"(module (memory (export "memory") 2)
  (data (i32.const 16) "{m}") (data (i32.const 8192) "{r}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param i32 i32) (result i64) (i64.or (i64.shl (i64.const {rl}) (i64.const 32)) (i64.const 8192))))"#,
            m = esc(&manifest),
            r = esc(reply),
            ml = manifest.len(),
            rl = reply.len()
        );
        wat::parse_str(&src).unwrap()
    }

    /// G19: a field is set on several photos at once, shows as mixed where they differ, and its
    /// catalog copy is searchable by rules and goes into the photo's sidecar packet.
    #[test]
    fn plugin_fields_edit_the_selection_search_and_reach_xmp() {
        let _turn = turn();
        manager().get_or_insert_with(Manager::in_memory).install_bytes(&fields_module("test.jobs"), None, false).unwrap();
        let mut s = Session::with_demo();
        let ids: Vec<u64> = s.visible_cloned().iter().take(3).map(|p| p.0).collect();
        let r = s.execute("plugin.setField", &json!({"plugin": "test.jobs", "field": "job", "value": "J-77", "ids": [ids[0], ids[1]]})).unwrap();
        assert_eq!(r["count"], 2);
        let field = |s: &mut Session, ids: Value| {
            let f = s.execute("plugin.metadataFields", &json!({"ids": ids})).unwrap();
            f["plugins"].as_array().unwrap().iter().find(|p| p["plugin"] == "test.jobs").cloned().unwrap()["fields"][0].clone()
        };
        let both = field(&mut s, json!([ids[0], ids[1]]));
        assert_eq!((both["value"].clone(), both.get("mixed").cloned()), (json!("J-77"), None), "the same value: shown");
        let mixed = field(&mut s, json!([ids[0], ids[2]]));
        assert_eq!((mixed["value"].clone(), mixed["mixed"].clone()), (Value::Null, json!(true)), "{mixed}");
        // the catalog's copy: rules and Any Searchable Text find it
        let p0 = s.catalog.photo(lcc_catalog::PhotoId(ids[0])).unwrap().clone();
        assert_eq!(p0.plugin_fields.get("test.jobs/job"), Some(&json!("J-77")));
        let rule: lcc_catalog::rules::RuleSet =
            serde_json::from_value(json!({"rules": [{"field": "plugin:test.jobs/job", "op": "contains", "value": "j-77"}]})).unwrap();
        let mut found: Vec<u64> = s.catalog.photos().filter(|p| rule.matches(p, &s.catalog)).map(|p| p.id.0).collect();
        found.sort_unstable();
        let mut want = vec![ids[0], ids[1]];
        want.sort_unstable();
        assert_eq!(found, want);
        // the sidecar packet carries it under the plug-in fields namespace
        let packet = crate::sidecar::sidecar_packet(&p0, &s.catalog);
        assert!(
            packet.contains(&lcc_meta::plugin_fields_ns())
                && packet.contains("<lcpf:plugin>test.jobs</lcpf:plugin>")
                && packet.contains("<lcpf:value>J-77</lcpf:value>"),
            "{packet}"
        );
        // an index in memory only: the catalog's saved form (format 7) doesn't carry it
        assert!(!s.catalog.to_snapshot().contains("J-77"), "not saved with the catalog");
        // a library opened again rebuilds it from the plug-in's data
        let dir = lcc_testkit::TempDir::new("plugin-fields-lib");
        let mut lib = Session::new();
        lib.open_library(&dir, true).unwrap();
        let first = lib.visible_cloned()[0].0;
        lib.execute("plugin.setField", &json!({"plugin": "test.jobs", "field": "job", "value": "K-1", "id": first})).unwrap();
        drop(lib);
        let mut again = Session::new();
        again.open_library(&dir, false).unwrap();
        assert_eq!(again.catalog.photo(lcc_catalog::PhotoId(first)).unwrap().plugin_fields.get("test.jobs/job"), Some(&json!("K-1")));
        drop(again);
        let _ = std::fs::remove_dir_all(&dir);
        // clearing it clears the copy
        s.execute("plugin.setField", &json!({"plugin": "test.jobs", "field": "job", "value": null, "ids": [ids[0], ids[1]]})).unwrap();
        assert!(s.catalog.photo(lcc_catalog::PhotoId(ids[0])).unwrap().plugin_fields.is_empty());
        // removing the plug-in removes its fields from the catalog
        s.execute("plugin.setField", &json!({"plugin": "test.jobs", "field": "ok", "value": true, "id": ids[2]})).unwrap();
        assert!(!s.catalog.photo(lcc_catalog::PhotoId(ids[2])).unwrap().plugin_fields.is_empty());
        s.execute("plugin.uninstall", &json!({"id": "test.jobs"})).unwrap();
        assert!(s.catalog.photo(lcc_catalog::PhotoId(ids[2])).unwrap().plugin_fields.is_empty());
    }

    /// G19: plug-in fields written to an XMP sidecar come back from it: Read Metadata from File and
    /// an import into another library put them into the plug-in's data again; hostile values and
    /// unknown plug-ins are skipped.
    #[test]
    fn plugin_fields_read_back_from_xmp() {
        let _turn = turn();
        manager().get_or_insert_with(Manager::in_memory).install_bytes(&fields_module("test.back"), None, false).unwrap();
        let src = crate::tests_xmp::temp_dir("pf-src");
        let lib = crate::tests_xmp::temp_dir("pf-lib");
        let lib2 = crate::tests_xmp::temp_dir("pf-lib2");
        let file = src.join("job.png");
        crate::tests_xmp::write_png(&file, 3);
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        let id = s.catalog.photos().next().unwrap().id;
        s.execute("plugin.setField", &json!({"plugin": "test.back", "field": "job", "value": "J-5", "id": id.0})).unwrap();
        s.execute("plugin.setField", &json!({"plugin": "test.back", "field": "ok", "value": true, "id": id.0})).unwrap();
        s.execute("photo.saveMetadataToFile", &json!({"ids": [id.0]})).unwrap();
        // the plug-in loses its data; reading the sidecar brings it back
        s.execute("plugin.setField", &json!({"plugin": "test.back", "field": "job", "value": null, "id": id.0})).unwrap();
        s.execute("plugin.setField", &json!({"plugin": "test.back", "field": "ok", "value": null, "id": id.0})).unwrap();
        assert!(s.catalog.photo(id).unwrap().plugin_fields.is_empty());
        let r = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
        assert_eq!(r["pluginFields"], 2, "{r}");
        let p = s.catalog.photo(id).unwrap();
        assert_eq!((p.plugin_fields.get("test.back/job"), p.plugin_fields.get("test.back/ok")), (Some(&json!("J-5")), Some(&json!(true))));
        // an import into another library restores them for the new photo record
        let mut t = Session::new().with_fs();
        t.open_library(&lib2, false).unwrap();
        t.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        let id2 = t.catalog.photos().next().unwrap().id;
        assert_eq!(t.catalog.photo(id2).unwrap().plugin_fields.get("test.back/job"), Some(&json!("J-5")));
        // hostile sidecar: a bool that isn't one, an unknown field and plug-in, a huge value: skipped, no panic
        let ns = lcc_meta::plugin_fields_ns();
        let big = "x".repeat(70 * 1024);
        let xmp = format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:lcpf="{ns}"><lcpf:fields><rdf:Bag>
<rdf:li rdf:parseType="Resource"><lcpf:plugin>test.back</lcpf:plugin><lcpf:key>ok</lcpf:key><lcpf:value>maybe</lcpf:value></rdf:li>
<rdf:li rdf:parseType="Resource"><lcpf:plugin>test.back</lcpf:plugin><lcpf:key>nope</lcpf:key><lcpf:value>1</lcpf:value></rdf:li>
<rdf:li rdf:parseType="Resource"><lcpf:plugin>no.such</lcpf:plugin><lcpf:key>job</lcpf:key><lcpf:value>1</lcpf:value></rdf:li>
<rdf:li rdf:parseType="Resource"><lcpf:plugin>test.back</lcpf:plugin><lcpf:key>job</lcpf:key><lcpf:value>{big}</lcpf:value></rdf:li>
</rdf:Bag></lcpf:fields></rdf:Description></rdf:RDF></x:xmpmeta>"#
        );
        let sc = crate::sidecar::parse_sidecar(&xmp, crate::crs::Target::Rendered).unwrap();
        assert_eq!(sc.plugin_fields.len(), 4);
        assert_eq!(restore_fields(&mut t, &[(id2, sc.plugin_fields)]), 0);
        let p = t.catalog.photo(id2).unwrap();
        assert_eq!((p.plugin_fields.get("test.back/job"), p.plugin_fields.get("test.back/ok")), (Some(&json!("J-5")), Some(&json!(true))));
        drop((s, t));
        for d in [src, lib, lib2] {
            let _ = std::fs::remove_dir_all(d);
        }
        manager().get_or_insert_with(Manager::in_memory).uninstall("test.back").unwrap();
    }

    /// G19: plug-in data is kept per library: photo 1 of one library never shows (or is searched
    /// by) the value set on photo 1 of another, also after reopening; number fields compare as
    /// numbers in rules.
    #[test]
    fn plugin_fields_are_kept_per_library() {
        let _turn = turn();
        manager().get_or_insert_with(Manager::in_memory).install_bytes(&fields_module("test.libs"), None, false).unwrap();
        let a = crate::tests_xmp::temp_dir("pf-lib-a");
        let b = crate::tests_xmp::temp_dir("pf-lib-b");
        let job = |s: &Session, id: u64| s.catalog.photo(lcc_catalog::PhotoId(id)).and_then(|p| p.plugin_fields.get("test.libs/job").cloned());
        let mut s = Session::new();
        s.open_library(&a, true).unwrap();
        let first = s.visible_cloned()[0].0;
        s.execute("plugin.setField", &json!({"plugin": "test.libs", "field": "job", "value": "A-1", "id": first})).unwrap();
        s.execute("plugin.setField", &json!({"plugin": "test.libs", "field": "n", "value": 10, "id": first})).unwrap();
        let second = s.visible_cloned()[1].0;
        s.execute("plugin.setField", &json!({"plugin": "test.libs", "field": "n", "value": 9, "id": second})).unwrap();
        let rule: lcc_catalog::rules::RuleSet =
            serde_json::from_value(json!({"rules": [{"field": "plugin:test.libs/n", "op": "gt", "value": 9.5}]})).unwrap();
        assert!(rule.check(&s.catalog).is_empty());
        let found: Vec<u64> = s.catalog.photos().filter(|p| rule.matches(p, &s.catalog)).map(|p| p.id.0).collect();
        assert_eq!(found, vec![first], "10 > 9.5 > 9, as numbers");
        drop(s);
        let mut t = Session::new();
        t.open_library(&b, true).unwrap();
        assert!(t.catalog.photo(lcc_catalog::PhotoId(first)).is_some(), "the same photo id in both libraries");
        assert_eq!(job(&t, first), None, "library B doesn't get library A's value");
        let f = t.execute("plugin.metadataFields", &json!({"id": first})).unwrap();
        let mine = f["plugins"].as_array().unwrap().iter().find(|p| p["plugin"] == "test.libs").cloned().unwrap();
        assert!(mine["fields"][0]["value"].is_null(), "{mine}");
        t.execute("plugin.setField", &json!({"plugin": "test.libs", "field": "job", "value": "B-1", "id": first})).unwrap();
        drop(t);
        let mut s = Session::new();
        s.open_library(&a, false).unwrap();
        assert_eq!(job(&s, first), Some(json!("A-1")), "library A keeps its own");
        drop(s);
        let mut t = Session::new();
        t.open_library(&b, false).unwrap();
        assert_eq!(job(&t, first), Some(json!("B-1")));
        drop(t);
        for d in [a, b] {
            let _ = std::fs::remove_dir_all(d);
        }
        manager().get_or_insert_with(Manager::in_memory).uninstall("test.libs").unwrap();
    }

    /// A plug-in with `manifest` that answers every call with `{}`, written to `<name>.wasm` in a
    /// Temp folder of its own, removed when the returned guard is dropped.
    pub(crate) fn module_file(name: &str, manifest: &Value) -> lcc_testkit::TempFile {
        let manifest = manifest.to_string();
        let esc = |s: &str| s.replace('"', "\\\"");
        let src = format!(
            r#"(module (memory (export "memory") 2)
  (data (i32.const 16) "{m}") (data (i32.const 8192) "{{}}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param i32 i32) (result i64) (i64.or (i64.shl (i64.const 2) (i64.const 32)) (i64.const 8192))))"#,
            m = esc(&manifest),
            ml = manifest.len()
        );
        let file = lcc_testkit::TempFile::new(&format!("lcc-engine-plugin-compat-{name}"), &format!("{name}.wasm"));
        std::fs::write(&file, wat::parse_str(&src).unwrap()).unwrap();
        file
    }

    /// A plug-in's own icon and header, as a pixel filter's: listed, and served by `plugin.picture`.
    #[test]
    fn a_plugins_pictures_are_listed_and_served() {
        let _turn = turn();
        let mut s = Session::with_demo();
        let svg = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 4 4'><rect width='4' height='4'/></svg>";
        let light = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 2 2'><rect width='1' height='1'/></svg>";
        let manifest = json!({"id": "test.pictures", "name": "Pictures", "version": "1.0.0", "icon": svg, "header": {"dark": svg, "light": light}});
        let pictures = module_file("pictures", &manifest);
        let info = s.execute("plugin.install", &json!({"path": pictures.path()})).unwrap();
        assert_eq!((info["icon"].as_bool(), info["header"].as_bool()), (Some(true), Some(true)));
        let listed = s.execute("plugin.list", &json!({})).unwrap();
        let row = listed["plugins"].as_array().unwrap().iter().find(|p| p["id"] == "test.pictures").unwrap().clone();
        assert_eq!(row["icon"], true);
        assert_eq!(s.execute("plugin.picture", &json!({"id": "test.pictures", "picture": "icon"})).unwrap()["svg"], svg);
        assert_eq!(s.execute("plugin.picture", &json!({"id": "test.pictures"})).unwrap()["svg"], svg, "the header, dark by default");
        assert_eq!(s.execute("plugin.picture", &json!({"id": "test.pictures", "theme": "light"})).unwrap()["svg"], light);
        // without pictures: listed as absent, none served
        let plain_file = module_file("plain", &json!({"id": "test.plain", "name": "Plain", "version": "1.0.0"}));
        let plain = s.execute("plugin.install", &json!({"path": plain_file.path()})).unwrap();
        assert_eq!((plain["icon"].as_bool(), plain["header"].as_bool()), (Some(false), Some(false)));
        assert_eq!(s.execute("plugin.picture", &json!({"id": "test.plain", "picture": "icon"})).unwrap()["svg"], Value::Null);
        assert!(s.execute("plugin.picture", &json!({"id": "test.nowhere"})).is_err());
        for id in ["test.pictures", "test.plain"] {
            s.execute("plugin.uninstall", &json!({"id": id})).unwrap();
        }
    }

    #[test]
    fn install_checks_requires_and_versions_and_inspect_says_when_a_file_is_what_is_installed() {
        // `requires`, the version rule and downgrades through the commands the install dialog and
        // agents use; `plugin.list` says what the host has.
        {
            let _turn = turn();
            let mut s = Session::with_demo();
            let list = s.execute("plugin.list", &json!({})).unwrap();
            assert_eq!(list["host"]["abi"], lcc_plugins::ABI_VERSION);
            assert_eq!(list["host"]["features"], json!(lcc_plugins::HOST_FEATURES));

            // a feature no host has: the dialog learns why, the install is refused
            let needs = module_file("needs", &json!({"id": "test.needs", "name": "N", "version": "1.0.0", "requires": ["test-unknown-feature"]}));
            let info = s.execute("plugin.inspectFile", &json!({"path": needs.path()})).unwrap();
            assert_eq!(info["missing"], json!(["test-unknown-feature"]));
            let e = s.execute("plugin.install", &json!({"path": needs.path()})).unwrap_err().to_string();
            assert!(e.contains("test-unknown-feature"), "{e}");
            let listed = |s: &mut Session, id: &str| {
                let l = s.execute("plugin.list", &json!({})).unwrap();
                l["plugins"].as_array().unwrap().iter().find(|p| p["id"] == id).cloned()
            };
            assert!(listed(&mut s, "test.needs").is_none());

            // a feature this host has (set for the test): installs, and the list shows what it requires
            manager().get_or_insert_with(Manager::in_memory).set_features(&["test-known-feature"]);
            let known = module_file("known", &json!({"id": "test.known", "name": "K", "version": "1.0.0", "requires": ["test-known-feature"]}));
            let r = s.execute("plugin.install", &json!({"path": known.path()}));
            manager().get_or_insert_with(Manager::in_memory).set_features(lcc_plugins::HOST_FEATURES);
            r.unwrap();
            assert_eq!(listed(&mut s, "test.known").unwrap()["requires"], json!(["test-known-feature"]));
            s.execute("plugin.uninstall", &json!({"id": "test.known"})).unwrap();

            // the version: semver, and a downgrade only when confirmed
            let bad = module_file("bad", &json!({"id": "test.ver", "name": "V", "version": "1.2"}));
            assert!(s.execute("plugin.inspectFile", &json!({"path": bad.path()})).unwrap()["versionError"].is_string());
            assert!(s.execute("plugin.install", &json!({"path": bad.path()})).unwrap_err().to_string().contains("MAJOR.MINOR.PATCH"));
            let v12 = module_file("v12", &json!({"id": "test.ver", "name": "V", "version": "1.2.0"}));
            let v11 = module_file("v11", &json!({"id": "test.ver", "name": "V", "version": "1.1.0"}));
            s.execute("plugin.install", &json!({"path": v12.path()})).unwrap();
            let info = s.execute("plugin.inspectFile", &json!({"path": v11.path()})).unwrap();
            assert_eq!((info["downgrade"].clone(), info["installed"]["version"].clone()), (json!(true), json!("1.2.0")));
            assert_eq!(s.execute("plugin.inspectFile", &json!({"path": v12.path()})).unwrap()["downgrade"], false, "the same version is a repair");
            let e = s.execute("plugin.install", &json!({"path": v11.path()})).unwrap_err().to_string();
            assert!(e.contains("1.1.0") && e.contains("1.2.0"), "{e}");
            assert_eq!(listed(&mut s, "test.ver").unwrap()["version"], "1.2.0");
            let r = s.execute("plugin.install", &json!({"path": v11.path(), "allowDowngrade": true})).unwrap();
            assert_eq!(r["version"], "1.1.0");
            let log = s.execute("plugin.log", &json!({"id": "test.ver"})).unwrap();
            assert!(log.as_array().unwrap().iter().any(|l| l["text"] == "downgraded from 1.2.0 to 1.1.0" && l["source"] == "host"), "{log}");
            s.execute("plugin.uninstall", &json!({"id": "test.ver"})).unwrap();
        }
        // The install dialog learns whether a file is exactly what is installed (`installed.same`):
        // the same version and code, not a repair (other code) or an update; and `plugin.list` gives
        // what a page of the plug-in needs to notice it changed (`moduleHash`, `settingsRevision`).
        {
            let _turn = turn();
            let mut s = Session::with_demo();
            let settings = json!([{"key": "level", "label": "Level", "type": "number", "min": 0, "max": 10, "default": 1}]);
            let v1 = module_file("same-v1", &json!({"id": "test.same", "name": "S", "version": "1.0.0", "settings": settings}));
            let repair = module_file("same-v1b", &json!({"id": "test.same", "name": "S again", "version": "1.0.0", "settings": settings}));
            let v2 = module_file("same-v2", &json!({"id": "test.same", "name": "S", "version": "2.0.0", "settings": settings}));
            let same = |s: &mut Session, path: &std::path::Path| {
                s.execute("plugin.inspectFile", &json!({"path": path})).unwrap()["installed"]["same"].clone()
            };
            assert_eq!(same(&mut s, &v1), Value::Null, "nothing installed yet");
            s.execute("plugin.install", &json!({"path": v1.path()})).unwrap();
            assert_eq!(same(&mut s, &v1), true, "the installed module again");
            assert_eq!(same(&mut s, &repair), false, "the same version with other code is a repair");
            assert_eq!(same(&mut s, &v2), false, "a newer version is an update");

            let listed = |s: &mut Session| {
                let l = s.execute("plugin.list", &json!({})).unwrap();
                l["plugins"].as_array().unwrap().iter().find(|p| p["id"] == "test.same").cloned().unwrap()
            };
            let before = listed(&mut s);
            assert!(before["moduleHash"].as_str().is_some_and(|h| h.len() == 64), "{before}");
            s.execute("plugin.setSettings", &json!({"id": "test.same", "values": {"level": 5}})).unwrap();
            let after = listed(&mut s);
            assert_ne!(before["settingsRevision"], after["settingsRevision"], "a saved setting changes the revision");
            s.execute("plugin.install", &json!({"path": v2.path()})).unwrap();
            assert_ne!(after["moduleHash"], listed(&mut s)["moduleHash"], "an update changes the module hash");
            s.execute("plugin.uninstall", &json!({"id": "test.same"})).unwrap();
        }
    }

    #[test]
    fn modules_that_did_not_load_are_listed_with_their_kind_and_a_filter_module_is_never_uninstalled_as_one() {
        // A module that didn't load is listed with its kind: a pixel filter's module as a filter, anything
        // else as a plug-in, so the Plug-in Manager shows it in its section.
        {
            let _turn = turn();
            let mut s = Session::with_demo();
            let dir = lcc_testkit::TempDir::new("lcc-engine-failed-kind");
            let filter = dir.join("test.failedkind.filter.wasm");
            std::fs::write(&filter, crate::tests_plugin_filters::invert_module("test.failedkind.filter")).unwrap();
            // a filter module the registry refuses (its manifest isn't JSON)
            let refused = dir.join("test.failedkind.refused.wasm");
            let refused_bytes = crate::tests_plugin_filters::module("{ not a manifest", None);
            let why = lcc_filters::Filter::load(&refused_bytes, lcc_filters::Limits::default()).expect_err("the filter is refused").to_string();
            std::fs::write(&refused, &refused_bytes).unwrap();
            let other = dir.join("test.failedkind.plugin.wasm");
            std::fs::write(&other, b"\0asm and then nothing a module needs").unwrap();
            let row = |path: &std::path::Path, id: &str| lcc_plugins::Failed {
                file: path.file_name().unwrap().to_string_lossy().into_owned(),
                error: "didn't load".into(),
                missing: vec![],
                id: id.into(),
                path: Some(path.to_path_buf()),
            };
            let mut g = manager();
            let m = g.get_or_insert_with(Manager::in_memory);
            m.failed.push(row(&filter, "test.failedkind.filter"));
            m.failed.push(row(&other, "test.failedkind.plugin"));
            m.failed.push(row(&refused, "test.failedkind.refused"));
            // a file that's gone isn't a filter
            m.failed.push(row(&dir.join("test.failedkind.gone.wasm"), "test.failedkind.gone"));
            drop(g);
            let listed = s.execute("plugin.list", &json!({}));
            manager().as_mut().unwrap().failed.retain(|f| !f.id.starts_with("test.failedkind."));
            let _ = std::fs::remove_dir_all(&dir);
            let listed = listed.unwrap();
            let kind = |id: &str| listed["failed"].as_array().unwrap().iter().find(|f| f["id"] == id).map(|f| f["kind"].clone());
            assert_eq!(kind("test.failedkind.filter"), Some(json!("filter")));
            assert_eq!(kind("test.failedkind.plugin"), Some(json!("plugin")));
            assert_eq!(kind("test.failedkind.gone"), Some(json!("plugin")));
            // a refused filter: listed as one, with the filter registry's reason
            assert_eq!(kind("test.failedkind.refused"), Some(json!("filter")));
            let error = |id: &str| listed["failed"].as_array().unwrap().iter().find(|f| f["id"] == id).map(|f| f["error"].clone());
            assert_eq!(error("test.failedkind.refused"), Some(json!(why)), "the filter's own reason");
            assert_eq!(error("test.failedkind.plugin"), Some(json!("didn't load")), "a plug-in keeps the manager's");
        }
        // A pixel filter's module also fails to load in the plug-in manager; `plugin.uninstall` by its
        // file name never removes it as a failed plug-in.
        {
            let _turn = turn();
            let mut s = Session::with_demo();
            let file = std::env::temp_dir().join("lcc-engine-guard").join("copied-in.wasm").display().to_string();
            let bytes = crate::tests_plugin_filters::invert_module("test.guard.filter");
            let filter = lcc_filters::Filter::load(&bytes, lcc_filters::Limits::default()).unwrap().with_source(file.clone());
            crate::filter_plugins::registry().install(filter);
            let row = lcc_plugins::Failed { file: file.clone(), error: "not a plug-in".into(), missing: vec![], id: "copied-in".into(), path: None };
            manager().get_or_insert_with(Manager::in_memory).failed.push(row);
            let r = s.execute("plugin.uninstall", &json!({"id": "copied-in"}));
            let kept = manager().as_ref().unwrap().failed.iter().any(|f| f.id == "copied-in");
            manager().as_mut().unwrap().failed.retain(|f| f.id != "copied-in");
            crate::filter_plugins::registry().remove("test.guard.filter");
            assert!(r.unwrap_err().to_string().contains("pixel filter"));
            assert!(kept, "the filter's row is untouched");
        }
    }

    #[test]
    fn a_filter_and_a_plugin_sharing_an_id_are_removed_only_by_their_files() {
        let _turn = turn();
        let mut s = Session::with_demo();
        let dir = lcc_testkit::TempDir::new("lcc-engine-id-clash");
        let (filter_file, plugin_file) = (dir.join("a.wasm"), dir.join("b.wasm"));
        let bytes = crate::tests_plugin_filters::invert_module("test.clash");
        std::fs::write(&filter_file, &bytes).unwrap();
        std::fs::write(&plugin_file, b"a plug-in that didn't load").unwrap();
        let filter = lcc_filters::Filter::load(&bytes, lcc_filters::Limits::default()).unwrap().with_source(filter_file.display().to_string());
        crate::filter_plugins::registry().install(filter);
        let row = lcc_plugins::Failed {
            file: plugin_file.display().to_string(),
            error: "didn't load".into(),
            missing: vec![],
            id: "test.clash".into(),
            path: Some(plugin_file.clone()),
        };
        manager().get_or_insert_with(Manager::in_memory).failed.push(row);

        // by id: which one? neither goes, and the error names both files and `file`
        let e = s.execute("plugin.uninstall", &json!({"id": "test.clash"})).unwrap_err().to_string();
        let (still_filter, still_row) =
            (crate::filter_plugins::registry().get("test.clash").is_some(), manager().as_ref().unwrap().failed.iter().any(|f| f.id == "test.clash"));
        let (a, b) = (filter_file.display().to_string(), plugin_file.display().to_string());
        let kept = (filter_file.exists(), plugin_file.exists());
        // each by its file
        let by_plugin = s.execute("plugin.uninstall", &json!({"file": b}));
        let after_plugin = (crate::filter_plugins::registry().get("test.clash").is_some(), filter_file.exists(), plugin_file.exists());
        let by_filter = s.execute("plugin.uninstall", &json!({"file": a}));
        let after_filter = (crate::filter_plugins::registry().get("test.clash").is_some(), filter_file.exists());
        manager().as_mut().unwrap().failed.retain(|f| f.id != "test.clash");
        crate::filter_plugins::registry().remove("test.clash");

        assert!(e.contains(&a) && e.contains(&b) && e.contains("file"), "{e}");
        assert!(still_filter && still_row && kept == (true, true), "nothing was removed");
        by_plugin.unwrap();
        assert_eq!(after_plugin, (true, true, false), "the plug-in's file went, the filter stayed");
        by_filter.unwrap();
        assert_eq!(after_filter, (false, false), "then the filter by its file");
    }

    #[test]
    fn a_plugin_is_not_installed_over_a_filter_module_in_its_file() {
        let _turn = turn();
        let mut s = Session::with_demo();
        let dir = lcc_testkit::TempDir::new("lcc-engine-id-clash-file");
        // a pixel filter copied in under the file name the plug-in would be written to; the manager
        // opened on the folder (the filter registry has none of it: it wasn't loaded from there)
        let filter_bytes = crate::tests_plugin_filters::invert_module("test.clashfile.filter");
        std::fs::write(dir.join("test.clashfile.plugin.wasm"), &filter_bytes).unwrap();
        let before = manager().replace(Manager::open(&dir).unwrap());
        let manifest = json!({"id": "test.clashfile.plugin", "name": "P", "version": "1.0.0"});
        let module = module_file("clashfile", &manifest);
        let r = s.execute("plugin.install", &json!({"path": module.path()}));
        let info = s.execute("plugin.inspectFile", &json!({"path": module.path()}));
        let left = std::fs::read(dir.join("test.clashfile.plugin.wasm")).unwrap();
        *manager() = before;
        let e = r.unwrap_err().to_string();
        assert!(e.contains("test.clashfile.plugin.wasm") && e.contains("pixel filter"), "{e}");
        assert_eq!(left, filter_bytes, "the filter module is left as it was");
        assert!(info.unwrap()["conflict"].is_string(), "the install dialog says so before");
    }

    /// A plug-in with `manifest` that answers every call with `reply`, written to `<name>.wasm` in a
    /// Temp folder of its own, removed when the returned guard is dropped.
    fn replying_module_file(name: &str, manifest: &Value, reply: &str) -> lcc_testkit::TempFile {
        let manifest = manifest.to_string();
        let esc = |s: &str| s.replace('"', "\\\"");
        let src = format!(
            r#"(module (memory (export "memory") 2)
  (data (i32.const 16) "{m}") (data (i32.const 8192) "{r}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param i32 i32) (result i64) (i64.or (i64.shl (i64.const {rl}) (i64.const 32)) (i64.const 8192))))"#,
            m = esc(&manifest),
            r = esc(reply),
            ml = manifest.len(),
            rl = reply.len()
        );
        let file = lcc_testkit::TempFile::new(&format!("lcc-engine-plugin-settings-{name}"), &format!("{name}.wasm"));
        std::fs::write(&file, wat::parse_str(&src).unwrap()).unwrap();
        file
    }

    /// Agents read and change a plug-in's settings with `plugin.settings` / `plugin.setSettings`,
    /// checked like the plug-in's own calls; `plugin.prepare` and `plugin.commands` give what a
    /// command's dialog opens with, and a prepare step's message stops the run.
    #[test]
    fn settings_and_prepare_through_engine_commands() {
        let _turn = turn();
        let mut s = Session::with_demo();
        let manifest = json!({"id": "test.engset", "name": "S", "version": "1.0.0", "requires": ["settings"],
            "settings": [{"key": "n", "label": "N", "type": "number", "min": 0, "max": 10, "default": 3},
                {"key": "mode", "label": "Mode", "type": "choice", "options": ["fast", "best"]}],
            "commands": [{"id": "go", "label": "Go", "dialog": [{"key": "who", "label": "Who", "type": "text", "default": "me"}]},
                {"id": "ask", "label": "Ask", "prepare": true, "dialog": [{"key": "v", "label": "V", "type": "choice", "options": []}]}]});
        let path = replying_module_file("engset", &manifest, r#"{"ok":{"message":"Nothing to do here."}}"#);
        s.execute("plugin.install", &json!({"path": path.path()})).unwrap();

        let got = s.execute("plugin.settings", &json!({"id": "test.engset"})).unwrap();
        assert_eq!(got["values"], json!({"n": 3.0, "mode": "fast"}));
        assert_eq!(got["fields"][1]["value"], "fast");
        let set = s.execute("plugin.setSettings", &json!({"id": "test.engset", "values": {"n": 12, "mode": "best"}})).unwrap();
        assert_eq!(set["values"], json!({"n": 10.0, "mode": "best"}));
        for bad in [json!({"mode": "slow"}), json!({"other": 1}), json!({"n": 1, "mode": 2})] {
            assert!(s.execute("plugin.setSettings", &json!({"id": "test.engset", "values": bad})).is_err(), "{bad}");
        }
        assert!(s.execute("plugin.setSettings", &json!({"id": "test.engset"})).is_err(), "values required");
        assert_eq!(s.execute("plugin.settings", &json!({"id": "test.engset"})).unwrap()["values"], json!({"n": 10.0, "mode": "best"}));

        // a dialog opens with what it last ran with
        let start = |s: &mut Session| {
            let c = s.execute("plugin.commands", &json!({})).unwrap();
            c.as_array().unwrap().iter().find(|c| c["plugin"] == "test.engset" && c["command"] == "go").unwrap()["values"].clone()
        };
        assert_eq!(start(&mut s), json!({"who": "me"}));
        s.execute("plugin.run", &json!({"plugin": "test.engset", "command": "go", "args": {"who": "you"}})).unwrap();
        assert_eq!(start(&mut s), json!({"who": "you"}));
        let p = s.execute("plugin.prepare", &json!({"plugin": "test.engset", "command": "go"})).unwrap();
        assert_eq!(p["dialog"][0]["value"], "you");
        // a prepare step that explains: nothing runs
        let p = s.execute("plugin.prepare", &json!({"plugin": "test.engset", "command": "ask"})).unwrap();
        assert_eq!(p, json!({"message": "Nothing to do here."}));
        let r = s.execute("plugin.run", &json!({"plugin": "test.engset", "command": "ask", "args": {"v": "x"}})).unwrap();
        assert_eq!(r, json!({"message": "Nothing to do here.", "ran": false}));
        s.execute("plugin.uninstall", &json!({"id": "test.engset"})).unwrap();
        assert!(s.execute("plugin.settings", &json!({"id": "test.engset"})).is_err());
        if let Some(dir) = path.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn host_reads_the_catalog_guards_writes_and_takes_string_ids() {
        // the host reads the catalog and guards writes
        {
            let mut s = Session::with_demo();
            let mut h = SessionHost(&mut s);
            let stats = h.catalog("catalog.stats", &json!({})).unwrap();
            assert!(stats.is_object());
            assert!(h.catalog("photo.delete", &json!({})).is_err());
            assert!(h.set_metadata(&json!({"title": "x"})).is_err(), "ids required");
            assert!(h.set_metadata(&json!({"ids": [1], "rating": 5})).is_err(), "only standard fields");
        }
        // the host takes the string ids plug-ins get
        {
            let mut s = Session::with_demo();
            let ids: Vec<u64> = s.visible_cloned().iter().take(2).map(|p| p.0).collect();
            // the app's selection is another photo: a string id must not fall back to it
            s.execute("library.select", &json!({"ids": [ids[1]]})).unwrap();
            let mut h = SessionHost(&mut s);
            let v = h.catalog("photo.inspect", &json!({"id": ids[0].to_string()})).unwrap();
            assert_eq!(v["id"], ids[0]);
            h.set_metadata(&json!({"ids": [ids[0].to_string()], "title": "From a plug-in"})).unwrap();
            assert!(h.catalog("photo.inspect", &json!({"id": "not-an-id"})).is_err());
            assert!(h.set_metadata(&json!({"ids": ["x"], "title": "y"})).is_err());
            let a = s.execute("photo.inspect", &json!({"id": ids[0]})).unwrap();
            let b = s.execute("photo.inspect", &json!({"id": ids[1]})).unwrap();
            assert_eq!(a["meta"]["title"], "From a plug-in");
            assert_ne!(b["meta"]["title"], "From a plug-in");
        }
    }

    /// A plug-in with the program `conv` whose every call sends `program.start` for it. Its
    /// `program.end` hook fails (the run is still active then, so the start is refused as already
    /// running) and logs that once per run, which the tests count.
    fn program_module() -> Vec<u8> {
        program_module_with(r#""commands":[{"id":"go","label":"Go"}]"#)
    }

    /// [`program_module`] with `more` in its manifest (commands, hooks, destinations).
    fn program_module_with(more: &str) -> Vec<u8> {
        let manifest = format!(
            r#"{{"id":"test.prog","name":"Prog","version":"1.0.0","requires":["programs"],"permissions":{{"programs":[{{"id":"conv","name":"Converter","macBundleIds":["org.example.conv"],"windowsExe":"conv.exe","linuxExe":"conv"}}]}},{more}}}"#
        );
        let request = r#"{"method":"program.start","params":{"program":"conv","args":["{tmpDir}/job.txt"],"files":{"job.txt":"1\n"}}}"#;
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let src = format!(
            r#"(module
  (import "host" "call" (func $call (param i32 i32) (result i32)))
  (import "host" "response" (func $response (param i32)))
  (memory (export "memory") 2)
  (data (i32.const 16) "{m}") (data (i32.const 8192) "{r}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param i32 i32) (result i64) (local $n i32)
    (local.set $n (call $call (i32.const 8192) (i32.const {rl})))
    (call $response (i32.const 16384))
    (i64.or (i64.shl (i64.extend_i32_u (local.get $n)) (i64.const 32)) (i64.const 16384))))"#,
            m = esc(&manifest),
            r = esc(request),
            ml = manifest.len(),
            rl = request.len()
        );
        wat::parse_str(&src).unwrap()
    }

    /// Waits up to 20 s for `done`.
    fn eventually(what: &str, done: impl Fn() -> bool) {
        let start = std::time::Instant::now();
        while !done() {
            assert!(start.elapsed() < std::time::Duration::from_secs(20), "timed out waiting: {what}");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn end_failures() -> usize {
        manager()
            .get_or_insert_with(Manager::in_memory)
            .get("test.prog")
            .map_or(0, |p| p.log.iter().filter(|l| l.text.starts_with("program.end failed")).count())
    }

    /// A run: recorded start with its folder, a row in the activity stack, ✕ ends it without
    /// stopping the program (the folder stays), `program.end` once per run, the folder removed
    /// once the program has exited.
    #[test]
    fn a_plugin_program_run_is_watched_and_cleaned_up() {
        let _test_plugins = super::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = turn();
        let mut s = Session::with_demo();
        let desktop = std::sync::Arc::new(crate::desktop::Recorder::default());
        s.desktop = desktop.clone();
        let decl = json!({"programs": [{"id": "conv", "name": "Converter", "linuxExe": "conv", "windowsExe": "conv.exe", "macBundleIds": ["org.example.conv"]}]});
        manager()
            .get_or_insert_with(Manager::in_memory)
            .install_bytes_by_user(&program_module(), Some(serde_json::from_value(decl).unwrap()), false)
            .unwrap();

        let first = s.execute("plugin.run", &json!({"plugin": "test.prog", "command": "go"})).unwrap();
        let folder = PathBuf::from(first["tmpDir"].as_str().unwrap());
        let job = folder.join("job.txt");
        assert_eq!(std::fs::read_to_string(&job).unwrap(), "1\n", "the files are written before the start");
        let started = desktop.requests();
        assert!(
            matches!(started.as_slice(), [crate::desktop::Request::StartProgram { args, tmp, .. }] if args == &[format!("{}/job.txt", folder.display())] && tmp == &folder),
            "{started:?}"
        );
        let rows: Vec<_> = s.activity.list().into_iter().filter(|t| t.kind == "pluginProgram").collect();
        assert_eq!(rows.len(), 1, "one row for the run");
        // the row names the program and the plug-in, says when the results come back, and warns that stopping
        // throws them away (agents see the same in `activity.list`)
        assert_eq!(rows[0].label, "Waiting for Converter to finish (Prog)");
        assert_eq!(rows[0].detail, "The results come back when Converter closes");
        let listed = s.execute("activity.list", &json!({})).unwrap();
        let listed = listed["tasks"].as_array().into_iter().flatten().find(|t| t["kind"] == "pluginProgram").cloned().unwrap_or_default();
        assert!(listed["stopWarning"].as_str().is_some_and(|w| w.contains("Converter keeps running")), "{listed}");
        assert_eq!(listed["label"], "Waiting for Converter to finish (Prog)", "{listed}");

        // activity.cancel (what ✕ was; the app now asks first): the run ends at once (its hook runs once), the
        // program and its folder stay
        s.activity.cancel(rows[0].id).unwrap();
        eventually("the cancelled run's hook", || end_failures() == 1);
        eventually("the cancelled run's row to go", || s.activity.list().iter().all(|t| t.kind != "pluginProgram"));
        // the watcher removes the folder right after the row if it doesn't wait for the program
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(folder.exists(), "the program may still use its folder");

        // the run is over, so a new start works
        let second = s.execute("plugin.run", &json!({"plugin": "test.prog", "command": "go"})).unwrap();
        let second_folder = PathBuf::from(second["tmpDir"].as_str().unwrap());
        assert_ne!(second_folder, folder);

        // both programs exit: the second run's hook runs once, and both folders go
        desktop.finish_programs();
        eventually("both folders to go", || !folder.exists() && !second_folder.exists());
        assert_eq!(end_failures(), 2, "program.end once per run");
        assert!(s.activity.list().iter().all(|t| t.kind != "pluginProgram"));
        manager().get_or_insert_with(Manager::in_memory).uninstall("test.prog").unwrap();
    }

    /// A plug-in `id` with the program `conv` whose command starts it. Its `program.end` hook fails with the status
    /// it got (`status quit`, `status exited`, `status other`), so the log tells them apart; with `spin`, a `quit`
    /// hook first runs that many turns of an empty loop and then reads the catalog (the failure is that read's).
    fn quit_program_module(id: &str, spin: Option<u32>) -> Vec<u8> {
        let manifest = format!(
            r#"{{"id":"{id}","name":"Prog","version":"1.0.0","requires":["programs"],"permissions":{{"catalog":true,"programs":[{{"id":"conv","name":"Converter","macBundleIds":["org.example.conv"],"windowsExe":"conv.exe","linuxExe":"conv"}}]}},"commands":[{{"id":"go","label":"Go"}}]}}"#
        );
        let start = r#"{"method":"program.start","params":{"program":"conv","args":["{tmpDir}/job.txt"],"files":{"job.txt":"1\n"}}}"#;
        let stats = r#"{"method":"catalog.stats","params":{}}"#;
        let (hook, quit, exited) = (r#""hook":"program.end""#, r#""status":"quit""#, r#""status":"exited""#);
        let (said_quit, said_exited, said_other) = (r#"{"error":"status quit"}"#, r#"{"error":"status exited"}"#, r#"{"error":"status other"}"#);
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let ret = |at: usize, text: &str| format!("(i64.or (i64.shl (i64.const {}) (i64.const 32)) (i64.const {at}))", text.len());
        let answer =
            "(call $response (i32.const 32768)) (return (i64.or (i64.shl (i64.extend_i32_u (local.get $n)) (i64.const 32)) (i64.const 32768)))";
        let on_quit = match spin {
            None => format!("(return {})", ret(20480, said_quit)),
            Some(turns) => format!(
                "(block $done (loop $spin (br_if $done (i32.ge_u (local.get $i) (i32.const {turns}))) (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $spin)))
                 (local.set $n (call $call (i32.const 13056) (i32.const {}))) {answer}",
                stats.len()
            ),
        };
        let src = format!(
            r#"(module
  (import "host" "call" (func $call (param i32 i32) (result i32)))
  (import "host" "response" (func $response (param i32)))
  (memory (export "memory") 2)
  (data (i32.const 16) "{m}") (data (i32.const 8192) "{start}") (data (i32.const 12288) "{quit}") (data (i32.const 12544) "{exited}")
  (data (i32.const 12800) "{hook}") (data (i32.const 13056) "{stats}")
  (data (i32.const 20480) "{said_quit}") (data (i32.const 21504) "{said_exited}") (data (i32.const 22528) "{said_other}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func $has (param $p i32) (param $n i32) (param $q i32) (param $m i32) (result i32) (local $i i32) (local $j i32)
    (block $no (loop $outer
      (br_if $no (i32.gt_s (i32.add (local.get $i) (local.get $m)) (local.get $n)))
      (local.set $j (i32.const 0))
      (block $miss (loop $inner
        (if (i32.eq (local.get $j) (local.get $m)) (then (return (i32.const 1))))
        (br_if $miss (i32.ne (i32.load8_u (i32.add (local.get $p) (i32.add (local.get $i) (local.get $j)))) (i32.load8_u (i32.add (local.get $q) (local.get $j)))))
        (local.set $j (i32.add (local.get $j) (i32.const 1)))
        (br $inner)))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br $outer)))
    (i32.const 0))
  (func (export "lcc_handle") (param $ptr i32) (param $len i32) (result i64) (local $n i32) (local $i i32)
    (if (call $has (local.get $ptr) (local.get $len) (i32.const 12800) (i32.const {hl})) (then
      (if (call $has (local.get $ptr) (local.get $len) (i32.const 12288) (i32.const {ql})) (then {on_quit}))
      (if (call $has (local.get $ptr) (local.get $len) (i32.const 12544) (i32.const {el})) (then (return {r_exited})))
      (return {r_other})))
    (local.set $n (call $call (i32.const 8192) (i32.const {sl})))
    {answer}))"#,
            m = esc(&manifest),
            start = esc(start),
            quit = esc(quit),
            exited = esc(exited),
            hook = esc(hook),
            stats = esc(stats),
            said_quit = esc(said_quit),
            said_exited = esc(said_exited),
            said_other = esc(said_other),
            ml = manifest.len(),
            hl = hook.len(),
            ql = quit.len(),
            el = exited.len(),
            sl = start.len(),
            r_exited = ret(21504, said_exited),
            r_other = ret(22528, said_other),
        );
        wat::parse_str(&src).unwrap()
    }

    /// A session with a recording desktop and plug-in `id` from [`quit_program_module`], its window `window`.
    fn with_quit_program(id: &str, spin: Option<u32>, window: std::time::Duration) -> (Session, std::sync::Arc<crate::desktop::Recorder>) {
        let mut s = Session::with_demo();
        s.activity.set_plugin_window(window);
        let desktop = std::sync::Arc::new(crate::desktop::Recorder::default());
        s.desktop = desktop.clone();
        let decl = json!({"catalog": true, "programs": [{"id": "conv", "name": "Converter", "linuxExe": "conv", "windowsExe": "conv.exe", "macBundleIds": ["org.example.conv"]}]});
        manager()
            .get_or_insert_with(Manager::in_memory)
            .install_bytes_by_user(&quit_program_module(id, spin), Some(serde_json::from_value(decl).unwrap()), false)
            .unwrap();
        (s, desktop)
    }

    fn log_of(id: &str) -> Vec<String> {
        manager().get_or_insert_with(Manager::in_memory).get(id).map(|p| p.log.iter().map(|l| l.text.clone()).collect()).unwrap_or_default()
    }

    fn program_rows(s: &Session) -> Vec<crate::activity::TaskInfo> {
        s.activity.list().into_iter().filter(|t| t.kind == "pluginProgram").collect()
    }

    #[test]
    fn quit_anyway_ends_a_program_wait_with_status_quit_and_leaves_the_program_running() {
        let _test_plugins = super::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = turn();
        let (mut s, desktop) = with_quit_program("test.progquit", None, std::time::Duration::from_secs(60));
        let run = s.execute("plugin.run", &json!({"plugin": "test.progquit", "command": "go"})).unwrap();
        let folder = PathBuf::from(run["tmpDir"].as_str().unwrap());
        assert_eq!(program_rows(&s).len(), 1);
        assert_eq!(s.activity.cancel_all_for(crate::activity::StopReason::Shutdown), 1, "Quit Anyway stops the wait");
        eventually("the wait's row to go", || program_rows(&s).is_empty());
        let log = log_of("test.progquit");
        assert!(log.iter().any(|l| l.contains("status quit")), "program.end runs with status quit, not cancelled: {log:?}");
        assert!(
            log.iter()
                .any(|l| l.starts_with("quit: program.end (quit) for Converter ended within its window") && l.contains("Converter was left running")),
            "{log:?}"
        );
        // the app never ends the program: it may still use its folder
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(folder.exists(), "the program is left running");
        desktop.finish_programs();
        eventually("the folder to go once the program exits", || !folder.exists());
        manager().get_or_insert_with(Manager::in_memory).uninstall("test.progquit").unwrap();
    }

    #[test]
    fn switch_anyway_ends_a_program_wait_with_status_switch_and_leaves_the_program_running() {
        let _test_plugins = super::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = turn();
        let (mut s, desktop) = with_quit_program("test.progswitch", None, std::time::Duration::from_secs(60));
        let run = s.execute("plugin.run", &json!({"plugin": "test.progswitch", "command": "go"})).unwrap();
        let folder = PathBuf::from(run["tmpDir"].as_str().unwrap());
        assert_eq!(s.activity.cancel_all_for(crate::activity::StopReason::Switch), 1, "Switch Anyway stops the wait");
        eventually("the wait's row to go", || program_rows(&s).is_empty());
        let log = log_of("test.progswitch");
        // (the test plug-in answers `quit` and `exited` by name, any other status as "other")
        assert!(log.iter().any(|l| l.contains("status other")), "program.end runs with neither quit nor exited: {log:?}");
        assert!(
            log.iter()
                .any(|l| l.starts_with("switch: program.end (switch) for Converter ended within its window")
                    && l.contains("Converter was left running")),
            "{log:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(folder.exists(), "the program is left running");
        s.activity.switch_over();
        desktop.finish_programs();
        eventually("the folder to go once the program exits", || !folder.exists());
        manager().get_or_insert_with(Manager::in_memory).uninstall("test.progswitch").unwrap();
    }

    #[test]
    fn a_program_end_past_its_window_is_given_up_on_and_its_catalog_requests_are_refused() {
        let _test_plugins = super::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = turn();
        // a good second of work in the hook, well past the window
        let (mut s, desktop) = with_quit_program("test.proglate", Some(150_000_000), std::time::Duration::from_millis(50));
        s.execute("plugin.run", &json!({"plugin": "test.proglate", "command": "go"})).unwrap();
        let row = program_rows(&s).first().map(|t| t.id).unwrap();
        assert_eq!(s.activity.cancel_all_for(crate::activity::StopReason::Shutdown), 1);
        let start = std::time::Instant::now();
        let given_up = loop {
            let v = s.activity.abandon_lapsed();
            if !v.is_empty() {
                break v;
            }
            assert!(start.elapsed() < std::time::Duration::from_secs(20), "the window never lapsed");
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert!(given_up.iter().any(|t| t.id == row), "{given_up:?}");
        assert!(!s.activity.quit_waits_for().iter().any(|t| t.id == row), "Quit Anyway no longer waits for it");
        let log = log_of("test.proglate");
        assert!(log.iter().any(|l| l.contains("didn't reply within") && l.contains("Converter was left running")), "{log:?}");
        // the hook goes on until it returns; its catalog read after the window is refused
        eventually("the hook to end", || program_rows(&s).is_empty());
        let log = log_of("test.proglate");
        assert!(log.iter().any(|l| l.starts_with("program.end failed") && l.contains("shutting down")), "{log:?}");
        desktop.finish_programs();
        manager().get_or_insert_with(Manager::in_memory).uninstall("test.proglate").unwrap();
    }

    #[test]
    fn a_program_that_exits_as_quit_anyway_comes_in_reports_exited_not_quit() {
        let _test_plugins = super::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = turn();
        let (mut s, desktop) = with_quit_program("test.progexit", None, std::time::Duration::from_secs(60));
        s.execute("plugin.run", &json!({"plugin": "test.progexit", "command": "go"})).unwrap();
        // the program exits, and Quit Anyway comes before the watcher's next look (it looks every 100 ms)
        desktop.finish_programs();
        assert_eq!(s.activity.cancel_all_for(crate::activity::StopReason::Shutdown), 1);
        eventually("the wait's row to go", || program_rows(&s).is_empty());
        let log = log_of("test.progexit");
        assert!(log.iter().any(|l| l.contains("status exited")), "its normal end: {log:?}");
        assert!(!log.iter().any(|l| l.contains("status quit")), "{log:?}");
        let quit: Vec<_> = log.iter().filter(|l| l.starts_with("quit:")).collect();
        assert!(
            quit.iter().any(|l| l.contains("(exited)") && l.contains("ended within its window") && !l.contains("left running")),
            "reported as ended, not timed out: {quit:?}"
        );
        manager().get_or_insert_with(Manager::in_memory).uninstall("test.progexit").unwrap();
    }

    /// A desktop whose programs all fail as they start.
    struct FailsAtOnce;
    struct Failed;
    impl lcc_plugins::Running for Failed {
        fn try_wait(&mut self) -> std::result::Result<Option<lcc_plugins::Exit>, String> {
            Ok(Some(lcc_plugins::Exit { success: false, code: Some(1) }))
        }
    }
    impl crate::desktop::Desktop for FailsAtOnce {
        fn reveal(&self, _: &std::path::Path) -> std::result::Result<(), String> {
            Ok(())
        }
        fn launch(&self, _: &[String]) -> std::result::Result<(), String> {
            Ok(())
        }
        fn run_and_wait(&self, _: &[String]) -> std::result::Result<bool, String> {
            Ok(true)
        }
        fn find_program(&self, p: &lcc_plugins::ProgramDecl) -> Vec<lcc_plugins::Found> {
            crate::desktop::Recorder::default().find_program(p)
        }
        fn start_program(
            &self,
            _: &lcc_plugins::Found,
            _: &[String],
            _: &std::path::Path,
        ) -> std::result::Result<Box<dyn lcc_plugins::Running>, String> {
            Ok(Box::new(Failed))
        }
    }

    /// A program that exits with an error as it starts: the start is an error (in the plug-in's
    /// log), no row is shown, the run folder is gone and the program can be started again.
    #[test]
    fn a_program_that_fails_as_it_starts_leaves_nothing_behind() {
        let _turn = turn();
        let root = lcc_testkit::TempDir::new("lcc-engine-runs");
        let mut s = Session::with_demo();
        s.desktop = std::sync::Arc::new(FailsAtOnce);
        let decl = json!({"programs": [{"id": "conv", "name": "Converter", "linuxExe": "conv", "windowsExe": "conv.exe", "macBundleIds": ["org.example.conv"]}]});
        {
            let mut g = manager();
            let m = g.get_or_insert_with(Manager::in_memory);
            m.set_runs_root(Some(root.to_path_buf()));
            m.install_bytes_by_user(&program_module(), Some(serde_json::from_value(decl).unwrap()), false).unwrap();
        }
        for _ in 0..2 {
            let _ = s.execute("plugin.run", &json!({"plugin": "test.prog", "command": "go"}));
        }
        let mut g = manager();
        let m = g.get_or_insert_with(Manager::in_memory);
        let failed: Vec<String> =
            m.get("test.prog").unwrap().log.iter().filter(|l| l.text.starts_with("program.start failed")).map(|l| l.text.clone()).collect();
        assert_eq!(failed.len(), 2, "each start fails, and the second isn't refused as already running: {failed:?}");
        assert!(failed[0].contains("exited at once"), "{failed:?}");
        assert!(s.activity.list().iter().all(|t| t.kind != "pluginProgram"), "no row");
        let left: Vec<_> = std::fs::read_dir(&root).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name()).collect();
        assert!(left.is_empty(), "the run folders and their locks are gone: {left:?}");
        m.set_runs_root(None);
        m.uninstall("test.prog").unwrap();
        drop(g);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Hooks (`program.end`, export hooks and destinations, on a worker or the session's thread)
    /// find programs through the session's desktop and can't start one.
    #[test]
    fn hooks_look_programs_up_but_start_none() {
        use lcc_plugins::HostApi;
        let desktop = std::sync::Arc::new(crate::desktop::Recorder::default());
        let mut s = Session::with_demo();
        s.desktop = desktop.clone();
        let decl: lcc_plugins::ProgramDecl = serde_json::from_value(
            json!({"id": "conv", "name": "Converter", "linuxExe": "conv", "windowsExe": "conv.exe", "macBundleIds": ["org.example.conv"]}),
        )
        .unwrap();
        let root = lcc_testkit::TempDir::new("lcc-engine-hook-runs");
        let check = |host: &mut dyn HostApi, what: &str| {
            assert_eq!(host.find_program(&decl).len(), 1, "{what}: found through the desktop");
            let dir = lcc_plugins::RunDir::create(&root).unwrap();
            let folder = dir.path().to_path_buf();
            let found = host.find_program(&decl).remove(0);
            let reservation = lcc_plugins::Reservation::take("test.hook", "conv").unwrap();
            let req = lcc_plugins::StartRequest {
                plugin: "test.hook".into(),
                plugin_name: "Test hook".into(),
                program: decl.clone(),
                found,
                args: vec![],
                dir,
                reservation,
            };
            let e = host.start_program(req).unwrap_err();
            assert!(e.contains("from a command"), "{what}: {e}");
            assert!(!folder.exists(), "{what}: the refused run's folder is gone");
        };
        let (relay, _requests) = relay_host(&s);
        check(&mut super::super::plugin_programs::hook_host(relay), "program.end");
        let (mut relay, _requests) = relay_host(&s);
        check(&mut relay, "a worker's export hooks");
        check(&mut HookSession::plain(SessionHost(&mut s)), "hooks on the session's thread");
        assert!(desktop.requests().is_empty(), "nothing started");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `program.run` from a hook or a worker: only a program whose entry says `hooks: true` runs (a
    /// standing grant); it runs on the caller's thread and gives its folder back; a wait that is
    /// stopped leaves the folder to the program until it exits.
    #[test]
    fn hooks_run_only_programs_with_hooks() {
        use lcc_plugins::HostApi;
        let desktop = std::sync::Arc::new(crate::desktop::Recorder::default());
        let mut s = Session::with_demo();
        s.desktop = desktop.clone();
        let entry = |hooks: bool| -> lcc_plugins::ProgramDecl {
            serde_json::from_value(json!({"id": "conv", "name": "Converter", "linuxExe": "conv", "windowsExe": "conv.exe",
                "macBundleIds": ["org.example.conv"], "hooks": hooks}))
            .unwrap()
        };
        let root = lcc_testkit::TempDir::new("lcc-engine-hook-run");
        let request = |host: &mut dyn HostApi, decl: &lcc_plugins::ProgramDecl| {
            let found = host.find_program(decl).remove(0);
            lcc_plugins::StartRequest {
                plugin: "test.hookrun".into(),
                plugin_name: "Test hook".into(),
                program: decl.clone(),
                found,
                args: vec!["{tmpDir}".into()],
                dir: lcc_plugins::RunDir::create(&root).unwrap(),
                reservation: lcc_plugins::Reservation::take("test.hookrun", "conv").unwrap(),
            }
        };
        let check = |host: &mut dyn HostApi, what: &str| {
            let req = request(host, &entry(false));
            let folder = req.dir.path().to_path_buf();
            let e = host.run_program(req, &mut || false).unwrap_err();
            assert!(e.contains("hooks"), "{what}: {e}");
            assert!(!folder.exists(), "{what}: the refused run's folder is gone");
            let req = request(host, &entry(true));
            let ran = host.run_program(req, &mut || false).unwrap();
            assert_eq!(ran.code, Some(0), "{what}");
            assert!(ran.dir.path().exists(), "{what}: the folder comes back");
            let folder = ran.dir.path().to_path_buf();
            drop(ran);
            assert!(!folder.exists(), "{what}: and goes with it");
        };
        desktop.finish_programs();
        let (relay, _requests) = relay_host(&s);
        check(&mut super::super::plugin_programs::hook_host(relay), "program.end");
        let (mut relay, _requests) = relay_host(&s);
        check(&mut relay, "a worker's export hooks");
        check(&mut HookSession::plain(SessionHost(&mut s)), "hooks on the session's thread");
        // from a command any granted program runs
        let req = request(&mut SessionHost(&mut s), &entry(false));
        let ran = SessionHost(&mut s).run_program(req, &mut || false).unwrap();
        assert_eq!(ran.code, Some(0));
        drop(ran);

        // stopped waiting: the program goes on, its folder stays until it exits
        let desktop = std::sync::Arc::new(crate::desktop::Recorder::default());
        s.desktop = desktop.clone();
        let req = request(&mut SessionHost(&mut s), &entry(true));
        let folder = req.dir.path().to_path_buf();
        let e = SessionHost(&mut s).run_program(req, &mut || true).unwrap_err();
        assert!(e.contains("stopped waiting"), "{e}");
        assert!(folder.exists(), "the program may still use its folder");
        assert!(lcc_plugins::Reservation::take("test.hookrun", "conv").is_err(), "and the program is still claimed");
        desktop.finish_programs();
        let t = std::time::Instant::now();
        while folder.exists() && t.elapsed() < std::time::Duration::from_secs(10) {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!folder.exists(), "once it exited, the folder goes");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prepare_steps_export_hooks_and_destinations_start_no_program() {
        // A prepare step only reads, so it starts no program: opening a command's dialog or the
        // plug-in's settings never runs one.
        {
            let _turn = turn();
            let mut s = Session::with_demo();
            let desktop = std::sync::Arc::new(crate::desktop::Recorder::default());
            s.desktop = desktop.clone();
            let decl = json!({"programs": [{"id": "conv", "name": "Converter", "linuxExe": "conv", "windowsExe": "conv.exe", "macBundleIds": ["org.example.conv"]}]});
            manager()
                .get_or_insert_with(Manager::in_memory)
                .install_bytes_by_user(
                    &program_module_with(
                        r#""commands":[{"id":"go","label":"Go","prepare":true}],"settings":[{"key":"n","label":"N","type":"number","min":0,"max":10,"default":1,"prepare":true}]"#,
                    ),
                    Some(serde_json::from_value(decl).unwrap()),
                    false,
                )
                .unwrap();
            let id = s.visible_cloned()[0].0;
            let prepared = s.execute("plugin.prepare", &json!({"id": "test.prog", "command": "go", "ids": [id]}));
            let settings = s.execute("plugin.settings", &json!({"id": "test.prog"}));
            let started = desktop.requests();
            // a program started by mistake exits, so its run ends and its folder goes
            desktop.finish_programs();
            for r in &started {
                if let crate::desktop::Request::StartProgram { tmp, .. } = r {
                    eventually("a mistaken run's folder to go", || !tmp.exists());
                }
            }
            manager().get_or_insert_with(Manager::in_memory).uninstall("test.prog").unwrap();
            assert!(started.is_empty(), "nothing started: {started:?}\nprepare: {prepared:?}\nsettings: {settings:?}");
            for (what, reply) in [("the dialog's prepare step", &prepared), ("the settings' prepare step", &settings)] {
                let error = reply.as_ref().ok().and_then(|r| r["error"].as_str()).unwrap_or_default();
                assert!(error.contains("can only read"), "{what} is refused as read-only: {reply:?}");
            }
        }
        // The hook commands run on the session's thread start nothing either.
        {
            let _turn = turn();
            let mut s = Session::with_demo();
            let desktop = std::sync::Arc::new(crate::desktop::Recorder::default());
            s.desktop = desktop.clone();
            let decl = json!({"programs": [{"id": "conv", "name": "Converter", "linuxExe": "conv", "windowsExe": "conv.exe", "macBundleIds": ["org.example.conv"]}]});
            manager()
                .get_or_insert_with(Manager::in_memory)
                .install_bytes_by_user(
                    &program_module_with(r#""hooks":{"export":true,"metadata":true},"exportDestinations":[{"id":"d","name":"D"}]"#),
                    Some(serde_json::from_value(decl).unwrap()),
                    false,
                )
                .unwrap();
            let file = json!([{"path": "/tmp/x.jpg"}]);
            let _ = s.execute("plugin.postExport", &json!({"files": file}));
            let _ = s.execute("plugin.exportTo", &json!({"plugin": "test.prog", "destination": "d", "files": file}));
            let _ = s.execute("plugin.suggestMetadata", &json!({}));
            let _ = after_export(&mut s, &[json!({"path": "/tmp/x.jpg"})], Some(&json!({"plugin": "test.prog", "destination": "d"})));
            assert!(desktop.requests().is_empty(), "nothing started");
            let mut g = manager();
            let m = g.get_or_insert_with(Manager::in_memory);
            let refused = m
                .get("test.prog")
                .unwrap()
                .log
                .iter()
                .filter(|l| l.text.starts_with("program.start failed") && l.text.contains("start the program from a command"))
                .count();
            assert_eq!(refused, 5, "each hook's start is refused: {:?}", m.get("test.prog").unwrap().log);
            m.uninstall("test.prog").unwrap();
        }
    }

    /// A relayed write its caller gave up on is never made later; one the session's thread has
    /// taken is waited for.
    #[test]
    fn a_relayed_request_given_up_on_is_never_answered_late() {
        let mut s = Session::with_demo();
        let id = s.visible_cloned()[0].0;
        let (host, requests) = relay_host(&s);
        let late = json!({"ids": [id.to_string()], "title": "Too late"});
        let e = host.ask_within(Relayed::SetMetadata, &late, std::time::Duration::from_millis(20)).unwrap_err();
        assert!(e.contains("didn't answer"), "{e}");
        requests.recv().unwrap().answer(&mut s);
        let title = s.execute("photo.inspect", &json!({"id": id})).unwrap()["meta"]["title"].clone();
        assert_ne!(title, "Too late", "the abandoned write was not made");

        // taken in time: the answer comes back even when it arrives after the limit
        let worker =
            std::thread::spawn(move || host.ask_within(Relayed::Catalog("catalog.stats".into()), &json!({}), std::time::Duration::from_millis(500)));
        let taken = requests.recv_timeout(std::time::Duration::from_secs(20)).unwrap();
        use std::sync::atomic::Ordering;
        assert!(taken.state.compare_exchange(WAITING, TAKEN, Ordering::AcqRel, Ordering::Acquire).is_ok(), "taken before the limit");
        std::thread::sleep(std::time::Duration::from_millis(800));
        taken.reply.send(Ok(json!({"late": true}))).unwrap();
        assert_eq!(worker.join().unwrap().unwrap()["late"], true, "the answer after the limit is the one returned");
    }

    /// A plug-in `id` whose command `go` sends `catalog.stats` and returns the reply.
    fn catalog_module(id: &str) -> Vec<u8> {
        catalog_module_with(id, r#"{"id":"go","label":"Go"}"#)
    }

    /// A plug-in `id` asking for `catalog` and `pixels` whose every call (a command, a prepare
    /// step) reads `catalog.stats`, with `command` its one command.
    fn catalog_module_with(id: &str, command: &str) -> Vec<u8> {
        let manifest =
            format!(r#"{{"id":"{id}","name":"Asks","version":"1.0.0","permissions":{{"catalog":true,"pixels":true}},"commands":[{command}]}}"#);
        let request = r#"{"method":"catalog.stats","params":{}}"#;
        let esc = |s: &str| s.replace('"', "\\\"");
        let src = format!(
            r#"(module
  (import "host" "call" (func $call (param i32 i32) (result i32)))
  (import "host" "response" (func $response (param i32)))
  (memory (export "memory") 2)
  (data (i32.const 16) "{m}") (data (i32.const 8192) "{r}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param i32 i32) (result i64) (local $n i32)
    (local.set $n (call $call (i32.const 8192) (i32.const {rl})))
    (call $response (i32.const 16384))
    (i64.or (i64.shl (i64.extend_i32_u (local.get $n)) (i64.const 32)) (i64.const 16384))))"#,
            m = esc(&manifest),
            r = esc(request),
            ml = manifest.len(),
            rl = request.len()
        );
        wat::parse_str(&src).unwrap()
    }

    fn request_state(s: &mut Session, id: &str, group: &str) -> Value {
        let list = s.execute("plugin.list", &json!({})).unwrap();
        let p = list["plugins"].as_array().unwrap().iter().find(|p| p["id"] == id).cloned().unwrap();
        p["requests"].as_array().unwrap().iter().find(|r| r["group"] == group).cloned().unwrap()
    }

    #[test]
    fn commands_never_grant_and_a_run_or_prepare_step_the_user_started_leaves_an_ask() {
        let _turn = turn();
        // commands never grant, and a run the user started leaves an ask
        {
            let id = "test.asks";
            let mut s = Session::with_demo();
            let dir = lcc_testkit::TempDir::new("lcc-engine-asks");
            let file = dir.join("asks.wasm");
            std::fs::write(&file, catalog_module(id)).unwrap();
            // a command can't install with a grant, nor grant afterwards
            let e = s.execute("plugin.install", &json!({"path": file, "grant": {"catalog": true}})).unwrap_err().to_string();
            assert!(e.contains("only be allowed by the user"), "{e}");
            s.execute("plugin.install", &json!({"path": file})).unwrap();
            let e = s.execute("plugin.grant", &json!({"id": id, "grant": {"catalog": true}})).unwrap_err().to_string();
            assert!(e.contains("only be allowed by the user"), "{e}");
            assert_eq!(request_state(&mut s, id, "catalog")["state"], "never");
            // run by a request (an agent, a script): told where to allow it, nothing to ask
            let e = s.execute("plugin.run", &json!({"plugin": id, "command": "go"})).unwrap_err().to_string();
            assert!(e.contains("allow it in the Plug-in Manager"), "{e}");
            assert!(s.plugin_asks.is_empty(), "nobody is asked");
            // started by the user in the UI: the usual error, and an ask for the UI
            s.plugin_ask_user = true;
            let e = s.execute("plugin.run", &json!({"plugin": id, "command": "go"})).unwrap_err().to_string();
            s.plugin_ask_user = false;
            assert!(e.contains("permission `catalog` not granted"), "{e}");
            let ask = s.plugin_asks.pop().expect("an ask");
            assert!(s.plugin_asks.is_empty(), "one ask");
            assert_eq!(
                (ask.plugin.as_str(), ask.plugin_name.as_str(), ask.request.clone()),
                (id, "Asks", lcc_plugins::Request::group(lcc_plugins::Group::Catalog))
            );
            assert_eq!((ask.rerun["plugin"].as_str(), ask.rerun["command"].as_str()), (Some(id), Some("go")));
            // Allow, then the same run again
            allow_by_user(&mut s, &json!({"id": id, "group": "catalog"})).unwrap();
            let r = s.execute("plugin.run", &ask.rerun).unwrap();
            assert!(r.is_object(), "it ran: {r}");
            assert_eq!(request_state(&mut s, id, "catalog")["state"], "allowed");
            // a command revokes; the plug-in may ask again
            let g = s.execute("plugin.revoke", &json!({"id": id, "group": "catalog"})).unwrap();
            assert_eq!(g["granted"]["catalog"], false);
            assert_eq!(request_state(&mut s, id, "catalog")["state"], "never");
            assert!(s.execute("plugin.revoke", &json!({"id": id, "group": "nope"})).is_err(), "an unknown group");
            assert!(s.execute("plugin.revoke", &json!({"id": id, "group": "catalog", "value": "x"})).is_err(), "catalog takes no value");
            // Deny: remembered with a date, and a later run asks nothing
            deny_by_user(&mut s, &json!({"id": id, "group": "catalog"})).unwrap();
            let state = request_state(&mut s, id, "catalog");
            assert_eq!(state["state"], "denied");
            assert!(state["deniedOn"].as_str().is_some_and(|d| d.len() == 10), "{state}");
            s.plugin_ask_user = true;
            let e = s.execute("plugin.run", &json!({"plugin": id, "command": "go"})).unwrap_err().to_string();
            s.plugin_ask_user = false;
            assert!(e.contains("permission `catalog` not granted"), "{e}");
            assert!(s.plugin_asks.is_empty(), "a denied permission isn't asked again");
            s.execute("plugin.uninstall", &json!({"id": id})).unwrap();
            let _ = std::fs::remove_dir_all(&dir);
        }
        // A prepare step the user started asks too; Allow starts the command again (`prepare`), and
        // one with nobody to ask is told where to allow it.
        // a prepare step
        {
            let id = "test.asks.prepare";
            let mut s = Session::with_demo();
            let dir = lcc_testkit::TempDir::new("lcc-engine-asks-prepare");
            let file = dir.join("asks.wasm");
            std::fs::write(&file, catalog_module_with(id, r#"{"id":"go","label":"Go","prepare":true}"#)).unwrap();
            s.execute("plugin.install", &json!({"path": file})).unwrap();
            let prepare = json!({"plugin": id, "command": "go"});
            let r = s.execute("plugin.prepare", &prepare).unwrap();
            assert!(r["error"].as_str().is_some_and(|e| e.contains("allow it in the Plug-in Manager")), "{r}");
            assert!(s.plugin_asks.is_empty(), "nobody is asked");
            s.plugin_ask_user = true;
            let r = s.execute("plugin.prepare", &prepare).unwrap();
            s.plugin_ask_user = false;
            assert!(r["error"].as_str().is_some_and(|e| e.contains("permission `catalog` not granted")), "{r}");
            let ask = s.plugin_asks.pop().expect("an ask");
            assert!(s.plugin_asks.is_empty(), "one ask");
            assert_eq!(ask.request, lcc_plugins::Request::group(lcc_plugins::Group::Catalog));
            assert!(ask.prepare, "Allow starts the command again, as from its menu");
            assert_eq!((ask.rerun["plugin"].as_str(), ask.rerun["command"].as_str()), (Some(id), Some("go")));
            // denied: the next prepare step asks nothing
            deny_by_user(&mut s, &json!({"id": id, "group": "catalog"})).unwrap();
            s.plugin_ask_user = true;
            s.execute("plugin.prepare", &prepare).unwrap();
            s.plugin_ask_user = false;
            assert!(s.plugin_asks.is_empty(), "a denied permission isn't asked again");
            s.execute("plugin.uninstall", &json!({"id": id})).unwrap();
            let _ = std::fs::remove_dir_all(&dir);
        }
        // agents cannot grant programs
        {
            let mut s = Session::with_demo();
            let grant = json!({"programs": [{"id": "conv", "name": "Converter", "linuxExe": "conv", "windowsExe": "conv.exe", "macBundleIds": ["org.example.conv"]}]});
            let _ = manager().get_or_insert_with(Manager::in_memory).uninstall("test.prog");
            manager().get_or_insert_with(Manager::in_memory).install_bytes(&program_module(), None, false).unwrap();
            let e = s.execute("plugin.grant", &json!({"id": "test.prog", "grant": grant})).unwrap_err().to_string();
            assert!(e.contains("Plug-in Manager"), "{e}");
            // the Plug-in Manager's path grants it
            let g = grant_by_user(&mut s, &json!({"id": "test.prog", "grant": grant})).unwrap();
            assert_eq!(g["granted"]["programs"][0]["id"], "conv", "{g}");
            // an agent may repeat it (kept) or leave it out (revoked)
            let kept = s.execute("plugin.grant", &json!({"id": "test.prog", "grant": grant})).unwrap();
            assert_eq!(kept["granted"]["programs"][0]["id"], "conv", "{kept}");
            let revoked = s.execute("plugin.grant", &json!({"id": "test.prog", "grant": {}})).unwrap();
            assert!(revoked["granted"]["programs"].as_array().is_none_or(Vec::is_empty), "{revoked}");
            manager().get_or_insert_with(Manager::in_memory).uninstall("test.prog").unwrap();
        }
    }

    /// Hostile `beforeImport` replies (wrong types, odd paths, the file itself as temporary) are
    /// errors or decisions, never a panic; a replacement is taken only when the plug-in may read
    /// it, the file the import found is never a temporary one, and a moving import takes only one
    /// the plug-in may write.
    #[test]
    fn hostile_before_import_replies_never_panic() {
        let d = std::env::temp_dir().join(format!("lcc-before-reply-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub.png")).unwrap();
        let d = d.canonicalize().unwrap();
        for f in ["a.png", "b.png", "c.txt"] {
            std::fs::write(d.join(f), b"not really").unwrap();
        }
        let at = |f: &str| d.join(f).display().to_string();
        let (asked, other) = (at("a.png"), at("b.png"));
        let modes = [("add", false), ("copy", true), ("move", true)].map(|(name, copies)| crate::import::HookMode { name, copies });
        let replies = [
            json!(null),
            json!([]),
            json!("b.png"),
            json!({"replace": 5}),
            json!({"replace": null}),
            json!({"replace": ""}),
            json!({"replace": "relative.png"}),
            json!({"replace": "/"}),
            json!({"replace": "\u{0}"}),
            json!({"replace": "x".repeat(100_000)}),
            json!({"replace": d.join("..").join("b.png").display().to_string()}),
            json!({"replace": at("sub.png")}),
            json!({"replace": at("c.txt")}),
            json!({"replace": at("gone.png")}),
            json!({"replace": other, "temporary": "yes"}),
            json!({"replace": other, "temporary": 1}),
            json!({"replace": other, "temporary": null}),
            json!({"skip": "true"}),
            json!({"skip": true, "replace": other}),
            json!({"replace": asked, "temporary": true}),
            json!({"replace": other, "temporary": true}),
            json!({"replace": other}),
        ];
        let accesses = [(false, false), (true, false), (true, true)].map(|(readable, writable)| ReplyAccess { readable, writable });
        for mode in modes {
            for access in accesses {
                for v in &replies {
                    for (asked, original) in [(&asked, &asked), (&other, &asked)] {
                        let _ = before_import_reply(v, asked, original, &FoundFiles::default(), Some(&d.join("scratch")), mode, access);
                    }
                }
            }
        }
        let (copy, moves) = (modes[1], modes[2]);
        let (none, read, write) = (accesses[0], accesses[1], accesses[2]);
        let reply = |v: Value, asked: &str, original: &str, mode, access| {
            before_import_reply(&v, asked, original, &FoundFiles::default(), None, mode, access)
        };
        assert!(reply(json!({"replace": other}), &asked, &asked, copy, none).is_err(), "a file it may not read");
        assert!(matches!(reply(json!({"replace": other}), &asked, &asked, copy, read), Ok(BeforeImportDecision::Replace { .. })));
        assert!(reply(json!({"replace": asked, "temporary": true}), &other, &asked, copy, write).is_err(), "the original as temporary");
        assert!(reply(json!({"replace": other, "temporary": true}), &other, &asked, copy, write).is_err(), "the file asked about as temporary");
        assert!(reply(json!({"replace": other}), &other, &asked, copy, read).is_ok_and(|r| r == BeforeImportDecision::AsIs));
        assert!(reply(json!({"replace": other}), &asked, &asked, moves, read).is_err(), "moved away: only a file it may write");
        assert!(matches!(reply(json!({"replace": other}), &asked, &asked, moves, write), Ok(BeforeImportDecision::Replace { .. })));
        // another file the import found never stands in for this one
        let found = FoundFiles::new(&[asked.clone(), other.clone()]);
        let got = before_import_reply(&json!({"replace": other}), &asked, &asked, &found, None, copy, read);
        assert!(got.as_ref().is_err_and(|e| e.contains("another file this import found")), "{got:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The scratch folder an import lends as `tmpDir` is a plain path (on Windows never a
    /// verbatim `\\?\` one, where `/` is no separator): a replacement the plug-in wrote at
    /// `{tmpDir}/name`, as plug-ins join names, is found, counts as in the scratch folder (so it
    /// may be temporary without write access elsewhere) and is imported by its plain path. One
    /// named in the verbatim form, `/`-joined, is read as meant too.
    #[test]
    fn a_replacement_joined_with_a_slash_in_tmp_dir_is_taken() {
        let root = std::env::temp_dir().join(format!("lcc-before-slash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let scratch = lcc_plugins::RunDir::create(&root).unwrap();
        let tmp = scratch.path().display().to_string();
        assert!(!tmp.starts_with(r"\\?\"), "lent plain: {tmp}");
        let original = root.join("a.png");
        std::fs::write(&original, b"x").unwrap();
        let replacement = format!("{tmp}/a.png");
        std::fs::write(&replacement, b"y").unwrap();
        let copy = crate::import::HookMode { name: "copy", copies: true };
        let read = ReplyAccess { readable: true, writable: false };
        let orig = original.display().to_string();
        let got = before_import_reply(
            &json!({"replace": replacement, "temporary": true}),
            &orig,
            &orig,
            &FoundFiles::default(),
            Some(scratch.path()),
            copy,
            read,
        );
        let Ok(BeforeImportDecision::Replace { path, temporary: true }) = got else { panic!("{got:?}") };
        assert!(!path.starts_with(r"\\?\") && Path::new(&path).starts_with(scratch.path()), "{path}");
        if cfg!(windows) {
            let verbatim = format!("{}/a.png", std::fs::canonicalize(scratch.path()).unwrap().display());
            let got = before_import_reply(
                &json!({"replace": verbatim, "temporary": true}),
                &orig,
                &orig,
                &FoundFiles::default(),
                Some(scratch.path()),
                copy,
                read,
            );
            assert!(matches!(&got, Ok(BeforeImportDecision::Replace { path: p, .. }) if *p == path), "{got:?}");
        }
        drop(scratch);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A replacement in tmpDir whose path runs past the classic length limit (a long name the
    /// plug-in chose) still counts as in tmpDir: on Windows its canonical path keeps the verbatim
    /// form while the folder's is plain, so containment is judged on canonical forms. A copying
    /// import takes it as temporary; one that adds files where they are refuses it.
    #[test]
    fn a_long_replacement_path_in_tmp_dir_counts_as_in_tmp_dir() {
        let root = std::env::temp_dir().join(format!("lcc-before-long-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let scratch = lcc_plugins::RunDir::create(&root).unwrap();
        let original = root.join("a.png");
        std::fs::write(&original, b"x").unwrap();
        let replacement = format!("{}/{}.png", scratch.path().display(), "n".repeat(240));
        assert!(replacement.len() > 260, "{}", replacement.len());
        std::fs::write(&replacement, b"y").unwrap();
        let read = ReplyAccess { readable: true, writable: false };
        let orig = original.display().to_string();
        let found = FoundFiles::new(std::slice::from_ref(&orig));
        let ask =
            |mode| before_import_reply(&json!({"replace": replacement, "temporary": true}), &orig, &orig, &found, Some(scratch.path()), mode, read);
        let got = ask(crate::import::HookMode { name: "copy", copies: true });
        assert!(matches!(got, Ok(BeforeImportDecision::Replace { temporary: true, .. })), "{got:?}");
        let got = ask(crate::import::HookMode { name: "add", copies: false });
        assert!(got.as_ref().is_err_and(|e| e.contains("adds files where they are")), "{got:?}");
        drop(scratch);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `program.run` from a hook runs only a program whose entry says `hooks: true`, attended
    /// import or not (the attended flag lets `program.start` alone through).
    #[test]
    fn hooks_run_only_programs_marked_for_hooks() {
        let mut s = Session::with_demo();
        let runs = std::env::temp_dir().join(format!("lcc-hook-run-{}", std::process::id()));
        let request = |hooks: bool, program: &str| lcc_plugins::StartRequest {
            plugin: "t.run".into(),
            plugin_name: "Run".into(),
            program: serde_json::from_value(json!({"id": program, "name": "Conv", "linuxExe": "conv", "windowsExe": "conv.exe", "hooks": hooks}))
                .unwrap(),
            found: lcc_plugins::Found { bundle_id: None, path: "/nowhere/conv".into(), version: None },
            args: Vec::new(),
            dir: lcc_plugins::RunDir::create(&runs).unwrap(),
            reservation: lcc_plugins::Reservation::take("t.run", program).unwrap(),
        };
        for attended in [false, true] {
            let e = HookSession(SessionHost(&mut s), attended).run_program(request(false, "conv"), &mut || false).unwrap_err();
            assert_eq!(e, HOOK_NO_RUN, "attended: {attended}");
            let relay = RelayHost::new(super::super::plugin_programs::relay_sender(), &s);
            let mut relay = if attended { relay.allowing_program_start() } else { relay };
            assert_eq!(relay.run_program(request(false, "conv"), &mut || false).unwrap_err(), HOOK_NO_RUN, "attended: {attended}");
            // marked for hooks: it is started (and the wait for it stopped at once)
            let program = if attended { "conv3" } else { "conv2" };
            let r = HookSession(SessionHost(&mut s), attended).run_program(request(true, program), &mut || true);
            assert!(r.as_ref().is_err_and(|e| e != HOOK_NO_RUN), "attended: {attended}: {:?}", r.map(|r| r.code));
        }
        let _ = std::fs::remove_dir_all(&runs);
    }
    /// A desktop that finds no program, and starts none.
    struct NoPrograms;
    impl crate::desktop::Desktop for NoPrograms {
        fn reveal(&self, _: &std::path::Path) -> std::result::Result<(), String> {
            Ok(())
        }
        fn launch(&self, _: &[String]) -> std::result::Result<(), String> {
            Ok(())
        }
        fn run_and_wait(&self, _: &[String]) -> std::result::Result<bool, String> {
            Ok(true)
        }
        fn find_program(&self, _: &lcc_plugins::ProgramDecl) -> Vec<lcc_plugins::Found> {
            Vec::new()
        }
        fn start_program(
            &self,
            _: &lcc_plugins::Found,
            _: &[String],
            _: &std::path::Path,
        ) -> std::result::Result<Box<dyn lcc_plugins::Running>, String> {
            Err("nothing to start".into())
        }
    }

    /// `plugin.list` says, on a program's request, whether it is installed here.
    #[test]
    fn plugin_list_says_whether_a_declared_program_is_installed() {
        let _test_plugins = super::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = turn();
        let mut s = Session::with_demo();
        let decl = json!({"programs": [{"id": "conv", "name": "Converter", "linuxExe": "conv", "windowsExe": "conv.exe", "macBundleIds": ["org.example.conv"]}]});
        manager()
            .get_or_insert_with(Manager::in_memory)
            .install_bytes_by_user(&program_module(), Some(serde_json::from_value(decl).unwrap()), false)
            .unwrap();
        let installed = |s: &mut Session| {
            let listed = s.execute("plugin.list", &json!({})).unwrap();
            let p = listed["plugins"].as_array().unwrap().iter().find(|p| p["id"] == "test.prog").cloned().unwrap();
            p["requests"].as_array().unwrap().iter().find(|r| r["group"] == "programs").map(|r| r["installed"].clone()).unwrap()
        };
        s.desktop = std::sync::Arc::new(NoPrograms);
        let missing = installed(&mut s);
        s.desktop = std::sync::Arc::new(crate::desktop::Recorder::default());
        let present = installed(&mut s);
        manager().get_or_insert_with(Manager::in_memory).uninstall("test.prog").unwrap();
        assert_eq!(missing, json!(false), "a program this machine lacks is listed as not installed");
        assert_eq!(present, json!(true), "and one it has as installed");
    }

    /// What was saved for a plug-in is forgotten only when the manager can tell that the plug-in is gone.
    #[test]
    fn a_plug_in_counts_as_gone_only_when_the_installed_ones_are_known() {
        let ids = ["org.example.one".to_string()];
        let mut seen = None;
        assert!(gone_from(None, 1, &mut seen, &ids).is_empty(), "nothing is known before the manager is open");
        assert_eq!(seen, None, "so the next call looks again");
        let mut unread = Manager::in_memory();
        unread.failed.push(lcc_plugins::Failed::new("plugins".into(), "permission denied".into()));
        assert!(gone_from(Some(&unread), 1, &mut seen, &ids).is_empty(), "a folder that can't be read says nothing about what is in it");
        let open = Manager::in_memory();
        assert_eq!(gone_from(Some(&open), 2, &mut seen, &ids), ids, "one that isn't installed is gone");
        assert!(gone_from(Some(&open), 2, &mut seen, &ids).is_empty(), "and is looked for once per change");
        assert_eq!(gone_from(Some(&open), 3, &mut seen, &ids), ids, "a change makes it look again");
    }
}
