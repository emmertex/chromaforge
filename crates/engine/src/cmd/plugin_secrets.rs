//! Plug-in secrets and the settings only the user sets.
//!
//! - `secrets.get` / `secrets.set` / `secrets.delete` ([`HostApi::secret`](lcc_plugins::HostApi::secret)):
//!   the plug-in's own secrets in the session's secret store ([`Session::secret_store`]: the
//!   system keychain, or the encrypted credentials file once unlocked), under the key
//!   `("plugin:<id>", name)`. Never in `settings/<id>.json`, never in a log. The names it set
//!   (at most [`MAX_SECRET_NAMES`]) are listed in the store too (under [`INDEX`], a name no
//!   plug-in can use), as are the `secret` settings the user typed a value for, so removing the
//!   plug-in deletes every secret it kept, not only its `secret` settings ([`forget`]). A store
//!   that can't be reached then (locked) keeps the plug-in's id in a pending list, and its secrets
//!   are deleted the next time the store is used for that id, before anything else.
//! - [`set_secret_by_user`]: what the user types into a `secret` setting on the plug-in's
//!   Settings page.
//! - [`set_chosen_by_user`]: the folder or host the user picks in a `folder` / `host` setting,
//!   which is granted to the plug-in while chosen.
//!
//! Neither of the `_by_user` functions is a registered command: like
//! [`super::plugins::allow_by_user`], only the user's own clicks in the Plug-in Manager reach them.

use lcc_credentials::{Key, Secret, SecretStore};
use lcc_plugins::{SecretOp, SecretRequest};
use serde_json::{Value, json};

use crate::cmd::{bad, str_param};
use crate::{Result, Session};

/// The store key of secret `name` of plug-in `plugin`.
fn key(plugin: &str, name: &str) -> Key {
    Key::new(&lcc_plugins::secret_service(plugin), name)
}

/// The account under a plug-in's service listing the names of the secrets it set, one a line. Not
/// a valid secret name (`#`), so no plug-in can read or write it: `lcc_plugins` checks a name
/// before it gets here, and [`run`] refuses this one and a name with a line break again, since
/// the list is one name a line.
const INDEX: &str = "#names";

/// Most distinct secret names one plug-in may keep with `secrets.set` (the list is read and
/// rewritten on each new name, and a store may limit one item's size: 256 names of at most 64
/// bytes are under 17 KB). Setting a name it already keeps always works.
pub const MAX_SECRET_NAMES: usize = 256;

/// Whether `name` could be told apart from the list's own account and lines ([`INDEX`]).
fn name_fits_index(name: &str) -> bool {
    !name.is_empty() && name != INDEX && !name.contains(['\n', '\r'])
}

/// The secret names listed for plug-in `id` ([`INDEX`]).
fn listed(store: &dyn SecretStore, id: &str) -> std::result::Result<Vec<String>, String> {
    let v = store.get(&key(id, INDEX)).map_err(|e| e.to_string())?;
    Ok(v.map(|v| v.expose().lines().filter(|l| !l.is_empty()).map(str::to_string).collect()).unwrap_or_default())
}

fn write_list(store: &dyn SecretStore, id: &str, names: &[String]) -> std::result::Result<(), String> {
    if names.is_empty() {
        return store.delete(&key(id, INDEX)).map(|_| ()).map_err(|e| e.to_string());
    }
    store.set(&key(id, INDEX), &Secret::new(names.join("\n").as_str())).map_err(|e| e.to_string())
}

/// Lists `name` for plug-in `id`. With `cap`, a name not listed yet is refused once that many are.
fn list_name(store: &dyn SecretStore, id: &str, name: &str, cap: Option<usize>) -> std::result::Result<(), String> {
    let mut names = listed(store, id)?;
    if names.iter().any(|n| n == name) {
        return Ok(());
    }
    if let Some(cap) = cap
        && names.len() >= cap
    {
        return Err(format!(
            "this plug-in already keeps {cap} secrets, the most there can be; delete one with secrets.delete before keeping another"
        ));
    }
    names.push(name.to_string());
    write_list(store, id, &names)
}

/// Takes `name` off plug-in `id`'s list.
fn unlist_name(store: &dyn SecretStore, id: &str, name: &str) -> std::result::Result<(), String> {
    let mut names = listed(store, id)?;
    let before = names.len();
    names.retain(|n| n != name);
    if names.len() == before {
        return Ok(());
    }
    write_list(store, id, &names)
}

type Pending = std::collections::BTreeMap<String, Vec<String>>;

/// Plug-ins removed with their data whose secrets couldn't be deleted (the store was locked), by
/// id, with their `secret` settings' keys; kept in `<plugins>/secrets-forget.json` across runs.
fn pending() -> std::sync::MutexGuard<'static, Option<Pending>> {
    static PENDING: std::sync::Mutex<Option<Pending>> = std::sync::Mutex::new(None);
    let mut g = PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if g.is_none() {
        *g = Some(pending_file().map(|f| load_pending(&f)).unwrap_or_default());
    }
    g
}

/// The biggest pending list read (a few ids and keys each: far more than any real one).
const MAX_PENDING_BYTES: u64 = 1 << 20;

/// The pending list in `file`: none if there is no file. A file that can't be read or understood
/// is set aside as `<file>.damaged` (so the next save doesn't overwrite what it said) and said so
/// in the log: the secrets it listed can't be found again by this app, and the file is there for
/// the user to read.
fn load_pending(file: &std::path::Path) -> Pending {
    let bytes = match lcc_readcap::read_no_follow(file, MAX_PENDING_BYTES) {
        Ok(b) => b,
        Err(lcc_readcap::ReadError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return Pending::new(),
        Err(e) => return set_aside(file, &e.to_string()),
    };
    serde_json::from_slice(&bytes).unwrap_or_else(|e| set_aside(file, &e.to_string()))
}

fn set_aside(file: &std::path::Path, why: &str) -> Pending {
    let mut aside = file.as_os_str().to_owned();
    aside.push(".damaged");
    let moved = match std::fs::rename(file, &aside) {
        Ok(()) => format!("kept as {}", std::path::Path::new(&aside).display()),
        Err(e) => format!("and it couldn't be set aside ({e})"),
    };
    log::error!(
        "{}: the list of removed plug-ins whose secrets still need deleting can't be read ({why}); {moved}. Secrets of a plug-in removed while the secret store was locked may remain in it",
        file.display()
    );
    Pending::new()
}

/// Where the pending list is kept (none under test: the list stays in memory).
fn pending_file() -> Option<std::path::PathBuf> {
    if cfg!(test) {
        return None;
    }
    super::plugins::plugins_dir().map(|d| d.join("secrets-forget.json"))
}

fn save_pending(list: &Pending) {
    let Some(f) = pending_file() else { return };
    let r = if list.is_empty() {
        match std::fs::remove_file(&f) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        }
    } else {
        serde_json::to_vec(list).map_err(|e| e.to_string()).and_then(|b| lcc_catalog::safe_file::write_atomic(&f, &b).map_err(|e| e.to_string()))
    };
    if let Err(e) = r {
        log::error!(
            "{}: the list of removed plug-ins whose secrets still need deleting couldn't be saved ({e}); if the app quits before the secret store is reachable, they stay in it",
            f.display()
        );
    }
}

/// Deletes secrets `keys` of plug-in `id`, every name it listed, and the list.
fn wipe(store: &dyn SecretStore, id: &str, keys: &[String]) -> std::result::Result<(), String> {
    let mut all = keys.to_vec();
    all.extend(listed(store, id)?);
    all.sort();
    all.dedup();
    // the list last: a name that couldn't be deleted stays listed
    all.push(INDEX.to_string());
    for k in &all {
        store.delete(&key(id, k)).map_err(|e| format!("its secret {k} couldn't be deleted: {e}"))?;
    }
    Ok(())
}

/// The session's secret store for plug-in `id`'s secrets: when the plug-in (or an earlier one with
/// its id) was removed while the store couldn't be reached, its secrets are deleted first.
fn store_for(s: &mut Session, id: &str) -> std::result::Result<std::sync::Arc<dyn SecretStore>, String> {
    let store = s.secret_store()?;
    let mut g = pending();
    let list = g.get_or_insert_with(Default::default);
    if let Some(keys) = list.get(id).cloned() {
        wipe(store.as_ref(), id, &keys).map_err(|e| format!("the secrets of a plug-in removed earlier with this id: {e}"))?;
        list.remove(id);
        save_pending(list);
    }
    Ok(store)
}

fn op_name(op: &SecretOp) -> &'static str {
    match op {
        SecretOp::Get => "get",
        SecretOp::Set(_) => "set",
        SecretOp::Delete => "delete",
    }
}

/// A `secrets.*` call of a plug-in, on the session's thread (see the module docs).
pub(crate) fn run(s: &mut Session, req: &SecretRequest) -> std::result::Result<Value, String> {
    if !name_fits_index(&req.name) {
        return Err(format!("secrets.{}: the name {:?} can't be used", op_name(&req.op), req.name));
    }
    if let SecretOp::Set(v) = &req.op
        && v.len() > lcc_plugins::MAX_SECRET_BYTES
    {
        return Err(format!("secrets.set: `value` must be text of at most {} bytes", lcc_plugins::MAX_SECRET_BYTES));
    }
    let store = store_for(s, &req.plugin).map_err(|e| format!("the secret store isn't available: {e}"))?;
    let k = key(&req.plugin, &req.name);
    match &req.op {
        SecretOp::Get => store.get(&k).map(|v| v.map_or(Value::Null, |v| Value::from(v.expose()))).map_err(|e| e.to_string()),
        SecretOp::Set(v) => {
            // listed first: a secret is never kept that removing the plug-in wouldn't find
            list_name(store.as_ref(), &req.plugin, &req.name, Some(MAX_SECRET_NAMES))?;
            store.set(&k, &Secret::new(v.as_str())).map(|()| Value::Null).map_err(|e| e.to_string())
        }
        SecretOp::Delete => {
            let deleted = store.delete(&k).map_err(|e| e.to_string())?;
            unlist_name(store.as_ref(), &req.plugin, &req.name)?;
            Ok(Value::from(deleted))
        }
    }
}

/// Whether a value is kept for each of `keys` of plug-in `id`, for its Settings page: `{key: true |
/// false}`, or why the store can't say (locked, none set up).
pub(crate) fn stored(s: &mut Session, id: &str, keys: &[String]) -> std::result::Result<serde_json::Map<String, Value>, String> {
    if keys.is_empty() {
        return Ok(serde_json::Map::new());
    }
    let store = store_for(s, id)?;
    keys.iter().map(|k| Ok((k.clone(), Value::from(store.get(&key(id, k)).map_err(|e| e.to_string())?.is_some())))).collect()
}

/// Deletes every secret of plug-in `id` (it was removed with its data): its `secret` settings
/// `keys` and every name it set with `secrets.set`. A store that can't be reached now keeps the id
/// in the pending list, and they are deleted the next time the store is used for that id.
pub(crate) fn forget(s: &mut Session, id: &str, keys: &[String]) {
    let mut g = pending();
    let list = g.get_or_insert_with(Default::default);
    // the keys an earlier removal left pending go too, whatever `keys` this one names
    let mut all = list.get(id).cloned().unwrap_or_default();
    all.extend(keys.iter().cloned());
    all.sort();
    all.dedup();
    let r = s.secret_store().and_then(|store| wipe(store.as_ref(), id, &all));
    match r {
        Ok(()) => {
            if list.remove(id).is_some() {
                save_pending(list);
            }
        }
        Err(e) => {
            log::warn!("plug-in {id}: its secrets couldn't be deleted yet: {e}");
            list.insert(id.to_string(), all);
            save_pending(list);
        }
    }
}

/// The user typed a value for plug-in `id`'s `secret` setting `key` (`{id, key, value}`; an empty
/// or missing value deletes it). Kept in the secret store, never shown again. The Settings page
/// only (and tests); never registered as a command.
pub fn set_secret_by_user(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "plugin.setSecret";
    let id = str_param(p, "id").ok_or_else(|| bad(C, "missing `id`"))?;
    let k = str_param(p, "key").ok_or_else(|| bad(C, "missing `key`"))?;
    let value = match p.get("value") {
        None | Some(Value::Null) => "",
        Some(Value::String(v)) if v.len() <= lcc_plugins::MAX_SECRET_BYTES => v.as_str(),
        Some(_) => return Err(bad(C, format!("`value` must be text of at most {} bytes", lcc_plugins::MAX_SECRET_BYTES))),
    };
    if !super::plugins::secret_keys(id).iter().any(|s| s == k) {
        return Err(bad(C, format!("plug-in {id} has no secret setting {k:?}")));
    }
    let store = store_for(s, id).map_err(|e| bad(C, format!("the secret store isn't available: {e}")))?;
    if value.is_empty() {
        let deleted = store.delete(&key(id, k)).map_err(|e| bad(C, e.to_string()))?;
        unlist_name(store.as_ref(), id, k).map_err(|e| bad(C, e))?;
        super::plugins::plugin_log(id, &format!("secret {k} removed by the user"));
        return Ok(json!({"id": id, "key": k, "stored": false, "deleted": deleted}));
    }
    // listed first, as a plug-in's own are: removing the plug-in finds this one even when the
    // manifest it is removed with no longer names the setting (no cap: the manifest bounds these)
    list_name(store.as_ref(), id, k, None).map_err(|e| bad(C, e))?;
    store.set(&key(id, k), &Secret::new(value)).map_err(|e| bad(C, e.to_string()))?;
    super::plugins::note_secret(id, value);
    super::plugins::plugin_log(id, &format!("secret {k} set by the user"));
    Ok(json!({"id": id, "key": k, "stored": true}))
}

/// The user picked a folder or typed a host for plug-in `id`'s `folder` / `host` setting `key`
/// (`{id, key, value}`; empty or missing: none). It is granted to the plug-in while chosen. The
/// Settings page only (and tests); never registered as a command → `{id, granted}`.
pub fn set_chosen_by_user(_: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "plugin.choose";
    let id = str_param(p, "id").ok_or_else(|| bad(C, "missing `id`"))?;
    let k = str_param(p, "key").ok_or_else(|| bad(C, "missing `key`"))?;
    let value = match p.get("value") {
        None | Some(Value::Null) => None,
        Some(Value::String(v)) => Some(v.as_str()),
        Some(_) => return Err(bad(C, "`value` must be a folder path or a host name")),
    };
    super::plugins::choose(id, k, value).map(|g| json!({"id": id, "granted": g})).map_err(|e| super::plugins::plugin_err(C, e))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use lcc_plugins::{HostApi, Manager, SecretOp, SecretRequest};
    use serde_json::json;

    use super::*;
    use crate::cmd::plugins::tests::{module_file, turn};
    use crate::cmd::plugins::{SessionHost, manager, relay_host};

    fn req(op: SecretOp) -> SecretRequest {
        SecretRequest { plugin: "test.secrets".into(), name: "token".into(), op }
    }

    /// The user's secret goes to the session's store under the plug-in's service, the Settings page
    /// says only whether one is kept, the plug-in's calls (on the session's thread or relayed from a
    /// worker) reach it, and removing the plug-in deletes it.
    #[test]
    fn secrets_live_in_the_session_store() {
        let _turn = turn();
        let mut s = Session::new();
        let store = Arc::new(crate::remote::MemorySecrets::default());
        s.set_secret_store(store.clone());
        let manifest = json!({"id": "test.secrets", "name": "Secrets", "version": "1.0.0", "requires": ["secrets", "folderSettings"],
            "permissions": {"secrets": true},
            "settings": [{"key": "token", "label": "Token", "type": "secret"}, {"key": "out", "label": "Out", "type": "folder"}]});
        let file = module_file("secrets", &manifest);
        s.execute("plugin.install", &json!({"path": file.path()})).unwrap();

        let fields = |s: &mut Session| s.execute("plugin.settings", &json!({"id": "test.secrets"})).unwrap();
        let v = fields(&mut s);
        assert_eq!(v["fields"][0]["stored"], false, "{v}");
        assert!(v["values"].get("token").is_none(), "a secret is never a setting value: {v}");

        set_secret_by_user(&mut s, &json!({"id": "test.secrets", "key": "token", "value": "abc-123-xyz"})).unwrap();
        let key = lcc_credentials::Key::new("plugin:test.secrets", "token");
        use lcc_credentials::SecretStore;
        assert_eq!(store.get(&key).unwrap().unwrap().expose(), "abc-123-xyz");
        let v = fields(&mut s);
        assert_eq!(v["fields"][0]["stored"], true);
        assert!(!v.to_string().contains("abc-123-xyz"), "never shown: {v}");
        assert!(set_secret_by_user(&mut s, &json!({"id": "test.secrets", "key": "out", "value": "x"})).is_err(), "not a secret setting");
        assert!(set_secret_by_user(&mut s, &json!({"id": "test.secrets", "key": "token", "value": 5})).is_err());

        // the plug-in's calls, on the session's thread and relayed from a worker
        assert_eq!(SessionHost(&mut s).secret(&req(SecretOp::Get)).unwrap(), json!("abc-123-xyz"));
        let (mut relay, rx) = relay_host(&s);
        let worker = std::thread::spawn(move || relay.secret(&req(SecretOp::Set("new-value-1".into()))));
        let asked = rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        asked.answer(&mut s);
        worker.join().unwrap().unwrap();
        assert_eq!(store.get(&key).unwrap().unwrap().expose(), "new-value-1");

        // the plug-in's folder setting isn't set by a command
        assert!(s.execute("plugin.setSettings", &json!({"id": "test.secrets", "values": {"out": {"path": "/", "write": false}}})).is_err());
        assert!(s.execute("plugin.setSettings", &json!({"id": "test.secrets", "values": {"token": "x"}})).is_err());
        let dir = std::env::temp_dir().canonicalize().unwrap();
        let g = set_chosen_by_user(&mut s, &json!({"id": "test.secrets", "key": "out", "value": dir.display().to_string()})).unwrap();
        assert_eq!(g["granted"]["fs"][0]["path"], dir.display().to_string());
        let listed = s.execute("plugin.list", &json!({})).unwrap();
        let row = listed["plugins"].as_array().unwrap().iter().find(|p| p["id"] == "test.secrets").unwrap().clone();
        assert!(row["requests"].as_array().unwrap().iter().any(|r| r["setting"] == "out"), "{row}");
        s.execute("plugin.setSettings", &json!({"id": "test.secrets", "values": {"out": null}})).unwrap();
        let listed = s.execute("plugin.list", &json!({})).unwrap();
        let row = listed["plugins"].as_array().unwrap().iter().find(|p| p["id"] == "test.secrets").unwrap().clone();
        assert!(row["granted"]["fs"].as_array().is_none_or(Vec::is_empty), "cleared: {row}");

        // removed with its data: its secret goes too
        s.execute("plugin.uninstall", &json!({"id": "test.secrets"})).unwrap();
        assert!(store.get(&key).unwrap().is_none());
        assert!(manager().get_or_insert_with(Manager::in_memory).get("test.secrets").is_none());
    }

    /// A store that is locked: every call fails.
    struct Locked;

    impl lcc_credentials::SecretStore for Locked {
        fn name(&self) -> &'static str {
            "locked"
        }
        fn get(&self, _: &lcc_credentials::Key) -> std::result::Result<Option<Secret>, lcc_credentials::CredError> {
            Err(lcc_credentials::CredError::Locked)
        }
        fn set(&self, _: &lcc_credentials::Key, _: &Secret) -> std::result::Result<(), lcc_credentials::CredError> {
            Err(lcc_credentials::CredError::Locked)
        }
        fn delete(&self, _: &lcc_credentials::Key) -> std::result::Result<bool, lcc_credentials::CredError> {
            Err(lcc_credentials::CredError::Locked)
        }
    }

    /// Secrets a plug-in set under names of its own (not `secret` settings) go when it is removed
    /// with its data; when the store is locked then, they go the next time the store is used for
    /// that id, so a plug-in installed later with the same id never reads them.
    #[test]
    fn removing_a_plugin_deletes_every_secret_it_set() {
        use lcc_credentials::SecretStore;
        let _turn = turn();
        let mut s = Session::new();
        let store = Arc::new(crate::remote::MemorySecrets::default());
        s.set_secret_store(store.clone());
        let id = "test.secrets.own";
        let manifest = json!({"id": id, "name": "Own Secrets", "version": "1.0.0", "requires": ["secrets"], "permissions": {"secrets": true}});
        let file = module_file("own-secrets", &manifest);
        let set = |name: &str, v: &str| SecretRequest { plugin: id.into(), name: name.into(), op: SecretOp::Set(v.into()) };
        let get = |name: &str| SecretRequest { plugin: id.into(), name: name.into(), op: SecretOp::Get };
        let kept = |name: &str| store.get(&key(id, name)).unwrap().is_some();

        s.execute("plugin.install", &json!({"path": file.path()})).unwrap();
        SessionHost(&mut s).secret(&set("refresh_token", "refresh-1")).unwrap();
        SessionHost(&mut s).secret(&set("other", "other-1")).unwrap();
        let del = SecretRequest { plugin: id.into(), name: "other".into(), op: SecretOp::Delete };
        assert_eq!(SessionHost(&mut s).secret(&del).unwrap(), json!(true));
        assert_eq!(listed(store.as_ref(), id).unwrap(), ["refresh_token"], "a deleted name leaves the list");
        s.execute("plugin.uninstall", &json!({"id": id})).unwrap();
        assert!(!kept("refresh_token") && !kept(INDEX), "every secret it set is gone");

        // removed while the store is locked: deleted before the next plug-in with its id gets it
        s.execute("plugin.install", &json!({"path": file.path()})).unwrap();
        SessionHost(&mut s).secret(&set("refresh_token", "refresh-2")).unwrap();
        s.set_secret_store(Arc::new(Locked));
        s.execute("plugin.uninstall", &json!({"id": id})).unwrap();
        s.set_secret_store(store.clone());
        assert!(kept("refresh_token"), "still there while the store was locked");
        s.execute("plugin.install", &json!({"path": file.path()})).unwrap();
        assert_eq!(SessionHost(&mut s).secret(&get("refresh_token")).unwrap(), Value::Null, "the new plug-in never reads it");
        assert!(!kept("refresh_token") && !kept(INDEX));
        s.execute("plugin.uninstall", &json!({"id": id})).unwrap();
    }

    /// A session with no secret store set up (the encrypted file preferred and not unlocked) says
    /// what to do instead of failing quietly.
    #[test]
    fn a_missing_store_is_an_actionable_error() {
        let mut s = Session::new();
        s.remote.store_pref = Some("file".into());
        let e = SessionHost(&mut s).secret(&req(SecretOp::Get)).unwrap_err();
        assert!(e.contains("passphrase"), "{e}");
    }

    /// A session with an in-memory secret store, and plug-in `id` (requiring `secrets`) installed with
    /// the `secret` settings `keys`.
    fn session_with(id: &str, keys: &[&str]) -> (Session, Arc<crate::remote::MemorySecrets>, lcc_testkit::TempFile) {
        let mut s = Session::new();
        let store = Arc::new(crate::remote::MemorySecrets::default());
        s.set_secret_store(store.clone());
        let settings: Vec<_> = keys.iter().map(|k| json!({"key": k, "label": k, "type": "secret"})).collect();
        let manifest =
            json!({"id": id, "name": "Secrets", "version": "1.0.0", "requires": ["secrets"], "permissions": {"secrets": true}, "settings": settings});
        let file = module_file(&id.replace('.', "-"), &manifest);
        s.execute("plugin.install", &json!({"path": file.path()})).unwrap();
        (s, store, file)
    }

    fn set_req(plugin: &str, name: &str, v: &str) -> SecretRequest {
        SecretRequest { plugin: plugin.into(), name: name.into(), op: SecretOp::Set(v.into()) }
    }

    /// The value a user types for a `secret` setting is held to [`lcc_plugins::MAX_SECRET_BYTES`]
    /// (at it kept, one byte past refused with the old value left), and an empty or missing one
    /// deletes it, whether or not one was kept.
    #[test]
    fn a_typed_secret_is_capped_and_an_empty_one_deletes() {
        use lcc_credentials::SecretStore;
        let _turn = turn();
        let id = "test.secrets.typed";
        let (mut s, store, _file) = session_with(id, &["token"]);
        let k = key(id, "token");
        let cap = lcc_plugins::MAX_SECRET_BYTES;
        let at = "a".repeat(cap);
        set_secret_by_user(&mut s, &json!({"id": id, "key": "token", "value": at})).unwrap();
        assert_eq!(store.get(&k).unwrap().unwrap().expose().len(), cap, "at the cap is kept");
        let e = set_secret_by_user(&mut s, &json!({"id": id, "key": "token", "value": "b".repeat(cap + 1)})).unwrap_err();
        assert!(e.to_string().contains(&cap.to_string()), "{e}");
        assert_eq!(store.get(&k).unwrap().unwrap().expose(), at, "the old value is left");
        for v in [json!(5), json!(["x"]), json!({"a": 1})] {
            assert!(set_secret_by_user(&mut s, &json!({"id": id, "key": "token", "value": v})).is_err(), "{v}");
        }
        // empty deletes, and says whether one was kept
        let r = set_secret_by_user(&mut s, &json!({"id": id, "key": "token", "value": ""})).unwrap();
        assert_eq!((r["stored"].clone(), r["deleted"].clone()), (json!(false), json!(true)), "{r}");
        assert!(store.get(&k).unwrap().is_none());
        let r = set_secret_by_user(&mut s, &json!({"id": id, "key": "token"})).unwrap();
        assert_eq!((r["stored"].clone(), r["deleted"].clone()), (json!(false), json!(false)), "nothing was kept: {r}");
        s.execute("plugin.uninstall", &json!({"id": id})).unwrap();
    }

    /// A `secret` setting's value is listed like a plug-in's own, so removing the plug-in finds it
    /// even when the removal names no setting (a module that didn't load): it doesn't stay for a
    /// later plug-in with the same id.
    #[test]
    fn a_typed_secret_is_deleted_when_the_plugin_is_removed_with_no_manifest_keys() {
        use lcc_credentials::SecretStore;
        let _turn = turn();
        let id = "test.secrets.typedgone";
        let (mut s, store, _file) = session_with(id, &["token", "other"]);
        set_secret_by_user(&mut s, &json!({"id": id, "key": "token", "value": "typed-1"})).unwrap();
        set_secret_by_user(&mut s, &json!({"id": id, "key": "other", "value": "typed-2"})).unwrap();
        assert_eq!(listed(store.as_ref(), id).unwrap(), ["token", "other"]);
        set_secret_by_user(&mut s, &json!({"id": id, "key": "other", "value": ""})).unwrap();
        assert_eq!(listed(store.as_ref(), id).unwrap(), ["token"], "a deleted setting leaves the list");
        forget(&mut s, id, &[]);
        assert!(store.get(&key(id, "token")).unwrap().is_none(), "found through the list alone");
        assert!(store.get(&key(id, INDEX)).unwrap().is_none());
        s.execute("plugin.uninstall", &json!({"id": id})).unwrap();
    }

    /// What the Settings page says of a plug-in's secret settings: nothing asked, nothing read (a
    /// locked store is not touched); otherwise whether each is kept, or why the store can't say.
    #[test]
    fn the_settings_page_asks_the_store_only_for_the_keys_it_has() {
        let _turn = turn();
        let id = "test.secrets.page";
        let (mut s, _store, _file) = session_with(id, &["token", "other"]);
        set_secret_by_user(&mut s, &json!({"id": id, "key": "token", "value": "v"})).unwrap();
        let both = ["token".to_string(), "other".to_string()];
        let m = stored(&mut s, id, &both).unwrap();
        assert_eq!((m["token"].clone(), m["other"].clone()), (json!(true), json!(false)), "{m:?}");
        assert!(stored(&mut s, id, &[]).unwrap().is_empty());
        s.set_secret_store(Arc::new(Locked));
        assert!(stored(&mut s, id, &[]).unwrap().is_empty(), "no key, no store access: a locked store is no error");
        let e = stored(&mut s, id, &both).unwrap_err();
        assert!(!e.is_empty(), "a locked store says why");
        s.set_secret_store(Arc::new(crate::remote::MemorySecrets::default()));
        s.execute("plugin.uninstall", &json!({"id": id})).unwrap();
    }

    /// Two plug-ins' secrets of the same name are separate: one never reads, overwrites or
    /// deletes the other's, and removing one leaves the other's.
    #[test]
    fn plugins_secrets_are_isolated_from_each_other() {
        let mut s = Session::new();
        let store = Arc::new(crate::remote::MemorySecrets::default());
        s.set_secret_store(store.clone());
        let (a, b) = ("test.secrets.iso-a", "test.secrets.iso-b");
        let get = |p: &str| SecretRequest { plugin: p.into(), name: "token".into(), op: SecretOp::Get };
        let del = |p: &str| SecretRequest { plugin: p.into(), name: "token".into(), op: SecretOp::Delete };
        run(&mut s, &set_req(a, "token", "a-value")).unwrap();
        assert_eq!(run(&mut s, &get(b)).unwrap(), Value::Null, "b never reads a's");
        run(&mut s, &set_req(b, "token", "b-value")).unwrap();
        assert_eq!(run(&mut s, &get(a)).unwrap(), json!("a-value"), "b's set left a's");
        assert_eq!(run(&mut s, &del(b)).unwrap(), json!(true));
        assert_eq!(run(&mut s, &get(a)).unwrap(), json!("a-value"), "b's delete left a's");
        assert_eq!(listed(store.as_ref(), a).unwrap(), ["token"]);
        assert!(listed(store.as_ref(), b).unwrap().is_empty());
        forget(&mut s, a, &[]);
        assert_eq!(run(&mut s, &get(a)).unwrap(), Value::Null);
    }

    /// A plug-in keeps at most [`MAX_SECRET_NAMES`] distinct names: that many are kept, the next new
    /// name is refused with what to do, a name it already keeps can still be set, and deleting one
    /// makes room.
    #[test]
    fn a_plugin_keeps_at_most_so_many_secret_names() {
        let mut s = Session::new();
        let store = Arc::new(crate::remote::MemorySecrets::default());
        s.set_secret_store(store.clone());
        let id = "test.secrets.cap";
        for n in 0..MAX_SECRET_NAMES {
            run(&mut s, &set_req(id, &format!("n{n}"), "v")).unwrap();
        }
        assert_eq!(listed(store.as_ref(), id).unwrap().len(), MAX_SECRET_NAMES);
        let e = run(&mut s, &set_req(id, "one-too-many", "v")).unwrap_err();
        assert!(e.contains(&MAX_SECRET_NAMES.to_string()) && e.contains("secrets.delete"), "{e}");
        let get = SecretRequest { plugin: id.into(), name: "one-too-many".into(), op: SecretOp::Get };
        assert_eq!(run(&mut s, &get).unwrap(), Value::Null, "the refused secret wasn't kept");
        run(&mut s, &set_req(id, "n0", "again")).unwrap();
        run(&mut s, &SecretRequest { plugin: id.into(), name: "n1".into(), op: SecretOp::Delete }).unwrap();
        run(&mut s, &set_req(id, "one-too-many", "v")).unwrap();
        assert_eq!(listed(store.as_ref(), id).unwrap().len(), MAX_SECRET_NAMES);
        forget(&mut s, id, &[]);
    }

    /// The list's own account and a name that would split its lines are never a plug-in's secret,
    /// whatever reaches `run` (it is checked again here); and a value over the cap is refused here too.
    #[test]
    fn the_list_account_and_a_name_that_splits_it_are_refused() {
        use lcc_credentials::SecretStore;
        let mut s = Session::new();
        let store = Arc::new(crate::remote::MemorySecrets::default());
        s.set_secret_store(store.clone());
        let id = "test.secrets.index";
        run(&mut s, &set_req(id, "real", "v")).unwrap();
        let before = store.get(&key(id, INDEX)).unwrap().unwrap().expose().to_string();
        for name in [INDEX, "", "a\nb", "a\rb"] {
            for op in [SecretOp::Get, SecretOp::Set("x".into()), SecretOp::Delete] {
                let e = run(&mut s, &SecretRequest { plugin: id.into(), name: name.into(), op }).unwrap_err();
                assert!(e.contains("can't be used"), "{name:?}: {e}");
            }
        }
        assert_eq!(store.get(&key(id, INDEX)).unwrap().unwrap().expose(), before, "the list is as it was");
        let cap = lcc_plugins::MAX_SECRET_BYTES;
        run(&mut s, &set_req(id, "big", &"x".repeat(cap))).unwrap();
        let e = run(&mut s, &set_req(id, "bigger", &"x".repeat(cap + 1))).unwrap_err();
        assert!(e.contains(&cap.to_string()), "{e}");
        assert!(store.get(&key(id, "bigger")).unwrap().is_none());
        forget(&mut s, id, &[]);
    }

    /// A removal that couldn't delete (locked store) leaves its settings' keys pending, and a later
    /// removal of the same id that can delete takes those too, not only its own keys.
    #[test]
    fn a_later_removal_also_deletes_the_keys_an_earlier_one_left_pending() {
        use lcc_credentials::SecretStore;
        let mut s = Session::new();
        let id = "test.secrets.pendingkeys";
        s.set_secret_store(Arc::new(Locked));
        forget(&mut s, id, &["old-setting".to_string()]);
        let store = Arc::new(crate::remote::MemorySecrets::default());
        store.set(&key(id, "old-setting"), &Secret::new("left-behind")).unwrap();
        store.set(&key(id, "new-setting"), &Secret::new("current")).unwrap();
        s.set_secret_store(store.clone());
        forget(&mut s, id, &["new-setting".to_string()]);
        assert!(store.get(&key(id, "old-setting")).unwrap().is_none(), "the earlier removal's key");
        assert!(store.get(&key(id, "new-setting")).unwrap().is_none());
        assert!(!pending().as_ref().is_some_and(|p| p.contains_key(id)), "nothing is pending any more");
    }

    /// The pending list on disk: none is none; a good one is read; one that can't be read or
    /// understood (damaged, too big, a folder) is set aside as `.damaged` rather than overwritten, and the
    /// list starts empty.
    #[test]
    fn a_damaged_pending_list_is_set_aside_not_overwritten() {
        let dir = lcc_testkit::TempDir::new("lcc-engine-forget-list");
        let file = dir.join("secrets-forget.json");
        let aside = dir.join("secrets-forget.json.damaged");
        assert!(load_pending(&file).is_empty());
        assert!(!aside.exists());
        std::fs::write(&file, br#"{"a.b": ["k1", "k2"]}"#).unwrap();
        let list = load_pending(&file);
        assert_eq!(list.get("a.b").map(Vec::as_slice), Some(&["k1".to_string(), "k2".to_string()][..]));
        assert!(file.exists() && !aside.exists(), "a good list stays where it is");
        // damaged
        std::fs::write(&file, b"{ not json").unwrap();
        assert!(load_pending(&file).is_empty());
        assert!(!file.exists(), "set aside");
        assert_eq!(std::fs::read(&aside).unwrap(), b"{ not json", "what it said is kept");
        // wrong shape
        std::fs::write(&file, br#"{"a.b": "k1"}"#).unwrap();
        assert!(load_pending(&file).is_empty());
        assert!(!file.exists());
        // too big
        let big = vec![b' '; MAX_PENDING_BYTES as usize + 1];
        std::fs::write(&file, &big).unwrap();
        assert!(load_pending(&file).is_empty());
        assert!(!file.exists());
        // not a file at all
        std::fs::remove_file(&aside).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert!(load_pending(&file).is_empty());
        assert!(aside.exists(), "even a folder is moved out of the way");
    }
}
