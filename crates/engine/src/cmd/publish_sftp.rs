//! The SFTP publish service (kind [`lcc_publish::KIND_SFTP`]): each published collection is a
//! folder on an SFTP server, each photo a file in it. The server is one of the web module's
//! saved upload servers (`web.saveServer`, its password or key passphrase in the keychain) or an
//! inline `{host, port?, user, path, keyFile?, knownFingerprint?}` without a password (key
//! files only). Upload and delete reuse `lcc_webgallery::sftp`.
//!
//! Settings: `{server: saved server name | {host, …}}`. The remote id is the file's path
//! relative to the server's folder (`<collection folder>/<file name>`).

use lcc_publish::{CollectionConfig, PublishError, PublishService, Published, ServiceConfig, Upload};
use lcc_webgallery::sftp::{self, Auth, Server};
use serde_json::Value;

use crate::Session;
use crate::cmd::immich::publish::Opener;

/// Check an SFTP service's settings (`publish.createService` / `updateService`).
pub fn check_settings(settings: &Value) -> std::result::Result<(), String> {
    match settings.get("server") {
        Some(Value::String(n)) if !n.trim().is_empty() => Ok(()),
        Some(v @ Value::Object(_)) => {
            let s: Server = serde_json::from_value(v.clone()).map_err(|e| format!("invalid `server`: {e}"))?;
            if s.host.trim().is_empty() || s.user.trim().is_empty() {
                return Err("an SFTP server needs `host` and `user`".into());
            }
            Ok(())
        }
        _ => Err("an SFTP service needs `server` (a saved upload server's name, see web.saveServer, or {host, port, user, path, keyFile})".into()),
    }
}

/// Opens the service for a run: the server and its login are resolved now (they need the session).
pub fn opener(s: &mut Session, svc: &ServiceConfig, coll: &CollectionConfig) -> std::result::Result<Option<Opener>, String> {
    if svc.kind != lcc_publish::KIND_SFTP {
        return Ok(None);
    }
    const C: &str = "publish.run";
    let server = crate::cmd::web::server_param(s, &svc.settings, C).map_err(|e| e.to_string())?;
    let auth = crate::cmd::web::server_auth(s, &server, None, C).map_err(|e| e.to_string())?;
    let folder = coll.folder.clone();
    let recorded = coll.sidecars.clone();
    Ok(Some(Box::new(move || Ok(Box::new(SftpPublish { server, auth, folder, recorded }) as Box<dyn PublishService>))))
}

struct SftpPublish {
    server: Server,
    auth: Auth,
    folder: String,
    /// Per published file, the sidecars written with it (as the collection recorded them).
    recorded: std::collections::BTreeMap<String, Vec<String>>,
}

/// What is removed with the published file `remote_id`: the file and the sidecars recorded as written
/// with it, except those in `keep` (just written by the publish that replaces it). A file that merely
/// shares the stem (the original's own `.xmp`) is not this collection's and is never listed: SFTP has
/// no trash, so a wrong delete is for good.
fn removal_set(remote_id: &str, recorded: &std::collections::BTreeMap<String, Vec<String>>, keep: &[String]) -> Vec<String> {
    let mut out = vec![remote_id.to_string()];
    out.extend(recorded.get(remote_id).into_iter().flatten().filter(|sc| sc.as_str() != remote_id && !keep.contains(sc)).cloned());
    out
}

impl SftpPublish {
    fn rel(&self, name: &str) -> String {
        let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
        if self.folder.trim().is_empty() { name.to_string() } else { format!("{}/{name}", self.folder.trim()) }
    }
}

impl PublishService for SftpPublish {
    fn kind(&self) -> &'static str {
        lcc_publish::KIND_SFTP
    }

    fn publish(&mut self, up: &Upload<'_>) -> Result<Published, PublishError> {
        let rel = self.rel(up.file_name);
        let mut files = vec![(rel.clone(), up.bytes.to_vec())];
        for (ext, bytes) in up.sidecars {
            files.push((lcc_publish::hard_drive::with_ext(&rel, ext), bytes.clone()));
        }
        // the host key must already be pinned (web.trustServer): an unknown key refuses before login
        sftp::upload(&self.server, self.auth.clone(), &files, &mut |_, _| true).map_err(PublishError::Io)?;
        let sidecars: Vec<String> = files.iter().skip(1).map(|(name, _)| name.clone()).collect();
        if let Some(prev) = up.previous.filter(|p| *p != rel) {
            // the old file and the sidecars written with it, but not those just rewritten
            let gone = removal_set(prev, &self.recorded, &sidecars);
            sftp::remove(&self.server, self.auth.clone(), &gone).map_err(PublishError::Io)?;
            self.recorded.remove(prev);
        }
        self.recorded.insert(rel.clone(), sidecars.clone());
        Ok(Published { remote_id: rel, sidecars, replaced: None })
    }

    fn remove(&mut self, remote_id: &str) -> Result<(), PublishError> {
        // the file and the sidecars the collection recorded with it, nothing else
        let rels = removal_set(remote_id, &self.recorded, &[]);
        sftp::remove(&self.server, self.auth.clone(), &rels).map_err(PublishError::Io)?;
        self.recorded.remove(remote_id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::removal_set;
    use std::collections::BTreeMap;

    /// Removing a published file removes only the sidecars recorded with it: not an `.xmp` that shares
    /// its stem (the photo's own sidecar, a file of the user's), which an SFTP server never gets back.
    #[test]
    fn a_removal_names_only_the_file_and_its_recorded_sidecars() {
        let mut recorded = BTreeMap::new();
        recorded.insert("Web/a.jpg".to_string(), vec!["Web/a.xmp".to_string()]);
        assert_eq!(removal_set("Web/a.jpg", &recorded, &[]), vec!["Web/a.jpg", "Web/a.xmp"]);
        // nothing was recorded (an older publication, or a service that wrote no sidecar): only the file
        assert_eq!(removal_set("Web/b.jpg", &recorded, &[]), vec!["Web/b.jpg"]);
        // a sidecar just rewritten by the publish that replaces the file is kept
        assert_eq!(removal_set("Web/a.jpg", &recorded, &["Web/a.xmp".to_string()]), vec!["Web/a.jpg"]);
        // a record that names the file itself never lists it twice
        recorded.insert("Web/c.jpg".to_string(), vec!["Web/c.jpg".to_string()]);
        assert_eq!(removal_set("Web/c.jpg", &recorded, &[]), vec!["Web/c.jpg"]);
    }
}
