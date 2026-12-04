//! Example plug-in: files to and from a server over HTTP, an SFTP backup, and printing. Build:
//! `cargo build --release --target wasm32-unknown-unknown`, then install
//! `target/wasm32-unknown-unknown/release/transfer_tools.wasm` from the Plug-in Manager. Needs the
//! `httpFiles`, `sftp` and `print` hosts.
//!
//! - **Settings**: *Photos folder* (a `folder` setting, read: the originals below it can be sent),
//!   *Downloads folder* (a `folder` setting with `write`), the HTTP server (*Server*, a `host`
//!   setting, with its scheme, port and API path), the SFTP server (*Saved upload server*, the name
//!   of one saved in the app, or a host on the local network with a user and a *SFTP password*
//!   kept as a `secret` setting, and the remote folder), and the printer (*Printer*, its `ipp://`
//!   address, *CUPS server*, *Copies* and *Quality*).
//! - **Send to Server** (menu command): sends each selected photo's original to the server, either
//!   as a form (`host::http_form`: the file streamed by the host with `form_file`, the photo's id
//!   with `form_text` and a small JSON part from memory with `form_bytes`) or as the body of a `PUT`
//!   (`host::http_send_file`). Neither has a size cap: the bytes never pass through the plug-in. The
//!   server's `Location` header (`HttpResponse::headers`) is logged for each.
//! - **Fetch from Server…** (menu command): downloads one file into the downloads folder with
//!   `host::http_download` (`saveTo`): only a whole 2xx answer is put in place; an error answer
//!   comes back in the body instead.
//! - **Server Status** (menu command): `host::http_request` with a 5-second `timeout` and the
//!   answer as bytes (`responseBase64`), reporting the status, its size and the `server` header.
//! - **Check SFTP Server** (menu command): shows the server's host key (`sftp::host_key`) and, when
//!   it isn't trusted yet, looks at the remote folder (`sftp::stat`), which makes the app ask the
//!   user to trust it. The user can only be asked from a command they started, so this runs before
//!   the backup, which is a job.
//! - **Back Up over SFTP** (a job): uploads the selected originals into the remote folder
//!   (`sftp::mkdir` with parents, `sftp::stat` to skip a file already there at the same size,
//!   `sftp::upload` through a temporary name), ten per call, going on with `job::continue_with`.
//!   In a job the time spent transferring doesn't count against the call's budget, the row shows
//!   the bytes, and ✕ stops an upload at once. It ends by listing the folder (`sftp::list`).
//! - **Restore from SFTP…** (menu command): downloads one file from the remote folder into the
//!   downloads folder (`sftp::download`).
//! - **List Printers** (menu command): the printers the CUPS server shares (`print::printers`).
//! - **Print Selected JPEGs** (menu command): asks the printer what it takes (`print::info`), sends
//!   each selected JPEG original as it is (`print::send`, with copies, a job name and the quality),
//!   and reports each job's state (`print::status`).

use lcc_plugin_sdk::serde_json::{Value, json};
use lcc_plugin_sdk::{Request, export_plugin, form_bytes, form_file, form_text, host, job, print, sftp};

const MANIFEST: &str = r#"{
  "id": "org.example.transfer-tools",
  "name": "Transfer Tools (example)",
  "version": "1.0.0",
  "requires": ["settings", "jobs", "fsFiles", "folderSettings", "secrets", "httpFiles", "sftp", "print"],
  "description": "Sends originals to a server over HTTP, backs them up over SFTP, and prints JPEGs",
  "author": "the app's authors",
  "license": "MIT",
  "permissions": {"catalog": true, "secrets": true, "print": true, "sftp": ["*.local", "*.lan", "*.home.arpa"]},
  "settings": [
    {"key": "photos", "label": "Photos folder", "type": "folder"},
    {"key": "downloads", "label": "Downloads folder", "type": "folder", "write": true},
    {"key": "server", "label": "Server", "type": "host"},
    {"key": "scheme", "label": "Server scheme", "type": "choice", "options": ["https", "http"], "default": "https"},
    {"key": "port", "label": "Server port (0: the scheme's own)", "type": "number", "min": 0, "max": 65535, "default": 0},
    {"key": "apiPath", "label": "API path", "type": "text", "default": "/api"},
    {"key": "uploadAs", "label": "Send files as", "type": "choice", "options": ["form", "put"], "default": "form"},
    {"key": "sftpSaved", "label": "Saved upload server (empty: the SFTP host below)", "type": "text", "default": ""},
    {"key": "sftpHost", "label": "SFTP host", "type": "text", "default": ""},
    {"key": "sftpUser", "label": "SFTP user", "type": "text", "default": ""},
    {"key": "sftpPassword", "label": "SFTP password", "type": "secret"},
    {"key": "sftpFolder", "label": "Remote folder", "type": "text", "default": "Photos"},
    {"key": "printer", "label": "Printer (ipp:// address)", "type": "text", "default": ""},
    {"key": "cups", "label": "CUPS server (empty: this computer)", "type": "text", "default": ""},
    {"key": "copies", "label": "Copies", "type": "number", "min": 1, "max": 99, "default": 1},
    {"key": "quality", "label": "Quality", "type": "choice", "options": ["normal", "draft", "high"], "default": "normal"}
  ],
  "commands": [
    {"id": "send", "label": "Send to Server", "menu": "HTTP"},
    {"id": "fetch", "label": "Fetch from Server…", "menu": "HTTP",
     "dialog": [{"key": "name", "label": "File name on the server", "type": "text", "default": ""}]},
    {"id": "status", "label": "Server Status", "menu": "HTTP"},
    {"id": "sftpCheck", "label": "Check SFTP Server", "menu": "SFTP"},
    {"id": "backup", "label": "Back Up over SFTP", "menu": "SFTP", "job": true},
    {"id": "restore", "label": "Restore from SFTP…", "menu": "SFTP",
     "dialog": [{"key": "name", "label": "File name in the remote folder", "type": "text", "default": ""}]},
    {"id": "printers", "label": "List Printers", "menu": "Print"},
    {"id": "print", "label": "Print Selected JPEGs", "menu": "Print"}
  ]
}"#;

/// Photos the backup job uploads per call.
const PER_CALL: usize = 10;

fn handle(req: &Request) -> Result<Value, String> {
    match (req.hook(), req.command()) {
        ("command", "send") => send(req),
        ("command", "fetch") => fetch(req),
        ("command", "status") => status(),
        ("command", "sftpCheck") => sftp_check(),
        ("command", "backup") => backup(req),
        ("command", "restore") => restore(req),
        ("command", "printers") => printers(),
        ("command", "print") => print_selected(req),
        (hook, command) => Err(format!("unsupported hook {hook} {command}")),
    }
}

fn message(text: impl Into<String>) -> Result<Value, String> {
    Ok(json!({"message": text.into()}))
}

/// `folder/name`, with the separator the folder already uses.
fn join(folder: &str, name: &str) -> String {
    let sep = if folder.contains('\\') && !folder.contains('/') { '\\' } else { '/' };
    format!("{}{sep}{name}", folder.trim_end_matches(['/', '\\']))
}

/// The last part of a path.
fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// A plain file name from a dialog: no folders, nothing hidden.
fn plain_name(v: &Value) -> Option<String> {
    let name = v.as_str()?.trim();
    let ok = !name.is_empty() && !name.starts_with('.') && !name.contains(['/', '\\']) && name.len() <= 255;
    ok.then(|| name.to_string())
}

/// A text setting, trimmed.
fn text(key: &str) -> String {
    host::setting(key).as_str().unwrap_or_default().trim().to_string()
}

/// A selected photo's original: its path below the photos folder.
fn original(id: &str) -> Result<String, String> {
    let v = host::call("photo.inspect", json!({"id": id}))?;
    v["source"]["path"].as_str().map(str::to_string).ok_or_else(|| format!("photo {id} has no file"))
}

// --- HTTP -----------------------------------------------------------------------------------

/// The API's base URL from the settings, or what to set first.
fn api() -> Result<String, String> {
    let server = host::chosen_host("server").ok_or("Allow a server on the plug-in's Settings tab first.")?;
    let scheme = if host::setting("scheme") == "http" { "http" } else { "https" };
    // a number setting comes back as a JSON number, maybe with a fraction
    let port = host::setting("port").as_f64().filter(|p| (1.0..=65535.0).contains(p)).map(|p| format!(":{}", p as u16)).unwrap_or_default();
    let path = text("apiPath");
    Ok(format!("{scheme}://{server}{port}/{}", path.trim_matches('/')).trim_end_matches('/').to_string())
}

/// The content type a file of this name is sent as.
fn content_type(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).as_deref() {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("tif" | "tiff") => "image/tiff",
        Some("png") => "image/png",
        Some("dng") => "image/x-adobe-dng",
        _ => "application/octet-stream",
    }
}

fn send(req: &Request) -> Result<Value, String> {
    let base = match api() {
        Ok(b) => b,
        Err(e) => return message(e),
    };
    let ids = req.selection();
    if ids.is_empty() {
        return message("Select the photos to send first.");
    }
    let as_put = host::setting("uploadAs") == "put";
    let (mut sent, mut failed) = (0usize, 0usize);
    for id in &ids {
        let result = original(id).and_then(|path| {
            let name = file_name(&path).to_string();
            let ct = content_type(&name);
            if as_put {
                host::http_send_file("PUT", &format!("{base}/files/{name}"), json!({}), ct, &path)
            } else {
                let meta = json!({"photo": id, "name": name}).to_string();
                let parts =
                    vec![form_file("file", &path, ct), form_text("photo", id), form_bytes("meta", "meta.json", "application/json", meta.as_bytes())];
                host::http_form(&format!("{base}/upload"), json!({}), parts)
            }
        });
        match result {
            Ok(r) if r.is_success() => {
                let at = r.headers.get("location").and_then(Value::as_str).unwrap_or("(no location)");
                host::log(&format!("photo {id}: sent, {} {at}", r.status));
                sent += 1;
            }
            Ok(r) => {
                host::log(&format!("photo {id}: the server answered {}: {}", r.status, r.text()));
                failed += 1;
            }
            Err(e) => {
                host::log(&format!("photo {id}: {e}"));
                failed += 1;
            }
        }
    }
    let mut text = format!("Sent {sent} photo(s)");
    if failed > 0 {
        text.push_str(&format!(", {failed} failed (see the plug-in's log)"));
    }
    Ok(json!({"message": text, "sent": sent, "failed": failed}))
}

fn fetch(req: &Request) -> Result<Value, String> {
    let base = match api() {
        Ok(b) => b,
        Err(e) => return message(e),
    };
    let Some(downloads) = host::chosen_folder("downloads") else {
        return message("Choose a downloads folder on the plug-in's Settings tab first.");
    };
    let Some(name) = plain_name(req.arg("name")) else {
        return message("Give the name of a file on the server.");
    };
    let to = join(&downloads, &name);
    if host::stat(&to)?.is_some() {
        return message(format!("{name} is in the downloads folder already."));
    }
    let r = host::http_download(&format!("{base}/files/{name}"), json!({}), &to, false)?;
    match r.saved {
        Some(saved) => Ok(json!({"message": format!("Saved {name}, {} bytes.", r.size.unwrap_or(0)), "saved": saved})),
        None => message(format!("The server answered {}: {}", r.status, r.text())),
    }
}

fn status() -> Result<Value, String> {
    let base = match api() {
        Ok(b) => b,
        Err(e) => return message(e),
    };
    let r = host::http_request(json!({"url": format!("{base}/status"), "responseBase64": true, "timeout": 5}))?;
    let server = r.headers.get("server").and_then(Value::as_str).unwrap_or("unnamed");
    Ok(json!({"message": format!("The server ({server}) answered {} with {} bytes.", r.status, r.body.len()), "status": r.status}))
}

// --- SFTP -----------------------------------------------------------------------------------

/// The SFTP server from the settings: a saved upload server, or a host with a user and the
/// password kept in the secret store (never read by the plug-in: the host reads it to log in).
fn sftp_server() -> Result<sftp::Server, String> {
    let saved = text("sftpSaved");
    if !saved.is_empty() {
        return Ok(sftp::Server::saved(&saved));
    }
    let (h, user) = (text("sftpHost"), text("sftpUser"));
    if h.is_empty() || user.is_empty() {
        return Err("Set a saved upload server, or an SFTP host and user, on the plug-in's Settings tab first.".into());
    }
    Ok(sftp::Server::with_password(&h, &user, "sftpPassword"))
}

/// The remote folder from the settings, without a trailing `/`.
fn remote_folder() -> String {
    let f = text("sftpFolder");
    let f = f.trim_end_matches('/');
    if f.is_empty() { ".".into() } else { f.to_string() }
}

fn sftp_check() -> Result<Value, String> {
    let server = match sftp_server() {
        Ok(s) => s,
        Err(e) => return message(e),
    };
    // a saved server's key is pinned in the app; a host of the plug-in's own is trusted by the user
    // for this plug-in, asked here (from a command they started) when the first call that logs in
    // meets a key that isn't trusted yet
    let mut fingerprint = String::new();
    if let Some(h) = server.0["host"].as_str() {
        let key = sftp::host_key(&sftp::Server::at(h))?;
        host::log(&format!("{}:{} host key {} ({})", key.host, key.port, key.fingerprint, if key.trusted { "trusted" } else { "not trusted yet" }));
        fingerprint = key.fingerprint;
    }
    let what = match sftp::stat(&server, &remote_folder())? {
        Some(e) if e.dir => "the remote folder is there",
        Some(_) => "the remote folder's name is a file",
        None => "the first backup makes the remote folder",
    };
    let key_text = if fingerprint.is_empty() { String::new() } else { format!("Host key {fingerprint}; ") };
    Ok(json!({"message": format!("{key_text}logged in; {what}."), "fingerprint": fingerprint}))
}

fn backup(req: &Request) -> Result<Value, String> {
    let server = sftp_server()?;
    let ids = req.selection();
    if ids.is_empty() {
        return message("Select the photos to back up first.");
    }
    let total = ids.len();
    let folder = remote_folder();
    let mut next = req.state().as_u64().map_or(0, |n| n as usize).min(total);
    if next == 0 {
        sftp::mkdir(&server, &folder, true)?;
    }
    let end = next.saturating_add(PER_CALL).min(total);
    for id in ids.get(next..end).unwrap_or_default() {
        if job::cancelled() {
            return message(format!("Stopped after {next} of {total} photos"));
        }
        job::detail(id);
        let result = original(id).and_then(|path| {
            let to = format!("{folder}/{}", file_name(&path));
            let size = host::stat(&path)?.map(|s| s.size).ok_or_else(|| format!("{path} is gone"))?;
            match sftp::stat(&server, &to)? {
                Some(e) if !e.dir && e.size == size => Ok(false),
                there => sftp::upload(&server, &path, &to, there.is_some()).map(|_| true),
            }
        });
        match result {
            Ok(uploaded) => {
                if !uploaded {
                    host::log(&format!("photo {id}: already backed up"));
                }
                job::item_done();
            }
            Err(e) => job::item_failed(&format!("photo {id}: {e}")),
        }
        next += 1;
        job::progress(next as u64, total as u64);
    }
    if next < total {
        return Ok(job::continue_with(json!(next)));
    }
    let files = sftp::list(&server, &folder)?.into_iter().filter(|e| !e.dir).count();
    message(format!("Backed up {total} photo(s); the remote folder holds {files} file(s)."))
}

fn restore(req: &Request) -> Result<Value, String> {
    let server = match sftp_server() {
        Ok(s) => s,
        Err(e) => return message(e),
    };
    let Some(downloads) = host::chosen_folder("downloads") else {
        return message("Choose a downloads folder on the plug-in's Settings tab first.");
    };
    let Some(name) = plain_name(req.arg("name")) else {
        return message("Give the name of a file in the remote folder.");
    };
    let size = sftp::download(&server, &format!("{}/{name}", remote_folder()), &join(&downloads, &name), false)?;
    message(format!("Restored {name}, {size} bytes."))
}

// --- Printing -------------------------------------------------------------------------------

fn printers() -> Result<Value, String> {
    let cups = text("cups");
    let list = print::printers(Some(cups.as_str()).filter(|s| !s.is_empty()))?;
    if list.is_empty() {
        return message("The CUPS server shares no printers.");
    }
    let names: Vec<String> = list.iter().map(|p| format!("{} ({})", p.name, p.uri)).collect();
    Ok(json!({"message": format!("Printers: {}", names.join(", ")), "printers": list.iter().map(|p| p.uri.clone()).collect::<Vec<_>>()}))
}

fn print_selected(req: &Request) -> Result<Value, String> {
    let printer = text("printer");
    if printer.is_empty() {
        return message("Set the printer's ipp:// address on the plug-in's Settings tab first (List Printers finds it).");
    }
    let jpegs: Vec<(String, String)> =
        req.selection().into_iter().filter_map(|id| original(&id).ok().map(|p| (id, p))).filter(|(_, p)| content_type(p) == "image/jpeg").collect();
    if jpegs.is_empty() {
        return message("Select photos whose originals are JPEGs.");
    }
    let info = print::info(&printer)?;
    let takes_jpeg = info["formats"].as_array().is_none_or(|f| f.iter().any(|f| f == "image/jpeg"));
    if !takes_jpeg {
        return message(format!("{} doesn't print JPEGs.", info["name"].as_str().unwrap_or("The printer")));
    }
    let copies = host::setting("copies").as_f64().map_or(1, |c| c.clamp(1.0, 99.0) as u32);
    let quality = match host::setting("quality").as_str() {
        Some("draft") => 3,
        Some("high") => 5,
        _ => 4,
    };
    let options = print::Options { print_quality: Some(quality), ..Default::default() };
    let mut states = Vec::new();
    for (id, path) in jpegs {
        let sent = print::send(&printer, &path, print::Format::Jpeg, copies, Some(file_name(&path)), &options)?;
        for w in &sent.warnings {
            host::log(&format!("photo {id}: {w}"));
        }
        let state = print::status(&printer, sent.job)?;
        states.push(json!({"photo": id, "job": sent.job, "state": state.state}));
    }
    Ok(json!({"message": format!("Sent {} photo(s) to the printer.", states.len()), "jobs": states}))
}

export_plugin!(MANIFEST, handle);
