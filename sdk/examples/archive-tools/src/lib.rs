//! Example plug-in: large files, folder and host settings, and secrets. Build: `cargo build
//! --release --target wasm32-unknown-unknown`, then install
//! `target/wasm32-unknown-unknown/release/archive_tools.wasm` from the Plug-in Manager. Needs the
//! `fsFiles`, `folderSettings` and `secrets` hosts.
//!
//! Its manifest names no folder and no server: the user picks them on the plug-in's Settings tab,
//! and what they pick is granted for as long as it stays picked.
//!
//! - **Settings**: *Photos folder* (a `folder` setting, read: the originals below it can be
//!   copied), *Archive folder* (a `folder` setting with `write`), *Server* (a `host` setting) and
//!   *API token* (a `secret` setting, kept in the app's secret store, never in `settings.get`).
//! - **Copy to Archive** (menu command): copies the selected photos' originals to
//!   `<archive>/<year>/<file name>` with `host::copy`, which the host makes without the bytes
//!   passing through the plug-in, synced and checked against each photo's `content_hash`. It
//!   checks the free space first (`host::free_space`), makes the year folders (`host::mkdir`),
//!   skips a photo already archived at the same size (`host::stat`), keeps the previous index as
//!   `index.prev.txt` (`host::rename`) and writes the new `index.txt` in pieces
//!   (`host::write_begin` / `write_chunk` / `write_end`). A plain command, so its copies must end
//!   within the call's time limit; copying more than that is a job's work (`job-tools` shows how
//!   one goes on with `{continue}`, and there each copy's time doesn't count).
//! - **Verify Archive** (menu command): reads `index.txt` 64 KiB at a time (`host::read`, as one
//!   would a file of any size) and checks that each file it lists is there at its size.
//! - **Server Status** (menu command): says which server is chosen and whether a token is kept,
//!   never the token itself (`host::chosen_host`, `host::secret`). A session it derives from the
//!   token is kept under a name of the plug-in's own (`host::secret_set`), as a refreshed token
//!   would be; **Forget Session** deletes it (`host::secret_delete`).

use lcc_plugin_sdk::serde_json::{Value, json};
use lcc_plugin_sdk::{Request, export_plugin, host};

const MANIFEST: &str = r#"{
  "id": "org.example.archive-tools",
  "name": "Archive Tools (example)",
  "version": "1.0.0",
  "requires": ["settings", "fsFiles", "folderSettings", "secrets"],
  "description": "Copies originals to an archive folder you choose, checks it, and keeps a server token in the secret store",
  "author": "the app's authors",
  "license": "MIT",
  "permissions": {"catalog": true, "secrets": true},
  "settings": [
    {"key": "photos", "label": "Photos folder", "type": "folder"},
    {"key": "archive", "label": "Archive folder", "type": "folder", "write": true},
    {"key": "server", "label": "Server", "type": "host"},
    {"key": "token", "label": "API token", "type": "secret"}
  ],
  "commands": [
    {"id": "archive", "label": "Copy to Archive"},
    {"id": "verify", "label": "Verify Archive"},
    {"id": "status", "label": "Server Status"},
    {"id": "forget", "label": "Forget Session"}
  ]
}"#;

/// The secret this plug-in keeps of its own (next to the user's `token`).
const SESSION: &str = "session";
/// How much of the index `verify` reads per call.
const READ_CHUNK: u64 = 64 << 10;

fn handle(req: &Request) -> Result<Value, String> {
    match (req.hook(), req.command()) {
        ("command", "archive") => archive(req),
        ("command", "verify") => verify(),
        ("command", "status") => status(),
        ("command", "forget") => forget(),
        (hook, command) => Err(format!("unsupported hook {hook} {command}")),
    }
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

/// One photo to copy, from `photo.inspect`.
struct Original {
    path: String,
    size: u64,
    hash: Option<String>,
    year: String,
}

fn original(id: &str) -> Result<Original, String> {
    let v = host::call("photo.inspect", json!({"id": id}))?;
    let path = v["source"]["path"].as_str().ok_or_else(|| format!("photo {id} has no file"))?.to_string();
    let year = v["captured"].as_str().and_then(|c| c.get(..4)).filter(|y| y.chars().all(|c| c.is_ascii_digit())).unwrap_or("Undated");
    Ok(Original { path, size: v["file_size"].as_u64().unwrap_or(0), hash: v["content_hash"].as_str().map(str::to_string), year: year.to_string() })
}

/// Reads a whole file in [`READ_CHUNK`] pieces; empty when there is none.
fn read_all(path: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    if host::stat(path)?.is_none() {
        return Ok(out);
    }
    loop {
        let chunk = host::read(path, out.len() as u64, READ_CHUNK)?;
        out.extend_from_slice(&chunk.data);
        if chunk.eof || chunk.data.is_empty() {
            return Ok(out);
        }
    }
}

fn archive(req: &Request) -> Result<Value, String> {
    let Some(archive) = host::chosen_folder("archive") else {
        return Ok(json!({"message": "Choose an archive folder on the plug-in's Settings tab first."}));
    };
    let ids = req.selection();
    if ids.is_empty() {
        return Ok(json!({"message": "Select the photos to archive first."}));
    }
    let photos: Vec<(String, Result<Original, String>)> = ids.iter().map(|id| (id.clone(), original(id))).collect();
    let needed: u64 = photos.iter().filter_map(|(_, o)| o.as_ref().ok()).map(|o| o.size).sum();
    if let Some(free) = host::free_space(&archive)?
        && free < needed
    {
        return Ok(json!({"message": format!("The archive's drive has {free} bytes free; these photos need {needed}.")}));
    }

    let index = join(&archive, "index.txt");
    let mut text = String::from_utf8_lossy(&read_all(&index)?).into_owned();
    let (mut copied, mut skipped, mut failed) = (0usize, 0usize, 0usize);
    for (id, photo) in photos {
        let o = match photo {
            Ok(o) => o,
            Err(e) => {
                host::log(&format!("photo {id}: {e}"));
                failed += 1;
                continue;
            }
        };
        let folder = join(&archive, &o.year);
        let name = file_name(&o.path);
        let to = join(&folder, name);
        if host::stat(&to)?.is_some_and(|s| !s.dir && s.size == o.size) {
            skipped += 1;
            continue;
        }
        let result = host::mkdir(&folder).and_then(|()| host::copy(&o.path, &to, o.hash.as_deref(), false));
        match result {
            Ok(size) => {
                text.push_str(&format!("{}/{name}\t{size}\n", o.year));
                copied += 1;
            }
            Err(e) => {
                host::log(&format!("photo {id}: {e}"));
                failed += 1;
            }
        }
    }
    if copied > 0 {
        // the previous index stays beside the new one
        if host::stat(&index)?.is_some() {
            host::rename(&index, &join(&archive, "index.prev.txt"), true)?;
        }
        let handle = host::write_begin(&index, true)?;
        for line in text.split_inclusive('\n') {
            host::write_chunk(handle, line.as_bytes())?;
        }
        host::write_end(handle)?;
    }
    let mut message = format!("Copied {copied} photo(s), {skipped} already archived");
    if failed > 0 {
        message.push_str(&format!(", {failed} failed (see the plug-in's log)"));
    }
    Ok(json!({"message": message, "copied": copied, "skipped": skipped, "failed": failed}))
}

fn verify() -> Result<Value, String> {
    let Some(archive) = host::chosen_folder("archive") else {
        return Ok(json!({"message": "Choose an archive folder on the plug-in's Settings tab first."}));
    };
    let text = String::from_utf8_lossy(&read_all(&join(&archive, "index.txt"))?).into_owned();
    let (mut ok, mut bad) = (0usize, Vec::new());
    for line in text.lines().filter(|l| !l.is_empty()) {
        let Some((rel, size)) = line.split_once('\t') else { continue };
        let want: u64 = size.trim().parse().unwrap_or(0);
        let path = rel.split('/').fold(archive.clone(), |p, part| join(&p, part));
        match host::stat(&path)? {
            Some(s) if !s.dir && s.size == want => ok += 1,
            _ => bad.push(rel.to_string()),
        }
    }
    for b in &bad {
        host::log(&format!("missing or changed: {b}"));
    }
    Ok(json!({"message": format!("{ok} of {} archived file(s) match", ok + bad.len()), "ok": ok, "bad": bad}))
}

fn status() -> Result<Value, String> {
    let Some(server) = host::chosen_host("server") else {
        return Ok(json!({"message": "Allow a server on the plug-in's Settings tab first."}));
    };
    let Some(token) = host::secret("token")? else {
        return Ok(json!({"message": format!("Server {server}: no API token kept.")}));
    };
    // a real plug-in would sign in here (`host::http` to the chosen server, which is granted) and
    // keep the session it gets; this one only derives a stand-in
    let session = match host::secret(SESSION)? {
        Some(s) => s,
        None => {
            let s = format!("session-{}-{}", server, token.len());
            host::secret_set(SESSION, &s)?;
            s
        }
    };
    host::log(&format!("status for {server}; session {session}"));
    Ok(json!({"message": format!("Server {server}: an API token is kept; signed in."), "server": server}))
}

fn forget() -> Result<Value, String> {
    let had = host::secret_delete(SESSION)?;
    Ok(json!({"message": if had { "Session forgotten." } else { "No session was kept." }}))
}

export_plugin!(MANIFEST, handle);
