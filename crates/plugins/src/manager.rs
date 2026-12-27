//! [`Manager`]: installed plug-ins, grants, enabled state, logs, and disk layout
//! (`<id>.wasm`, `plugins.json`, `data/<id>.json`, `settings/<id>.json`, `previous/<id>.{wasm,json}` for rollback).
//! No folder = in-memory only (tests, web).

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::background::{Background, Candidate, Planned, WatchSpec};
use crate::context::{CallContext, HostApi, JobReporter, Unwatched};
use crate::manifest::{Field, dialog_args, parse_version, version_order};
use crate::permissions::{Group, Permissions, Request, refused_root};
use crate::runtime::{Limits, LogLine, ManifestSource, Plugin};
use crate::settings::{MAX_SETTINGS_BYTES, SettingsStore, command_scope, destination_scope};
use crate::signature::{Signature, Signer};
use crate::store::{NamespaceStore, write_atomic};
use crate::updates::{CHECK_INTERVAL_SECS, Fetch, Net, Offer};
use crate::{Error, Result};

const MAX_LOG: usize = 500;
const MAX_PLUGINS: usize = 256;
/// Most bytes `plugins.json` may have.
const MAX_STATE_BYTES: u64 = 16 * 1024 * 1024;
/// Most entries of the plug-ins folder that are looked at (the `.wasm` files among them are then limited to [`MAX_PLUGINS`]).
const MAX_FOLDER_ENTRIES: usize = 100_000;
/// The most files, photos or selected ids one plug-in call is given. A caller with more says so (or refuses): the
/// manager only cuts.
pub const MAX_BATCH: usize = 10_000;
const MAX_PREPARE_MESSAGE: usize = 4096;
const MAX_PREVIOUS_BYTES: u64 = MAX_SETTINGS_BYTES as u64 + 64 * 1024;

#[derive(Debug)]
pub struct Installed {
    pub plugin: Arc<Plugin>,
    pub enabled: bool,
    pub grant: Permissions,
    pub denied: Vec<Denial>,
    refused: Vec<(String, String)>,
    pub log: VecDeque<LogLine>,
    store: Option<NamespaceStore>,
    settings: Arc<Mutex<SettingsStore>>,
    /// Set on uninstall (unless `keep_data`): prevents in-flight calls from writing back.
    data_gone: Arc<AtomicBool>,
    /// Non-None while a call runs off-lock (`begin`..`end`), holding its namespace store.
    busy: Option<String>,
    /// Live effective permissions shared with off-lock jobs so revokes/disables apply on next `{continue}`.
    live: Arc<Mutex<Permissions>>,
    seen_secrets: Arc<Mutex<Vec<String>>>,
    path: Option<PathBuf>,
    pin: Pin,
    /// The user turned automatic updates on for it (off by default).
    auto_update: bool,
    /// The version the user went back from ([`Manager::rollback`]): never installed by the automatic
    /// pass again (a later one can be).
    declined: Option<String>,
    last_check: Option<LastCheck>,
    /// Its place in the install order ([`Manager::next_order`]; 0: installed before the order was
    /// kept): hooks that chain (`beforeImport`) ask plug-ins in this order, ties by id.
    order: u64,
    /// Its background work ([`crate::background`]): shared with a call running off the lock,
    /// which may start or stop some.
    background: Arc<Mutex<Background>>,
}

/// A plug-in's last update check ([`Manager::record_check`]), as `plugins.json` keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LastCheck {
    /// When, in seconds since 1970 (UTC).
    pub at: i64,
    /// The version it found the plug-in at: a result for another version is out of date.
    pub version: String,
    /// The newer version the feed offers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer: Option<Offer>,
    /// Why the check failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One update check to run ([`Manager::update_checks`]): plug-in `id` at `version`, whose feed is
/// `url`. Fetched off the manager's lock, then handed to [`Manager::record_check`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateCheck {
    pub id: String,
    pub version: String,
    pub url: String,
}

impl Installed {
    /// The author key pinned for it ([`Pin`]).
    pub fn pin(&self) -> &Pin {
        &self.pin
    }

    /// Its `plugins.json` entry.
    fn entry(&self) -> Entry {
        Entry {
            enabled: self.enabled,
            grant: self.grant.clone(),
            denied: self.denied.clone(),
            signer: self.pin.stored(),
            auto_update: self.auto_update,
            declined: self.declined.clone(),
            last_check: self.last_check.clone(),
            order: self.order,
            background: self.background(),
        }
    }

    /// Its background work as it stands ([`crate::background`]).
    pub fn background(&self) -> Background {
        self.background.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Whether watch `w` may run: the plug-in is enabled and declares the hook (else why not:
    /// `disabled`, `noHook`); whether it may read the folder is checked apart
    /// ([`crate::background::may_watch`]).
    fn watch_hook_state(&self) -> &'static str {
        if !self.enabled {
            "disabled"
        } else if !self.plugin.manifest().hooks.watch {
            "noHook"
        } else {
            "active"
        }
    }

    /// [`Installed::watch_hook_state`] for a timer.
    fn timer_state(&self) -> &'static str {
        if !self.enabled {
            "disabled"
        } else if !self.plugin.manifest().hooks.timer {
            "noHook"
        } else {
            "active"
        }
    }

    /// How `plugin.list` shows watch `w`: [`Installed::watch_hook_state`], then whether it may
    /// read the folder ([`crate::background::shown_state`]: no filesystem look under the lock).
    fn watch_shown(&self, w: &WatchSpec) -> &'static str {
        match self.watch_hook_state() {
            "active" => crate::background::shown_state(self.plugin.manifest().id.as_str(), &self.effective(), w),
            other => other,
        }
    }

    /// Its background work as `plugin.list` gives it: `[{kind: "watch", id, path, recursive,
    /// patterns, state} | {kind: "timer", id, everySeconds, state}]`, `state` `active` or why it
    /// doesn't run (`disabled`, `noHook`, `notGranted`).
    pub fn background_info(&self) -> Vec<Value> {
        let b = self.background();
        let watches = b.watches.iter().map(
            |w| json!({"kind": "watch", "id": w.id, "path": w.path, "recursive": w.recursive, "patterns": w.patterns, "state": self.watch_shown(w)}),
        );
        let timers = b.timers.iter().map(|t| json!({"kind": "timer", "id": t.id, "everySeconds": t.every_seconds, "state": self.timer_state()}));
        watches.chain(timers).collect()
    }

    /// Its update feed, or why it gets no update checks: only a plug-in whose manifest names a
    /// feed (`updateUrl`) and whose file is stamped and signed by its pinned author key, so an
    /// update's permissions can be read before it runs and only its author can ship one.
    pub fn update_feed(&self) -> std::result::Result<&str, String> {
        let url = self.plugin.manifest().update_url.as_deref().ok_or("its manifest names no update feed (updateUrl)")?;
        if !self.plugin.stamped() {
            return Err("its file isn't stamped with its manifest".into());
        }
        match (self.plugin.signature().signer(), self.pin.signer()) {
            (Some(file), Some(pinned)) if file == pinned => Ok(url),
            _ => Err("its file isn't signed by an author key pinned for it".into()),
        }
    }

    /// Whether automatic updates are on for it.
    pub fn auto_update(&self) -> bool {
        self.auto_update
    }

    /// The version the user went back from: the automatic pass never installs it again.
    pub fn declined(&self) -> Option<&str> {
        self.declined.as_deref()
    }

    /// The update its feed last offered, when it has a feed and the check was of the version
    /// installed now.
    pub fn feed_offer(&self) -> Option<&Offer> {
        self.update_feed().ok()?;
        self.last_check.as_ref().filter(|c| c.version == self.plugin.manifest().version)?.offer.as_ref()
    }

    /// Its feed's last check as `plugin.list` gives it: whether it has a feed (or why not), and the
    /// last result: the version offered, with the declared permission groups it adds and the host
    /// features `features` lacks.
    pub fn updates_info(&self, features: &[String]) -> Value {
        let feed = self.update_feed();
        let mut v = json!({"auto": self.auto_update, "available": feed.is_ok(), "reason": feed.err()});
        let current = self.last_check.as_ref().filter(|c| c.version == self.plugin.manifest().version);
        if let Some(c) = current {
            v["checkedAt"] = json!(c.at);
            v["error"] = json!(c.error);
            v["offer"] = match &c.offer {
                Some(o) => {
                    let mut ov = serde_json::to_value(o).unwrap_or(Value::Null);
                    ov["adds"] = json!(o.adds(&self.plugin.manifest().permissions));
                    ov["missing"] = json!(o.missing(features));
                    ov
                }
                None => Value::Null,
            };
        }
        v
    }

    /// Its module file in the plug-ins folder (`None` without a folder).
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// What the user chose in its `folder` and `host` settings ([`SettingsStore::chosen`]).
    pub fn chosen(&self) -> Permissions {
        self.settings().chosen(&self.plugin.manifest().settings)
    }

    /// Its manifest's request, with the folders and hosts the user chose in its settings.
    pub fn requested(&self) -> Permissions {
        self.plugin.manifest().permissions.with_chosen(&self.chosen())
    }

    /// The capabilities calls actually get: the grant within the manifest's request, plus what
    /// the user chose in its settings, less the folders no one may grant.
    pub fn effective(&self) -> Permissions {
        let chosen = self.chosen();
        let requested = self.plugin.manifest().permissions.with_chosen(&chosen);
        self.grant.with_chosen(&chosen).intersect(&requested).without_refused(|p| self.refused.iter().any(|(r, _)| r == p))
    }

    /// Drops the trusted certificates and host keys of hosts that are no longer granted or chosen
    /// ([`Permissions::without_unreachable`]), so a host chosen again is decided again. Whether
    /// anything went, and so the grant needs saving.
    fn forget_unreachable_trust(&mut self) -> bool {
        let kept = self.grant.without_unreachable(&self.chosen());
        let forgot = kept != self.grant;
        self.grant = kept;
        forgot
    }

    /// Where `r` stands: allowed, denied (on a date), refused (a folder that can't be granted)
    /// or never asked.
    pub fn state(&self, r: &Request) -> RequestState {
        if let Some((_, why)) = self.refused.iter().find(|(p, _)| r.group == crate::Group::Fs && r.value.as_deref() == Some(p)) {
            RequestState::Refused(why.clone())
        } else if self.effective().holds(r) && self.write_allowed(r) {
            RequestState::Allowed
        } else if let Some(d) = self.denied.iter().find(|d| d.request == *r) {
            RequestState::Denied(d.on.clone())
        } else {
            RequestState::Never
        }
    }

    /// Whether a folder `r` that is held is held as asked: a root the manifest wants writable (an
    /// update can turn a read-only one into that) only counts with its `write` granted. True for
    /// every other request.
    fn write_allowed(&self, r: &Request) -> bool {
        let (crate::Group::Fs, Some(path)) = (r.group, r.value.as_deref()) else { return true };
        let asked = self.requested().fs.iter().any(|f| f.path == path && f.write);
        !asked || self.effective().fs.iter().any(|f| f.path == path && f.write)
    }

    /// Each request of the manifest with its state, as `plugin.list` gives them.
    pub fn requests(&self) -> Vec<Value> {
        let requested = &self.plugin.manifest().permissions;
        requested
            .requests()
            .into_iter()
            .map(|r| {
                let mut v = json!({"group": r.group, "value": r.value});
                if r.group == crate::Group::Fs {
                    v["write"] = json!(requested.fs.iter().any(|f| Some(&f.path) == r.value.as_ref() && f.write));
                    v["exists"] = json!(r.value.as_deref().is_none_or(crate::permissions::root_exists));
                    // a folder granted for reading stays readable while the write an update added isn't
                    // allowed: the request isn't `allowed`, yet the read is there to see and take back
                    if !self.write_allowed(&r) && self.effective().holds(&r) {
                        v["readHeld"] = json!(true);
                    }
                }
                match self.state(&r) {
                    RequestState::Allowed => v["state"] = json!("allowed"),
                    RequestState::Never => v["state"] = json!("never"),
                    RequestState::Denied(on) => {
                        v["state"] = json!("denied");
                        v["deniedOn"] = json!(on);
                    }
                    RequestState::Refused(why) => {
                        v["state"] = json!("refused");
                        v["reason"] = json!(why);
                    }
                }
                v
            })
            .chain(self.chosen_requests())
            .chain(self.trusted_certificates())
            .chain(self.trusted_host_keys())
            .chain(self.lent_saved_servers())
            .collect()
    }

    /// The saved upload servers the user lent it ([`crate::Group::SavedServer`]), as `plugin.list`
    /// → `requests` lists them: `{group: "savedServer", value: "<name>", state: "allowed"}`.
    fn lent_saved_servers(&self) -> Vec<Value> {
        self.effective().saved_servers.iter().map(|n| json!({"group": crate::Group::SavedServer, "value": n, "state": "allowed"})).collect()
    }

    /// The SSH host keys the user trusted for it ([`crate::Group::HostKey`]), as `plugin.list` →
    /// `requests` lists them: `{group: "hostKey", value: "<host>:<port> SHA256:...", host, port,
    /// fingerprint, state: "allowed"}`.
    fn trusted_host_keys(&self) -> Vec<Value> {
        self.effective()
            .host_keys
            .iter()
            .filter_map(|k| crate::permissions::host_key_value(k).map(|(host, port, fp)| (k, host, port, fp)))
            .map(|(k, host, port, fp)| {
                json!({"group": crate::Group::HostKey, "value": k, "host": host, "port": port, "fingerprint": fp, "state": "allowed"})
            })
            .collect()
    }

    /// The server certificates the user trusted for it ([`crate::Group::Certificate`]), as
    /// `plugin.list` → `requests` lists them: `{group: "certificate", value: "<host> <fingerprint>",
    /// host, fingerprint, state: "allowed"}`.
    fn trusted_certificates(&self) -> Vec<Value> {
        self.effective()
            .certificates
            .iter()
            .filter_map(|c| crate::permissions::cert_value(c).map(|(host, fp)| (c, host, fp)))
            .map(|(c, host, fp)| json!({"group": crate::Group::Certificate, "value": c, "host": host, "fingerprint": fp, "state": "allowed"}))
            .collect()
    }

    /// The folders and hosts chosen in its settings, as `plugin.list` → `requests` lists them:
    /// `{group, value, write?, setting: the setting's key, state: allowed | refused, reason?}`.
    fn chosen_requests(&self) -> Vec<Value> {
        let s = self.settings();
        let mut out = Vec::new();
        for f in &self.plugin.manifest().settings {
            let Some(v) = s.stored(&f.key).and_then(|v| f.coerce(&v).ok()) else { continue };
            let mut row = match f.kind {
                crate::FieldKind::Folder { .. } => {
                    json!({"group": crate::Group::Fs, "value": v["path"], "write": v["write"].as_bool() == Some(true)})
                }
                crate::FieldKind::Host => json!({"group": crate::Group::Network, "value": v["host"]}),
                _ => continue,
            };
            row["setting"] = json!(f.key);
            if let (crate::FieldKind::Folder { .. }, Some(path)) = (&f.kind, row["value"].as_str()) {
                row["exists"] = json!(crate::permissions::root_exists(path));
            }
            match self.refused.iter().find(|(p, _)| f.kind != crate::FieldKind::Host && Some(p.as_str()) == row["value"].as_str()) {
                Some((_, why)) => {
                    row["state"] = json!("refused");
                    row["reason"] = json!(why);
                }
                None => row["state"] = json!("allowed"),
            }
            out.push(row);
        }
        out
    }

    /// Hands [`Installed::effective`] (nothing while disabled) to calls running now: their next
    /// call gets it.
    fn share_effective(&self) {
        let perms = if self.enabled { self.effective() } else { Permissions::default() };
        *self.live.lock().unwrap_or_else(PoisonError::into_inner) = perms;
    }

    /// A note of the host's.
    fn push_log(&mut self, line: String) {
        self.push_line(LogLine::host(line));
    }

    fn push_line(&mut self, line: LogLine) {
        if self.log.len() >= MAX_LOG {
            self.log.pop_front();
        }
        self.log.push_back(line);
    }

    /// The plug-in as JSON for lists (`plugin.list`).
    pub fn info(&self) -> Value {
        let m = self.plugin.manifest();
        json!({
            "id": m.id, "name": m.name, "version": m.version, "description": m.description, "author": m.author,
            "requires": m.requires,
            "enabled": self.enabled, "size": self.plugin.size(),
            "requested": m.permissions, "granted": self.effective(), "requests": self.requests(),
            "commands": m.commands, "hooks": m.hooks, "publish": m.publish,
            "exportDestinations": m.export_destinations, "metadataFields": m.metadata_fields,
            "settings": m.settings,
            // its own pictures (`plugin.picture` gives them)
            "icon": m.icon.is_some(), "header": m.header.is_some(),
            // where it comes from: homepage, repository, changelog, license, issues
            "about": m.about.info(),
            // the author key pinned for it, as a fingerprint; null: unsigned
            "signer": self.pin.signer().map(|s| s.fingerprint()),
            // a page showing the settings is out of date when either changes (an update, or a
            // value set by the plug-in or another window)
            "moduleHash": self.plugin.module_hash(), "settingsRevision": self.settings().revision(),
            // folders it watches and timers it runs (`watch.start`, `timer.start`), with Stop
            "background": self.background_info(),
        })
    }

    fn settings(&self) -> std::sync::MutexGuard<'_, SettingsStore> {
        self.settings.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A plug-in's settings as its page shows them ([`Manager::settings`]).
#[derive(Debug, Clone)]
pub struct SettingsView {
    /// The manifest's settings fields, as the `settings.prepare` hook prepared them.
    pub fields: Vec<Field>,
    /// Per field, the stored value when the field (as prepared) takes it, else its default.
    pub values: serde_json::Map<String, Value>,
    /// Why the prepare step failed (the fields are then as declared).
    pub error: Option<String>,
}

/// How [`Manager::begin_command`] went: the prepare step's message (nothing runs), or the call.
pub enum Begun {
    Message(String),
    Call(Box<PendingCall>),
}

/// What a command's `prepare` step decided ([`Manager::prepare_command`]).
#[derive(Clone, Debug, PartialEq)]
pub enum Prepared {
    /// Show the dialog with these fields (the manifest's, with the options and defaults the
    /// plug-in gave). `error`: the prepare step failed, and these are the manifest's own fields.
    Dialog { fields: Vec<Field>, error: Option<String> },
    /// Run the command at once with these arguments, without the dialog.
    Run(Value),
    /// Show this message and run nothing.
    Message(String),
}

#[derive(Default, Serialize, Deserialize)]
struct State {
    #[serde(default)]
    plugins: BTreeMap<String, Entry>,
}

/// The grants kept in `dir/plugins.json` of at most `max` bytes, and whether the file could be used: no file is a first run
/// (usable); one that doesn't parse, is larger than `max`, or is not a plain file is not read, is said so in the log and
/// is never written over.
fn load_state(dir: &Path, max: u64) -> (State, bool) {
    match lcc_readcap::read(&dir.join("plugins.json"), max) {
        Ok(b) => match serde_json::from_slice(&b) {
            Ok(state) => (state, true),
            Err(e) => {
                log::warn!("plugins.json is unreadable ({e}); plug-ins load disabled");
                (State::default(), false)
            }
        },
        Err(lcc_readcap::ReadError::Io(io)) if io.kind() == std::io::ErrorKind::NotFound => (State::default(), true),
        Err(e) => {
            log::warn!("plugins.json is unreadable ({e}); plug-ins load disabled");
            (State::default(), false)
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Entry {
    enabled: bool,
    grant: Permissions,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    denied: Vec<Denial>,
    /// The pinned author key in standard base64 ([`Pin`]); none: unsigned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    signer: Option<String>,
    /// The user turned automatic updates on for it (off by default). The `checkUpdates` flag older
    /// versions saved is read as an unknown field and dropped.
    #[serde(default, rename = "autoUpdate", skip_serializing_if = "std::ops::Not::not")]
    auto_update: bool,
    /// The version the user went back from: the automatic pass leaves it alone ([`Installed::declined`]).
    #[serde(default, rename = "declinedVersion", skip_serializing_if = "Option::is_none")]
    declined: Option<String>,
    #[serde(default, rename = "lastCheck", skip_serializing_if = "Option::is_none")]
    last_check: Option<LastCheck>,
    /// Its place in the install order ([`Installed::order`]).
    #[serde(default, skip_serializing_if = "is_zero")]
    order: u64,
    /// Its background work ([`crate::background`]), resumed at start.
    #[serde(default, skip_serializing_if = "Background::is_empty", deserialize_with = "crate::background::lenient")]
    background: Background,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl Entry {
    fn pin(&self) -> Pin {
        match &self.signer {
            None => Pin::None,
            Some(text) => Signer::from_base64(text).map_or_else(|_| Pin::Unreadable(text.clone()), Pin::Key),
        }
    }
}

/// The author key pinned for an installed plug-in: set at its first signed install, kept while
/// later files are signed by the same key, and changed only when the user says yes to another
/// signer ([`SignerAnswer`]). A file that no longer matches it doesn't load.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pin {
    /// Installed unsigned: its first signed version pins its key.
    None,
    Key(Signer),
    /// `plugins.json` holds something that isn't a key (kept as it was): treated as another signer.
    Unreadable(String),
}

impl Pin {
    /// The pinned key, when there is one that can be read.
    pub fn signer(&self) -> Option<Signer> {
        match self {
            Pin::Key(s) => Some(*s),
            _ => None,
        }
    }

    /// As `plugins.json` keeps it.
    fn stored(&self) -> Option<String> {
        match self {
            Pin::None => None,
            Pin::Key(s) => Some(s.to_base64()),
            Pin::Unreadable(text) => Some(text.clone()),
        }
    }

    /// The pin a file signed as `signature` (none or valid) sets when nothing was pinned.
    fn of(signature: &Signature) -> Pin {
        signature.signer().map_or(Pin::None, Pin::Key)
    }

    /// A pin as a JSON file keeps it ([`Pin::stored`]): `null` for none, a key in base64, and
    /// anything else as [`Pin::Unreadable`].
    fn read(value: &Value) -> Pin {
        match value {
            Value::Null => Pin::None,
            Value::String(text) => Signer::from_base64(text).map_or_else(|_| Pin::Unreadable(text.clone()), Pin::Key),
            other => Pin::Unreadable(other.to_string()),
        }
    }

    /// Whether a file signed as `file` is signed exactly as this pin says: by its key, or (for
    /// [`Pin::None`]) not at all.
    fn matches(&self, file: &Signature) -> bool {
        match (self, file) {
            (Pin::Key(k), Signature::Valid(s)) => k == s,
            (Pin::None, Signature::None) => true,
            _ => false,
        }
    }
}

/// The user's answer to "this file isn't signed by the key pinned for the plug-in: install it
/// anyway?" ([`Manager::install_loaded_as`]), as `plugin.install` takes it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SignerAnswer {
    /// Not asked: a file that isn't signed by the pinned key is refused, saying why.
    #[default]
    None,
    /// Yes to the file's signer (`acceptSigner`): its full public key in base64, as
    /// `plugin.inspectFile` gives it in `signerKey`, or its fingerprint (spaces and case ignored).
    /// It becomes the pinned key. Only for a file signed by exactly that key.
    Signer(String),
    /// Yes to an unsigned file (`acceptUnsigned`): the pin goes.
    Unsigned,
}

/// What `current` (`None`: not installed) becomes when a file signed as `file` installs over it,
/// or why that needs the user's yes. `trusted`: a file the user had installed (a rollback).
/// `by_user`: the install is the user's own (their file pick or click): a signed file over an
/// unsigned plug-in is then pinned without asking, since they chose it; from a command it needs
/// the user's yes to that signer ([`SignerAnswer::Signer`]), as a changed signer does.
fn decide_pin(name: &str, current: Option<&Pin>, file: &Signature, answer: &SignerAnswer, trusted: bool, by_user: bool) -> Result<Pin> {
    let signer = file.signer();
    let current = match current {
        None => return Ok(Pin::of(file)),
        Some(Pin::None) if signer.is_none() || by_user || trusted => return Ok(Pin::of(file)),
        Some(Pin::Key(k)) if signer == Some(*k) => return Ok(Pin::Key(*k)),
        Some(c) => c,
    };
    if trusted {
        return Ok(Pin::of(file));
    }
    if let Some(pin) = answered(file, answer) {
        return Ok(pin);
    }
    let was = match current {
        Pin::Key(k) => format!("was installed signed by {}", k.fingerprint()),
        Pin::None => "was installed unsigned".to_string(),
        _ => "has a pinned signer in plugins.json that can't be read".to_string(),
    };
    Err(signer_error(name, &was, file))
}

/// The pin the user's `answer` says yes to for a file signed as `file`, when it says yes to exactly
/// that file's signer (or to its being unsigned).
fn answered(file: &Signature, answer: &SignerAnswer) -> Option<Pin> {
    let squash = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase();
    match (file, answer) {
        (Signature::Valid(s), SignerAnswer::Signer(given))
            if Signer::from_base64(given.trim()).ok() == Some(*s) || squash(given) == squash(&s.fingerprint()) =>
        {
            Some(Pin::Key(*s))
        }
        (Signature::None, SignerAnswer::Unsigned) => Some(Pin::None),
        _ => None,
    }
}

/// Clears every `folder` and `host` setting of `fields` in `settings`: the folders and hosts the
/// user chose for code that is gone. The lines say what was cleared, or why it couldn't be.
fn clear_chosen(settings: &Mutex<SettingsStore>, fields: &[Field]) -> Vec<String> {
    let mut s = settings.lock().unwrap_or_else(PoisonError::into_inner);
    let mut lines = Vec::new();
    for group in [Group::Fs, Group::Network] {
        for key in s.chosen_keys(fields, group, None) {
            match s.set(&key, None) {
                Ok(()) => lines.push(format!("setting {key}: choice cleared, this version's code is different; choose it again in its settings")),
                Err(e) => lines.push(format!("setting {key}: its choice couldn't be cleared ({e})")),
            }
        }
    }
    if !lines.is_empty()
        && let Err(e) = s.save()
    {
        lines.push(format!("settings: {e}"));
    }
    lines
}

/// Why a file signed as `file` needs the user's yes: plug-in `name` `was` (how it was signed).
fn signer_error(name: &str, was: &str, file: &Signature) -> Error {
    let (is, ask) = match file.signer() {
        // the full key, so a yes from a script covers exactly this signer (the fingerprint works too)
        Some(s) => (format!("this file is signed by {}", s.fingerprint()), format!("acceptSigner: \"{}\"", s.to_base64())),
        None => ("this file isn't signed".to_string(), "acceptUnsigned: true".to_string()),
    };
    Error::Signer(format!("\"{name}\" {was}, but {is}: install it only if you trust where it came from ({ask} says yes, and pins the new signer)"))
}

/// A request the user said no to, and when (`YYYY-MM-DD`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Denial {
    #[serde(flatten)]
    pub request: Request,
    pub on: String,
}

/// Where one request of a plug-in stands ([`Installed::state`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestState {
    Allowed,
    /// The user said no, on this date: later calls fail without asking.
    Denied(String),
    /// A folder no one can grant, and why ([`refused_root`]).
    Refused(String),
    Never,
}

/// What a call is lent beyond its plug-in's own roots, for that call only.
#[derive(Default)]
struct Lent {
    /// Files it may read and rewrite (an export hook's written files).
    files: Vec<PathBuf>,
    /// Files it may read (the file a `beforeImport` hook is asked about).
    read: Vec<PathBuf>,
    /// Folders it may read below (a program run's folder in `program.end`).
    dirs: Vec<PathBuf>,
    /// Folders it may read and write below (a `beforeImport` hook's `tmpDir`).
    write_dirs: Vec<PathBuf>,
}

/// One file a `beforeImport` hook is asked about ([`Manager::before_import_call_for`]).
pub struct BeforeImportAsk<'a> {
    /// The file the import would read now: the one it found, or an earlier plug-in's replacement.
    pub path: &'a str,
    /// The file the import found.
    pub original: &'a str,
    /// `path`'s size in bytes.
    pub size: u64,
    /// The Library source the import was started from.
    pub source: &'a Value,
    /// The plug-in's scratch folder for this import, lent read/write (`None`: none).
    pub tmp_dir: Option<&'a Path>,
    /// How the import takes files: `add` (where they are), `copy` or `move`.
    pub mode: &'a str,
    /// Whether someone started this import and is there for it (`false`: Auto Import, a watched
    /// folder, tethering, a plug-in's `library.import`), so a plug-in can honour a setting such as
    /// "convert unattended imports too".
    pub attended: bool,
    /// What the plug-in asked before this one answered (`{plugin, replace?, temporary?}`).
    pub previous: Option<Value>,
}

/// A plug-in call prepared by [`Manager::begin`]: it owns what the call needs, so it can run
/// without the manager (on another thread), and goes back with [`Manager::end`].
pub struct PendingCall {
    id: String,
    plugin: Arc<Plugin>,
    /// The plug-in's capabilities, read afresh for each call a job makes ([`Installed::live`]).
    perms: Arc<Mutex<Permissions>>,
    store: NamespaceStore,
    settings: Arc<Mutex<SettingsStore>>,
    /// [`Installed::data_gone`] of the install this call began on.
    data_gone: Arc<AtomicBool>,
    /// [`Installed::seen_secrets`]: what its log hides.
    seen_secrets: Arc<Mutex<Vec<String>>>,
    request: Value,
    lent: Vec<PathBuf>,
    /// Files lent for reading only (the file a `beforeImport` hook is asked about).
    lent_read: Vec<PathBuf>,
    /// Folders lent for reading (a program run's folder in `program.end`).
    lent_dirs: Vec<PathBuf>,
    /// Folders lent for reading and writing below them (a `beforeImport` hook's `tmpDir`).
    lent_dirs_rw: Vec<PathBuf>,
    /// Where `program.start` makes run folders (`None`: [`crate::programs::runs_root`]).
    runs_root: Option<PathBuf>,
    /// A prepare step: its host calls may read, never write.
    read_only: bool,
    /// A job ([`crate::CommandDecl::job`]), by its command's label: its `job.*` calls reach a
    /// [`JobReporter`], and a reply `{continue: state}` calls it again.
    job: Option<String>,
    /// One slice of a job queued with `job.spawn` ([`Manager::begin_spawned`]): [`PendingCall::run_with`]
    /// makes one call and hands back its reply, `continue` and all; the host begins the next.
    slice: bool,
    /// What the plug-in may be asked about: its manifest's request without the folders no one
    /// may grant.
    askable: Permissions,
    /// The requests the user said no to: refused without asking.
    denied: Vec<Request>,
    /// The user can be asked ([`PendingCall::ask_user`]): a refused call that was never asked
    /// about is noted in `needs` instead of telling the plug-in to go to the Plug-in Manager.
    asking: bool,
    /// What calls were refused for that the user was never asked about ([`PendingCall::take_needs`]).
    needs: Vec<Request>,
    /// The plug-in's background work ([`Installed::background`]).
    background: Arc<Mutex<Background>>,
    /// A call changed `background`: [`Manager::end`] saves `plugins.json`.
    background_changed: bool,
}

impl PendingCall {
    /// The plug-in this call is for.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Whether this call is a job ([`PendingCall::run_with`] reports its progress).
    pub fn is_job(&self) -> bool {
        self.job.is_some()
    }

    /// Lets the call note what it needs that the user was never asked about, for the host to ask
    /// once it ends ([`PendingCall::take_needs`]): for a command the user started, with the user at
    /// the app. Not for a job, which runs with nobody to ask.
    pub fn ask_user(&mut self) {
        self.asking = self.job.is_none();
    }

    /// The requests calls were refused for that the user was never asked about (only with
    /// [`PendingCall::ask_user`]), each once, in the order they came.
    pub fn take_needs(&mut self) -> Vec<Request> {
        std::mem::take(&mut self.needs)
    }

    /// A job's command label (as the manifest gives it).
    pub fn job_label(&self) -> Option<&str> {
        self.job.as_deref()
    }

    /// Whether the call may write `path`: below one of its writable roots (granted and asked for,
    /// chosen folders included) or a folder lent to it read/write. A file lent to it isn't enough.
    pub fn may_write(&self, path: &str) -> bool {
        let manifest = self.plugin.manifest();
        let chosen = self.settings.lock().unwrap_or_else(PoisonError::into_inner).chosen(&manifest.settings);
        let perms = self.perms.lock().unwrap_or_else(PoisonError::into_inner).intersect(&manifest.permissions.with_chosen(&chosen));
        perms.check_path_lent(path, true, &[], &[], &self.lent_dirs_rw).is_ok()
    }

    /// Whether the call may read `path`: below one of its roots (chosen folders included), a file
    /// lent to it (for reading or writing) or below a folder lent to it.
    pub fn may_read(&self, path: &str) -> bool {
        let manifest = self.plugin.manifest();
        let chosen = self.settings.lock().unwrap_or_else(PoisonError::into_inner).chosen(&manifest.settings);
        let perms = self.perms.lock().unwrap_or_else(PoisonError::into_inner).intersect(&manifest.permissions.with_chosen(&chosen));
        let files: Vec<PathBuf> = self.lent.iter().chain(&self.lent_read).cloned().collect();
        perms.check_path_lent(path, false, &files, &self.lent_dirs, &self.lent_dirs_rw).is_ok()
    }

    /// The plug-in's display name (its manifest's `name`).
    pub fn plugin_name(&self) -> &str {
        &self.plugin.manifest().name
    }

    /// The command this call runs (`None`: a hook).
    pub fn command(&self) -> Option<&str> {
        self.request.get("command").and_then(Value::as_str)
    }

    /// Runs the call (the plug-in's code: possibly long, e.g. an upload). A job runs to its end
    /// with nobody watching ([`Unwatched`]).
    pub fn run(&mut self, host: &mut dyn HostApi) -> crate::Outcome {
        self.run_with(host, &Unwatched)
    }

    /// [`PendingCall::run`], a job reporting to `job`. Each reply `{continue: state}` calls the job
    /// again, in a fresh instance under a fresh budget, with the request plus `state`, until a
    /// reply without `continue`, an error, or a cancel (`job`): then no further call is made. A
    /// state that makes the next request larger than the message cap fails the job. Between calls
    /// the plug-in's namespace data is saved. A call that isn't a job ignores `job`.
    pub fn run_with(&mut self, host: &mut dyn HostApi, job: &dyn JobReporter) -> crate::Outcome {
        if self.job.is_none() {
            return self.call_once(host, None, None);
        }
        if self.slice {
            let mut outcome = self.call_once(host, Some(job), None);
            if outcome.value.is_err() && job.cancelled() {
                outcome.value = Err(Error::Cancelled);
            }
            return outcome;
        }
        let mut logs: Vec<LogLine> = Vec::new();
        loop {
            let outcome = self.call_once(host, Some(job), None);
            logs.extend(outcome.logs);
            if logs.len() > MAX_LOG {
                logs.drain(..logs.len() - MAX_LOG);
            }
            let value = match outcome.value {
                // a call that failed after a cancel was stopped by it
                Err(_) if job.cancelled() => Err(Error::Cancelled),
                Ok(v) => match v.get("continue") {
                    None => Ok(v),
                    Some(_) if job.cancelled() => Err(Error::Cancelled),
                    Some(state) => {
                        // the next request carries the state: it must fit in a message
                        let mut next = self.request.clone();
                        next["state"] = state.clone();
                        let (max, size) = (self.plugin.limits().max_message_bytes, serde_json::to_vec(&next).map_or(usize::MAX, |b| b.len()));
                        if size > max {
                            Err(Error::Limit(format!(
                                "message size: with its continue state the next call would be {size} bytes, more than the {max} a message may have"
                            )))
                        } else if let Err(e) = self.store.save() {
                            // what the calls so far wrote is kept now, so a quit or a crash
                            // during the next call loses only that call's writes
                            Err(e)
                        } else {
                            self.request = next;
                            continue;
                        }
                    }
                },
                Err(e) => Err(e),
            };
            return crate::Outcome { value, logs };
        }
    }

    /// [`PendingCall::run`] for a non-job call (a background hook), stopped by `stop`: once it reports cancelled, the
    /// plug-in's host calls fail ("shutting down" when [`JobReporter::shutting_down`]) and a wait in one
    /// (`program.run`, `fs.copy`, a transfer) ends. The plug-in's own code isn't interrupted. A job runs as
    /// [`PendingCall::run_with`].
    pub fn run_stoppable(&mut self, host: &mut dyn HostApi, stop: &dyn JobReporter) -> crate::Outcome {
        if self.job.is_some() {
            return self.run_with(host, stop);
        }
        self.call_once(host, None, Some(stop))
    }

    fn call_once(&mut self, host: &mut dyn HostApi, job: Option<&dyn JobReporter>, stop: Option<&dyn JobReporter>) -> crate::Outcome {
        let plugin = self.plugin.clone();
        let manifest = plugin.manifest();
        // never more than this module's own manifest asks for: after an update the cell holds the
        // new version's grant, while a job still runs the old code
        // the folders and hosts chosen in its settings as they are now (a choice cleared while a
        // job runs is gone for its next call)
        let chosen = self.settings.lock().unwrap_or_else(PoisonError::into_inner).chosen(&manifest.settings);
        let perms = self.perms.lock().unwrap_or_else(PoisonError::into_inner).intersect(&manifest.permissions.with_chosen(&chosen));
        let mut ctx = CallContext {
            plugin: &self.id,
            plugin_name: &manifest.name,
            requested: &manifest.permissions,
            perms: &perms,
            lent: &self.lent,
            lent_read: &self.lent_read,
            lent_dirs: &self.lent_dirs,
            lent_dirs_rw: &self.lent_dirs_rw,
            runs_root: self.runs_root.as_deref(),
            host,
            store: &mut self.store,
            notes: Vec::new(),
            settings: &self.settings,
            fields: &manifest.settings,
            read_only: self.read_only,
            job,
            stop,
            askable: &self.askable,
            denied: &self.denied,
            asking: self.asking,
            needs: &mut self.needs,
            writes: Vec::new(),
            next_write: 1,
            paused: std::time::Duration::ZERO,
            deadline: None,
            seen_secrets: &self.seen_secrets,
            job_handler: manifest.hooks.job,
            max_message: plugin.limits().max_message_bytes,
            run_dirs: Vec::new(),
            sftp: Vec::new(),
            background: &self.background,
            background_changed: false,
            user_command: self.request.get("hook").and_then(Value::as_str) == Some("command"),
            hooks: &manifest.hooks,
        };
        let mut outcome = plugin.invoke(&self.request, &mut ctx);
        // what the host did on the plug-in's behalf that the user should see in its log
        let notes = std::mem::take(&mut ctx.notes);
        self.background_changed |= ctx.background_changed;
        drop(ctx);
        outcome.logs.extend(notes.into_iter().map(LogLine::host));
        // no secret it handled reaches its log, or the error shown for the call
        let seen = self.seen_secrets.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if !seen.is_empty() {
            for line in &mut outcome.logs {
                line.text = crate::redact(&line.text, &seen);
            }
            if let Err(Error::Failed(e)) = &mut outcome.value {
                *e = crate::redact(e, &seen);
            }
        }
        outcome
    }
}

/// `file` as a watch hook may get it: a regular file (not a link), its real place inside `root`
/// (resolved already) and named in UTF-8: `(real place, as text)`.
fn confined(file: &Path, root: &Path) -> Option<(PathBuf, String)> {
    if !std::fs::symlink_metadata(file).ok()?.file_type().is_file() {
        return None;
    }
    let real = file.canonicalize().ok()?;
    if !real.starts_with(root) || real == root {
        return None;
    }
    let text = real.to_str()?.to_string();
    Some((real, text))
}

/// Why setting `f` (a folder, host or secret field) can't be set by a command or the plug-in.
pub(crate) fn user_only(f: &Field) -> &'static str {
    match f.kind {
        crate::FieldKind::Secret => "a secret: the user types it on the plug-in's Settings page, and the plug-in keeps one with secrets.set",
        _ => "chosen by the user on the plug-in's Settings page (File ▸ Plug-ins ▸ Plug-in Manager…): what is chosen there is granted to the plug-in",
    }
}

/// Refuses a grant from a command that holds anything `granted` doesn't (a permission, a host, a
/// folder or its `write`, a program or a wider entry of one, [`Permissions::more_than`]). Repeating
/// or leaving out what is granted is fine: only the user adds, when the plug-in asks or in the
/// Plug-in Manager.
fn adds_nothing(grant: &Permissions, requested: &Permissions, granted: &Permissions) -> Result<()> {
    // what the manifest doesn't ask for is cut back, except a program entry: a wider one than the
    // granted entry is an error, not the manifest's entry in its place
    let mut cut = grant.intersect(requested);
    cut.programs = grant.programs.clone();
    match cut.more_than(granted) {
        Some(r) => Err(Error::Params(format!(
            "permissions can only be allowed by the user, when the plug-in asks or in the Plug-in Manager (File ▸ Plug-ins ▸ Plug-in Manager…); this grant adds `{r}`, which the user hasn't allowed"
        ))),
        None => Ok(()),
    }
}

/// Why a file doesn't load against its plug-in's pin ([`Pin::Key`] it isn't signed by, or
/// [`Pin::Unreadable`]); its grant and data are kept.
fn pin_error(pin: &Pin, file: &Signature) -> String {
    let is = match file.signer() {
        Some(s) => format!("it is signed by {}", s.fingerprint()),
        None => "it isn't signed".to_string(),
    };
    match pin {
        Pin::Key(k) => format!(
            "its file isn't signed by the key pinned when it was installed ({}): {is}. It may have been replaced; install it again to choose whether to trust it",
            k.fingerprint()
        ),
        _ => "the signer pinned for it in plugins.json can't be read; install it again to choose whether to trust its signer".to_string(),
    }
}

/// Plug-in `id`'s data under `dir` (in memory without one), and a log note when its file isn't
/// there: a plug-in starts empty then, and nothing is written until it saves something.
fn open_store(dir: Option<&Path>, id: &str) -> Result<(NamespaceStore, Option<String>)> {
    let Some(d) = dir else { return Ok((NamespaceStore::in_memory(), None)) };
    let path = d.join("data").join(format!("{id}.json"));
    let note = matches!(path.try_exists(), Ok(false)).then(|| format!("no data file yet ({}): starting with empty data", path.display()));
    Ok((NamespaceStore::open(path)?, note))
}

/// Why a call of `id` finds nothing loaded: its module file is missing, or it isn't installed.
fn not_loaded_error(failed: &[Failed], id: &str) -> Error {
    match failed.iter().find(|f| f.id == id && f.file_missing()) {
        Some(f) => Error::Failed(format!("{id:?} can't run: its module file {} is missing", f.file)),
        None => Error::NotFound(id.into()),
    }
}

/// A module in the plug-in folder that didn't load.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failed {
    pub file: String,
    pub error: String,
    /// The host features it requires that this version lacks (empty: it failed for another reason).
    pub missing: Vec<String>,
    /// The plug-in's id, to remove it by ([`Manager::uninstall`]): its manifest's when that could be
    /// read, else the file's name without `.wasm` (installed modules are `<id>.wasm`). Empty: not a
    /// module in the folder.
    pub id: String,
    /// The module file, deleted when the plug-in is removed.
    pub path: Option<PathBuf>,
}

impl Failed {
    /// The plug-in has an entry in `plugins.json` but its module file is gone ([`Failed::file`] is
    /// where it would be): nothing is loaded, and its grant is kept.
    pub fn file_missing(&self) -> bool {
        !self.id.is_empty() && self.path.is_none()
    }

    /// A failure that isn't a module in the folder (the folder itself couldn't be opened).
    pub fn new(file: String, error: String) -> Failed {
        Failed { file, error, missing: Vec::new(), id: String::new(), path: None }
    }
}

/// The set of installed plug-ins.
#[derive(Debug)]
pub struct Manager {
    dir: Option<PathBuf>,
    /// Folders no plug-in may be granted (the settings folder; the plug-ins folder always is).
    protected: Vec<PathBuf>,
    limits: Limits,
    /// The host features plug-ins may require ([`crate::HOST_FEATURES`]).
    features: Vec<String>,
    plugins: BTreeMap<String, Installed>,
    /// Modules in the folder that failed to load.
    pub failed: Vec<Failed>,
    /// Modules in the folder past the most it loads ([`MAX_PLUGINS`], counting every `.wasm`,
    /// pixel filters too), by file name: none of them was looked at.
    pub skipped: Vec<PathBuf>,
    /// `plugins.json` entries of modules that didn't load, written back unchanged, so a plug-in that
    /// loads again (the app updated, the module replaced) keeps its enabled state and grant.
    kept: BTreeMap<String, Entry>,
    /// The versions of modules that didn't load because they need features this version lacks, by
    /// id: installing an older one over them is still a downgrade.
    unloaded: BTreeMap<String, String>,
    /// The version kept to go back to ([`Manager::rollback`]), by id: of loaded plug-ins only.
    previous: BTreeMap<String, String>,
    /// The open library's id: plug-in data is kept per library (photo ids are per library).
    library: String,
    /// Where `program.start` makes run folders (`None`: [`crate::programs::runs_root`]).
    runs_root: Option<PathBuf>,
    /// What update checks and updates download with ([`Net`]; tests serve their own).
    fetcher: Arc<dyn Fetch>,
}

impl Default for Manager {
    fn default() -> Self {
        Manager {
            dir: None,
            protected: Vec::new(),
            limits: Limits::default(),
            features: crate::HOST_FEATURES.iter().map(|f| f.to_string()).collect(),
            plugins: BTreeMap::new(),
            failed: Vec::new(),
            skipped: Vec::new(),
            kept: BTreeMap::new(),
            unloaded: BTreeMap::new(),
            previous: BTreeMap::new(),
            library: String::new(),
            runs_root: None,
            fetcher: Arc::new(Net),
        }
    }
}

impl Manager {
    /// A manager that keeps nothing on disk.
    pub fn in_memory() -> Manager {
        Manager::default()
    }

    /// Opens the plug-in folder `dir` (created when missing) and loads every installed module;
    /// a module that fails to load is listed in [`Manager::failed`] and skipped.
    pub fn open(dir: &Path) -> Result<Manager> {
        Manager::open_with_features(dir, crate::HOST_FEATURES)
    }

    /// [`Manager::open`] for a host that has `features` (tests; the app has [`crate::HOST_FEATURES`]).
    pub fn open_with_features(dir: &Path, features: &[&str]) -> Result<Manager> {
        let io = |e: std::io::Error| Error::Io(format!("{}: {e}", dir.display()));
        std::fs::create_dir_all(dir).map_err(io)?;
        // unreadable: never written over by the pins set below, so the grants in it aren't lost
        let (state, readable) = load_state(dir, MAX_STATE_BYTES);
        let mut pinned_now = false;
        // run folders a program still used when the app last quit
        #[cfg(not(target_arch = "wasm32"))]
        crate::programs::sweep_old_runs(&crate::programs::runs_root(), crate::programs::STALE_RUN_AGE);
        let mut m = Manager { dir: Some(dir.to_path_buf()), ..Manager::default() };
        m.set_features(features);
        let listing = lcc_readcap::list_dir_capped(dir, MAX_FOLDER_ENTRIES).map_err(io)?;
        if listing.truncated {
            log::warn!("{} holds more than {MAX_FOLDER_ENTRIES} entries; the rest are not looked at for plug-ins", dir.display());
        }
        let mut files: Vec<PathBuf> =
            listing.entries.iter().map(std::fs::DirEntry::path).filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("wasm"))).collect();
        files.sort();
        m.skipped = files.split_off(files.len().min(MAX_PLUGINS));
        // the first module (by file name) with an id is the one that loads
        let mut seen: BTreeMap<String, String> = BTreeMap::new();
        for f in files {
            let file = f.display().to_string();
            // installed modules are `<id>.wasm`: the id when the manifest can't be read
            let stem = f.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let loaded = read_module(&f, &m.limits).and_then(|b| Plugin::load(&b, m.limits.clone()));
            let p = match loaded {
                Ok(p) => p,
                Err(e) => {
                    m.keep(&state, &stem);
                    m.failed.push(Failed { file, error: e.to_string(), missing: Vec::new(), id: stem, path: Some(f) });
                    continue;
                }
            };
            let id = p.id().to_string();
            if let Some(first) = seen.get(&id) {
                m.failed.push(Failed { error: duplicate_error(first), file, missing: Vec::new(), id, path: Some(f) });
                continue;
            }
            let missing = p.manifest().missing_features(&m.features);
            if !missing.is_empty() {
                // the app was downgraded: keep its grant and data for when it's updated again
                m.keep(&state, &id);
                m.unloaded.entry(id.clone()).or_insert_with(|| p.manifest().version.clone());
                m.failed.push(Failed { file, error: Error::Unsupported(missing.clone()).to_string(), missing, id, path: Some(f) });
                continue;
            }
            // a file that isn't signed by the pinned key doesn't load (replaced behind the app's
            // back); not in plugins.json, or pinned as unsigned: its own signer is pinned
            let pin = match state.plugins.get(&id).map(Entry::pin) {
                Some(Pin::Key(k)) if p.signature().signer() == Some(k) => Pin::Key(k),
                Some(Pin::None) | None => {
                    // written at once, so a file swapped in before the next save can't take its place
                    pinned_now |= p.signature().signer().is_some();
                    Pin::of(p.signature())
                }
                Some(pin) => {
                    m.keep(&state, &id);
                    m.failed.push(Failed { file, error: pin_error(&pin, p.signature()), missing: Vec::new(), id, path: Some(f) });
                    continue;
                }
            };
            // only a module that loads holds its id: one that can't gives way to a later file
            seen.insert(id.clone(), file.clone());
            m.unloaded.remove(&id);
            // not in plugins.json (copied in by hand): disabled, nothing granted
            let (enabled, grant, denied) =
                state.plugins.get(&id).map_or((false, Permissions::default(), Vec::new()), |e| (e.enabled, e.grant.clone(), e.denied.clone()));
            let (auto_update, last_check) = state.plugins.get(&id).map_or((false, None), |e| (e.auto_update, e.last_check.clone()));
            let declined = state.plugins.get(&id).and_then(|e| e.declined.clone());
            // (0: installed before the order was kept, so before every plug-in that has one)
            let order = state.plugins.get(&id).map_or(0, |e| e.order);
            let background = state.plugins.get(&id).map(|e| e.background.clone().sanitized()).unwrap_or_default();
            let mut log = VecDeque::new();
            if let Err(e) = p.manifest().semver() {
                log.push_back(LogLine::host(format!("loaded without a valid version ({e}); installing a new version will need one")));
            }
            let (settings, damaged) = m.open_settings(&id);
            log.extend(damaged.into_iter().map(LogLine::host));
            log.extend(p.manifest().advice.iter().cloned().map(LogLine::host));
            let live = Arc::new(Mutex::new(Permissions::default()));
            let mut installed = Installed {
                plugin: Arc::new(p),
                enabled,
                grant,
                denied,
                refused: Vec::new(),
                log,
                store: None,
                settings,
                busy: None,
                live,
                seen_secrets: Arc::default(),
                path: Some(f),
                pin,
                auto_update,
                declined,
                last_check,
                order,
                data_gone: Arc::new(AtomicBool::new(false)),
                background: Arc::new(Mutex::new(background)),
            };
            installed.refused = m.refused_roots(&installed.requested());
            installed.share_effective();
            if let Some((version, ..)) = read_previous(dir, &id) {
                m.previous.insert(id.clone(), version);
            }
            m.plugins.insert(id, installed);
        }
        // an entry whose module file is gone: listed with its grant kept, never loaded
        let known: std::collections::BTreeSet<String> =
            m.plugins.keys().cloned().chain(m.failed.iter().map(|f| f.id.clone())).chain(m.kept.keys().cloned()).collect();
        for id in state.plugins.keys().filter(|id| !known.contains(*id)) {
            // an id that can't name a module file (hand-edited plugins.json) is never turned into a path
            if !crate::manifest::valid_id(id) {
                m.keep(&state, id);
                log::warn!("plugins.json: an entry with the id {id:?} is kept as it is: it can't name a module file");
                continue;
            }
            let file = dir.join(format!("{id}.wasm"));
            // missing only when the folder says so: a file past the most it loads exists, and one that
            // can't be looked at (no access) is not known to be gone
            if !matches!(file.try_exists(), Ok(false)) || !m.skipped.is_empty() {
                m.keep(&state, id);
                continue;
            }
            m.keep(&state, id);
            let granted = state.plugins.get(id).map(|e| e.grant.requests().iter().map(Request::describe).collect::<Vec<_>>()).unwrap_or_default();
            let granted = if granted.is_empty() { "nothing granted".to_string() } else { format!("granted: {}", granted.join(", ")) };
            let error = format!("its module file {} is missing ({granted}); put the file back, or remove the plug-in", file.display());
            m.failed.push(Failed { file: file.display().to_string(), error, missing: Vec::new(), id: id.clone(), path: None });
        }
        if pinned_now
            && readable
            && let Err(e) = m.save_over(&state)
        {
            log::warn!("plug-ins: the signers pinned at start-up couldn't be saved to plugins.json: {e}");
        }
        Ok(m)
    }

    /// A catalog was restored: every plug-in's values for `library`'s photos numbered `from` and up are moved aside under
    /// `tag`, since those numbers will be given to other photos. → how many photos' values moved, and what couldn't be
    /// done. ([`Manager::bring_back_photo_data`].)
    pub fn set_aside_photo_data(&mut self, library: &str, from: u64, tag: &str) -> (usize, Vec<String>) {
        self.each_data_store(|store| store.set_aside(library, from, tag))
    }

    /// The restore under `tag` was undone: what it moved aside is `library`'s again.
    pub fn bring_back_photo_data(&mut self, library: &str, tag: &str) -> (usize, Vec<String>) {
        self.each_data_store(|store| store.bring_back(library, tag))
    }

    /// Change and save the data of every plug-in, loaded or not.
    fn each_data_store(&mut self, change: impl Fn(&mut NamespaceStore) -> usize) -> (usize, Vec<String>) {
        /// The most entries of the data folder looked at.
        const MAX_DATA_FILES: usize = 4_096;
        let (mut moved, mut failed) = (0, Vec::new());
        let mut done: std::collections::BTreeSet<String> = Default::default();
        for (id, p) in &mut self.plugins {
            if p.busy.is_some() {
                failed.push(format!("{id} is running, so its values were not changed"));
                done.insert(format!("{id}.json"));
            } else if let Some(store) = p.store.as_mut() {
                done.insert(format!("{id}.json"));
                moved += change(store);
                if let Err(e) = store.save() {
                    failed.push(format!("{id}: {e}"));
                }
            }
        }
        let Some(data) = self.dir.as_ref().map(|d| d.join("data")) else { return (moved, failed) };
        let entries = match std::fs::read_dir(&data) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (moved, failed),
            Err(e) => {
                failed.push(format!("{}: {e}", data.display()));
                return (moved, failed);
            }
        };
        for (n, entry) in entries.enumerate() {
            if n >= MAX_DATA_FILES {
                failed.push(format!("{}: too many files to look through", data.display()));
                break;
            }
            let path = match entry {
                Ok(entry) => entry.path(),
                Err(e) => {
                    failed.push(format!("{}: {e}", data.display()));
                    continue;
                }
            };
            let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_string) else { continue };
            let is_data = name.strip_suffix(".json").is_some_and(crate::manifest::valid_id);
            if !is_data || done.contains(&name) {
                continue;
            }
            let saved = NamespaceStore::open(path).and_then(|mut store| {
                moved += change(&mut store);
                store.save()
            });
            if let Err(e) = saved {
                failed.push(format!("{name}: {e}"));
            }
        }
        (moved, failed)
    }

    /// What plug-in `id` was granted, for a module that isn't loaded (its entry is kept).
    pub fn kept_grant(&self, id: &str) -> Option<&Permissions> {
        self.kept.get(id).map(|e| &e.grant)
    }

    /// Plug-in `id`'s settings: from its file, or in memory without a folder. A damaged file gives
    /// the defaults and a log line (also returned, for the plug-in's log).
    fn open_settings(&self, id: &str) -> (Arc<Mutex<SettingsStore>>, Option<String>) {
        let (store, damaged) = match &self.dir {
            Some(d) => SettingsStore::open(SettingsStore::path_in(d, id)),
            None => (SettingsStore::in_memory(), None),
        };
        let damaged = damaged.map(|e| {
            log::warn!("plug-in {id}: settings: {e}");
            format!("settings: {e}")
        });
        (Arc::new(Mutex::new(store)), damaged)
    }

    /// Keeps `id`'s `plugins.json` entry from `state` (its module didn't load).
    fn keep(&mut self, state: &State, id: &str) {
        if let Some(e) = state.plugins.get(id) {
            self.kept.insert(id.to_string(), e.clone());
        }
    }

    /// The host features plug-ins may require (default [`crate::HOST_FEATURES`]). Affects installs
    /// from now on; [`Manager::open_with_features`] sets them for loading.
    pub fn set_features(&mut self, features: &[&str]) {
        self.features = features.iter().map(|f| f.to_string()).collect();
    }

    /// The host features plug-ins may require.
    pub fn features(&self) -> &[String] {
        &self.features
    }

    /// The version of plug-in `id` in the folder: loaded, or kept there because it needs features
    /// this version lacks.
    pub fn installed_version(&self, id: &str) -> Option<String> {
        self.plugins.get(id).map(|i| i.plugin.manifest().version.clone()).or_else(|| self.unloaded.get(id).cloned())
    }

    /// A plug-in in the folder that didn't load because it needs features this version lacks: its
    /// version and the grant it keeps.
    pub fn unloaded(&self, id: &str) -> Option<(String, Permissions)> {
        let version = self.unloaded.get(id)?.clone();
        Some((version, self.kept.get(id).map(|e| e.grant.clone()).unwrap_or_default()))
    }

    /// Why `manifest` can't be installed over what is installed now, as `(missing features,
    /// version problem, downgrade from)`, for the install dialog ([`Manager::install_bytes`]
    /// refuses each one; a downgrade only without `allow_downgrade`).
    pub fn install_check(&self, manifest: &crate::Manifest) -> (Vec<String>, Option<String>, Option<String>) {
        let missing = manifest.missing_features(&self.features);
        let new = manifest.semver();
        let old = self.installed_version(&manifest.id);
        let downgrade = match (&new, old) {
            (Ok(new), Some(old)) => parse_version(&old).ok().filter(|o| version_order(new, o) == std::cmp::Ordering::Less).map(|_| old),
            _ => None,
        };
        (missing, new.err(), downgrade)
    }

    /// Limits for plug-ins installed from now on.
    /// The library now open (a stable id; `""`: none). Plug-in data is kept per library, since
    /// photo ids are only unique within one: every read and write from now on goes to this one's.
    /// The first library with an id claims data saved before data was kept per library.
    pub fn set_library(&mut self, library: &str) {
        self.library = library.to_string();
        for p in self.plugins.values_mut() {
            if let Some(store) = p.store.as_mut() {
                scope(store, library);
            }
        }
    }

    /// The open library's id (see [`Manager::set_library`]).
    pub fn library(&self) -> &str {
        &self.library
    }

    /// Where `program.start` makes run folders from now on (tests; `None`, the default:
    /// [`crate::programs::runs_root`]).
    pub fn set_runs_root(&mut self, root: Option<PathBuf>) {
        self.runs_root = root;
    }

    /// Where run folders go: [`Manager::set_runs_root`]'s, else [`crate::programs::runs_root`]. An
    /// import's scratch folders for its `beforeImport` hooks go there too.
    pub fn runs_root(&self) -> PathBuf {
        self.runs_root.clone().unwrap_or_else(crate::programs::runs_root)
    }

    pub fn set_limits(&mut self, limits: Limits) {
        self.limits = limits;
    }

    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// Installs (or updates) a module, as a command does. `None` grants nothing new: a fresh
    /// install gets no permissions (the plug-in asks the user for each as it needs it), an update
    /// keeps the previous grant (cut back to what the new version still asks for) and the
    /// denials, so an update can never gain a capability without the user allowing it. The
    /// plug-in starts enabled.
    ///
    /// Refused, with nothing written: a plug-in that requires host features this version lacks, a
    /// `version` that isn't semver, and a lower version than the installed one unless
    /// `allow_downgrade` (the same version again is a repair, and allowed).
    ///
    /// `grant` can't add anything ([`Permissions::more_than`]): it may repeat or leave out what the
    /// installed version has granted; anything more is an error and installs nothing. A module
    /// whose code differs from the installed one (another digest) keeps none of its programs, and
    /// its log says so: the user allowed them for the code they had.
    pub fn install_bytes(&mut self, bytes: &[u8], grant: Option<Permissions>, allow_downgrade: bool) -> Result<&Installed> {
        self.install_checked(bytes, grant, allow_downgrade, false)
    }

    /// [`Manager::install_bytes`] as the user started it from the Plug-in Manager: a module whose
    /// code differs keeps its programs. `grant` is taken as given (the install dialog passes none;
    /// tests set one up this way). Never reachable from a command.
    pub fn install_bytes_by_user(&mut self, bytes: &[u8], grant: Option<Permissions>, allow_downgrade: bool) -> Result<&Installed> {
        self.install_checked(bytes, grant, allow_downgrade, true)
    }

    /// Loads a module with the limits of plug-ins installed from now on, without installing it:
    /// to look at its manifest first, then install it with [`Manager::install_loaded`].
    pub fn load(&self, bytes: &[u8]) -> Result<Plugin> {
        Plugin::load(bytes, self.limits.clone())
    }

    /// [`Manager::install_bytes`] for a module already loaded by [`Manager::load`] from `bytes`.
    pub fn install_loaded(&mut self, plugin: Plugin, bytes: &[u8], grant: Option<Permissions>, allow_downgrade: bool) -> Result<&Installed> {
        self.install_plugin(plugin, bytes, grant, allow_downgrade, false, false, &SignerAnswer::None)
    }

    /// [`Manager::install_loaded`] as the user approved it ([`Manager::install_bytes_by_user`]).
    pub fn install_loaded_by_user(&mut self, plugin: Plugin, bytes: &[u8], grant: Option<Permissions>, allow_downgrade: bool) -> Result<&Installed> {
        self.install_plugin(plugin, bytes, grant, allow_downgrade, true, false, &SignerAnswer::None)
    }

    /// [`Manager::install_loaded`] (`by_user`: [`Manager::install_loaded_by_user`]) with the user's
    /// answer about a file that isn't signed by the key pinned for its plug-in. The first signed
    /// install pins the file's key; a file signed by the pinned key keeps it; one signed by another
    /// key, unsigned, or over a pin that can't be read is refused ([`Error::Signer`]) unless
    /// `signer` says yes to exactly that ([`SignerAnswer`]), which pins the new signer (or none).
    pub fn install_loaded_as(
        &mut self,
        plugin: Plugin,
        bytes: &[u8],
        grant: Option<Permissions>,
        allow_downgrade: bool,
        by_user: bool,
        signer: &SignerAnswer,
    ) -> Result<&Installed> {
        self.install_plugin(plugin, bytes, grant, allow_downgrade, by_user, false, signer)
    }

    /// The pin plug-in `id` has: loaded, or kept for a module in the folder that didn't load.
    /// `None`: not installed.
    pub fn pin(&self, id: &str) -> Option<Pin> {
        self.plugins.get(id).map(|i| i.pin.clone()).or_else(|| self.kept.get(id).map(Entry::pin))
    }

    fn install_checked(&mut self, bytes: &[u8], grant: Option<Permissions>, allow_downgrade: bool, by_user: bool) -> Result<&Installed> {
        let plugin = Plugin::load(bytes, self.limits.clone())?;
        self.install_plugin(plugin, bytes, grant, allow_downgrade, by_user, false, &SignerAnswer::None)
    }

    /// `path` is where plug-in `id` is written: refuses when a module with another id is there. A
    /// file that can't be read as a module is no one's, and is replaced as before.
    fn check_file_free(&self, path: &Path, id: &str) -> Result<()> {
        let Ok(bytes) = read_module(path, &self.limits) else { return Ok(()) };
        let Ok(found) = Plugin::inspect(&bytes, self.limits.clone(), false) else { return Ok(()) };
        let other = found.manifest.id;
        if other != id {
            return Err(Error::Io(format!(
                "{} holds the plug-in {other:?}, not {id:?}; installing would replace it. Remove that module first (plugin.uninstall {{file}}) or rename it",
                path.display()
            )));
        }
        Ok(())
    }

    /// `rollback`: going back to the version kept ([`Manager::rollback`]): it keeps no version to
    /// go back to, logs the rollback, and pins that version's signer (the user had installed it).
    #[allow(clippy::too_many_arguments)]
    fn install_plugin(
        &mut self,
        plugin: Plugin,
        bytes: &[u8],
        grant: Option<Permissions>,
        allow_downgrade: bool,
        by_user: bool,
        rollback: bool,
        signer: &SignerAnswer,
    ) -> Result<&Installed> {
        let (missing, version, downgrade) = self.install_check(plugin.manifest());
        if !missing.is_empty() {
            return Err(Error::Unsupported(missing));
        }
        if let Some(e) = version {
            return Err(Error::Manifest(e));
        }
        let new = plugin.manifest().version.clone();
        if let Some(installed) = &downgrade
            && !allow_downgrade
        {
            return Err(Error::Downgrade { installed: installed.clone(), new });
        }
        let id = plugin.id().to_string();
        // before anything is written: a module copied in under this file name holds another id, and
        // the write would replace it while it is loaded
        if let Some(dir) = &self.dir {
            self.check_file_free(&dir.join(format!("{id}.wasm")), &id)?;
        }
        // before anything is written: a file not signed by the pinned key needs the user's yes
        let old_pin = self.pin(&id);
        let pin = decide_pin(&plugin.manifest().name, old_pin.as_ref(), plugin.signature(), signer, rollback, by_user)?;
        let pin_line = match (&old_pin, &pin) {
            (_, Pin::Key(k)) if old_pin.as_ref().and_then(Pin::signer) == Some(*k) => None,
            (None | Some(Pin::None), Pin::Key(k)) => Some(format!("signed by {}: pinned as its signer", k.fingerprint())),
            (Some(_), Pin::Key(k)) if rollback => Some(format!("went back to the version signed by {}: pinned as its signer", k.fingerprint())),
            (Some(_), Pin::Key(k)) => Some(format!("signer changed to {}, as you said yes to", k.fingerprint())),
            (Some(Pin::Key(_) | Pin::Unreadable(_)), Pin::None) if rollback => {
                Some("went back to the unsigned version: no signer is pinned".to_string())
            }
            (Some(Pin::Key(_) | Pin::Unreadable(_)), Pin::None) => Some("installed unsigned, as you said yes to: no signer is pinned".to_string()),
            _ => None,
        };
        // a module that stopped loading keeps its grant for the version that replaces it
        let mut previous = self.plugins.get(&id).map(|i| i.grant.clone()).or_else(|| self.kept.get(&id).map(|e| e.grant.clone())).unwrap_or_default();
        // every grant was given for the code the user saw: different code from a command (a
        // module that stopped loading counts as different) starts with none of them, and the user
        // allows again what it asks for in the Plug-in Manager
        let same_code = self.plugins.get(&id).is_some_and(|i| i.plugin.digest() == plugin.digest());
        let mut dropped = Vec::new();
        let forget_chosen = !by_user && !same_code && !rollback;
        if !by_user && !same_code {
            let asked = &plugin.manifest().permissions;
            let had = std::mem::take(&mut previous);
            dropped = had
                .requests()
                .into_iter()
                .filter(|r| asked.asks_for(r))
                .map(|r| match (r.group, r.value.as_deref()) {
                    (Group::Programs, Some(id)) => {
                        let name = had.program(id).map_or(id, |p| p.name.as_str());
                        format!("{name}: this version's code is different, so it may no longer start it; allow it again in the Plug-in Manager")
                    }
                    _ => format!("{r}: this version's code is different, so what you allowed is not kept; allow it again in the Plug-in Manager"),
                })
                .collect();
        }
        // a grant from a command never adds to what the plug-in had: a fresh install starts with
        // nothing, and only the user allows more, when the plug-in asks or in the Plug-in Manager
        if let Some(g) = &grant
            && !by_user
        {
            adds_nothing(g, &plugin.manifest().permissions, &previous)?;
        }
        let denied = self.plugins.get(&id).map(|i| i.denied.clone()).or_else(|| self.kept.get(&id).map(|e| e.denied.clone())).unwrap_or_default();
        // an update keeps its place in the install order; a fresh install goes last
        let order = self
            .plugins
            .get(&id)
            .map(|i| i.order)
            .or_else(|| self.kept.get(&id).map(|e| e.order))
            .filter(|o| *o > 0)
            .unwrap_or_else(|| self.next_order());
        // automatic updates stay as the user set them; the last check's result only for the same version
        let (auto_update, last_check) = self
            .plugins
            .get(&id)
            .map(|i| (i.auto_update, i.last_check.clone()))
            .or_else(|| self.kept.get(&id).map(|e| (e.auto_update, e.last_check.clone())))
            .unwrap_or_default();
        let last_check = last_check.filter(|c| c.version == new);
        // the version a rollback leaves is the one the user declined; any other install keeps what was recorded
        let declined = match (rollback, self.plugins.get(&id).map(|i| i.plugin.manifest().version.clone())) {
            (true, Some(left)) => Some(left),
            _ => self.plugins.get(&id).map(|i| i.declined.clone()).or_else(|| self.kept.get(&id).map(|e| e.declined.clone())).flatten(),
        };
        let grant = grant.unwrap_or_else(|| previous.clone()).intersect(&plugin.manifest().permissions);
        // a granted program whose entry the update widened is no longer allowed: say why
        let widened: Vec<String> = plugin
            .manifest()
            .permissions
            .programs
            .iter()
            .filter(|p| previous.program(&p.id).is_some_and(|g| !p.within(g)) && grant.program(&p.id).is_none())
            .map(|p| format!("{}: this version finds it in more places than you allowed; allow it again in the Plug-in Manager", p.name))
            .collect();
        let old_version = self.plugins.get(&id).map(|i| i.plugin.manifest().version.clone());
        // an update keeps the version it replaces, module and settings (before they're pruned), to
        // go back to; read now, since the write replaces its file
        let keep = match (&self.dir, self.plugins.get(&id)) {
            (Some(_), Some(old)) if !rollback && !same_code => Some(
                old.path
                    .as_deref()
                    .ok_or_else(|| Error::NotFound(format!("{id}.wasm")))
                    .and_then(|p| read_module(p, &self.limits))
                    .map(|b| (b, old.plugin.manifest().version.clone(), old.settings().snapshot(), old.pin.clone())),
            ),
            _ => None,
        };
        let path = self.dir.as_ref().map(|d| d.join(format!("{id}.wasm")));
        if let Some(path) = &path {
            write_atomic(path, bytes)?;
            let file = path.display().to_string();
            self.failed.retain(|f| f.file != file);
        }
        // the version it replaces was copied in under another name: that file goes, or it would
        // load again in place of this one at the next start
        let stale = self.plugins.get(&id).and_then(|i| i.path.clone()).filter(|p| Some(p) != path.as_ref());
        let mut stale_error = None;
        if let Some(stale) = stale {
            match std::fs::remove_file(&stale) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    stale_error =
                        Some(format!("the old module {} couldn't be removed ({e}); remove it by hand, or it may load again", stale.display()))
                }
            }
        }
        let mut kept_error = None;
        if let Some(dir) = &self.dir
            && !rollback
        {
            match keep {
                Some(keep) => {
                    match keep.and_then(|(b, version, settings, pin)| keep_previous(dir, &id, &b, &version, &settings, &pin).map(|_| version)) {
                        Ok(version) => {
                            self.previous.insert(id.clone(), version);
                        }
                        Err(e) => {
                            // none rather than an older one under the wrong version
                            let _ = discard_previous(dir, &id);
                            self.previous.remove(&id);
                            kept_error = Some(format!("the version it replaces couldn't be kept to go back to: {e}"));
                        }
                    }
                }
                // the same code again keeps what it had; a fresh install finds one a removal kept
                None if old_version.is_none() => match read_previous(dir, &id) {
                    Some((version, ..)) => {
                        self.previous.insert(id.clone(), version);
                    }
                    None => {
                        self.previous.remove(&id);
                    }
                },
                None => {}
            }
        }
        self.kept.remove(&id);
        self.unloaded.remove(&id);
        let old = self.plugins.remove(&id);
        let mut log = old.as_ref().map(|i| i.log.clone()).unwrap_or_default();
        log.extend(stale_error.into_iter().map(LogLine::host));
        log.extend(kept_error.into_iter().map(LogLine::host));
        // a call still running keeps the cell, and gets the new version's grant on its next call
        let live = old.as_ref().map_or_else(|| Arc::new(Mutex::new(Permissions::default())), |i| i.live.clone());
        let seen_secrets = old.as_ref().map(|i| i.seen_secrets.clone()).unwrap_or_default();
        // an update keeps what the plug-in runs in the background (the new version may stop it)
        let background = old.as_ref().map(|i| i.background.clone()).unwrap_or_default();
        let settings = match old.map(|i| i.settings) {
            Some(s) => s,
            None => {
                let (s, damaged) = self.open_settings(&id);
                log.extend(damaged.into_iter().map(LogLine::host));
                s
            }
        };
        // an update: what the new version no longer declares goes, new settings start at their defaults
        let pruned = {
            let mut s = settings.lock().unwrap_or_else(PoisonError::into_inner);
            s.prune(plugin.manifest());
            s.save()
        };
        if let Err(e) = pruned {
            log.push_back(LogLine::host(format!("settings: {e}")));
        }
        // a folder or host the user chose is a grant too: not for different code from a command
        // (a rollback's settings come back after this, see `rollback_as`)
        if forget_chosen {
            log.extend(clear_chosen(&settings, &plugin.manifest().settings).into_iter().map(LogLine::host));
        }
        let mut installed = Installed {
            plugin: Arc::new(plugin),
            enabled: true,
            grant,
            denied,
            refused: Vec::new(),
            log,
            store: None,
            settings,
            busy: None,
            live,
            seen_secrets,
            path,
            pin,
            auto_update,
            declined,
            last_check,
            order,
            data_gone: Arc::new(AtomicBool::new(false)),
            background,
        };
        installed.refused = self.refused_roots(&installed.requested());
        installed.share_effective();
        self.plugins.insert(id.clone(), installed);
        crate::background::bump();
        self.save()?;
        self.plugins
            .get_mut(&id)
            .map(|i| {
                i.push_log(match (rollback, old_version, downgrade) {
                    (true, Some(old), _) => format!("rolled back from {old} to {new}"),
                    (_, _, Some(old)) => format!("downgraded from {old} to {new}"),
                    _ => format!("installed version {new}"),
                });
                let unknown = &i.plugin.manifest().unknown_fields;
                let unknown = (!unknown.is_empty()).then(|| format!("unknown manifest fields: {}", unknown.join(", ")));
                let ignored = i.plugin.manifest().dropped.iter().map(|d| format!("manifest value dropped: {d}")).collect::<Vec<_>>();
                let advice = i.plugin.manifest().advice.clone();
                for line in pin_line.into_iter().chain(dropped).chain(widened).chain(unknown).chain(ignored).chain(advice) {
                    i.push_log(line);
                }
                &*i
            })
            .ok_or(Error::NotFound(id))
    }

    /// Reads a `.wasm` file and installs it (see [`Manager::install_bytes`]).
    pub fn install_file(&mut self, path: &Path, grant: Option<Permissions>, allow_downgrade: bool) -> Result<&Installed> {
        let bytes = read_module(path, &self.limits)?;
        self.install_bytes(&bytes, grant, allow_downgrade)
    }

    /// [`Manager::install_file`] as the user approved it ([`Manager::install_bytes_by_user`]).
    pub fn install_file_by_user(&mut self, path: &Path, grant: Option<Permissions>, allow_downgrade: bool) -> Result<&Installed> {
        let bytes = read_module(path, &self.limits)?;
        self.install_bytes_by_user(&bytes, grant, allow_downgrade)
    }

    /// The version plug-in `id` goes back to ([`Manager::rollback`]), if one is kept.
    pub fn previous_version(&self, id: &str) -> Option<&str> {
        self.previous.get(id).map(String::as_str)
    }

    /// Goes back to the version of plug-in `id` its last update replaced: its module and its
    /// settings as they were then. A downgrade nobody needs to confirm; the grant is kept, cut back
    /// to what that version asks for, without programs (code that differs from a command, as for
    /// [`Manager::install_bytes`]; the user's rollback keeps them, [`Manager::rollback_by_user`]).
    /// No version is kept after it (one level deep).
    ///
    /// When the module can't be written, the current version stays as it was, settings too.
    pub fn rollback(&mut self, id: &str) -> Result<&Installed> {
        self.rollback_as(id, false, &SignerAnswer::None)
    }

    /// [`Manager::rollback`] as the user asked for it on the plug-in's page: it keeps the programs
    /// granted (those the old version asks for). Never reachable from a command.
    pub fn rollback_by_user(&mut self, id: &str) -> Result<&Installed> {
        self.rollback_as(id, true, &SignerAnswer::None)
    }

    /// [`Manager::rollback`] (`by_user`: [`Manager::rollback_by_user`]) with the user's answer
    /// about a kept version that isn't signed as it was when it was replaced: the signer recorded
    /// beside it in `previous/<id>.json` (another key, unsigned, or invalid: changed since). Such a
    /// file is refused ([`Error::Signer`]) unless `signer` says yes to exactly its signer, as for
    /// [`Manager::install_loaded_as`]. A version kept before signers were recorded goes back as it is.
    pub fn rollback_as(&mut self, id: &str, by_user: bool, signer: &SignerAnswer) -> Result<&Installed> {
        let none = || Error::Params(format!("{id} has no previous version to go back to"));
        if !self.plugins.contains_key(id) {
            return Err(Error::NotFound(id.into()));
        }
        let Some(dir) = self.dir.clone().filter(|_| self.previous.contains_key(id)) else { return Err(none()) };
        let (_, settings, recorded) = read_previous(&dir, id).ok_or_else(none)?;
        let bytes = read_module(&previous_paths(&dir, id).0, &self.limits)?;
        let plugin = Plugin::load(&bytes, self.limits.clone())?;
        if plugin.id() != id {
            return Err(Error::Failed(format!("the version kept to go back to is another plug-in ({})", plugin.id())));
        }
        // the kept file is still the one the update replaced: signed as it was then, or the user's yes
        if let Some(recorded) = recorded
            && !recorded.matches(plugin.signature())
            && answered(plugin.signature(), signer).is_none()
        {
            let was = match &recorded {
                Pin::Key(k) => format!("version {} was kept signed by {}", plugin.manifest().version, k.fingerprint()),
                Pin::None => format!("version {} was kept unsigned", plugin.manifest().version),
                Pin::Unreadable(_) => format!("version {} was kept with a signer that can't be read", plugin.manifest().version),
            };
            return Err(signer_error(&plugin.manifest().name, &was, plugin.signature()));
        }
        // the settings go back with the module or not at all: staged beside their file first
        let file = SettingsStore::path_in(&dir, id);
        let mut staged = file.clone().into_os_string();
        staged.push(".rollback");
        let staged = PathBuf::from(staged);
        let restore = match &settings {
            Value::Null => None,
            s => Some(SettingsStore::snapshot_file(s).map_err(|e| Error::Failed(format!("the settings kept to go back to: {e}")))?),
        };
        if let Some(b) = &restore {
            write_atomic(&staged, b)?;
        }
        match self.install_plugin(plugin, &bytes, None, true, by_user, true, &SignerAnswer::None) {
            Ok(_) => {}
            Err(e) => {
                let _ = std::fs::remove_file(&staged);
                return Err(e);
            }
        }
        let mut lines = Vec::new();
        if restore.is_some() {
            // under the store's lock, so a call running off the manager's can't save the settings
            // it had over the file between the two
            let store = self.plugins.get(id).map(|p| p.settings.clone());
            let mut store = store.as_ref().map(|s| s.lock().unwrap_or_else(PoisonError::into_inner));
            match std::fs::rename(&staged, &file) {
                Ok(()) => {
                    if let Some(s) = store.as_mut() {
                        s.restored(&settings);
                    }
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&staged);
                    lines.push(format!("settings: the ones kept couldn't be put back ({e}); it keeps the current ones"));
                }
            }
        }
        // the folders and hosts chosen for the version that went are no grant to this one, from a command
        if !by_user && let Some(p) = self.plugins.get(id) {
            lines.extend(clear_chosen(&p.settings, &p.plugin.manifest().settings));
        }
        self.previous.remove(id);
        if let Err(e) = discard_previous(&dir, id) {
            lines.push(format!("the version gone back to couldn't be removed from previous/: {e}"));
        }
        let p = self.plugins.get_mut(id).ok_or_else(|| Error::NotFound(id.into()))?;
        for line in lines {
            p.push_log(line);
        }
        Ok(&*p)
    }

    /// Removes a plug-in, its module, its data and its settings.
    ///
    /// A plug-in in the folder that didn't load ([`Manager::failed`]: it needs features this version
    /// lacks, or its module can't be read) is removed the same way, by its id there.
    pub fn uninstall(&mut self, id: &str) -> Result<()> {
        self.uninstall_with(id, false)
    }

    /// [`Manager::uninstall`]; `keep_data`: its data (`data/<id>.json`) and settings stay in the
    /// folder, for a later install of the same id to pick up. Its grant and enabled state go either
    /// way, and a call still running can't write its settings or its data back once they're gone.
    pub fn uninstall_with(&mut self, id: &str, keep_data: bool) -> Result<()> {
        let is_failed = |f: &Failed| !id.is_empty() && f.id == id;
        if !self.plugins.contains_key(id) && !self.failed.iter().any(is_failed) {
            return Err(Error::NotFound(id.into()));
        }
        // a call still running keeps the store: held while the files go, and forgotten once they
        // have, it can't write its file back (and if one can't be deleted, it keeps saving)
        let store = self.plugins.get(id).map(|p| p.settings.clone());
        let mut store = store.as_ref().map(|s| s.lock().unwrap_or_else(PoisonError::into_inner));
        // kept settings are the latest: a change whose save failed is written now, or nothing goes
        if keep_data && let Some(s) = store.as_mut() {
            s.save()?;
        }
        // the files first: if one can't be deleted, nothing is forgotten (its entry stays saved)
        if let Some(dir) = &self.dir {
            let modules: Vec<PathBuf> = self.failed.iter().filter(|f| is_failed(f)).filter_map(|f| f.path.clone()).collect();
            // the modules before the data: a module that can't be deleted keeps its data too
            let settings = SettingsStore::path_in(dir, id);
            let mut bad = settings.clone().into_os_string();
            bad.push(".bad");
            // its own module, when it was copied in under another name
            let own = self.plugins.get(id).and_then(|p| p.path.clone());
            let (previous, about) = previous_paths(dir, id);
            let data = [dir.join("data").join(format!("{id}.json")), settings, bad.into(), about, previous];
            let data = if keep_data { Vec::new() } else { data.to_vec() };
            let files = std::iter::once(dir.join(format!("{id}.wasm"))).chain(own).chain(modules).chain(data);
            for f in files {
                match std::fs::remove_file(&f) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(Error::Io(format!("{}: {e}", f.display()))),
                }
            }
        }
        if let Some(s) = store.as_mut() {
            s.forget();
        }
        drop(store);
        // a call still running holds its namespace store: it must not save it over the removed data
        if !keep_data && let Some(p) = self.plugins.get(id) {
            p.data_gone.store(true, Ordering::SeqCst);
        }
        // a job still running gets nothing more from its next call
        if let Some(p) = self.plugins.remove(id) {
            *p.live.lock().unwrap_or_else(PoisonError::into_inner) = Permissions::default();
        }
        self.failed.retain(|f| !is_failed(f));
        self.kept.remove(id);
        self.unloaded.remove(id);
        self.previous.remove(id);
        self.save()
    }

    /// Deletes module `file` ([`Failed::file`]) that didn't load and drops its row; nothing else
    /// changes (its id's entry and data stay): for a module another one with its id stands in for.
    pub fn remove_failed_module(&mut self, file: &str) -> Result<()> {
        let Some(at) = self.failed.iter().position(|f| f.file == file) else { return Err(Error::NotFound(file.into())) };
        if let Some(path) = self.failed.get(at).and_then(|f| f.path.clone()) {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(Error::Io(format!("{}: {e}", path.display()))),
            }
        }
        self.failed.remove(at);
        crate::background::bump();
        Ok(())
    }

    /// Unloads plug-in `id` and lists its module as failed with `error`, keeping its entry, grant
    /// and data (as for a module that stopped loading): another module with its id comes first.
    pub fn demote(&mut self, id: &str, error: String) -> bool {
        let Some(p) = self.plugins.remove(id) else { return false };
        *p.live.lock().unwrap_or_else(PoisonError::into_inner) = Permissions::default();
        self.kept.insert(id.to_string(), p.entry());
        let file = p.path.as_ref().map_or_else(|| format!("{id}.wasm"), |f| f.display().to_string());
        self.failed.push(Failed { file, error, missing: Vec::new(), id: id.to_string(), path: p.path });
        true
    }

    /// What update checks and updates download with (default: the network).
    pub fn set_fetcher(&mut self, fetcher: Arc<dyn Fetch>) {
        self.fetcher = fetcher;
    }

    /// See [`Manager::set_fetcher`]: cloned out, so a download runs off the manager's lock.
    pub fn fetcher(&self) -> Arc<dyn Fetch> {
        self.fetcher.clone()
    }

    /// Turns plug-in `id`'s automatic updates on or off (off by default).
    pub fn set_auto_update(&mut self, id: &str, on: bool) -> Result<()> {
        let p = self.plugins.get_mut(id).ok_or_else(|| Error::NotFound(id.into()))?;
        if p.auto_update != on {
            p.auto_update = on;
            p.push_log(if on { "automatic updates turned on".into() } else { "automatic updates turned off".into() });
        }
        self.save()
    }

    /// The update checks to run: plug-in `id` whatever the age of its last check (an error when
    /// it can't have one), or, with no `id`, every plug-in that has a feed; with `due_at` (now, in seconds since 1970) only those whose last check is
    /// a day old or more (or from another version, or from the future).
    pub fn update_checks(&self, id: Option<&str>, due_at: Option<i64>) -> Result<Vec<UpdateCheck>> {
        let check = |p: &Installed, url: &str| UpdateCheck {
            id: p.plugin.id().to_string(),
            version: p.plugin.manifest().version.clone(),
            url: url.to_string(),
        };
        if let Some(id) = id {
            let p = self.plugins.get(id).ok_or_else(|| Error::NotFound(id.into()))?;
            let url = p.update_feed().map_err(|why| Error::Update(format!("{} gets no update checks: {why}", p.plugin.manifest().name)))?;
            return Ok(vec![check(p, url)]);
        }
        let due = |p: &Installed| match (due_at, &p.last_check) {
            (None, _) | (_, None) => true,
            (Some(now), Some(c)) => c.version != p.plugin.manifest().version || c.at > now || now.saturating_sub(c.at) >= CHECK_INTERVAL_SECS,
        };
        Ok(self.plugins.values().filter(|p| due(p)).filter_map(|p| p.update_feed().ok().map(|url| check(p, url))).collect())
    }

    /// Keeps the result of `check` made at `at` (seconds since 1970): the feed as fetched, or why
    /// it couldn't be. Nothing is kept when the plug-in changed version (or went) meanwhile.
    pub fn record_check(&mut self, check: &UpdateCheck, at: i64, fetched: std::result::Result<Vec<u8>, String>) -> Result<()> {
        let Some(p) = self.plugins.get_mut(&check.id) else { return Ok(()) };
        if p.plugin.manifest().version != check.version {
            return Ok(());
        }
        let mut lines = Vec::new();
        let result = fetched.and_then(|feed| crate::updates::read_feed(&feed, &check.id, &check.version, &mut lines));
        // a check that couldn't be made (no network, a feed that is down or unreadable) learned nothing: the update an
        // earlier check of this version found stays on offer, with the error beside it. Only a feed that was read and
        // no longer offers one takes it away.
        let earlier = p.last_check.as_ref().filter(|c| c.version == check.version).and_then(|c| c.offer.clone());
        let (offer, error) = match result {
            Ok(offer) => (offer, None),
            Err(e) => (earlier, Some(e)),
        };
        lines.extend(error.as_ref().map(|e| format!("update check failed: {e}")));
        lines.extend(offer.as_ref().filter(|_| error.is_none()).map(|o| format!("update check: version {} is available", o.version)));
        // a clean check leaves a record too; a feed entry that was ignored already has its own line
        if error.is_none() && offer.is_none() && lines.is_empty() {
            lines.push(format!("update check: up to date (version {})", check.version));
        }
        for line in lines {
            p.push_log(line);
        }
        p.last_check = Some(LastCheck { at, version: check.version.clone(), offer, error });
        self.save()
    }

    /// The update plug-in `id`'s last check found, when it can be installed: not one that needs
    /// host features this version lacks.
    pub fn update_offer(&self, id: &str) -> Result<Offer> {
        let p = self.plugins.get(id).ok_or_else(|| Error::NotFound(id.into()))?;
        p.update_feed().map_err(|why| Error::Update(format!("{} gets no updates: {why}", p.plugin.manifest().name)))?;
        let offer = p
            .last_check
            .as_ref()
            .filter(|c| c.version == p.plugin.manifest().version)
            .and_then(|c| c.offer.clone())
            .ok_or_else(|| Error::Update(format!("no update of {} was found; check for one first", p.plugin.manifest().name)))?;
        let missing = offer.missing(&self.features);
        if !missing.is_empty() {
            return Err(Error::Unsupported(missing));
        }
        Ok(offer)
    }

    /// Installs `bytes`, downloaded from [`Manager::update_offer`]'s `url`, as plug-in `id`'s
    /// update, through the same path as an install (`by_user` as for one): its grant cut back to
    /// what it asks for, new permissions not granted, the version replaced kept to go back to.
    /// Refused, installing nothing: a file whose SHA-256 isn't the feed's, that isn't stamped, is
    /// another plug-in or version than offered, or isn't signed by the pinned key; and, unless
    /// `accept_undeclared`, one whose manifest asks for permission groups the feed didn't declare
    /// ([`Error::Undeclared`]).
    pub fn install_update(&mut self, id: &str, bytes: &[u8], accept_undeclared: bool, by_user: bool) -> Result<&Installed> {
        self.install_update_as(id, bytes, accept_undeclared, by_user, false)
    }

    /// [`Manager::install_update`], and with `auto` (the automatic pass) refused, installing
    /// nothing, when the file asks for any permission, host, folder or program the installed
    /// version doesn't: that update waits for the user.
    pub fn install_update_as(&mut self, id: &str, bytes: &[u8], accept_undeclared: bool, by_user: bool, auto: bool) -> Result<&Installed> {
        use sha2::{Digest, Sha256};
        let offer = self.update_offer(id)?;
        let fail = |why: String| Err(Error::Update(why));
        let sha: String = Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect();
        if sha != offer.sha256 {
            return fail(format!("the downloaded file's SHA-256 is {sha}, not the {} its update feed gives", offer.sha256));
        }
        // read from the stamped section and the signature without running the module: nothing
        // runs before it is known to be the offered version, signed by the pinned key
        let seen = Plugin::inspect(bytes, self.limits.clone(), false)?;
        if seen.source != ManifestSource::Section {
            return fail("the downloaded file isn't stamped with its manifest, so what it asks for can't be read before it runs".into());
        }
        if seen.manifest.id != id || seen.manifest.version != offer.version {
            return fail(format!(
                "the downloaded file is {} {}, not {id} {} as its update feed says",
                seen.manifest.id, seen.manifest.version, offer.version
            ));
        }
        if let Signature::Invalid(why) = &seen.signature {
            return fail(format!("the downloaded file's signature doesn't hold up: {why}"));
        }
        let installed = self.plugins.get(id).ok_or_else(|| Error::NotFound(id.into()))?;
        if auto {
            if let Some(why) = &installed.busy {
                return Err(Error::Busy(id.into(), why.clone()));
            }
            if installed.declined.as_deref() == Some(offer.version.as_str()) {
                return fail(format!(
                    "you went back from version {}, so it isn't installed automatically; install it by hand to take it",
                    offer.version
                ));
            }
        }
        if !installed.pin.matches(&seen.signature) || seen.signature.signer().is_none() {
            return fail(match seen.signature.signer() {
                Some(s) => {
                    format!("the downloaded file is signed by {}, not by the author key pinned for it; install it by hand to decide", s.fingerprint())
                }
                None => "the downloaded file isn't signed; install it by hand to decide".into(),
            });
        }
        let had = &installed.plugin.manifest().permissions;
        if auto && let Some(more) = seen.manifest.permissions.more_than(had) {
            return fail(format!("version {} asks for more than the installed version does ({more})", seen.manifest.version));
        }
        let requests: Vec<Request> = seen.manifest.permissions.requests().into_iter().filter(|r| !had.holds(r)).collect();
        let mut groups: Vec<String> = requests
            .iter()
            .filter(|r| !had.holds(&Request::group(r.group)) && !offer.permissions.iter().any(|g| g == r.group.name()))
            .map(|r| r.group.name().to_string())
            .collect();
        groups.dedup();
        if !groups.is_empty() && !accept_undeclared {
            return Err(Error::Undeclared { groups, requests });
        }
        // now it runs: loading checks the section against `lcc_manifest`'s answer
        let plugin = self.load(bytes)?;
        self.install_plugin(plugin, bytes, None, false, by_user, false, &SignerAnswer::None)
    }

    /// The limits of plug-ins installed from now on ([`Manager::set_limits`]).
    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> Result<()> {
        let p = self.plugins.get_mut(id).ok_or_else(|| Error::NotFound(id.into()))?;
        p.enabled = enabled;
        p.share_effective();
        p.push_log(if enabled { "enabled".into() } else { "disabled".into() });
        self.save()
    }

    /// Replaces the grant (revoking what it leaves out); it can never exceed the request. It can't
    /// add anything ([`Permissions::more_than`]): a grant holding a permission, host, folder or
    /// program the plug-in doesn't have is an error and changes nothing (only the user adds,
    /// [`Manager::allow_by_user`]). Repeating what is granted keeps it; leaving it out revokes it.
    pub fn set_grant(&mut self, id: &str, grant: Permissions) -> Result<Permissions> {
        let p = self.plugins.get(id).ok_or_else(|| Error::NotFound(id.into()))?;
        adds_nothing(&grant, &p.plugin.manifest().permissions, &p.effective())?;
        self.set_grant_by_user(id, grant)
    }

    /// [`Manager::set_grant`] without the check: the whole grant at once, as the user set it.
    /// Never reachable from a command (the Plug-in Manager allows one request at a time,
    /// [`Manager::allow_by_user`]; tests set a grant this way). Folders that can't be granted
    /// ([`refused_root`]) stay out of what calls get.
    pub fn set_grant_by_user(&mut self, id: &str, grant: Permissions) -> Result<Permissions> {
        let p = self.plugins.get_mut(id).ok_or_else(|| Error::NotFound(id.into()))?;
        p.grant = grant.intersect(&p.plugin.manifest().permissions);
        p.share_effective();
        let e = p.effective();
        p.push_log(format!("permissions set to {}", serde_json::to_string(&e).unwrap_or_default()));
        self.save()?;
        Ok(e)
    }

    /// The user allows request `r` of plug-in `id` (when it asked, or on its Permissions tab): it
    /// is granted as the manifest asks for it, and a denial of it is forgotten. An error when the
    /// manifest doesn't ask for it, or it is a folder no one may grant ([`refused_root`]). Never
    /// reachable from a command.
    pub fn allow_by_user(&mut self, id: &str, r: &Request) -> Result<Permissions> {
        let p = self.plugins.get_mut(id).ok_or_else(|| Error::NotFound(id.into()))?;
        let requested = &p.plugin.manifest().permissions;
        if !requested.asks_for(r) {
            return Err(Error::Params(format!("{id} doesn't ask for `{r}`")));
        }
        if let RequestState::Refused(why) = p.state(r) {
            return Err(Error::Params(format!("`{r}` can't be granted: {why}")));
        }
        p.grant = p.grant.with(r, requested).intersect(requested);
        p.denied.retain(|d| d.request != *r);
        p.share_effective();
        p.push_log(format!("allowed {r}"));
        let e = p.effective();
        self.save()?;
        Ok(e)
    }

    /// The user said no to request `r` of plug-in `id` on `on` (`YYYY-MM-DD`): it isn't granted,
    /// and calls that need it fail without asking until the user allows it. Never reachable from
    /// a command.
    pub fn deny_by_user(&mut self, id: &str, r: &Request, on: &str) -> Result<()> {
        let p = self.plugins.get_mut(id).ok_or_else(|| Error::NotFound(id.into()))?;
        if !p.plugin.manifest().permissions.asks_for(r) {
            return Err(Error::Params(format!("{id} doesn't ask for `{r}`")));
        }
        p.grant = p.grant.without(r).without_unreachable(&p.chosen());
        p.denied.retain(|d| d.request != *r);
        p.denied.push(Denial { request: r.clone(), on: on.to_string() });
        p.share_effective();
        p.push_log(format!("denied {r}"));
        self.save()
    }

    /// Revokes request `r` of plug-in `id` (every value of its group when `r` names none): open to
    /// commands. What is revoked counts as never asked: the plug-in may ask again.
    pub fn revoke(&mut self, id: &str, r: &Request) -> Result<Permissions> {
        let p = self.plugins.get_mut(id).ok_or_else(|| Error::NotFound(id.into()))?;
        // a folder or host chosen in its settings goes with the choice
        if matches!(r.group, crate::Group::Fs | crate::Group::Network) {
            let mut s = p.settings();
            let keys = s.chosen_keys(&p.plugin.manifest().settings, r.group, r.value.as_deref());
            for k in &keys {
                s.set(k, None)?;
            }
            if !keys.is_empty() {
                s.save()?;
            }
        }
        p.grant = p.grant.without(r).without_unreachable(&p.chosen());
        p.share_effective();
        p.push_log(format!("revoked {r}"));
        let e = p.effective();
        self.save()?;
        Ok(e)
    }

    /// Folders no plug-in may be granted, besides the plug-ins folder itself: the settings folder.
    /// A request for a folder that holds one of them (or lies inside the plug-ins folder) is
    /// refused: a plug-in that could write there could rewrite its own grant or another module.
    pub fn set_protected(&mut self, folders: Vec<PathBuf>) {
        self.protected = folders;
        let refused: Vec<(String, Vec<(String, String)>)> =
            self.plugins.iter().map(|(id, p)| (id.clone(), self.refused_roots(&p.requested()))).collect();
        for (id, r) in refused {
            if let Some(p) = self.plugins.get_mut(&id) {
                p.refused = r;
                p.share_effective();
            }
        }
    }

    /// The user picks `value` for plug-in `id`'s `folder` or `host` setting `key` (`None` or `""`:
    /// none, taking back what the old choice granted). A folder must be an absolute path without
    /// `..` that may be granted ([`refused_root`]); it is kept with the `write` its field asks for.
    /// Never reachable from a command: a chosen folder or host is granted to the plug-in.
    /// Returns what calls get now.
    pub fn set_chosen_by_user(&mut self, id: &str, key: &str, value: Option<&str>) -> Result<Permissions> {
        let mut protected = self.protected.clone();
        protected.extend(self.dir.clone());
        let dir = self.dir.clone();
        let p = self.plugins.get(id).ok_or_else(|| Error::NotFound(id.into()))?;
        let f = p.plugin.manifest().setting(key).ok_or_else(|| Error::Params(format!("plug-in {id} has no setting {key:?}")))?;
        let value = value.map(str::trim).filter(|v| !v.is_empty());
        let (stored, line) = match (&f.kind, value) {
            (crate::FieldKind::Folder { .. } | crate::FieldKind::Host, None) => (None, format!("setting {key}: choice cleared")),
            (crate::FieldKind::Folder { write }, Some(v)) => {
                let path = crate::manifest::folder_setting(v)
                    .ok_or_else(|| Error::Params(format!("{v}: a folder must be an absolute path without `..`")))?;
                if let Some(why) = refused_root(&path, &protected, dir.as_deref()) {
                    return Err(Error::Params(format!("{path} can't be granted: {why}")));
                }
                let what = if *write { "read and write" } else { "read" };
                (Some(json!({"path": path, "write": *write})), format!("setting {key}: folder {path} chosen ({what})"))
            }
            (crate::FieldKind::Host, Some(v)) => {
                let host = crate::manifest::host_setting(v)
                    .ok_or_else(|| Error::Params(format!("{v:?} is not a host name (letters, digits, `-` and `.`; no port or wildcard)")))?;
                (Some(json!({"host": host})), format!("setting {key}: host {host} chosen"))
            }
            _ => return Err(Error::Params(format!("setting {key:?} is not a folder or host setting"))),
        };
        {
            let mut s = p.settings();
            s.set(key, stored)?;
            s.save()?;
        }
        let refused = self.refused_roots(&p.requested());
        let p = self.plugins.get_mut(id).ok_or_else(|| Error::NotFound(id.into()))?;
        p.refused = refused;
        let forgot = p.forget_unreachable_trust();
        p.share_effective();
        p.push_log(line);
        let effective = p.effective();
        if forgot {
            self.save()?;
        }
        Ok(effective)
    }

    /// Notes a secret value of plug-in `id` that the user typed in its Settings, so its log hides
    /// it ([`crate::redact`]).
    pub fn note_secret(&self, id: &str, value: &str) {
        if let Some(p) = self.plugins.get(id) {
            crate::context::remember_secret(&p.seen_secrets, value);
        }
    }

    /// Adds `line` to plug-in `id`'s log (what the app did for it: a secret set by the user).
    pub fn log_line(&mut self, id: &str, line: String) {
        if let Some(p) = self.plugins.get_mut(id) {
            p.push_log(line);
        }
    }

    /// The keys of plug-in `id`'s `secret` settings.
    pub fn secret_keys(&self, id: &str) -> Vec<String> {
        self.plugins.get(id).map_or_else(Vec::new, |p| {
            p.plugin.manifest().settings.iter().filter(|f| f.kind == crate::FieldKind::Secret).map(|f| f.key.clone()).collect()
        })
    }

    /// The folders `requested` asks for that can't be granted, with why.
    fn refused_roots(&self, requested: &Permissions) -> Vec<(String, String)> {
        let mut protected = self.protected.clone();
        protected.extend(self.dir.clone());
        requested.fs.iter().filter_map(|f| refused_root(&f.path, &protected, self.dir.as_deref()).map(|why| (f.path.clone(), why))).collect()
    }

    /// A note of the host's in plug-in `id`'s log (what the Plug-in Manager tells the user about it: a refused click, a
    /// failed update). False when nothing is installed under `id`.
    pub fn note(&mut self, id: &str, text: impl Into<String>) -> bool {
        let Some(p) = self.plugins.get_mut(id) else { return false };
        p.push_log(text.into());
        true
    }

    pub fn get(&self, id: &str) -> Option<&Installed> {
        self.plugins.get(id)
    }

    /// Whether `id` is installed in some way: running, disabled, or with a module that is missing or didn't load.
    pub fn knows(&self, id: &str) -> bool {
        self.plugins.contains_key(id) || self.kept.contains_key(id) || self.failed.iter().any(|f| f.id == id)
    }

    /// Installed plug-ins, by id.
    pub fn list(&self) -> impl Iterator<Item = &Installed> {
        self.plugins.values()
    }

    fn save(&self) -> Result<()> {
        self.save_over(&State::default())
    }

    /// [`Manager::save`] over `base`, the `plugins.json` read at start-up: its entries this manager
    /// doesn't hold (modules past the most it loads, files it couldn't place) are written back as
    /// they were, so a save nobody asked for drops nothing.
    fn save_over(&self, base: &State) -> Result<()> {
        // what may run in the background may have changed (an enable, a grant, a removal)
        crate::background::bump();
        let Some(dir) = &self.dir else { return Ok(()) };
        let mut plugins = base.plugins.clone();
        plugins.extend(self.kept.iter().map(|(id, e)| (id.clone(), e.clone())));
        plugins.extend(self.plugins.iter().map(|(id, p)| (id.clone(), p.entry())));
        let state = State { plugins };
        let bytes = serde_json::to_vec_pretty(&state).map_err(|e| Error::Io(e.to_string()))?;
        write_atomic(&dir.join("plugins.json"), &bytes)
    }

    /// Sends `request` to plug-in `id` with its effective capabilities, `lent` files added for this
    /// call. Logs what it printed and how the call ended.
    pub fn invoke(&mut self, id: &str, request: &Value, host: &mut dyn HostApi, lent: &[PathBuf]) -> Result<Value> {
        let mut call = self.begin(id, request.clone(), lent.to_vec())?;
        let outcome = call.run(host);
        self.end(call, Some(outcome))
    }

    /// Prepares a call of plug-in `id` that runs without this manager ([`PendingCall::run`], e.g. on a
    /// worker thread while the manager's lock is free), then is handed back with [`Manager::end`]. The
    /// plug-in's data is lent to the call: until then, other calls of the same plug-in are refused as busy.
    pub fn begin(&mut self, id: &str, request: Value, lent: Vec<PathBuf>) -> Result<PendingCall> {
        self.begin_with_dirs(id, request, lent, Vec::new())
    }

    /// [`Manager::begin`] with folders lent to the call for reading.
    pub fn begin_with_dirs(&mut self, id: &str, request: Value, lent: Vec<PathBuf>, lent_dirs: Vec<PathBuf>) -> Result<PendingCall> {
        self.begin_as(id, request, Lent { files: lent, dirs: lent_dirs, ..Lent::default() }, None)
    }

    /// [`Manager::begin`] with files lent to the call for reading only (never rewritten).
    pub fn begin_reading(&mut self, id: &str, request: Value, read: Vec<PathBuf>) -> Result<PendingCall> {
        self.begin_as(id, request, Lent { read, ..Lent::default() }, None)
    }

    /// [`Manager::begin_with_dirs`]; `lent`: what is lent to the call; `job`: the call is a job
    /// with this label (named in the error other calls of the plug-in get while it runs).
    fn begin_as(&mut self, id: &str, request: Value, lent: Lent, job: Option<&str>) -> Result<PendingCall> {
        let Lent { files: lent, read: lent_read, dirs: lent_dirs, write_dirs: lent_dirs_rw } = lent;
        let library = self.library.clone();
        let dir = self.dir.clone();
        let Some(p) = self.plugins.get_mut(id) else { return Err(not_loaded_error(&self.failed, id)) };
        if !p.enabled {
            return Err(Error::Disabled(id.into()));
        }
        if let Some(why) = &p.busy {
            return Err(Error::Busy(id.into(), why.clone()));
        }
        if p.store.is_none() {
            let (store, note) = open_store(dir.as_deref(), id)?;
            p.store = Some(store);
            if let Some(note) = note {
                p.push_log(note);
            }
        }
        if let Some(store) = p.store.as_mut() {
            scope(store, &library);
        }
        p.share_effective();
        let perms = p.live.clone();
        let askable = p.plugin.manifest().permissions.without_refused(|f| p.refused.iter().any(|(r, _)| r == f));
        let denied = p.denied.iter().map(|d| d.request.clone()).collect();
        let plugin = p.plugin.clone();
        let store = p.store.take().unwrap_or_default();
        let settings = p.settings.clone();
        let data_gone = p.data_gone.clone();
        let seen_secrets = p.seen_secrets.clone();
        let background = p.background.clone();
        p.busy = Some(match job {
            Some(label) => format!("its job \"{label}\" is running; wait for it to end, or stop it in the activity stack"),
            None => "an earlier call of it is still running (an export's hooks, or a program's end)".into(),
        });
        // the host builds every request, so a plug-in can't make its prepare step anything else
        let read_only = matches!(request.get("hook").and_then(Value::as_str), Some("command.prepare" | "settings.prepare"));
        Ok(PendingCall {
            id: id.to_string(),
            plugin,
            perms,
            store,
            settings,
            data_gone,
            seen_secrets,
            request,
            lent,
            lent_read,
            lent_dirs,
            lent_dirs_rw,
            runs_root: self.runs_root.clone(),
            read_only,
            job: job.map(str::to_string),
            slice: false,
            askable,
            denied,
            asking: false,
            needs: Vec::new(),
            background,
            background_changed: false,
        })
    }

    /// The `program.end` call for a run of plug-in `id` ([`crate::programs`]): `{"hook": "program.end",
    /// "run", "program", "status", "code", "tmpDir"}` (`code`: the program's exit code, null when
    /// unknown), with the run's folder lent for reading. Run it like any [`Manager::begin`] call,
    /// then delete the folder once the program has exited too.
    pub fn program_end_call(
        &mut self,
        id: &str,
        run: &str,
        program: &str,
        status: crate::EndStatus,
        code: Option<i32>,
        dir: &Path,
    ) -> Result<PendingCall> {
        let req = json!({"hook": "program.end", "run": run, "program": program, "status": status.as_str(), "code": code, "tmpDir": crate::paths::shown(dir)});
        self.begin_with_dirs(id, req, Vec::new(), vec![dir.to_path_buf()])
    }

    /// Stops plug-in `id`'s watch (`timer`: timer) `name`, as the user's Stop in the Plug-in Manager
    /// does: whether it was there. Saved at once.
    pub fn stop_background(&mut self, id: &str, timer: bool, name: &str) -> Result<bool> {
        let p = self.plugins.get_mut(id).ok_or_else(|| Error::NotFound(id.into()))?;
        let stopped = p.background.lock().unwrap_or_else(PoisonError::into_inner).stop(timer, name);
        if stopped {
            p.push_log(format!("{} {name:?} stopped by the user", if timer { "timer" } else { "watch" }));
            self.save()?;
        }
        Ok(stopped)
    }

    /// What should run in the background now ([`crate::background`]): per enabled plug-in, its
    /// watches whose folder it may read and that declare the `watch` hook, and its timers when it
    /// declares the `timer` hook. Plug-ins with nothing to run are left out. Looks at the
    /// filesystem: a caller holding a lock others wait on takes [`Manager::background_candidates`]
    /// under it and checks them after.
    pub fn background_plan(&self) -> Vec<Planned> {
        self.background_candidates().into_iter().filter_map(crate::background::Candidate::checked).collect()
    }

    /// [`Manager::background_plan`] before the folders are checked, without touching the
    /// filesystem.
    pub fn background_candidates(&self) -> Vec<Candidate> {
        self.plugins
            .iter()
            .filter_map(|(id, p)| {
                let b = p.background();
                let watches = if p.watch_hook_state() == "active" { b.watches } else { Vec::new() };
                let timers = if p.timer_state() == "active" { b.timers } else { Vec::new() };
                let planned = Planned { plugin: id.clone(), plugin_name: p.plugin.manifest().name.clone(), watches, timers };
                (!planned.watches.is_empty() || !planned.timers.is_empty()).then(|| Candidate { planned, perms: p.effective() })
            })
            .collect()
    }

    /// The `watch` call for plug-in `id`'s watch `watch`: `{"hook": "watch", "watch", "path",
    /// "files": [{path, size}]}` (at most [`crate::background::MAX_WATCH_FILES`]; `path`: the
    /// watched folder), the files lent for reading. Refused when the watch is no longer the
    /// plug-in's, it doesn't declare the hook, or it may no longer read the folder where it leads
    /// now. Only regular files (not links) whose real place is inside that folder now, with a
    /// name in UTF-8, are lent and listed (by that real place), so a file swapped for a link after
    /// the folder was looked at, or one left from a folder the watch no longer has, is never lent;
    /// refused when none is left.
    pub fn watch_call(&mut self, id: &str, watch: &str, files: &[(PathBuf, u64)]) -> Result<PendingCall> {
        let p = self.plugins.get(id).ok_or_else(|| Error::NotFound(id.into()))?;
        if !p.plugin.manifest().hooks.watch {
            return Err(Error::Params(format!("plug-in {id} has no watch hook (`hooks.watch`)")));
        }
        let spec = p.background().watches.into_iter().find(|w| w.id == watch);
        let spec = spec.ok_or_else(|| Error::Params(format!("plug-in {id} no longer watches {watch:?}")))?;
        // where the folder leads now, which must still be the plug-in's to read
        let root = p.effective().check_path(&spec.path, false, &[]).map_err(|e| Error::Params(format!("plug-in {id}: watch {watch:?}: {e}")))?;
        let files = files.get(..crate::background::MAX_WATCH_FILES).unwrap_or(files);
        let lent: Vec<(PathBuf, String, u64)> = files.iter().filter_map(|(f, size)| confined(f, &root).map(|(real, s)| (real, s, *size))).collect();
        if lent.is_empty() {
            return Err(Error::Params(format!("plug-in {id}: watch {watch:?}: none of its files is still a file inside {}", spec.path)));
        }
        let list: Vec<Value> = lent.iter().map(|(_, path, size)| json!({"path": path, "size": size})).collect();
        let req = json!({"hook": "watch", "watch": watch, "path": spec.path, "files": list});
        self.begin_as(id, req, Lent { read: lent.into_iter().map(|(f, _, _)| f).collect(), ..Lent::default() }, None)
    }

    /// The `timer` call for plug-in `id`'s timer `timer`: `{"hook": "timer", "timer",
    /// "everySeconds"}`. Refused when the timer is no longer the plug-in's, or it doesn't declare
    /// the hook.
    pub fn timer_call(&mut self, id: &str, timer: &str) -> Result<PendingCall> {
        let p = self.plugins.get(id).ok_or_else(|| Error::NotFound(id.into()))?;
        if !p.plugin.manifest().hooks.timer {
            return Err(Error::Params(format!("plug-in {id} has no timer hook (`hooks.timer`)")));
        }
        let spec = p.background().timers.into_iter().find(|t| t.id == timer);
        let spec = spec.ok_or_else(|| Error::Params(format!("plug-in {id} no longer runs timer {timer:?}")))?;
        let req = json!({"hook": "timer", "timer": timer, "everySeconds": spec.every_seconds});
        self.begin_as(id, req, Lent::default(), None)
    }

    /// One slice of work plug-in `id` queued with `job.spawn`: `request` is the handler's request
    /// (`{"hook": "job", "label", "state"}`; for the next slice, with the `state` its last reply
    /// gave in `{continue: state}`). It runs as a job named `label` ([`PendingCall::run_with`]),
    /// one call only: the host ends it with [`Manager::end`] and begins the next, so the plug-in's
    /// hooks get in between. Refused when the plug-in has no job handler (`hooks.job`) or the
    /// request is larger than a message may be.
    pub fn begin_spawned(&mut self, id: &str, label: &str, request: Value) -> Result<PendingCall> {
        let p = self.plugins.get(id).ok_or_else(|| Error::NotFound(id.into()))?;
        if !p.plugin.manifest().hooks.job {
            return Err(Error::Params(format!("plug-in {id} has no job handler (`hooks.job`)")));
        }
        let max = p.plugin.limits().max_message_bytes;
        let size = serde_json::to_vec(&request).map_or(usize::MAX, |b| b.len());
        if size > max {
            return Err(Error::Limit(format!(
                "message size: with its state the job's next call would be {size} bytes, more than the {max} a message may have"
            )));
        }
        let mut call = self.begin_as(id, request, Lent::default(), Some(label))?;
        call.slice = true;
        Ok(call)
    }

    /// Whether plug-in `id` is running a call now (a hook, a command, a job's slice).
    pub fn is_busy(&self, id: &str) -> bool {
        self.plugins.get(id).is_some_and(|p| p.busy.is_some())
    }

    /// Hands a call from [`Manager::begin`] back with how it went (`None`: it never ran, e.g.
    /// cancelled): its data is saved and returned to the plug-in, its log lines kept.
    pub fn end(&mut self, call: PendingCall, outcome: Option<crate::Outcome>) -> Result<Value> {
        let PendingCall { id, mut store, request, data_gone, background_changed, .. } = call;
        // removed with its data meanwhile (and maybe installed again): its store is not saved or kept
        let gone = data_gone.load(Ordering::SeqCst);
        let saved = if gone { Ok(()) } else { store.save() };
        // uninstalled meanwhile: nothing to hand back to
        let Some(p) = self.plugins.get_mut(&id).filter(|_| !gone) else {
            saved?;
            return outcome.map_or_else(|| Err(Error::NotFound(id.clone())), |o| o.value);
        };
        p.store = Some(store);
        p.busy = None;
        // the watches and timers it started or stopped are kept for the next start
        let unsaved = if background_changed { self.save().err() } else { None };
        let Some(p) = self.plugins.get_mut(&id) else { return Err(Error::NotFound(id)) };
        if let Some(e) = unsaved {
            // the call already answered that they started: the plug-in's log, not only the app's, says they won't resume
            log::warn!("plug-in {id}: its background work couldn't be saved to plugins.json: {e}");
            p.push_log(format!("its watches and timers couldn't be saved to plugins.json ({e}): they stop when the app quits"));
        }
        let Some(outcome) = outcome else {
            saved?;
            return Err(Error::Failed("cancelled".into()));
        };
        let what = request.get("hook").and_then(Value::as_str).unwrap_or("call");
        for l in outcome.logs {
            p.push_line(l);
        }
        match &outcome.value {
            Err(Error::Cancelled) => p.push_log(format!("{what} cancelled")),
            Err(e) => p.push_log(format!("{what} failed: {e}")),
            Ok(_) => {}
        }
        saved?;
        outcome.value
    }

    /// The calls an export makes, in order: each enabled export hook (`hook: "export"`) on the
    /// written files `[{path, photo?}]`, then the export destination `(plugin, destination, args)`
    /// when one is named. Each is `(plugin id, destination id for the destination call, its
    /// request and lent files or why it can't be made)`; nothing runs.
    #[allow(clippy::type_complexity)]
    pub fn export_calls(
        &mut self,
        files: &[Value],
        destination: Option<(&str, &str, &Value)>,
    ) -> Vec<(String, Option<String>, Result<(Value, Vec<PathBuf>)>)> {
        let files: Vec<&Value> = files.iter().filter(|f| f.get("path").and_then(Value::as_str).is_some()).take(MAX_BATCH).collect();
        let lent: Vec<PathBuf> = files.iter().filter_map(|f| f.get("path").and_then(Value::as_str)).map(PathBuf::from).collect();
        let mut out: Vec<_> = self
            .with_hook(|m| m.hooks.export)
            .into_iter()
            .map(|id| (id, None, Ok((json!({"hook": "export", "files": files}), lent.clone()))))
            .collect();
        if let Some((id, dest, args)) = destination {
            let req = self.destination_request(id, dest, args, &files);
            out.push((id.to_string(), Some(dest.to_string()), req.map(|r| (r, lent.clone()))));
        }
        out
    }

    /// Whether any enabled plug-in's manifest satisfies `f` (nothing runs).
    pub fn any_hook(&self, f: impl Fn(&crate::Manifest) -> bool) -> bool {
        !self.with_hook(f).is_empty()
    }

    /// The enabled plug-ins with the `beforeImport` hook, in the order they are asked (install order).
    pub fn before_import_plugins(&self) -> Vec<String> {
        self.with_hook(|m| m.hooks.before_import)
    }

    /// The before-import call for one file: the first enabled plug-in with the `beforeImport`
    /// hook ([`Manager::before_import_plugins`]) is asked `{"hook": "beforeImport", "path",
    /// "size", "source", "mode": "add", "attended": true}`, with the file lent for reading. `None` when there is no
    /// such plug-in; nothing runs. An import asks each of them in turn with
    /// [`Manager::before_import_call_for`].
    pub fn before_import_call(&mut self, path: &str, size: u64, source: &Value) -> Option<Result<PendingCall>> {
        let id = self.before_import_plugins().into_iter().next()?;
        Some(self.before_import_call_for(
            &id,
            &BeforeImportAsk { path, original: path, size, source, tmp_dir: None, mode: "add", attended: true, previous: None },
        ))
    }

    /// The before-import call of plug-in `id` for one file ([`BeforeImportAsk`]): `{"hook":
    /// "beforeImport", "path", "size", "source", "mode", "attended", "tmpDir"?, "original"?,
    /// "previous"?}`
    /// (`original` when an earlier plug-in replaced the file, `previous` once one was asked). The
    /// file and the original are lent for reading only; `tmpDir` is lent for reading and writing
    /// below it. Nothing runs.
    pub fn before_import_call_for(&mut self, id: &str, ask: &BeforeImportAsk) -> Result<PendingCall> {
        let mut req =
            json!({"hook": "beforeImport", "path": ask.path, "size": ask.size, "source": ask.source, "mode": ask.mode, "attended": ask.attended});
        let mut read = vec![PathBuf::from(ask.path)];
        if ask.original != ask.path {
            req["original"] = json!(ask.original);
            read.push(PathBuf::from(ask.original));
        }
        let mut write_dirs = Vec::new();
        if let Some(d) = ask.tmp_dir {
            // plain: plug-ins join names to it with `/`
            req["tmpDir"] = json!(crate::paths::shown(d));
            write_dirs.push(d.to_path_buf());
        }
        if let Some(p) = &ask.previous {
            req["previous"] = p.clone();
        }
        // lent for reading only: the hook may read the file, never rewrite it
        self.begin_as(id, req, Lent { read, write_dirs, ..Lent::default() }, None)
    }

    /// The after-import calls for one committed batch: each enabled plug-in with the
    /// `afterImport` hook gets `{"hook": "afterImport", "photos": [photo.inspect JSON],
    /// "source"}`. One `(plugin id, its call or why it can't be made)` per plug-in; nothing runs.
    #[allow(clippy::type_complexity)]
    pub fn after_import_calls(&mut self, imported: &[Value], source: &Value) -> Vec<(String, Result<PendingCall>)> {
        self.after_import_calls_lending(imported, source, &[])
    }

    /// [`Manager::after_import_calls`] with `read` (the imported files, where they came from, their
    /// sidecars and companions) lent to each call for reading.
    #[allow(clippy::type_complexity)]
    pub fn after_import_calls_lending(&mut self, imported: &[Value], source: &Value, read: &[PathBuf]) -> Vec<(String, Result<PendingCall>)> {
        self.after_import_plugins()
            .into_iter()
            .map(|id| {
                let call = self.after_import_call_for(&id, imported, source, read);
                (id, call)
            })
            .collect()
    }

    /// The enabled plug-ins with the `afterImport` hook, in the order they are told.
    pub fn after_import_plugins(&self) -> Vec<String> {
        self.with_hook(|m| m.hooks.after_import)
    }

    /// The after-import call of plug-in `id` for one committed batch (see
    /// [`Manager::after_import_calls_lending`]); nothing runs.
    pub fn after_import_call_for(&mut self, id: &str, imported: &[Value], source: &Value, read: &[PathBuf]) -> Result<PendingCall> {
        let req = json!({"hook": "afterImport", "photos": imported, "source": source});
        self.begin_as(id, req, Lent { read: read.to_vec(), ..Lent::default() }, None)
    }

    /// The destination's request; `args` given (not null) are remembered for its dialog.
    fn destination_request(&mut self, id: &str, destination: &str, args: &Value, files: &[&Value]) -> Result<Value> {
        let p = self.plugins.get(id).ok_or_else(|| Error::NotFound(id.into()))?;
        let decl = p
            .plugin
            .manifest()
            .destination(destination)
            .ok_or_else(|| Error::Params(format!("plug-in {id} has no export destination {destination:?}")))?;
        let checked = dialog_args(&decl.dialog, args)?;
        if !args.is_null() {
            let fields = decl.dialog.clone();
            self.remember(id, &destination_scope(destination), &fields, &checked);
        }
        Ok(json!({"hook": "export.destination", "destination": destination, "args": checked, "files": files}))
    }

    /// Keeps the values a dialog ran with; a failure to save them only goes to the plug-in's log.
    fn remember(&mut self, id: &str, scope: &str, fields: &[Field], args: &Value) {
        let Some(p) = self.plugins.get_mut(id) else { return };
        let r = {
            let mut s = p.settings();
            s.remember(scope, fields, args).and_then(|_| s.save())
        };
        if let Err(e) = r {
            log::warn!("plug-in {id}: remembering dialog values: {e}");
            p.push_log(format!("remembering dialog values: {e}"));
        }
    }

    /// The values a command's dialog opens with: per field, what it last ran with (when the field
    /// remembers and still takes it), else its default. `fields`: the dialog as prepared.
    pub fn command_values(&self, id: &str, command: &str, fields: &[Field]) -> serde_json::Map<String, Value> {
        self.plugins.get(id).map(|p| p.settings().dialog_values(&command_scope(command), fields)).unwrap_or_default()
    }

    /// The values an export destination's dialog opens with (see [`Manager::command_values`]).
    pub fn destination_values(&self, id: &str, destination: &str) -> serde_json::Map<String, Value> {
        let Some(p) = self.plugins.get(id) else { return Default::default() };
        let Some(d) = p.plugin.manifest().destination(destination) else { return Default::default() };
        p.settings().dialog_values(&destination_scope(destination), &d.dialog)
    }

    /// Asks plug-in `id` how to run `command` on `selection` (`{"hook": "command.prepare"}`) when
    /// the command declares `prepare`; otherwise its dialog as declared. A prepare step that fails
    /// (traps, runs out of budget, is disabled or busy, answers something invalid) is logged and
    /// gives the declared dialog with the error, or the error when that dialog can't be shown (a
    /// choice whose options only the plug-in can give).
    pub fn prepare_command(&mut self, id: &str, command: &str, selection: &[String], host: &mut dyn HostApi) -> Result<Prepared> {
        self.prepare_command_from(id, command, selection, &Value::Null, host)
    }

    /// [`Manager::prepare_command`] for a command started from `source`, the Library source the
    /// user was in (`{kind, id?, name?, path?}`; null: none), which the request carries.
    pub fn prepare_command_from(
        &mut self,
        id: &str,
        command: &str,
        selection: &[String],
        source: &Value,
        host: &mut dyn HostApi,
    ) -> Result<Prepared> {
        self.prepare_from(id, command, selection, source, host, None)
    }

    /// [`Manager::prepare_command_from`] for a command the user started, with the user at the app
    /// ([`PendingCall::ask_user`]): what the prepare step was refused that the user was never
    /// asked about is added to `needs` (each once), for the host to ask once it ends.
    pub fn prepare_command_asking(
        &mut self,
        id: &str,
        command: &str,
        selection: &[String],
        source: &Value,
        host: &mut dyn HostApi,
        needs: &mut Vec<Request>,
    ) -> Result<Prepared> {
        self.prepare_from(id, command, selection, source, host, Some(needs))
    }

    fn prepare_from(
        &mut self,
        id: &str,
        command: &str,
        selection: &[String],
        source: &Value,
        host: &mut dyn HostApi,
        needs: Option<&mut Vec<Request>>,
    ) -> Result<Prepared> {
        let p = self.plugins.get(id).ok_or_else(|| not_loaded_error(&self.failed, id))?;
        let decl = p.plugin.manifest().command(command).ok_or_else(|| Error::Params(format!("plug-in {id} has no command {command:?}")))?.clone();
        if !decl.prepare {
            return Ok(Prepared::Dialog { fields: decl.dialog, error: None });
        }
        let mut req = json!({"hook": "command.prepare", "command": command, "selection": cap(selection)});
        if !source.is_null() {
            req["source"] = source.clone();
        }
        let answer = self.begin(id, req, Vec::new()).and_then(|mut call| {
            if needs.is_some() {
                call.ask_user();
            }
            let outcome = call.run(host);
            if let Some(needs) = needs {
                for r in call.take_needs() {
                    if !needs.contains(&r) {
                        needs.push(r);
                    }
                }
            }
            self.end(call, Some(outcome))
        });
        let answer = answer.and_then(|v| {
            prepared_answer(&decl.dialog, &v).map_err(|e| {
                // invoke logged failed calls; an answer that doesn't fit is logged here
                if let Some(p) = self.plugins.get_mut(id) {
                    p.push_log(format!("command.prepare: {e}"));
                }
                Error::Failed(format!("command.prepare: {e}"))
            })
        });
        match answer {
            Ok(a) => Ok(a),
            Err(e) if decl.dialog.iter().any(Field::options_at_run_time) => Err(e),
            Err(e) => Ok(Prepared::Dialog { fields: decl.dialog, error: Some(e.to_string()) }),
        }
    }

    /// Runs a plug-in's menu command: `args` are checked against its dialog, `selection` are the
    /// selected photo ids. Args given (not null) are remembered for the dialog.
    ///
    /// A command with `prepare` is asked first ([`Manager::prepare_command`]): a message comes back
    /// as `{message, ran: false}` and nothing runs; with the arguments it gave, it runs with those
    /// when `args` is null; with a dialog, `args` are checked against the fields as prepared.
    pub fn run_command(&mut self, id: &str, command: &str, args: &Value, selection: &[String], host: &mut dyn HostApi) -> Result<Value> {
        self.run_command_from(id, command, args, selection, &Value::Null, host)
    }

    /// [`Manager::run_command`] for a command started from `source` (see
    /// [`Manager::prepare_command_from`]): its prepare step and the command get it. A job runs to
    /// its end here, with nobody watching ([`Manager::begin_command`] runs one on a worker).
    pub fn run_command_from(
        &mut self,
        id: &str,
        command: &str,
        args: &Value,
        selection: &[String],
        source: &Value,
        host: &mut dyn HostApi,
    ) -> Result<Value> {
        match self.begin_command(id, command, args, selection, source, host)? {
            Begun::Message(m) => Ok(json!({"message": m, "ran": false})),
            Begun::Call(mut call) => {
                let outcome = call.run(host);
                self.end(*call, Some(outcome))
            }
        }
    }

    /// Prepares a run of plug-in `id`'s `command` as [`Manager::run_command_from`] does (its
    /// prepare step runs here, through `host`), and hands back the call to run without the manager
    /// ([`PendingCall::run_with`], e.g. a job on a worker), then [`Manager::end`]. A job is named
    /// by its command's label in the error other calls of the plug-in get until then.
    pub fn begin_command(
        &mut self,
        id: &str,
        command: &str,
        args: &Value,
        selection: &[String],
        source: &Value,
        host: &mut dyn HostApi,
    ) -> Result<Begun> {
        let p = self.plugins.get(id).ok_or_else(|| not_loaded_error(&self.failed, id))?;
        let decl = p.plugin.manifest().command(command).ok_or_else(|| Error::Params(format!("plug-in {id} has no command {command:?}")))?;
        let declared = decl.dialog.clone();
        let job = decl.job.then(|| decl.label.clone());
        let (fields, checked) = match self.prepare_command_from(id, command, selection, source, host)? {
            Prepared::Message(m) => return Ok(Begun::Message(m)),
            Prepared::Run(given) if args.is_null() => (declared, given),
            Prepared::Run(_) => {
                let a = dialog_args(&declared, args)?;
                (declared, a)
            }
            // the prepare step failed: run only with arguments someone chose, never on defaults
            Prepared::Dialog { error: Some(e), .. } if args.is_null() => return Err(Error::Failed(e)),
            Prepared::Dialog { fields, .. } => {
                let a = dialog_args(&fields, args)?;
                (fields, a)
            }
        };
        if !args.is_null() {
            self.remember(id, &command_scope(command), &fields, &checked);
        }
        let mut req = json!({"hook": "command", "command": command, "args": checked, "selection": cap(selection)});
        if !source.is_null() {
            req["source"] = source.clone();
        }
        self.begin_as(id, req, Lent::default(), job.as_deref()).map(|c| Begun::Call(Box::new(c)))
    }

    /// Plug-in `id`'s settings fields and values: the manifest's fields, prepared by the
    /// `settings.prepare` hook when one of them declares `prepare` (a failure is logged and gives
    /// the declared fields, with the error), and per field its value (the stored one when the field
    /// as prepared takes it, else its default).
    pub fn settings(&mut self, id: &str, host: &mut dyn HostApi) -> Result<SettingsView> {
        let (fields, error) = self.prepare_settings(id, host)?;
        let p = self.plugins.get(id).ok_or_else(|| Error::NotFound(id.into()))?;
        let values = p.settings().values(&fields);
        Ok(SettingsView { fields, values, error })
    }

    fn prepare_settings(&mut self, id: &str, host: &mut dyn HostApi) -> Result<(Vec<Field>, Option<String>)> {
        let p = self.plugins.get(id).ok_or_else(|| Error::NotFound(id.into()))?;
        let declared = p.plugin.manifest().settings.clone();
        if !declared.iter().any(|f| f.prepare) {
            return Ok((declared, None));
        }
        let answer = self.invoke(id, &json!({"hook": "settings.prepare"}), host, &[]).and_then(|v| {
            prepared_settings(&declared, &v).map_err(|e| {
                if let Some(p) = self.plugins.get_mut(id) {
                    p.push_log(format!("settings.prepare: {e}"));
                }
                Error::Failed(format!("settings.prepare: {e}"))
            })
        });
        Ok(match answer {
            Ok(fields) => (fields, None),
            Err(e) => (declared, Some(e.to_string())),
        })
    }

    /// Changes plug-in `id`'s settings (`values`: key → value, `null` back to the default). Every
    /// value is checked against its field (as prepared, see [`Manager::settings`]) before any is
    /// kept: an unknown key or a value that doesn't fit refuses them all. Returns the settings now.
    pub fn set_settings(&mut self, id: &str, values: &Value, host: &mut dyn HostApi) -> Result<serde_json::Map<String, Value>> {
        let values = values.as_object().ok_or_else(|| Error::Params("values must be an object {key: value}".into()))?;
        let (fields, _) = self.prepare_settings(id, host)?;
        let mut checked = Vec::with_capacity(values.len());
        for (k, v) in values {
            let f = fields.iter().find(|f| f.key == *k).ok_or_else(|| Error::Params(format!("plug-in {id} has no setting {k:?}")))?;
            // choosing grants: the user does it on the plug-in's Settings page (clearing is fine)
            if f.settings_only() && (!v.is_null() || f.kind == crate::FieldKind::Secret) {
                return Err(Error::Params(format!("{k:?} is {}", user_only(f))));
            }
            // a choice whose options weren't given (the prepare step failed) shows "" while unset:
            // saving the page then keeps it unset rather than refusing every other value
            let unset = v.is_null() || (f.options_at_run_time() && v.as_str() == Some(""));
            checked.push((k.clone(), if unset { None } else { Some(f.coerce(v).map_err(Error::Params)?) }));
        }
        let p = self.plugins.get_mut(id).ok_or_else(|| Error::NotFound(id.into()))?;
        let mut s = p.settings();
        let before: Vec<(String, Option<Value>)> = checked.iter().map(|(k, _)| (k.clone(), s.stored(k))).collect();
        let revision = s.revision();
        for (k, v) in checked {
            if let Err(e) = s.set(&k, v) {
                // all or nothing: put back what this call changed (and its revision: nothing changed)
                for (k, v) in before {
                    let _ = s.set(&k, v);
                }
                s.rewind(revision);
                return Err(e);
            }
        }
        s.save()?;
        let values = s.values(&fields);
        drop(s);
        // a folder or host cleared takes back what it granted
        let requested = p.requested();
        let refused = self.refused_roots(&requested);
        let p = self.plugins.get_mut(id).ok_or_else(|| Error::NotFound(id.into()))?;
        p.refused = refused;
        let forgot = p.forget_unreachable_trust();
        p.share_effective();
        if forgot {
            self.save()?;
        }
        Ok(values)
    }

    /// Runs every enabled export hook on the exported files `[{path, photo?}]`. Each hook may read
    /// and rewrite those files (lent for the call). Returns one result per plug-in; a failing
    /// hook doesn't stop the others.
    pub fn post_export(&mut self, files: &[Value], host: &mut dyn HostApi) -> Vec<Value> {
        let lent: Vec<PathBuf> = files.iter().filter_map(|f| f.get("path").and_then(Value::as_str)).map(PathBuf::from).take(MAX_BATCH).collect();
        let ids = self.with_hook(|m| m.hooks.export);
        let req = json!({"hook": "export", "files": files.iter().take(MAX_BATCH).collect::<Vec<_>>()});
        ids.into_iter().map(|id| outcome(&id, self.invoke(&id, &req, host, &lent))).collect()
    }

    /// Asks every enabled metadata provider about `photos` (photo JSON, as `photo.inspect`
    /// returns it). Each result is `{plugin, ok: {suggestions: [{photo, fields?, keywords?}]}}`
    /// or `{plugin, error}`; nothing is written.
    pub fn suggest_metadata(&mut self, photos: &[Value], host: &mut dyn HostApi) -> Vec<Value> {
        let ids = self.with_hook(|m| m.hooks.metadata);
        let req = json!({"hook": "metadata", "photos": photos.iter().take(MAX_BATCH).collect::<Vec<_>>()});
        ids.into_iter().map(|id| outcome(&id, self.invoke(&id, &req, host, &[]))).collect()
    }

    /// Enabled plug-ins' export destinations: `(plugin id, destination)`.
    pub fn export_destinations(&self) -> Vec<(String, crate::DestinationDecl)> {
        self.plugins
            .values()
            .filter(|p| p.enabled)
            .flat_map(|p| p.plugin.manifest().export_destinations.iter().map(|d| (p.plugin.id().to_string(), d.clone())))
            .collect()
    }

    /// Hands exported files `[{path, photo?}]` to a plug-in's export destination. `args` are
    /// checked against the destination's dialog; the files are lent to the call.
    pub fn export_to(&mut self, id: &str, destination: &str, args: &Value, files: &[Value], host: &mut dyn HostApi) -> Result<Value> {
        let files: Vec<&Value> = files.iter().filter(|f| f.get("path").and_then(Value::as_str).is_some()).take(MAX_BATCH).collect();
        let lent: Vec<PathBuf> = files.iter().filter_map(|f| f.get("path").and_then(Value::as_str)).map(PathBuf::from).collect();
        let req = self.destination_request(id, destination, args, &files)?;
        self.invoke(id, &req, host, &lent)
    }

    fn store_mut(&mut self, id: &str) -> Result<&mut Installed> {
        let library = self.library.clone();
        let dir = self.dir.clone();
        let p = self.plugins.get_mut(id).ok_or_else(|| Error::NotFound(id.into()))?;
        // its data is lent to a call running elsewhere: opening it again would fork it
        if let Some(why) = &p.busy {
            return Err(Error::Busy(id.into(), why.clone()));
        }
        if p.store.is_none() {
            let (store, note) = open_store(dir.as_deref(), id)?;
            p.store = Some(store);
            if let Some(note) = note {
                p.push_log(note);
            }
        }
        if let Some(store) = p.store.as_mut() {
            scope(store, &library);
        }
        Ok(p)
    }

    /// The custom metadata fields of every enabled plug-in, with their values for `photo`
    /// (from each plug-in's namespace; no plug-in code runs). A plug-in whose data can't be read
    /// is listed with an `error`.
    pub fn metadata_fields(&mut self, photo: &str) -> Vec<Value> {
        let ids: Vec<String> = self.with_hook(|m| !m.metadata_fields.is_empty());
        let mut out = Vec::new();
        for id in ids {
            let r = self.store_mut(&id).map(|p| {
                let data = p.store.as_ref().map(|s| s.get(photo)).unwrap_or(Value::Null);
                let m = p.plugin.manifest();
                let fields: Vec<Value> = m
                    .metadata_fields
                    .iter()
                    .map(|f| {
                        let mut v = serde_json::to_value(f).unwrap_or(Value::Null);
                        // a stored value the field no longer accepts shows as empty
                        v["value"] = data.get(&f.key).and_then(|x| f.as_field().coerce(x).ok()).unwrap_or(Value::Null);
                        v
                    })
                    .collect();
                json!({"plugin": m.id, "pluginName": m.name, "fields": fields})
            });
            out.push(r.unwrap_or_else(|e| json!({"plugin": id, "error": e.to_string()})));
        }
        out
    }

    /// Every enabled plug-in's custom metadata field values, by photo: `photo → {"<plug-in>/<key>": value}`
    /// (values the field accepts; empty ones left out). A plug-in whose data can't be read (or that is
    /// busy) is skipped and named in the second list.
    pub fn field_values(&mut self) -> (BTreeMap<String, BTreeMap<String, Value>>, Vec<String>) {
        let ids: Vec<String> = self.with_hook(|m| !m.metadata_fields.is_empty());
        let mut out: BTreeMap<String, BTreeMap<String, Value>> = BTreeMap::new();
        let mut skipped = Vec::new();
        for id in ids {
            let Ok(p) = self.store_mut(&id) else {
                skipped.push(id);
                continue;
            };
            let Some(store) = p.store.as_ref() else {
                skipped.push(id);
                continue;
            };
            let fields = &p.plugin.manifest().metadata_fields;
            for photo in store.photos() {
                let data = store.get(&photo);
                for f in fields {
                    if let Some(v) = data.get(&f.key).and_then(|x| f.as_field().coerce(x).ok()).filter(|v| !v.is_null()) {
                        out.entry(photo.clone()).or_default().insert(format!("{id}/{}", f.key), v);
                    }
                }
            }
        }
        (out, skipped)
    }

    /// Sets (or with `null`, clears) a custom metadata field the user edited. Read-only fields
    /// and values the field doesn't accept are refused.
    pub fn set_metadata_field(&mut self, id: &str, photo: &str, key: &str, value: &Value) -> Result<Value> {
        let p = self.plugins.get(id).ok_or_else(|| Error::NotFound(id.into()))?;
        if !p.enabled {
            return Err(Error::Disabled(id.into()));
        }
        let f = p.plugin.manifest().metadata_field(key).ok_or_else(|| Error::Params(format!("plug-in {id} has no metadata field {key:?}")))?;
        if f.read_only {
            return Err(Error::Params(format!("metadata field {key:?} is read-only")));
        }
        let v = if value.is_null() { Value::Null } else { f.as_field().coerce(value).map_err(Error::Params)? };
        let p = self.store_mut(id)?;
        let store = p.store.get_or_insert_with(NamespaceStore::in_memory);
        store.set(photo, key, v.clone()).map_err(Error::Params)?;
        store.save()?;
        Ok(v)
    }

    /// Restore a metadata field value read from an XMP sidecar (`text`, as the sidecar writes it) into
    /// plug-in `id`'s namespace for `photo`. Unlike [`Manager::set_metadata_field`] read-only fields
    /// are restored too (the plug-in set them). `Ok(false)`: nothing to do (no such plug-in or field,
    /// disabled, or the value is already there); a value the field doesn't take is an error.
    pub fn restore_metadata_field(&mut self, id: &str, photo: &str, key: &str, text: &str) -> Result<bool> {
        let Some(p) = self.plugins.get(id).filter(|p| p.enabled) else { return Ok(false) };
        let Some(f) = p.plugin.manifest().metadata_field(key) else { return Ok(false) };
        let v = f.as_field().from_text(text).map_err(Error::Params)?;
        let p = self.store_mut(id)?;
        let store = p.store.get_or_insert_with(NamespaceStore::in_memory);
        if store.get(photo).get(key) == Some(&v) {
            return Ok(false);
        }
        store.set(photo, key, v).map_err(Error::Params)?;
        store.save()?;
        Ok(true)
    }

    /// The enabled plug-ins whose manifest `f` picks, in install order ([`Installed::order`]; ties,
    /// plug-ins installed before the order was kept, by id).
    fn with_hook(&self, f: impl Fn(&crate::Manifest) -> bool) -> Vec<String> {
        let mut picked: Vec<&Installed> = self.plugins.values().filter(|p| p.enabled && f(p.plugin.manifest())).collect();
        // (stable: the map gives them by id)
        picked.sort_by_key(|p| p.order);
        picked.into_iter().map(|p| p.plugin.id().to_string()).collect()
    }

    /// The place the next fresh install takes in the install order: after every plug-in, loaded or
    /// kept.
    fn next_order(&self) -> u64 {
        self.plugins.values().map(|p| p.order).chain(self.kept.values().map(|e| e.order)).max().unwrap_or(0).saturating_add(1)
    }

    /// Enabled plug-ins that provide a publish service: `(plugin id, service)`.
    pub fn publish_services(&self) -> Vec<(String, crate::PublishDecl)> {
        self.plugins
            .values()
            .filter(|p| p.enabled)
            .filter_map(|p| p.plugin.manifest().publish.clone().map(|s| (p.plugin.id().to_string(), s)))
            .collect()
    }
}

/// A `command.prepare` answer, checked: exactly one of `{dialog: {<field key>: {options?, default?}}}`,
/// `{run: args}` (checked against `fields`) or `{message}`.
fn prepared_answer(fields: &[Field], v: &Value) -> std::result::Result<Prepared, String> {
    let o = v.as_object().filter(|o| o.len() == 1).ok_or("the answer must be an object with one of `dialog`, `run` or `message`")?;
    if let Some(m) = o.get("message") {
        let m = m.as_str().ok_or("`message` must be text")?;
        return Ok(Prepared::Message(m.chars().take(MAX_PREPARE_MESSAGE).collect()));
    }
    if let Some(a) = o.get("run") {
        if !a.is_object() {
            return Err("`run` must be an object of arguments".into());
        }
        return dialog_args(fields, a).map(Prepared::Run).map_err(|e| format!("`run`: {e}"));
    }
    let d = o.get("dialog").ok_or("the answer must have one of `dialog`, `run` or `message`")?;
    Ok(Prepared::Dialog { fields: prepare_fields(fields, d, |_| true)?, error: None })
}

/// A `settings.prepare` answer, checked: `{fields: {<key>: {options?, default?}}}` for settings
/// that declare `prepare`.
fn prepared_settings(fields: &[Field], v: &Value) -> std::result::Result<Vec<Field>, String> {
    let o = v.as_object().filter(|o| o.len() == 1).ok_or("the answer must be an object {fields}")?;
    let f = o.get("fields").ok_or("the answer must be an object {fields}")?;
    prepare_fields(fields, f, |f| f.prepare)
}

/// `fields` with the options and defaults in `given` (`{<key>: {options?, default?}}`), each for a
/// field `may` allows. A choice whose options are given at run time must get them.
fn prepare_fields(fields: &[Field], given: &Value, may: impl Fn(&Field) -> bool) -> std::result::Result<Vec<Field>, String> {
    let given = given.as_object().ok_or("expected an object {<field key>: {options?, default?}}")?;
    if let Some(k) = given.keys().find(|k| !fields.iter().any(|f| f.key == **k && may(f))) {
        return Err(format!("no field {:?} to prepare", k.chars().take(64).collect::<String>()));
    }
    fields
        .iter()
        .map(|f| match given.get(&f.key) {
            Some(o) => f.prepared(o),
            None if f.options_at_run_time() && may(f) => Err(format!("`{}`: no options given", f.key)),
            None => Ok(f.clone()),
        })
        .collect()
}

/// Points `store` at `library`; data it claims from before is saved at once, so another library
/// can't claim it on the next start.
fn scope(store: &mut NamespaceStore, library: &str) {
    if store.set_scope(library)
        && let Err(e) = store.save()
    {
        log::warn!("plug-in data: {e}");
    }
}

fn cap(ids: &[String]) -> &[String] {
    ids.get(..MAX_BATCH).unwrap_or(ids)
}

fn outcome(id: &str, r: Result<Value>) -> Value {
    match r {
        Ok(v) => json!({"plugin": id, "ok": v}),
        Err(e) => json!({"plugin": id, "error": e.to_string()}),
    }
}

/// The version of plug-in `id` an update replaced, in `dir`: its module and `{version, settings}`.
fn previous_paths(dir: &Path, id: &str) -> (PathBuf, PathBuf) {
    let d = dir.join("previous");
    (d.join(format!("{id}.wasm")), d.join(format!("{id}.json")))
}

/// The version kept for plug-in `id` in `dir` to go back to: its version, settings (`null`: none
/// kept) and the signer pinned when it was replaced (`None`: kept before signers were recorded).
/// `None`: no version is kept, or it can't be read.
fn read_previous(dir: &Path, id: &str) -> Option<(String, Value, Option<Pin>)> {
    let (module, about) = previous_paths(dir, id);
    if !std::fs::metadata(&module).is_ok_and(|m| m.is_file()) {
        return None;
    }
    let bytes = crate::safe_io::read_capped(&about, MAX_PREVIOUS_BYTES).ok()?;
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    let version = v.get("version")?.as_str()?.to_string();
    Some((version, v.get("settings").cloned().unwrap_or(Value::Null), v.get("signer").map(Pin::read)))
}

/// Keeps `module`, version `version` with `settings` and the signer pinned for it (`pin`), as plug-in
/// `id`'s version to go back to.
fn keep_previous(dir: &Path, id: &str, module: &[u8], version: &str, settings: &Value, pin: &Pin) -> Result<()> {
    let (path, about) = previous_paths(dir, id);
    write_atomic(&path, module)?;
    // compact: the settings may be as large as their own file allows, and must read back
    let text =
        serde_json::to_vec(&json!({"version": version, "settings": settings, "signer": pin.stored()})).map_err(|e| Error::Io(e.to_string()))?;
    write_atomic(&about, &text)
}

/// Deletes plug-in `id`'s version to go back to (what tells it's there first).
fn discard_previous(dir: &Path, id: &str) -> Result<()> {
    let (path, about) = previous_paths(dir, id);
    for f in [about, path] {
        match std::fs::remove_file(&f) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(Error::Io(format!("{}: {e}", f.display()))),
        }
    }
    Ok(())
}

/// Why a module didn't load: `first`, earlier by file name, has its id.
pub fn duplicate_error(first: &str) -> String {
    format!("another module has this id: {first} (the first by file name loads)")
}

/// Reads a module file: a regular file within the size limit (refused before it is read).
pub fn read_module(path: &Path, limits: &Limits) -> Result<Vec<u8>> {
    // (a FIFO or a device named `.wasm` is not opened, and a file that grew past the limit is refused, not cut)
    lcc_readcap::read(path, limits.max_module_bytes as u64).map_err(|e| match e {
        lcc_readcap::ReadError::NotAFile => Error::Io(format!("{} is not a file", path.display())),
        lcc_readcap::ReadError::TooLarge(n) => Error::Module(format!("{} is {} bytes (limit {})", path.display(), n, limits.max_module_bytes)),
        lcc_readcap::ReadError::Io(e) => Error::Io(format!("{}: {e}", path.display())),
    })
}

#[cfg(test)]
mod tests_hostile_reads {
    use super::*;

    #[test]
    fn the_state_file_is_usable_at_its_cap_and_not_past_it_and_missing_is_a_first_run() {
        let dir = lcc_testkit::TempDir::new("lc-plugins-state");
        let file = dir.join("plugins.json");
        assert!(load_state(&dir, 20).1, "no file is a first run");
        let padded = |len: usize| {
            let mut text = String::from("{\"plugins\":{}}");
            text.push_str(&" ".repeat(len - text.len()));
            text
        };
        for (len, usable) in [(19, true), (20, true), (21, false)] {
            std::fs::write(&file, padded(len)).unwrap();
            assert_eq!(load_state(&dir, 20).1, usable, "{len} bytes under a cap of 20");
        }
        std::fs::write(&file, "not json").unwrap();
        assert!(!load_state(&dir, 20).1, "a file that does not parse is never written over");
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert!(!load_state(&dir, 20).1, "a folder in its place");
    }

    #[test]
    fn a_fifo_for_the_state_file_is_not_opened_and_is_not_usable() {
        let dir = lcc_testkit::TempDir::new("lc-plugins-state-fifo");
        if !lcc_testkit::make_fifo(&dir.join("plugins.json")) {
            lcc_testkit::skip!(System, "mkfifo is not available");
            return;
        }
        let d = dir.to_path_buf();
        assert!(!lcc_testkit::within(10, move || load_state(&d, 1000).1).expect("a FIFO must not be opened"));
    }
}

#[cfg(test)]
mod photo_data_tests {
    use super::*;

    /// The data of a plug-in that isn't loaded is changed in its file; what can't be read is said, and the rest go on.
    #[test]
    fn the_data_of_every_plug_in_is_set_aside_loaded_or_not() {
        let dir = lcc_testkit::TempDir::new("lcc-plugin-aside");
        std::fs::create_dir_all(dir.join("data")).unwrap();
        std::fs::write(dir.join("data/a.json"), r#"{"format":2,"libraries":{"L":{"5":{"k":1}}}}"#).unwrap();
        std::fs::write(dir.join("data/b.json"), "not json").unwrap();
        std::fs::write(dir.join("data/notes.txt"), "left alone").unwrap();
        let mut m = Manager::open(dir.path()).unwrap();
        let (moved, failed) = m.set_aside_photo_data("L", 5, "t");
        assert_eq!(moved, 1);
        assert!(failed.len() == 1 && failed[0].starts_with("b.json"), "{failed:?}");
        assert!(std::fs::read_to_string(dir.join("data/a.json")).unwrap().contains("L before-restore t"));
        assert_eq!(m.bring_back_photo_data("L", "t").0, 1);
        assert!(!std::fs::read_to_string(dir.join("data/a.json")).unwrap().contains("before-restore"));
    }
}
