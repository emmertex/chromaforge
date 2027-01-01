//! Guest WASM plug-in SDK (ABI v1; see `docs/plugins.md`).
//! `export_plugin!(package: MANIFEST, handle)` fills `version`, `description`, `author`, `homepage`, `repository`, `license` from `Cargo.toml` when absent in JSON.
//! A command with a `dialog` says how its window behaves: `"dialogKeeps": "fixed"` (a short question), `"untilQuit"` or `"acrossRestarts"`.
//! No `unsafe` blocks; only `#[unsafe(no_mangle)]` on the four ABI exports.

use std::cell::RefCell;
use std::collections::BTreeMap;

pub use serde_json;
use serde_json::{Value, json};

pub const ABI_VERSION: i32 = 1;

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "host")]
unsafe extern "C" {
    #[link_name = "call"]
    safe fn host_call(ptr: i32, len: i32) -> i32;
    #[link_name = "response"]
    safe fn host_response(ptr: i32);
    #[link_name = "log"]
    safe fn host_log(ptr: i32, len: i32);
}

#[cfg(not(target_arch = "wasm32"))]
fn host_call(_: i32, _: i32) -> i32 {
    -1
}
#[cfg(not(target_arch = "wasm32"))]
fn host_response(_: i32) {}
#[cfg(not(target_arch = "wasm32"))]
fn host_log(_: i32, _: i32) {}

thread_local! {
    static BUFFERS: RefCell<BTreeMap<usize, Vec<u8>>> = const { RefCell::new(BTreeMap::new()) };
    static REPLY: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static MANIFEST: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

fn addr(v: &[u8]) -> i32 {
    v.as_ptr() as usize as i32
}

fn pack(v: &[u8]) -> i64 {
    ((v.len() as i64) << 32) | (addr(v) as u32 as i64)
}

#[doc(hidden)]
pub fn __alloc(len: i32) -> i32 {
    let v = vec![0u8; len.max(1) as usize];
    let p = addr(&v);
    BUFFERS.with(|b| b.borrow_mut().insert(p as u32 as usize, v));
    p
}

#[doc(hidden)]
pub fn __manifest(text: &str) -> i64 {
    MANIFEST.with(|m| {
        let mut m = m.borrow_mut();
        *m = text.as_bytes().to_vec();
        pack(&m)
    })
}

#[doc(hidden)]
pub fn __handle(ptr: i32, len: i32, handler: fn(&Request) -> Result<Value, String>) -> i64 {
    let bytes = BUFFERS.with(|b| b.borrow_mut().remove(&(ptr as u32 as usize))).unwrap_or_default();
    let bytes = bytes.get(..len.max(0) as usize).unwrap_or(&bytes);
    let reply = match serde_json::from_slice::<Value>(bytes) {
        Ok(v) => match handler(&Request(v)) {
            Ok(v) => json!({"ok": v}),
            Err(e) => json!({"error": e}),
        },
        Err(e) => json!({"error": format!("bad request: {e}")}),
    };
    REPLY.with(|r| {
        let mut r = r.borrow_mut();
        *r = serde_json::to_vec(&reply).unwrap_or_else(|_| br#"{"error":"reply not serializable"}"#.to_vec());
        pack(&r)
    })
}

#[derive(Clone, Debug)]
pub struct Request(pub Value);

impl Request {
    /// Hook name: `command`, `command.prepare`, `settings.prepare`, `export`, `export.destination`, `metadata`, `publish.{upload,delete,comments,begin,end}`, `program.end`, `beforeImport`, `afterImport`, `job`, `watch`, `timer`.
    pub fn hook(&self) -> &str {
        self.0.get("hook").and_then(Value::as_str).unwrap_or("")
    }
    pub fn command(&self) -> &str {
        self.0.get("command").and_then(Value::as_str).unwrap_or("")
    }
    pub fn arg(&self, key: &str) -> &Value {
        self.0.get("args").and_then(|a| a.get(key)).unwrap_or(&Value::Null)
    }
    pub fn selection(&self) -> Vec<String> {
        self.0
            .get("selection")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default()
    }
    /// `{kind: "album"|"smartAlbum", id, name, quick?}` | `{kind: "folder", path}` | `{kind: "allPhotos"}` | `{kind: "other", name}` | null.
    pub fn source(&self) -> &Value {
        self.get("source")
    }
    pub fn source_album(&self) -> Option<&str> {
        let s = self.source();
        (s.get("kind").and_then(Value::as_str) == Some("album")).then(|| s.get("id").and_then(Value::as_str)).flatten()
    }
    pub fn get(&self, key: &str) -> &Value {
        self.0.get(key).unwrap_or(&Value::Null)
    }
    /// Job/queued-work state from last reply (`command`/`job`); null on first call.
    pub fn state(&self) -> &Value {
        self.get("state")
    }
    pub fn label(&self) -> &str {
        self.0.get("label").and_then(Value::as_str).unwrap_or("")
    }
    pub fn run(&self) -> &str {
        self.0.get("run").and_then(Value::as_str).unwrap_or("")
    }
    pub fn program(&self) -> &str {
        self.0.get("program").and_then(Value::as_str).unwrap_or("")
    }
    /// `program.end`: `exited` | `cancelled` | `quit` (~2s grace) | `failed`.
    pub fn status(&self) -> &str {
        self.0.get("status").and_then(Value::as_str).unwrap_or("")
    }
    /// `program.end` (`exited`): `None` on macOS (`open`) or signal termination.
    pub fn code(&self) -> Option<i64> {
        self.0.get("code").and_then(Value::as_i64)
    }
    /// `program.end`: read-only run dir. `beforeImport` (`importFiles`): rw scratch dir, deleted after import.
    pub fn tmp_dir(&self) -> &str {
        self.0.get("tmpDir").and_then(Value::as_str).unwrap_or("")
    }
    pub fn destination(&self) -> &str {
        self.0.get("destination").and_then(Value::as_str).unwrap_or("")
    }
    /// `(path, photo_id)` (`export` | `export.destination`).
    pub fn files(&self) -> Vec<(String, String)> {
        self.0
            .get("files")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|f| {
                        let path = f.get("path")?.as_str()?.to_string();
                        let photo = match f.get("photo") {
                            Some(Value::String(s)) => s.clone(),
                            Some(Value::Number(n)) => n.to_string(),
                            _ => String::new(),
                        };
                        Some((path, photo))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
    pub fn path(&self) -> &str {
        self.0.get("path").and_then(Value::as_str).unwrap_or("")
    }
    pub fn size(&self) -> u64 {
        self.0.get("size").and_then(Value::as_u64).unwrap_or(0)
    }
    /// `beforeImport` (`importFiles`): original path if replaced by an earlier plug-in.
    pub fn original(&self) -> Option<&str> {
        self.0.get("original").and_then(Value::as_str)
    }
    /// `beforeImport`: `"add"` | `"copy"` | `"move"`. Temporary replacements require non-`"add"`.
    pub fn import_mode(&self) -> &str {
        self.0.get("mode").and_then(Value::as_str).unwrap_or("add")
    }
    /// `beforeImport`: `false` for auto-import/watched/tether/scripted; defaults `true`.
    pub fn attended(&self) -> bool {
        self.0.get("attended").and_then(Value::as_bool).unwrap_or(true)
    }
    /// `beforeImport` (`importFiles`): `{plugin, replace?, temporary?, failed?}` from prior plug-in.
    pub fn previous(&self) -> Option<&Value> {
        self.0.get("previous")
    }
    /// `afterImport`: `photo.inspect` JSON array.
    pub fn imported(&self) -> Vec<&Value> {
        self.0.get("photos").and_then(Value::as_array).map(|a| a.iter().collect()).unwrap_or_default()
    }
    /// `publish.{upload,delete,end}` (`publishBatch`): context from `publish.begin`.
    pub fn context(&self) -> &Value {
        self.get("context")
    }
    pub fn run_counts(&self) -> RunCounts {
        let c = self.get("counts");
        let n = |k: &str| c.get(k).and_then(Value::as_u64).unwrap_or(0);
        RunCounts { new: n("new"), update: n("update"), remove: n("remove") }
    }
    /// `publish.end` (`publishBatch`): failures, removals, then publications (truncated at cancel).
    pub fn run_results(&self) -> Vec<RunResult> {
        self.0
            .get("results")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|r| RunResult {
                        photo: r.get("photo").and_then(Value::as_str).unwrap_or_default().to_string(),
                        remote_id: r.get("remoteId").and_then(Value::as_str).map(str::to_string),
                        removed: r.get("removed").and_then(Value::as_bool).unwrap_or(false),
                        error: r.get("error").and_then(Value::as_str).map(str::to_string),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
    pub fn watch_id(&self) -> &str {
        self.0.get("watch").and_then(Value::as_str).unwrap_or("")
    }
    pub fn watched_files(&self) -> Vec<WatchedFile> {
        self.0
            .get("files")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|f| {
                        let path = f.get("path").and_then(Value::as_str)?.to_string();
                        Some(WatchedFile { path, size: f.get("size").and_then(Value::as_u64).unwrap_or(0) })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
    pub fn timer_id(&self) -> &str {
        self.0.get("timer").and_then(Value::as_str).unwrap_or("")
    }
    pub fn cancelled(&self) -> bool {
        self.0.get("cancelled").and_then(Value::as_bool).unwrap_or(false)
    }
    /// True when `run_results` was capped at 10,000.
    pub fn truncated(&self) -> bool {
        self.0.get("truncated").and_then(Value::as_bool).unwrap_or(false)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WatchedFile {
    pub path: String,
    pub size: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RunCounts {
    pub new: u64,
    pub update: u64,
    pub remove: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunResult {
    pub photo: String,
    pub remote_id: Option<String>,
    pub removed: bool,
    pub error: Option<String>,
}

/// A `publish.begin` reply: `context` (any JSON, up to 64 KiB) comes back as
/// [`Request::context`] in every `publish.upload`, `publish.delete` and `publish.end` of the run.
pub fn publish_begun(context: Value) -> Value {
    json!({ "context": context })
}

/// A `publish.end` reply: where the published collection can be seen (shown with the run's result).
pub fn publish_ended(url: Option<&str>) -> Value {
    match url {
        Some(u) => json!({ "url": u }),
        None => json!({}),
    }
}

/// Where an imported photo came from ([`imported_from`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportOrigin {
    /// The file the import read (a plug-in's replacement, when there was one).
    pub from: String,
    /// The file the import found, when a plug-in's `beforeImport` hook replaced it.
    pub replaced_from: Option<String>,
    /// A plug-in's replacement that failed to import: `from` (the file the import found) was
    /// imported in its place. Named only: a temporary one is gone by then.
    pub replacement_failed: Option<String>,
    /// The XMP sidecars the import took along: beside the file it found (the original, when a
    /// plug-in replaced it).
    pub sidecars: Vec<String>,
    /// The companion JPEG the import took along with a raw (beside the file it found).
    pub companion: Option<String>,
}

/// Where photo `photo` (one of [`Request::imported`]) came from (`importFiles`): its `import`
/// field, `None` when it has none (a photo brought back from Recently Deleted). The files it names
/// are lent to the call for reading, as is the photo's own file; a moved or temporary source may
/// be gone.
pub fn imported_from(photo: &Value) -> Option<ImportOrigin> {
    let i = photo.get("import")?;
    let text = |k: &str| i.get(k).and_then(Value::as_str).map(str::to_string);
    Some(ImportOrigin {
        from: text("from")?,
        replaced_from: text("replacedFrom"),
        replacement_failed: text("replacementFailed"),
        sidecars: i
            .get("sidecars")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default(),
        companion: text("companion"),
    })
}

/// `beforeImport` reply: substitute `path`. `temporary` deletes `path` after copy (requires non-`"add"` `import_mode` and `tmp_dir` or writable root).
pub fn replace_with(path: &str, temporary: bool) -> Value {
    if temporary { json!({"replace": path, "temporary": true}) } else { json!({ "replace": path }) }
}

/// `width × height` 8-bit sRGB, interleaved RGB rows top-to-bottom.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pixels {
    pub width: usize,
    pub height: usize,
    pub rgb: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HttpResponse {
    pub status: u16,
    pub content_type: Option<String>,
    /// Redirect target (redirects not followed).
    pub location: Option<String>,
    /// Lowercase header names; repeated values joined by `, ` (`set-cookie` by `\n`).
    pub headers: serde_json::Map<String, Value>,
    pub body: Vec<u8>,
    /// `saveTo` path (2xx only).
    pub saved: Option<String>,
    pub size: Option<u64>,
}

impl HttpResponse {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

pub fn form_text(name: &str, text: &str) -> Value {
    json!({"name": name, "text": text})
}

pub fn form_file(name: &str, path: &str, content_type: &str) -> Value {
    json!({"name": name, "file": path, "contentType": content_type})
}

/// Form memory part (text + memory parts <= 8 MiB total).
pub fn form_bytes(name: &str, filename: &str, content_type: &str, bytes: &[u8]) -> Value {
    json!({"name": name, "filename": filename, "contentType": content_type, "base64": crate::base64::encode(bytes)})
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub dir: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stat {
    pub size: u64,
    /// Unix epoch seconds.
    pub mtime: Option<i64>,
    pub dir: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chunk {
    pub data: Vec<u8>,
    pub size: u64,
    pub eof: bool,
}

/// Standard padded base64.
pub mod base64 {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    const INVALID: u8 = 0xff;
    const DECODE: [u8; 256] = {
        let mut t = [INVALID; 256];
        let mut i = 0;
        while i < 64 {
            t[ALPHABET[i] as usize] = i as u8;
            i += 1;
        }
        t
    };

    pub fn encode(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
        for chunk in bytes.chunks(3) {
            let b = [chunk[0], chunk.get(1).copied().unwrap_or(0), chunk.get(2).copied().unwrap_or(0)];
            let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
            for i in 0..4 {
                out.push(if i <= chunk.len() { char::from(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize]) } else { '=' });
            }
        }
        out
    }

    pub fn decode(text: &str) -> Result<Vec<u8>, String> {
        decode_bytes(text.as_bytes())
    }

    /// [`decode`] of base64 bytes, a whole group of four at a time.
    pub fn decode_bytes(s: &[u8]) -> Result<Vec<u8>, String> {
        if !s.len().is_multiple_of(4) {
            return Err("base64 length must be a multiple of 4".into());
        }
        let Some((body, last)) = s.len().checked_sub(4).map(|n| s.split_at(n)) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::with_capacity(s.len() / 4 * 3);
        for c in body.as_chunks::<4>().0 {
            let (a, b, x, y) = (DECODE[usize::from(c[0])], DECODE[usize::from(c[1])], DECODE[usize::from(c[2])], DECODE[usize::from(c[3])]);
            // every valid value fits in 6 bits; INVALID (also `=` before the end) doesn't
            if (a | b | x | y) & 0xc0 != 0 {
                return Err(if c.contains(&b'=') { "bad base64 padding" } else { "bad base64 character" }.into());
            }
            let n = (u32::from(a) << 18) | (u32::from(b) << 12) | (u32::from(x) << 6) | u32::from(y);
            out.push((n >> 16) as u8);
            out.push((n >> 8) as u8);
            out.push(n as u8);
        }
        let pad = last.iter().rev().take_while(|&&b| b == b'=').count();
        if pad > 2 {
            return Err("bad base64 padding".into());
        }
        let mut n = 0u32;
        for &b in &last[..4 - pad] {
            let v = DECODE[usize::from(b)];
            if v == INVALID {
                return Err("bad base64 character".into());
            }
            n = (n << 6) | u32::from(v);
        }
        n <<= 6 * pad as u32;
        out.extend_from_slice(&[(n >> 16) as u8, (n >> 8) as u8, n as u8][..3 - pad]);
        Ok(out)
    }
}

pub mod host {
    use super::*;

    pub fn call(method: &str, params: Value) -> Result<Value, String> {
        parse_reply(&call_raw(method, params)?)
    }

    fn call_raw(method: &str, params: Value) -> Result<Vec<u8>, String> {
        let req = serde_json::to_vec(&json!({"method": method, "params": params})).map_err(|e| e.to_string())?;
        let n = host_call(addr(&req), req.len() as i32);
        if n < 0 {
            return Err("no host".into());
        }
        let mut buf = vec![0u8; n as usize];
        host_response(buf.as_mut_ptr() as usize as i32);
        // host wrote into `buf`; black_box prevents zero-init optimization
        Ok(std::hint::black_box(buf))
    }

    pub(crate) fn parse_reply(buf: &[u8]) -> Result<Value, String> {
        let mut reply: Value = serde_json::from_slice(buf).map_err(|e| format!("bad host reply: {e}"))?;
        if let Some(e) = reply.get("error") {
            return Err(e.as_str().map_or_else(|| e.to_string(), str::to_string));
        }
        Ok(reply.get_mut("ok").map(Value::take).unwrap_or(Value::Null))
    }

    pub fn log(line: &str) {
        host_log(addr(line.as_bytes()), line.len() as i32);
    }

    pub fn query(params: Value) -> Result<Value, String> {
        call("catalog.query", params)
    }

    pub fn ns_get(photo: &str) -> Result<Value, String> {
        call("ns.get", json!({"photo": photo}))
    }

    pub fn ns_set(photo: &str, key: &str, value: Value) -> Result<(), String> {
        call("ns.set", json!({"photo": photo, "key": key, "value": value})).map(|_| ())
    }

    pub fn settings() -> Result<Value, String> {
        call("settings.get", json!({}))
    }

    pub fn setting(key: &str) -> Value {
        settings().ok().and_then(|mut s| s.get_mut(key).map(Value::take)).unwrap_or(Value::Null)
    }

    /// `Value::Null` resets to default; host validates/clamps and returns stored value.
    pub fn set_setting(key: &str, value: Value) -> Result<Value, String> {
        call("settings.set", json!({"key": key, "value": value}))
    }

    /// Requires `"folderSettings"`; grants folder while chosen.
    pub fn chosen_folder(key: &str) -> Option<String> {
        setting(key).as_str().filter(|s| !s.is_empty()).map(str::to_string)
    }

    /// Requires `"folderSettings"`; grants host while chosen.
    pub fn chosen_host(key: &str) -> Option<String> {
        chosen_folder(key)
    }

    /// Requires `"secrets"` + `"secrets": true`; value redacted in logs.
    pub fn secret(name: &str) -> Result<Option<String>, String> {
        call("secrets.get", json!({"name": name})).map(|v| v.as_str().map(str::to_string))
    }

    /// Max 16 KiB.
    pub fn secret_set(name: &str, value: &str) -> Result<(), String> {
        call("secrets.set", json!({"name": name, "value": value})).map(|_| ())
    }

    pub fn secret_delete(name: &str) -> Result<bool, String> {
        call("secrets.delete", json!({"name": name})).map(|v| v.as_bool().unwrap_or(false))
    }

    pub fn read_text(path: &str) -> Result<String, String> {
        call("fs.readText", json!({"path": path})).map(|v| v.as_str().unwrap_or_default().to_string())
    }

    pub fn write_text(path: &str, text: &str) -> Result<(), String> {
        call("fs.writeText", json!({"path": path, "text": text})).map(|_| ())
    }

    pub fn read_bytes(path: &str) -> Result<Vec<u8>, String> {
        call("fs.readBytes", json!({"path": path})).and_then(|v| crate::base64::decode(v.as_str().unwrap_or_default()))
    }

    pub fn write_bytes(path: &str, bytes: &[u8]) -> Result<(), String> {
        call("fs.writeBytes", json!({"path": path, "base64": crate::base64::encode(bytes)})).map(|_| ())
    }

    pub fn remove(path: &str) -> Result<(), String> {
        call("fs.remove", json!({"path": path})).map(|_| ())
    }

    pub fn exists(path: &str) -> Result<bool, String> {
        call("fs.exists", json!({"path": path})).map(|v| v.as_bool().unwrap_or(false))
    }

    pub fn list(path: &str) -> Result<Vec<crate::Entry>, String> {
        let v = call("fs.list", json!({"path": path}))?;
        Ok(v.as_array()
            .map(|a| {
                a.iter()
                    .map(|e| crate::Entry { name: e["name"].as_str().unwrap_or_default().to_string(), dir: e["dir"].as_bool().unwrap_or(false) })
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Requires `"fsFiles"`.
    pub fn stat(path: &str) -> Result<Option<crate::Stat>, String> {
        let v = call("fs.stat", json!({"path": path}))?;
        if v.is_null() {
            return Ok(None);
        }
        Ok(Some(crate::Stat { size: v["size"].as_u64().unwrap_or(0), mtime: v["mtime"].as_i64(), dir: v["dir"].as_bool().unwrap_or(false) }))
    }

    /// Requires `"fsFiles"`. Max 8 MiB/call.
    pub fn read(path: &str, offset: u64, length: u64) -> Result<crate::Chunk, String> {
        let v = call("fs.read", json!({"path": path, "offset": offset, "length": length}))?;
        Ok(crate::Chunk {
            data: crate::base64::decode(v["data"].as_str().unwrap_or_default())?,
            size: v["size"].as_u64().unwrap_or(0),
            eof: v["eof"].as_bool().unwrap_or(true),
        })
    }

    /// Requires `"fsFiles"`.
    pub fn free_space(path: &str) -> Result<Option<u64>, String> {
        call("fs.freeSpace", json!({"path": path})).map(|v| v.as_u64())
    }

    /// Requires `"fsFiles"`.
    pub fn mkdir(path: &str) -> Result<(), String> {
        call("fs.mkdir", json!({"path": path})).map(|_| ())
    }

    /// Requires `"fsFiles"`; `overwrite` replaces files only, never dirs.
    pub fn rename(from: &str, to: &str, overwrite: bool) -> Result<(), String> {
        call("fs.rename", json!({"from": from, "to": to, "overwrite": overwrite})).map(|_| ())
    }

    /// Requires `"fsFiles"`. Returns handle valid for this call; `write_end` atomically renames temp file.
    pub fn write_begin(path: &str, overwrite: bool) -> Result<u64, String> {
        let v = call("fs.writeBegin", json!({"path": path, "overwrite": overwrite}))?;
        v["handle"].as_u64().ok_or_else(|| "fs.writeBegin: no handle".to_string())
    }

    /// Max 8 MiB/chunk; returns total bytes written.
    pub fn write_chunk(handle: u64, bytes: &[u8]) -> Result<u64, String> {
        let v = call("fs.writeChunk", json!({"handle": handle, "base64": crate::base64::encode(bytes)}))?;
        Ok(v["written"].as_u64().unwrap_or(0))
    }

    /// Syncs and renames temp file; returns file size.
    pub fn write_end(handle: u64) -> Result<u64, String> {
        let v = call("fs.writeEnd", json!({"handle": handle}))?;
        Ok(v["size"].as_u64().unwrap_or(0))
    }

    pub fn write_large(path: &str, bytes: &[u8], overwrite: bool) -> Result<u64, String> {
        let h = write_begin(path, overwrite)?;
        for chunk in bytes.chunks(4 << 20) {
            write_chunk(h, chunk)?;
        }
        write_end(h)
    }

    /// Requires `"fsFiles"`. Host-side synced copy, verified against `expect_hash` (32-hex) or source.
    /// In a job: excluded from call time budget, reports progress, honours cancel.
    pub fn copy(from: &str, to: &str, expect_hash: Option<&str>, overwrite: bool) -> Result<u64, String> {
        let v = call("fs.copy", json!({"from": from, "to": to, "expectHash": expect_hash, "overwrite": overwrite}))?;
        Ok(v["size"].as_u64().unwrap_or(0))
    }

    pub fn http_bytes(method: &str, url: &str, headers: Value, content_type: &str, body: &[u8]) -> Result<Value, String> {
        call(
            "http.request",
            json!({"method": method, "url": url, "headers": headers, "contentType": content_type, "bodyBase64": crate::base64::encode(body)}),
        )
    }

    /// `[{program, name, granted, installed: [{bundleId?, path?, version?}]}]`.
    pub fn program_list() -> Result<Value, String> {
        call("program.list", json!({}))
    }

    /// `programs` perm. Substitutes `{tmpDir}` in `args`; triggers `program.end`. Returns `{run, tmpDir}`.
    pub fn program_start(program: &str, args: &[&str], files: Value, bundle_id: Option<&str>) -> Result<Value, String> {
        call("program.start", json!({"program": program, "args": args, "files": files, "bundleId": bundle_id}))
    }

    /// `programs` perm + `"programRun"`. Blocking `program_start`; hooks/jobs require `"hooks": true`. Returns `{code, tmpDir}`.
    pub fn program_run(program: &str, args: &[&str], files: Value, bundle_id: Option<&str>) -> Result<Value, String> {
        call("program.run", json!({"program": program, "args": args, "files": files, "bundleId": bundle_id}))
    }

    /// `"convert"` req. Lossless DNG to new `out` path; returns size. Excluded from job time budget.
    pub fn convert_to_dng(path: &str, out: &str) -> Result<u64, String> {
        let v = call("convert.toDng", json!({"path": path, "out": out}))?;
        Ok(v["size"].as_u64().unwrap_or(0))
    }

    /// `libraryAdd` perm. `path` must be under `from`'s dir. Returns `{photo, added, reloaded}`.
    pub fn library_add(path: &str, from: &str, stack: bool, album: Option<&str>) -> Result<Value, String> {
        call("library.add", json!({"path": path, "from": from, "stack": stack, "album": album}))
    }

    /// `libraryRemove` perm. Moves to Recently Deleted (files untouched). Returns `{removed, skipped}`.
    pub fn library_remove(ids: &[&str]) -> Result<Value, String> {
        call("library.remove", json!({ "ids": ids }))
    }

    /// `libraryImport` perm + req; `mode`: `"add"`|`"copy"`|`"move"`. Skips import hooks. Returns `{imported, restored, duplicates, failed}`.
    pub fn library_import(paths: &[&str], mode: &str, album: Option<&str>) -> Result<Value, String> {
        call("library.import", json!({"paths": paths, "mode": mode, "album": album}))
    }

    /// `pixels` perm. Pre-crop frame (oriented/lens-corrected), 8-bit sRGB, long edge clamped to 64..=1536.
    pub fn photo_pixels(photo: &str, long_edge: u32) -> Result<crate::Pixels, String> {
        pixels_reply(call_raw("photo.pixels", json!({"photo": photo, "longEdge": long_edge}))?)
    }

    /// The host's reply to `photo.pixels`, checked to hold `width × height` RGB pixels.
    pub(crate) fn pixels_reply(mut buf: Vec<u8>) -> Result<crate::Pixels, String> {
        // Decode & drain base64 before JSON parse to avoid double allocation in wasm interpreter.
        const KEY: &[u8] = b"\"data\":\"";
        let data = buf
            .windows(KEY.len())
            .position(|w| w == KEY)
            .map(|i| i + KEY.len())
            .and_then(|start| buf[start..].iter().position(|&b| b == b'"').map(|len| start..start + len));
        let rgb = match data {
            Some(r) => {
                let rgb = crate::base64::decode_bytes(&buf[r.clone()])?;
                buf.drain(r);
                Some(rgb)
            }
            None => None,
        };
        let v = parse_reply(&buf)?;
        let dim = |k: &str| v[k].as_u64().and_then(|n| usize::try_from(n).ok()).ok_or_else(|| format!("photo.pixels: no `{k}`"));
        let (width, height) = (dim("width")?, dim("height")?);
        let rgb = match rgb {
            Some(rgb) => rgb,
            None => crate::base64::decode(v["data"].as_str().unwrap_or_default())?,
        };
        // checked: wasm32 usize product can overflow
        if width.checked_mul(height).and_then(|n| n.checked_mul(3)) != Some(rgb.len()) {
            return Err(format!("photo.pixels: {} bytes for {width} × {height}", rgb.len()));
        }
        Ok(crate::Pixels { width, height, rgb })
    }

    /// `virtualCopy` perm. Returns copy id.
    pub fn virtual_copy(photo: &str, name: Option<&str>) -> Result<String, String> {
        let v = call("photo.virtualCopy", json!({"photo": photo, "name": name}))?;
        v["photo"].as_str().map(str::to_string).ok_or_else(|| "photo.virtualCopy: no `photo` in the reply".into())
    }

    /// `crop` perm. `rect` `[x0,y0,x1,y1]` normalized in `photo_pixels` frame rotated `angle` deg CW. Returns `{rect, angle}`.
    pub fn set_crop(photo: &str, rect: [f64; 4], angle: Option<f64>) -> Result<Value, String> {
        call("develop.setCrop", json!({"photo": photo, "rect": rect, "angle": angle}))
    }

    /// `network` perm. Returns `{status, contentType, location, body}`.
    pub fn http(method: &str, url: &str, headers: Value, body: Option<&str>) -> Result<Value, String> {
        call("http.request", json!({"method": method, "url": url, "headers": headers, "body": body}))
    }

    /// `http.request` (`"httpFiles"` req for file/multipart/saveTo/responseBase64). Base64 bodies decode to bytes.
    pub fn http_request(params: Value) -> Result<crate::HttpResponse, String> {
        let v = call("http.request", params)?;
        let body = match v["bodyBase64"].as_str() {
            Some(b) => crate::base64::decode(b)?,
            None => v["body"].as_str().unwrap_or_default().as_bytes().to_vec(),
        };
        Ok(crate::HttpResponse {
            status: v["status"].as_u64().and_then(|s| u16::try_from(s).ok()).unwrap_or(0),
            content_type: v["contentType"].as_str().map(str::to_string),
            location: v["location"].as_str().map(str::to_string),
            headers: v["headers"].as_object().cloned().unwrap_or_default(),
            body,
            saved: v["saved"].as_str().map(str::to_string),
            size: v["size"].as_u64(),
        })
    }

    /// Sends file `path` (any size, streamed by the host; a readable root or a lent file) as the
    /// body of a `method` request (`bodyFile`; needs `"httpFiles"`).
    pub fn http_send_file(method: &str, url: &str, headers: Value, content_type: &str, path: &str) -> Result<crate::HttpResponse, String> {
        http_request(json!({"method": method, "url": url, "headers": headers, "contentType": content_type, "bodyFile": path}))
    }

    /// Downloads `url` into file `save_to` (any size, streamed by the host to a temp file and put in
    /// place once whole; below a writable root), replacing a file there only with `overwrite`
    /// (`saveTo`; needs `"httpFiles"`). Only a 2xx answer is saved: check
    /// [`crate::HttpResponse::saved`]; another comes back in `body`.
    pub fn http_download(url: &str, headers: Value, save_to: &str, overwrite: bool) -> Result<crate::HttpResponse, String> {
        http_request(json!({"url": url, "headers": headers, "saveTo": save_to, "overwrite": overwrite}))
    }

    /// A `GET` whose answer comes back byte for byte, not as text (`responseBase64`; needs
    /// `"httpFiles"`).
    pub fn http_get_bytes(url: &str, headers: Value) -> Result<crate::HttpResponse, String> {
        http_request(json!({"url": url, "headers": headers, "responseBase64": true}))
    }

    /// Posts a `multipart/form-data` form (`multipart`; needs `"httpFiles"`): parts made with
    /// [`crate::form_text`], [`crate::form_file`] and [`crate::form_bytes`].
    pub fn http_form(url: &str, headers: Value, parts: Vec<Value>) -> Result<crate::HttpResponse, String> {
        http_request(json!({"method": "POST", "url": url, "headers": headers, "multipart": parts}))
    }
}

/// SFTP client (`sftp.*`; `"sftp"` req + `sftp` host perm). Requires trusted/pinned host key.
/// One connection per server/login per call; streamed transfers report progress and honour cancel in jobs.
pub mod sftp {
    use serde_json::{Value, json};

    /// Which server to reach and how to log in.
    #[derive(Clone, Debug, PartialEq)]
    pub struct Server(pub Value);

    impl Server {
        /// Saved app upload server (login/folder/host key managed by host).
        pub fn saved(name: &str) -> Server {
            Server(json!(name))
        }
        pub fn with_password(host: &str, user: &str, secret: &str) -> Server {
            Server(json!({"host": host, "user": user, "passwordSecret": secret}))
        }
        pub fn with_key(host: &str, user: &str, key_file: &str, passphrase_secret: Option<&str>) -> Server {
            Server(json!({"host": host, "user": user, "keyFile": key_file, "passphraseSecret": passphrase_secret}))
        }
        /// Host-only target for `host_key` (no login).
        pub fn at(host: &str) -> Server {
            Server(json!({"host": host}))
        }
        pub fn port(mut self, port: u16) -> Server {
            if let Value::Object(o) = &mut self.0 {
                o.insert("port".into(), json!(port));
            }
            self
        }
        /// Base dir for relative remote paths (not for saved servers).
        pub fn path(mut self, folder: &str) -> Server {
            if let Value::Object(o) = &mut self.0 {
                o.insert("path".into(), json!(folder));
            }
            self
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct HostKey {
        pub host: String,
        pub port: u16,
        pub fingerprint: String,
        pub trusted: bool,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Entry {
        pub name: String,
        pub dir: bool,
        pub size: u64,
        pub mtime: Option<i64>,
    }

    fn entry(v: &Value) -> Entry {
        Entry {
            name: v["name"].as_str().unwrap_or_default().to_string(),
            dir: v["dir"].as_bool().unwrap_or(false),
            size: v["size"].as_u64().unwrap_or(0),
            mtime: v["mtime"].as_i64(),
        }
    }

    fn call(method: &str, server: &Server, mut params: Value) -> Result<Value, String> {
        params["server"] = server.0.clone();
        crate::host::call(method, params)
    }

    pub fn host_key(server: &Server) -> Result<HostKey, String> {
        let v = call("sftp.hostKey", server, json!({}))?;
        Ok(HostKey {
            host: v["host"].as_str().unwrap_or_default().to_string(),
            port: v["port"].as_u64().and_then(|p| u16::try_from(p).ok()).unwrap_or(22),
            fingerprint: v["fingerprint"].as_str().unwrap_or_default().to_string(),
            trusted: v["trusted"].as_bool().unwrap_or(false),
        })
    }

    pub fn stat(server: &Server, path: &str) -> Result<Option<Entry>, String> {
        let v = call("sftp.stat", server, json!({"path": path}))?;
        Ok(if v.is_null() { None } else { Some(entry(&v)) })
    }

    pub fn list(server: &Server, path: &str) -> Result<Vec<Entry>, String> {
        let v = call("sftp.list", server, json!({"path": path}))?;
        Ok(v.as_array().map(|a| a.iter().map(entry).collect()).unwrap_or_default())
    }

    pub fn mkdir(server: &Server, path: &str, parents: bool) -> Result<(), String> {
        call("sftp.mkdir", server, json!({"path": path, "parents": parents})).map(|_| ())
    }

    pub fn rename(server: &Server, from: &str, to: &str, overwrite: bool) -> Result<(), String> {
        call("sftp.rename", server, json!({"from": from, "to": to, "overwrite": overwrite})).map(|_| ())
    }

    pub fn remove(server: &Server, path: &str) -> Result<(), String> {
        call("sftp.remove", server, json!({"path": path})).map(|_| ())
    }

    /// Atomic upload via temp file; returns bytes sent.
    pub fn upload(server: &Server, from: &str, to: &str, overwrite: bool) -> Result<u64, String> {
        call("sftp.upload", server, json!({"from": from, "to": to, "overwrite": overwrite})).map(|v| v["size"].as_u64().unwrap_or(0))
    }

    /// Atomic download via temp file (parent dir must exist); returns bytes received.
    pub fn download(server: &Server, from: &str, to: &str, overwrite: bool) -> Result<u64, String> {
        call("sftp.download", server, json!({"from": from, "to": to, "overwrite": overwrite})).map(|v| v["size"].as_u64().unwrap_or(0))
    }
}

/// IPP printing for PDF/JPEG (`print.*`; `"print"` req + perm). Local/private/permitted-`network` hosts; `ipps://` requires trusted cert.
pub mod print {
    use serde_json::{Value, json};

    /// A printer a CUPS server shares, from [`printers`].
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Printer {
        pub name: String,
        /// Its `ipp://` address, for [`info`], [`send`] and [`status`].
        pub uri: String,
        /// Its description (location, model), when the server gives one.
        pub info: String,
    }

    /// The format of a file [`send`] prints.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Format {
        Pdf,
        Jpeg,
    }

    /// The printer's own options a job asks for (keywords as [`info`] lists them under
    /// `options`); `None` leaves each to the printer. One it doesn't offer is left to its
    /// default, with a warning.
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct Options {
        /// `stationery`, `photographic-glossy`, ...
        pub media_type: Option<String>,
        /// The tray: `auto`, `main`, `photo`, ...
        pub media_source: Option<String>,
        /// 3 draft, 4 normal, 5 high.
        pub print_quality: Option<i32>,
        /// `one-sided`, `two-sided-long-edge`, `two-sided-short-edge`.
        pub sides: Option<String>,
    }

    /// What [`send`] did.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Sent {
        /// The printer's job number, for [`status`] (0 when it gave none).
        pub job: i64,
        /// Options the printer doesn't offer, or that it couldn't be asked about.
        pub warnings: Vec<String>,
    }

    /// A job's state, from [`status`].
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct JobStatus {
        /// `pending`, `held`, `processing`, `stopped`, `canceled`, `aborted`, `completed`.
        pub state: String,
        /// Canceled, aborted or completed: it won't change any more.
        pub finished: bool,
        pub reasons: Vec<String>,
        pub message: String,
    }

    fn strings(v: &Value) -> Vec<String> {
        v.as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
    }

    /// `server`: `host[:port]` (default `localhost:631`).
    pub fn printers(server: Option<&str>) -> Result<Vec<Printer>, String> {
        let v = crate::host::call("print.printers", json!({"server": server}))?;
        Ok(v.as_array()
            .map(|a| {
                a.iter()
                    .map(|p| Printer {
                        name: p["name"].as_str().unwrap_or_default().to_string(),
                        uri: p["uri"].as_str().unwrap_or_default().to_string(),
                        info: p["info"].as_str().unwrap_or_default().to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Printer capabilities (`print.info`): `{name, state: idle|processing|stopped, stateCode, formats, media: [{name, width, height, margins}], mediaDefault, options: {mediaTypes, mediaTypeDefault, mediaSources, mediaSourceDefault, qualities, qualityDefault, sides, sidesDefault}}`.
    pub fn info(printer: &str) -> Result<Value, String> {
        crate::host::call("print.info", json!({"printer": printer}))
    }

    /// Print `file` (PDF/JPEG <= 256 MiB) on `printer`; `copies` 1..=999 (`print.send`).
    pub fn send(printer: &str, file: &str, format: Format, copies: u32, name: Option<&str>, options: &Options) -> Result<Sent, String> {
        let format = match format {
            Format::Pdf => "pdf",
            Format::Jpeg => "jpeg",
        };
        let options = json!({
            "mediaType": options.media_type,
            "mediaSource": options.media_source,
            "printQuality": options.print_quality,
            "sides": options.sides,
        });
        let v = crate::host::call(
            "print.send",
            json!({"printer": printer, "file": file, "format": format, "copies": copies, "name": name, "options": options}),
        )?;
        Ok(Sent { job: v["job"].as_i64().unwrap_or(0), warnings: strings(&v["warnings"]) })
    }

    /// Job status (`print.status`).
    pub fn status(printer: &str, job: i64) -> Result<JobStatus, String> {
        let v = crate::host::call("print.status", json!({"printer": printer, "job": job}))?;
        Ok(JobStatus {
            state: v["state"].as_str().unwrap_or_default().to_string(),
            finished: v["final"].as_bool().unwrap_or(false),
            reasons: strings(&v["reasons"]),
            message: v["message"].as_str().unwrap_or_default().to_string(),
        })
    }
}

/// Job activity/cancel calls (`"job": true`, `"jobs"` req). Fails outside a job (`cancelled()` = false). Use [`continue_with`] to yield between batches.
pub mod job {
    use super::*;

    /// `done` / `total` (0 = indeterminate).
    pub fn progress(done: u64, total: u64) {
        let _ = host::call("job.progress", json!({"done": done, "total": total}));
    }

    /// [`progress`] with `unit`: `"count"` | `"bytes"` | `"percent"`.
    pub fn progress_in(done: u64, total: u64, unit: &str) -> Result<(), String> {
        host::call("job.progress", json!({"done": done, "total": total, "unit": unit})).map(|_| ())
    }

    /// Current item name (not a sentence).
    pub fn detail(text: &str) {
        let _ = host::call("job.detail", json!({"text": text}));
    }

    /// Increment completed item count.
    pub fn item_done() {
        let _ = host::call("job.itemDone", json!({}));
    }

    /// Record failed item (`why` = item + reason).
    pub fn item_failed(why: &str) {
        let _ = host::call("job.itemFailed", json!({"why": why}));
    }

    /// True if stopped by user, shutdown or catalog switch ([`stop_reason`]). Subsequent host calls fail; `continue` replies are ignored.
    pub fn cancelled() -> bool {
        host::call("job.cancelled", json!({})).ok().and_then(|v| v.as_bool()).unwrap_or(false)
    }

    /// `Some("user")` | `Some("shutdown")` (quit, ~2s grace) | `Some("switch")` (catalog closing, same grace) | `None`.
    pub fn stop_reason() -> Option<String> {
        host::call("job.stopReason", json!({})).ok().and_then(|v| v.as_str().map(str::to_string))
    }

    /// Continues job in fresh instance/budget with `state`.
    pub fn continue_with(state: Value) -> Value {
        json!({"continue": state})
    }

    /// Queue `{"hook": "job", "label", "state"}` (`"hooks": {"job": true}`, `"jobSpawn"` req; not in prepare steps). `label` 1..=128 chars. Returns job id.
    pub fn spawn(label: &str, state: Value) -> Result<u64, String> {
        let v = host::call("job.spawn", json!({"label": label, "state": state}))?;
        Ok(v["job"].as_u64().unwrap_or(0))
    }
}

/// Persistent folder watches & timers (`"watch"`/`"timers"` req, `"hooks": {"watch": true}`/`{"timer": true}`). Started from commands only; resumed on startup.
pub mod background {
    use super::*;

    /// Watch `folder` (under readable root) as `id` (1..=64 `[A-Za-z0-9._-]`, replaces existing). Emits `{"hook": "watch"}` ([`Request::watched_files`]) for new settled files matching `patterns` (`*`, `?`; empty = all). Max 16/plugin; command-only.
    pub fn watch(id: &str, folder: &str, recursive: bool, patterns: &[&str]) -> Result<Value, String> {
        host::call("watch.start", json!({"id": id, "path": folder, "recursive": recursive, "patterns": patterns}))
    }

    /// Stop watch `id`; returns whether it existed.
    pub fn stop_watch(id: &str) -> Result<bool, String> {
        Ok(host::call("watch.stop", json!({"id": id}))?["stopped"].as_bool().unwrap_or(false))
    }

    /// Emit `{"hook": "timer", "timer": id}` every `every_seconds` (min 5s). Max 16/plugin; command-only. Returns actual interval.
    pub fn timer(id: &str, every_seconds: f64) -> Result<u64, String> {
        let v = host::call("timer.start", json!({"id": id, "everySeconds": every_seconds}))?;
        Ok(v["everySeconds"].as_u64().unwrap_or(0))
    }

    /// Stop timer `id`; returns whether it existed.
    pub fn stop_timer(id: &str) -> Result<bool, String> {
        Ok(host::call("timer.stop", json!({"id": id}))?["stopped"].as_bool().unwrap_or(false))
    }

    /// Active `{watches: [{id, path, recursive, patterns}], timers: [{id, everySeconds}]}`.
    pub fn list() -> Result<Value, String> {
        host::call("watch.list", json!({}))
    }
}

/// Compile-time `Cargo.toml` fields via [`package!`].
#[derive(Clone, Copy, Debug, Default)]
pub struct Package {
    pub version: &'static str,
    pub description: &'static str,
    /// `:`-separated Cargo `authors`.
    pub authors: &'static str,
    pub homepage: &'static str,
    pub repository: &'static str,
    pub license: &'static str,
}

#[macro_export]
macro_rules! package {
    () => {
        $crate::Package {
            version: env!("CARGO_PKG_VERSION"),
            description: env!("CARGO_PKG_DESCRIPTION"),
            authors: env!("CARGO_PKG_AUTHORS"),
            homepage: env!("CARGO_PKG_HOMEPAGE"),
            repository: env!("CARGO_PKG_REPOSITORY"),
            license: env!("CARGO_PKG_LICENSE"),
        }
    };
}

/// Fill absent `version`, `description`, `author`, `homepage`, `repository`, `license` in `manifest` JSON from `package`.
pub fn with_package(manifest: &str, package: &Package) -> String {
    let Ok(Value::Object(mut m)) = serde_json::from_str::<Value>(manifest) else { return manifest.to_string() };
    let authors = package.authors.split(':').map(str::trim).filter(|a| !a.is_empty()).collect::<Vec<_>>().join(", ");
    let fields = [
        ("version", package.version),
        ("description", package.description),
        ("author", authors.as_str()),
        ("homepage", package.homepage),
        ("repository", package.repository),
        ("license", package.license),
    ];
    for (key, value) in fields {
        let value = value.trim();
        if !value.is_empty() && !m.contains_key(key) {
            m.insert(key.into(), Value::from(value));
        }
    }
    Value::Object(m).to_string()
}

/// Exports ABI (`handler: fn(&Request) -> Result<Value, String>`). Use `package:` prefix to merge `Cargo.toml` fields.
#[macro_export]
macro_rules! export_plugin {
    (package: $manifest:expr, $handler:path) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn lcc_abi_version() -> i32 {
            $crate::ABI_VERSION
        }
        #[unsafe(no_mangle)]
        pub extern "C" fn lcc_manifest() -> i64 {
            $crate::__manifest(&$crate::with_package($manifest, &$crate::package!()))
        }
        #[unsafe(no_mangle)]
        pub extern "C" fn lcc_alloc(len: i32) -> i32 {
            $crate::__alloc(len)
        }
        #[unsafe(no_mangle)]
        pub extern "C" fn lcc_handle(ptr: i32, len: i32) -> i64 {
            $crate::__handle(ptr, len, $handler)
        }
    };
    ($manifest:expr, $handler:path) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn lcc_abi_version() -> i32 {
            $crate::ABI_VERSION
        }
        #[unsafe(no_mangle)]
        pub extern "C" fn lcc_manifest() -> i64 {
            $crate::__manifest($manifest)
        }
        #[unsafe(no_mangle)]
        pub extern "C" fn lcc_alloc(len: i32) -> i32 {
            $crate::__alloc(len)
        }
        #[unsafe(no_mangle)]
        pub extern "C" fn lcc_handle(ptr: i32, len: i32) -> i64 {
            $crate::__handle(ptr, len, $handler)
        }
    };
}

#[cfg(test)]
mod tests_package {
    use super::{Package, with_package};
    use serde_json::{Value, json};

    #[test]
    fn package_fields_fill_only_what_the_manifest_leaves_out() {
        let p = Package {
            version: "1.2.3",
            description: "From Cargo",
            authors: "Ann <a@x.org>:Bo",
            homepage: "",
            repository: "https://github.com/me/geo",
            license: "MIT",
        };
        let m: Value = serde_json::from_str(&with_package(r#"{"id": "x", "name": "X", "description": "Mine"}"#, &p)).unwrap();
        assert_eq!(
            m,
            json!({"id": "x", "name": "X", "description": "Mine", "version": "1.2.3", "author": "Ann <a@x.org>, Bo", "repository": "https://github.com/me/geo", "license": "MIT"})
        );
        assert_eq!(with_package("not json", &p), "not json");
        assert_eq!(with_package("[1]", &p), "[1]");
    }
}

#[cfg(test)]
mod tests_base64 {
    use super::base64::{decode, encode};

    #[test]
    fn base64_round_trips_and_refuses_what_is_not_base64() {
        for len in 0..40 {
            let bytes: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            assert_eq!(decode(&encode(&bytes)).unwrap(), bytes, "length {len}");
        }
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(decode(&encode(&all)).unwrap(), all);
        assert_eq!(decode("TWFu").unwrap(), b"Man");
        assert_eq!(decode("TWE=").unwrap(), b"Ma");
        for bad in ["TWF", "TW!u", "T===", "TQ==TWFu", "TWFu\n"] {
            assert!(decode(bad).is_err(), "{bad:?}");
        }
    }
}

#[cfg(test)]
mod tests_publish_run {
    use super::*;

    #[test]
    fn run_requests_read_and_replies_shape() {
        let begin = Request(json!({"hook": "publish.begin", "counts": {"new": 2, "update": 1, "remove": "x"}}));
        assert_eq!(begin.run_counts(), RunCounts { new: 2, update: 1, remove: 0 });
        let end = Request(json!({"hook": "publish.end", "context": {"n": 3}, "cancelled": true,
            "results": [{"photo": "7", "error": "offline"}, {"photo": "8", "removed": true}, {"photo": "9", "remoteId": "r9"}, 5]}));
        assert!(end.cancelled() && !end.truncated());
        assert!(Request(json!({"hook": "publish.end", "truncated": true})).truncated());
        assert_eq!(end.context()["n"], 3);
        let r = end.run_results();
        assert_eq!(r.len(), 4, "a malformed entry reads as an empty result");
        assert_eq!(r[0].error.as_deref(), Some("offline"));
        assert!(r[1].removed);
        assert_eq!(r[2].remote_id.as_deref(), Some("r9"));
        assert!(Request(json!({})).run_results().is_empty() && Request(json!({})).context().is_null());
        assert_eq!(publish_begun(json!(1)), json!({"context": 1}));
        assert_eq!(publish_ended(None), json!({}));
        assert_eq!(publish_ended(Some("file:///g")), json!({"url": "file:///g"}));
    }
}

#[cfg(test)]
mod tests_background {
    use super::*;

    #[test]
    fn background_requests_read() {
        let w = Request(json!({"hook": "watch", "watch": "inbox", "path": "/in",
            "files": [{"path": "/in/a.cr3", "size": 7}, {"path": "/in/b.nef"}, {"size": 3}, 4]}));
        assert_eq!((w.watch_id(), w.path()), ("inbox", "/in"));
        assert_eq!(w.watched_files(), vec![WatchedFile { path: "/in/a.cr3".into(), size: 7 }, WatchedFile { path: "/in/b.nef".into(), size: 0 }]);
        let t = Request(json!({"hook": "timer", "timer": "tick", "everySeconds": 30}));
        assert_eq!(t.timer_id(), "tick");
        assert!(Request(json!({})).watched_files().is_empty() && Request(json!({})).timer_id().is_empty());
    }
}

#[cfg(test)]
mod tests_abi {
    use super::*;

    /// What the host does after `lcc_alloc`: write its bytes at the start of the buffer.
    fn host_writes(len: i32, bytes: &[u8]) -> i32 {
        let ptr = __alloc(len);
        BUFFERS.with(|b| b.borrow_mut().get_mut(&(ptr as u32 as usize)).expect("allocated")[..bytes.len()].copy_from_slice(bytes));
        ptr
    }

    /// The reply `__handle` packed, read as the host reads it.
    fn reply(packed: i64) -> Value {
        REPLY.with(|r| {
            let r = r.borrow();
            assert_eq!((packed >> 32) as usize, r.len(), "the high half is the length");
            assert_eq!(packed as u32, addr(&r) as u32, "the low half is the address");
            serde_json::from_slice(&r).expect("the reply is JSON")
        })
    }

    fn echo(r: &Request) -> Result<Value, String> {
        if r.hook() == "fail" { Err("it failed".into()) } else { Ok(json!({"hook": r.hook()})) }
    }

    fn call(alloc: i32, bytes: &[u8], len: i32) -> Value {
        reply(__handle(host_writes(alloc, bytes), len, echo))
    }

    fn is_bad_request(v: &Value) -> bool {
        v["error"].as_str().is_some_and(|e| e.starts_with("bad request: "))
    }

    #[test]
    fn a_request_is_the_first_len_bytes_of_its_buffer() {
        let req = br#"{"hook":"command"}"#;
        let n = req.len() as i32;
        // the buffer is larger than the request: what is past `len` is not part of it
        let mut bytes = req.to_vec();
        bytes.extend_from_slice(b"}}}garbage");
        let all = bytes.len() as i32;
        assert_eq!(call(all, &bytes, n), json!({"ok": {"hook": "command"}}));
        assert!(is_bad_request(&call(all, &bytes, n - 1)), "one byte short");
        assert!(is_bad_request(&call(all, &bytes, n + 1)), "one byte more");
        // a length past the buffer reads the buffer, no further; a negative one reads nothing
        assert_eq!(call(n, req, n + 1000), json!({"ok": {"hook": "command"}}));
        assert!(is_bad_request(&call(n, req, -1)));
        assert!(is_bad_request(&call(n, req, 0)));
    }

    #[test]
    fn a_buffer_is_handled_once_and_an_unknown_address_is_an_error() {
        let req = br#"{"hook":"command"}"#;
        let ptr = host_writes(req.len() as i32, req);
        assert_eq!(reply(__handle(ptr, req.len() as i32, echo))["ok"]["hook"], "command");
        assert!(is_bad_request(&reply(__handle(ptr, req.len() as i32, echo))), "the buffer was given back");
        assert!(is_bad_request(&reply(__handle(ptr.wrapping_add(1), 4, echo))));
    }

    #[test]
    fn a_handlers_error_is_the_reply() {
        let req = br#"{"hook":"fail"}"#;
        assert_eq!(call(req.len() as i32, req, req.len() as i32), json!({"error": "it failed"}));
    }

    #[test]
    fn alloc_gives_a_zeroed_buffer_of_at_least_one_byte() {
        for (asked, got) in [(-5, 1), (0, 1), (1, 1), (2, 2), (4096, 4096)] {
            let ptr = __alloc(asked);
            let v = BUFFERS.with(|b| b.borrow_mut().remove(&(ptr as u32 as usize))).expect("kept until handled");
            assert_eq!(v, vec![0u8; got], "asked {asked}");
        }
    }

    #[test]
    fn the_manifest_is_packed_as_length_and_address() {
        for text in [r#"{"id":"x","name":"X"}"#, "", "é"] {
            let packed = __manifest(text);
            MANIFEST.with(|m| {
                let m = m.borrow();
                assert_eq!(m.as_slice(), text.as_bytes());
                assert_eq!((packed >> 32) as usize, text.len());
                assert_eq!(packed as u32, addr(&m) as u32);
            });
        }
    }

    #[test]
    fn a_host_reply_is_ok_or_error() {
        let parse = |s: &str| host::parse_reply(s.as_bytes());
        assert_eq!(parse(r#"{"ok":{"a":1}}"#), Ok(json!({"a": 1})));
        assert_eq!(parse(r#"{}"#), Ok(Value::Null), "neither: nothing");
        assert_eq!(parse(r#"{"error":"no such photo"}"#), Err("no such photo".into()));
        assert_eq!(parse(r#"{"error":{"code":3},"ok":1}"#), Err(r#"{"code":3}"#.into()), "an error wins over ok");
        assert_eq!(parse(r#"{"error":null}"#), Err("null".into()), "any `error` member is an error");
        assert!(parse("not json").is_err_and(|e| e.starts_with("bad host reply: ")));
    }

    #[test]
    fn pixels_must_be_width_by_height_rgb() {
        let rgb: Vec<u8> = (0..12).collect();
        let data = crate::base64::encode(&rgb);
        let get = |s: String| host::pixels_reply(s.into_bytes());
        // the data is taken out before the JSON is parsed, or (spaced differently) read from the parsed reply
        for sep in [":", ": "] {
            let ok = get(format!(r#"{{"ok":{{"width":2,"height":2,"data"{sep}"{data}"}}}}"#));
            assert_eq!(ok, Ok(Pixels { width: 2, height: 2, rgb: rgb.clone() }));
            for (w, h) in [(2u64, 1u64), (2, 3), (3, 2), (1, 2), (0, 0), (4, 4), (u64::MAX, 2), (1 << 32, 1 << 32), ((1 << 63) + 2, 2)] {
                let got = get(format!(r#"{{"ok":{{"width":{w},"height":{h},"data"{sep}"{data}"}}}}"#));
                assert!(got.as_ref().is_err_and(|e| e.starts_with("photo.pixels: ")), "{w} x {h}: {got:?}");
            }
        }
        // one byte short of, and one over, width x height x 3
        for n in [11usize, 13] {
            let data = crate::base64::encode(&vec![7u8; n]);
            assert!(get(format!(r#"{{"ok":{{"width":2,"height":2,"data":"{data}"}}}}"#)).is_err(), "{n} bytes");
        }
        assert_eq!(get(format!(r#"{{"ok":{{"height":2,"data":"{data}"}}}}"#)), Err("photo.pixels: no `width`".into()));
        assert_eq!(get(format!(r#"{{"ok":{{"width":2,"data":"{data}"}}}}"#)), Err("photo.pixels: no `height`".into()));
        assert_eq!(get(r#"{"error":"not allowed"}"#.into()), Err("not allowed".into()));
        assert!(get(r#"{"ok":{"width":2,"height":2,"data":"!!!!"}}"#.into()).is_err());
        assert!(get(r#"{"ok":{"width":2,"height":2,"data":"unterminated"#.into()).is_err());
    }
}
