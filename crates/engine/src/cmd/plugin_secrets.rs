//! Plug-in secrets and the settings only the user sets.
//!
//! - `secrets.get` / `secrets.set` / `secrets.delete` ([`HostApi::secret`](lcc_plugins::HostApi::secret)):
//!   the plug-in's own secrets in the session's secret store ([`Session::secret_store`]: the
//!   system keychain, or the encrypted credentials file once unlocked), under the key
//!   `("plugin:<id>", name)`. Never in `settings/<id>.json`, never in a log. The names it set
//!   are listed in the store too (under [`INDEX`], a name no plug-in can use), so removing the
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
/// a valid secret name (`#`), so no plug-in can read or write it.
const INDEX: &str = "#names";

/// The secret names listed for plug-in `id` ([`INDEX`]).
fn listed(store: &dyn SecretStore, id: &str) -> std::result::Result<Vec<String>, String> {
    let v = store.get(&key(id, INDEX)).map_err(|e| e.to_string())?;
    Ok(v.map(|v| v.expose().lines().filter(|l| !l.is_empty()).map(str::to_string).collect()).unwrap_or_default())
}

/// Lists `name` for plug-in `id` (`add`) or takes it off the list.
fn relist(store: &dyn SecretStore, id: &str, name: &str, add: bool) -> std::result::Result<(), String> {
    let mut names = listed(store, id)?;
    let had = names.iter().any(|n| n == name);
    if had == add {
        return Ok(());
    }
    if add {
        names.push(name.to_string());
    } else {
        names.retain(|n| n != name);
    }
    if names.is_empty() {
        return store.delete(&key(id, INDEX)).map(|_| ()).map_err(|e| e.to_string());
    }
    store.set(&key(id, INDEX), &Secret::new(names.join("\n").as_str())).map_err(|e| e.to_string())
}

type Pending = std::collections::BTreeMap<String, Vec<String>>;

/// Plug-ins removed with their data whose secrets couldn't be deleted (the store was locked), by
/// id, with their `secret` settings' keys; kept in `<plugins>/secrets-forget.json` across runs.
fn pending() -> std::sync::MutexGuard<'static, Option<Pending>> {
    static PENDING: std::sync::Mutex<Option<Pending>> = std::sync::Mutex::new(None);
    let mut g = PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if g.is_none() {
        let read = pending_file().and_then(|f| std::fs::read(f).ok()).and_then(|b| serde_json::from_slice(&b).ok());
        *g = Some(read.unwrap_or_default());
    }
    g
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
        log::warn!("{}: {e}", f.display());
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

/// A `secrets.*` call of a plug-in, on the session's thread (see the module docs).
pub(crate) fn run(s: &mut Session, req: &SecretRequest) -> std::result::Result<Value, String> {
    let store = store_for(s, &req.plugin).map_err(|e| format!("the secret store isn't available: {e}"))?;
    let k = key(&req.plugin, &req.name);
    match &req.op {
        SecretOp::Get => store.get(&k).map(|v| v.map_or(Value::Null, |v| Value::from(v.expose()))).map_err(|e| e.to_string()),
        SecretOp::Set(v) => {
            // listed first: a secret is never kept that removing the plug-in wouldn't find
            relist(store.as_ref(), &req.plugin, &req.name, true)?;
            store.set(&k, &Secret::new(v.as_str())).map(|()| Value::Null).map_err(|e| e.to_string())
        }
        SecretOp::Delete => {
            let deleted = store.delete(&k).map_err(|e| e.to_string())?;
            relist(store.as_ref(), &req.plugin, &req.name, false)?;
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
    let r = s.secret_store().and_then(|store| wipe(store.as_ref(), id, keys));
    let mut g = pending();
    let list = g.get_or_insert_with(Default::default);
    match r {
        Ok(()) => {
            if list.remove(id).is_some() {
                save_pending(list);
            }
        }
        Err(e) => {
            log::warn!("plug-in {id}: its secrets couldn't be deleted yet: {e}");
            let mut all = list.remove(id).unwrap_or_default();
            all.extend(keys.iter().cloned());
            all.sort();
            all.dedup();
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
        super::plugins::plugin_log(id, &format!("secret {k} removed by the user"));
        return Ok(json!({"id": id, "key": k, "stored": false, "deleted": deleted}));
    }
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
}
