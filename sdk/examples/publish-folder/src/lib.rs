//! Example plug-in: a publish service. Build: `cargo build --release --target wasm32-unknown-unknown`,
//! then install `target/wasm32-unknown-unknown/release/publish_folder.wasm` from the Plug-in Manager.
//!
//! The service "Local Gallery" appears in the Publish Services panel (kind
//! `plugin:org.example.publish-folder`). Publishing copies each rendered photo into the gallery
//! folder `/tmp/lcc-gallery` (the one filesystem root the manifest asks for; change it before
//! building) and keeps an `index.json` of what is there. Re-publishing replaces the file;
//! removing a photo from the collection deletes it.
//!
//! It is told about whole runs (`publish.batch`, host feature `publishBatch`): each upload leaves
//! a small `.pending-*.json` note beside its photo, and `publish.end` folds the notes into
//! `index.json` once per run (after a cancel too), drops entries whose file is gone, and answers
//! the index's address.

use lcc_plugin_sdk::serde_json::{Map, Value, json};
use lcc_plugin_sdk::{Request, export_plugin, host, publish_begun, publish_ended};

const ROOT: &str = "/tmp/lcc-gallery";
/// The notes an upload leaves for `publish.end`: `.pending-<remote id>.json`.
const PENDING: &str = ".pending-";

const MANIFEST: &str = r#"{
  "id": "org.example.publish-folder",
  "name": "Local Gallery (example)",
  "description": "Publishes photos into a gallery folder with an index",
  "author": "the app's authors",
  "requires": ["publishBatch"],
  "permissions": {"fs": [{"path": "/tmp/lcc-gallery", "write": true}]},
  "publish": {"id": "gallery", "name": "Local Gallery", "batch": true}
}"#;

fn handle(req: &Request) -> Result<Value, String> {
    match req.hook() {
        "publish.begin" => {
            let c = req.run_counts();
            // the context comes back with every call of the run
            Ok(publish_begun(json!({"sending": c.new + c.update, "removing": c.remove})))
        }
        "publish.upload" => {
            let item = req.get("item");
            let path = item.get("path").and_then(Value::as_str).ok_or("item.path missing")?;
            let photo = item.get("photo").and_then(Value::as_str).unwrap_or("photo");
            let name = path.rsplit(['/', '\\']).next().unwrap_or("photo.jpg");
            // a stable remote id: the same photo always lands in the same file
            let remote = safe_name(&format!("{photo}-{name}"));
            if remote.is_empty() {
                return Err("no usable file name".into());
            }
            if let Some(old) = item.get("remoteId").and_then(Value::as_str).map(safe_name).filter(|o| !o.is_empty() && *o != remote) {
                let _ = host::remove(&format!("{ROOT}/{old}"));
            }
            let target = format!("{ROOT}/{remote}");
            host::write_bytes(&target, &host::read_bytes(path)?)?;
            let note = json!({"photo": photo, "title": item.get("title"), "caption": item.get("caption")});
            host::write_text(&format!("{ROOT}/{PENDING}{remote}.json"), &note.to_string())?;
            host::log(&format!("published {target}"));
            Ok(json!({"remoteId": remote, "url": format!("file://{target}")}))
        }
        "publish.delete" => {
            let remote = safe_name(req.get("remoteId").as_str().unwrap_or_default());
            if remote.is_empty() {
                return Err("remoteId missing".into());
            }
            let target = format!("{ROOT}/{remote}");
            if host::exists(&target)? {
                host::remove(&target)?;
            }
            Ok(Value::Null)
        }
        "publish.end" => {
            let mut index = read_index();
            for e in host::list(ROOT)? {
                let Some(remote) = e.name.strip_prefix(PENDING).and_then(|n| n.strip_suffix(".json")) else { continue };
                let note = format!("{ROOT}/{}", e.name);
                if let Some(v) = host::read_text(&note).ok().and_then(|t| lcc_plugin_sdk::serde_json::from_str::<Value>(&t).ok()) {
                    index.insert(remote.to_string(), v);
                }
                let _ = host::remove(&note);
            }
            // removed and replaced photos: their files are gone
            index.retain(|remote, _| host::exists(&format!("{ROOT}/{remote}")).unwrap_or(true));
            write_index(&index)?;
            let results = req.run_results();
            let failed = results.iter().filter(|r| r.error.is_some()).count();
            let sending = req.context().get("sending").and_then(Value::as_u64).unwrap_or(0);
            let sent = results.iter().filter(|r| r.remote_id.is_some()).count();
            let stopped = if req.cancelled() { " (stopped)" } else { "" };
            host::log(&format!("run ended{stopped}: {sent} of {sending} sent, {failed} failed, {} in the gallery", index.len()));
            Ok(publish_ended(Some(&format!("file://{ROOT}/index.json"))))
        }
        other => Err(format!("unsupported hook {other:?}")),
    }
}

fn read_index() -> Map<String, Value> {
    host::read_text(&format!("{ROOT}/index.json"))
        .ok()
        .and_then(|t| lcc_plugin_sdk::serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn write_index(index: &Map<String, Value>) -> Result<(), String> {
    let text = lcc_plugin_sdk::serde_json::to_string_pretty(index).map_err(|e| e.to_string())?;
    host::write_text(&format!("{ROOT}/index.json"), &text)
}

/// A file name without separators or `..`, so a remote id can't leave the folder.
fn safe_name(s: &str) -> String {
    let n: String = s.chars().map(|c| if c.is_alphanumeric() || "-_.".contains(c) { c } else { '_' }).take(200).collect();
    if n.trim_matches('.').is_empty() || n == "index.json" || n.starts_with('.') { String::new() } else { n }
}

export_plugin!(package: MANIFEST, handle);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_stay_in_the_folder() {
        assert_eq!(safe_name("7-a b.jpg"), "7-a_b.jpg");
        assert_eq!(safe_name("../../etc/passwd"), "", "a leading dot is refused");
        assert_eq!(safe_name("a/../b"), "a_.._b");
        assert_eq!(safe_name(".."), "");
        assert_eq!(safe_name("index.json"), "");
        assert_eq!(safe_name(".pending-x.json"), "", "the notes for publish.end can't be named");
    }
}
