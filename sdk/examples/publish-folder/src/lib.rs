//! Example: publish-folder.

use lcc_plugin_sdk::serde_json::{Map, Value, json};
use lcc_plugin_sdk::{Request, export_plugin, host, publish_begun, publish_ended};

const PENDING: &str = ".pending-";

const MANIFEST: &str = r#"{
  "id": "org.example.publish-folder",
  "name": "Local Gallery (example)",
  "description": "Publishes photos into a gallery folder you choose, with an index written once per run",
  "author": "the app's authors",
  "requires": ["settings", "fsFiles", "folderSettings", "publishBatch"],
  "settings": [{"key": "gallery", "label": "Gallery folder", "type": "folder", "write": true}],
  "publish": {"id": "gallery", "name": "Local Gallery", "batch": true}
}"#;

fn handle(req: &Request) -> Result<Value, String> {
    match req.hook() {
        "publish.begin" => {
            let Some(folder) = host::chosen_folder("gallery") else {
                return Err("Choose the gallery folder on the plug-in's Settings tab first.".into());
            };
            let c = req.run_counts();
            host::log(&format!("run begins: {} new, {} again, {} to remove, into {folder}", c.new, c.update, c.remove));
            Ok(publish_begun(json!({"folder": folder, "sending": c.new + c.update, "removing": c.remove})))
        }
        "publish.upload" => {
            let folder = gallery(req)?;
            let item = req.get("item");
            let path = item.get("path").and_then(Value::as_str).ok_or("item.path missing")?;
            let photo = item.get("photo").and_then(Value::as_str).unwrap_or("photo");
            let name = path.rsplit(['/', '\\']).next().unwrap_or("photo.jpg");
            let remote = safe_name(&format!("{photo}-{name}"));
            if remote.is_empty() {
                return Err("no usable file name".into());
            }
            if let Some(old) = item.get("remoteId").and_then(Value::as_str).map(safe_name).filter(|o| !o.is_empty() && *o != remote) {
                let _ = host::remove(&join(&folder, &old));
            }
            let target = join(&folder, &remote);
            host::copy(path, &target, None, true)?;
            let note = json!({"photo": photo, "title": item.get("title"), "caption": item.get("caption")});
            host::write_text(&join(&folder, &format!("{PENDING}{remote}.json")), &note.to_string())?;
            Ok(json!({"remoteId": remote, "url": file_url(&target)}))
        }
        "publish.delete" => {
            let folder = gallery(req)?;
            let remote = safe_name(req.get("remoteId").as_str().unwrap_or_default());
            if remote.is_empty() {
                return Err("remoteId missing".into());
            }
            let target = join(&folder, &remote);
            if host::exists(&target)? {
                host::remove(&target)?;
            }
            Ok(Value::Null)
        }
        "publish.end" => {
            let folder = gallery(req)?;
            let mut index = read_index(&folder);
            for e in host::list(&folder)? {
                let Some(remote) = e.name.strip_prefix(PENDING).and_then(|n| n.strip_suffix(".json")) else { continue };
                let note = join(&folder, &e.name);
                if let Some(v) = host::read_text(&note).ok().and_then(|t| lcc_plugin_sdk::serde_json::from_str::<Value>(&t).ok()) {
                    index.insert(remote.to_string(), v);
                }
                let _ = host::remove(&note);
            }
            index.retain(|remote, _| host::exists(&join(&folder, remote)).unwrap_or(true));
            let index_path = join(&folder, "index.json");
            write_index(&index_path, &index)?;
            let results = req.run_results();
            let failed = results.iter().filter(|r| r.error.is_some()).count();
            let removed = results.iter().filter(|r| r.removed).count();
            let sent = results.iter().filter(|r| r.remote_id.is_some() && !r.removed).count();
            let sending = req.context().get("sending").and_then(Value::as_u64).unwrap_or(0);
            let stopped = if req.cancelled() { " (stopped)" } else { "" };
            host::log(&format!("run ended{stopped}: {sent} of {sending} sent, {removed} removed, {failed} failed, {} in the gallery", index.len()));
            Ok(publish_ended(Some(&file_url(&index_path))))
        }
        other => Err(format!("unsupported hook {other:?}")),
    }
}

fn gallery(req: &Request) -> Result<String, String> {
    req.context()
        .get("folder")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| host::chosen_folder("gallery"))
        .ok_or_else(|| "Choose the gallery folder on the plug-in's Settings tab first.".into())
}

fn join(folder: &str, name: &str) -> String {
    let sep = if folder.contains('\\') && !folder.contains('/') { '\\' } else { '/' };
    format!("{}{sep}{name}", folder.trim_end_matches(['/', '\\']))
}

fn file_url(path: &str) -> String {
    let p = path.replace('\\', "/");
    if p.starts_with('/') { format!("file://{p}") } else { format!("file:///{p}") }
}

fn read_index(folder: &str) -> Map<String, Value> {
    host::read_text(&join(folder, "index.json"))
        .ok()
        .and_then(|t| lcc_plugin_sdk::serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn write_index(path: &str, index: &Map<String, Value>) -> Result<(), String> {
    let text = lcc_plugin_sdk::serde_json::to_string_pretty(index).map_err(|e| e.to_string())?;
    host::write_text(path, &text)
}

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

    #[test]
    fn paths_and_addresses() {
        assert_eq!(join("/srv/gallery/", "a.jpg"), "/srv/gallery/a.jpg");
        assert_eq!(join("C:\\Gallery", "a.jpg"), "C:\\Gallery\\a.jpg");
        assert_eq!(file_url("/srv/gallery/index.json"), "file:///srv/gallery/index.json");
        assert_eq!(file_url("C:\\Gallery\\index.json"), "file:///C:/Gallery/index.json");
    }
}
