//! Guest-side SDK for the app's WebAssembly plug-ins (ABI v1, see `docs/plugins.md`).
//!
//! A plug-in is a `cdylib` built for `wasm32-unknown-unknown`:
//!
//! ```ignore
//! use lcc_plugin_sdk::{export_plugin, host, Request};
//! use serde_json::{json, Value};
//!
//! const MANIFEST: &str = r#"{"id": "org.example.hello", "name": "Hello",
//!   "permissions": {"catalog": true},
//!   "commands": [{"id": "count", "label": "Count Photos"}]}"#;
//!
//! fn handle(req: &Request) -> Result<Value, String> {
//!     match req.hook() {
//!         "command" => Ok(json!({"message": format!("{}", host::call("catalog.stats", json!({}))?)})),
//!         other => Err(format!("unsupported hook {other}")),
//!     }
//! }
//! export_plugin!(MANIFEST, handle);
//! ```
//!
//! `export_plugin!(package: MANIFEST, handle)` takes the manifest's `version`, `description`,
//! `author`, `homepage`, `repository` and `license` from the crate's `Cargo.toml` where the JSON
//! doesn't set them, so they can't drift apart. Other manifest fields go in the JSON as they are,
//! such as `"updateUrl"` (the plug-in's update feed; `"requires": ["updates"]`): see the host's
//! `docs/plugins.md`.
//!
//! The SDK itself has no `unsafe` blocks: buffers the host fills are ordinary `Vec`s kept in a
//! table by address; the host imports are declared `safe`. The only `unsafe` token is the
//! `#[unsafe(no_mangle)]` the [`export_plugin!`] macro puts on the four ABI exports.

use std::cell::RefCell;
use std::collections::BTreeMap;

pub use serde_json;
use serde_json::{Value, json};

/// The ABI version this SDK implements.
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

// Off wasm (unit tests of a plug-in's logic): no host.
#[cfg(not(target_arch = "wasm32"))]
fn host_call(_: i32, _: i32) -> i32 {
    -1
}
#[cfg(not(target_arch = "wasm32"))]
fn host_response(_: i32) {}
#[cfg(not(target_arch = "wasm32"))]
fn host_log(_: i32, _: i32) {}

thread_local! {
    /// Buffers handed to the host by `lcc_alloc`, by address.
    static BUFFERS: RefCell<BTreeMap<usize, Vec<u8>>> = const { RefCell::new(BTreeMap::new()) };
    /// The last reply, kept alive until the next call.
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

/// A request from the host.
#[derive(Clone, Debug)]
pub struct Request(pub Value);

impl Request {
    /// `command`, `command.prepare`, `settings.prepare`, `export`, `export.destination`, `metadata`,
    /// `publish.upload`, `publish.delete`, `publish.comments`, `publish.begin`, `publish.end`,
    /// `program.end`, `beforeImport`, `afterImport`, `job`, `watch`, `timer`.
    pub fn hook(&self) -> &str {
        self.0.get("hook").and_then(Value::as_str).unwrap_or("")
    }
    /// The command id (`hook == "command"` or `"command.prepare"`).
    pub fn command(&self) -> &str {
        self.0.get("command").and_then(Value::as_str).unwrap_or("")
    }
    /// A dialog value or argument.
    pub fn arg(&self, key: &str) -> &Value {
        self.0.get("args").and_then(|a| a.get(key)).unwrap_or(&Value::Null)
    }
    /// Selected photo ids (`hook == "command"` or `"command.prepare"`).
    pub fn selection(&self) -> Vec<String> {
        self.0
            .get("selection")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default()
    }
    /// The Library source the command was started from (`hook == "command"` or
    /// `"command.prepare"`): `{kind: "album" | "smartAlbum", id, name, quick?}`, `{kind: "folder",
    /// path}`, `{kind: "allPhotos"}` or `{kind: "other", name}`; null from an older app.
    pub fn source(&self) -> &Value {
        self.get("source")
    }
    /// The album the command was started from, when it can hold photos (`source` is an `album`):
    /// its id, for `host::library_add`.
    pub fn source_album(&self) -> Option<&str> {
        let s = self.source();
        (s.get("kind").and_then(Value::as_str) == Some("album")).then(|| s.get("id").and_then(Value::as_str)).flatten()
    }
    pub fn get(&self, key: &str) -> &Value {
        self.0.get(key).unwrap_or(&Value::Null)
    }
    /// A job's state from its last reply (`hook == "command"` of a job, see [`job::continue_with`]):
    /// null on its first call. For queued work (`hook == "job"`, `jobSpawn`): the state
    /// [`job::spawn`] queued it with, then the one its last reply continued with.
    pub fn state(&self) -> &Value {
        self.get("state")
    }
    /// What queued work is called, as [`job::spawn`] named it (`hook == "job"`, `jobSpawn`).
    pub fn label(&self) -> &str {
        self.0.get("label").and_then(Value::as_str).unwrap_or("")
    }
    /// The run a `program.start` returned (`hook == "program.end"`).
    pub fn run(&self) -> &str {
        self.0.get("run").and_then(Value::as_str).unwrap_or("")
    }
    /// The program's id in the manifest (`hook == "program.end"`).
    pub fn program(&self) -> &str {
        self.0.get("program").and_then(Value::as_str).unwrap_or("")
    }
    /// How the run ended: `exited`, `cancelled` (the user stopped waiting; the program may still
    /// run), `quit` (the app is quitting and waits about two seconds for this hook; the program keeps
    /// running) or `failed` (`hook == "program.end"`).
    pub fn status(&self) -> &str {
        self.0.get("status").and_then(Value::as_str).unwrap_or("")
    }
    /// The program's exit code, when the app knows it (`hook == "program.end"`, status `exited`):
    /// `None` on macOS, where the app starts programs through `open`, and for a program ended by a
    /// signal.
    pub fn code(&self) -> Option<i64> {
        self.0.get("code").and_then(Value::as_i64)
    }
    /// The run's folder, lent for reading (`hook == "program.end"`); with the `importFiles` host
    /// feature, the plug-in's scratch folder for the import, lent for reading and writing below it
    /// and removed when the import ends (`hook == "beforeImport"`; empty when the host couldn't
    /// make one).
    pub fn tmp_dir(&self) -> &str {
        self.0.get("tmpDir").and_then(Value::as_str).unwrap_or("")
    }
    /// The export destination id (`hook == "export.destination"`).
    pub fn destination(&self) -> &str {
        self.0.get("destination").and_then(Value::as_str).unwrap_or("")
    }
    /// Exported files `(path, photo id)` (`hook == "export"` or `"export.destination"`).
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
    /// The file an import is preparing (`hook == "beforeImport"`).
    pub fn path(&self) -> &str {
        self.0.get("path").and_then(Value::as_str).unwrap_or("")
    }
    /// Its size in bytes, as the file system reports it (`hook == "beforeImport"`).
    pub fn size(&self) -> u64 {
        self.0.get("size").and_then(Value::as_u64).unwrap_or(0)
    }
    /// The file the import found, when an earlier plug-in replaced it with [`Request::path`]
    /// (`hook == "beforeImport"`, `importFiles`).
    pub fn original(&self) -> Option<&str> {
        self.0.get("original").and_then(Value::as_str)
    }
    /// How the import takes its files: `"add"` (where they are), `"copy"` or `"move"` into the
    /// library's folder (`hook == "beforeImport"`, `importFiles`). A temporary replacement only
    /// works when it isn't `"add"`.
    pub fn import_mode(&self) -> &str {
        self.0.get("mode").and_then(Value::as_str).unwrap_or("add")
    }
    /// Whether someone started this import and is there for it (`hook == "beforeImport"`,
    /// `importFiles`): `false` for Auto Import, a watched folder, tethering and imports other
    /// plug-ins or agents start, so a plug-in can leave those alone when its setting says so.
    /// `true` from a host that doesn't say.
    pub fn attended(&self) -> bool {
        self.0.get("attended").and_then(Value::as_bool).unwrap_or(true)
    }
    /// What the plug-in asked before this one answered: `{plugin, replace?, temporary?, failed?}`
    /// (`hook == "beforeImport"`, `importFiles`; `None` for the first one asked).
    pub fn previous(&self) -> Option<&Value> {
        self.0.get("previous")
    }
    /// The photos an import added, as `photo.inspect` JSON (`hook == "afterImport"`), like the
    /// metadata hook's `photos`.
    pub fn imported(&self) -> Vec<&Value> {
        self.0.get("photos").and_then(Value::as_array).map(|a| a.iter().collect()).unwrap_or_default()
    }
    /// The run's context: what this plug-in's `publish.begin` answered with [`publish_begun`]
    /// (`hook == "publish.upload"`, `"publish.delete"` or `"publish.end"`, `publishBatch`); null
    /// when it gave none.
    pub fn context(&self) -> &Value {
        self.get("context")
    }
    /// What a publish run is about to do (`hook == "publish.begin"`, `publishBatch`).
    pub fn run_counts(&self) -> RunCounts {
        let c = self.get("counts");
        let n = |k: &str| c.get(k).and_then(Value::as_u64).unwrap_or(0);
        RunCounts { new: n("new"), update: n("update"), remove: n("remove") }
    }
    /// What happened to each photo of the run (`hook == "publish.end"`, `publishBatch`):
    /// failures, then removals, then publications. A cancelled run lists only the photos it reached.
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
    /// The watch the files came in (`hook == "watch"`): the id [`background::watch`] started it
    /// with. [`Request::path`] is its folder.
    pub fn watch_id(&self) -> &str {
        self.0.get("watch").and_then(Value::as_str).unwrap_or("")
    }
    /// The files that came in the watched folder (`hook == "watch"`): new or changed, each the same
    /// size at two looks a moment apart; lent for reading for this call.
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
    /// The timer that came round (`hook == "timer"`): the id [`background::timer`] started it with.
    pub fn timer_id(&self) -> &str {
        self.0.get("timer").and_then(Value::as_str).unwrap_or("")
    }
    /// The user stopped the run before every photo was sent (`hook == "publish.end"`).
    pub fn cancelled(&self) -> bool {
        self.0.get("cancelled").and_then(Value::as_bool).unwrap_or(false)
    }
    /// [`run_results`](Self::run_results) was cut short: the run had more results than the host
    /// sends (10,000), so the list is not the whole run (`hook == "publish.end"`).
    pub fn truncated(&self) -> bool {
        self.0.get("truncated").and_then(Value::as_bool).unwrap_or(false)
    }
}

/// One file that came in a watched folder, from [`Request::watched_files`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WatchedFile {
    pub path: String,
    /// In bytes.
    pub size: u64,
}

/// What a publish run is about to do, from [`Request::run_counts`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RunCounts {
    /// Photos sent for the first time.
    pub new: u64,
    /// Photos sent again (their `remoteId` is set).
    pub update: u64,
    /// Photos to take off the service.
    pub remove: u64,
}

/// What happened to one photo of a publish run, from [`Request::run_results`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunResult {
    /// Catalog photo id.
    pub photo: String,
    /// Where it was published.
    pub remote_id: Option<String>,
    /// It was taken off the service.
    pub removed: bool,
    /// Why it failed.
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

/// A `beforeImport` reply importing `path` instead of the file asked about. `temporary`
/// (`importFiles`): the host deletes `path` once the import has copied it into the library; only
/// for a copying import ([`Request::import_mode`]) and a file in [`Request::tmp_dir`] or a folder
/// the plug-in may write.
pub fn replace_with(path: &str, temporary: bool) -> Value {
    if temporary { json!({"replace": path, "temporary": true}) } else { json!({ "replace": path }) }
}

/// A photo's pixels from [`host::photo_pixels`]: `width × height`, 8-bit sRGB, interleaved RGB
/// rows top to bottom.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pixels {
    pub width: usize,
    pub height: usize,
    pub rgb: Vec<u8>,
}

/// What `http.request` answered, from [`host::http_request`] and the helpers beside it.
#[derive(Clone, Debug, PartialEq)]
pub struct HttpResponse {
    pub status: u16,
    pub content_type: Option<String>,
    /// Where a redirect points (redirects are never followed: request it again).
    pub location: Option<String>,
    /// The response's headers (`"httpFiles"`): names in lower case, a repeated one's values
    /// joined by `, ` (`set-cookie` by line breaks).
    pub headers: serde_json::Map<String, Value>,
    /// The answer (empty when it was saved to a file).
    pub body: Vec<u8>,
    /// Where `saveTo` put the answer (a 2xx one only).
    pub saved: Option<String>,
    /// The saved file's size in bytes.
    pub size: Option<u64>,
}

impl HttpResponse {
    /// A 2xx status.
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// The answer as text (bytes that aren't UTF-8 replaced).
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// A text field of a [`host::http_form`] form.
pub fn form_text(name: &str, text: &str) -> Value {
    json!({"name": name, "text": text})
}

/// A file part of a [`host::http_form`] form, streamed from `path` by the host (a readable root
/// or a lent file), sent under its own file name.
pub fn form_file(name: &str, path: &str, content_type: &str) -> Value {
    json!({"name": name, "file": path, "contentType": content_type})
}

/// A file part of a [`host::http_form`] form from memory (the form's text and memory parts: at
/// most 8 MiB together).
pub fn form_bytes(name: &str, filename: &str, content_type: &str, bytes: &[u8]) -> Value {
    json!({"name": name, "filename": filename, "contentType": content_type, "base64": crate::base64::encode(bytes)})
}

/// One entry of a folder, from [`host::list`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub dir: bool,
}

/// What is at a path, from [`host::stat`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stat {
    /// Bytes (0 for a folder).
    pub size: u64,
    /// Last modified, in seconds since 1970-01-01 UTC, when the system can tell.
    pub mtime: Option<i64>,
    pub dir: bool,
}

/// Part of a file, from [`host::read`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chunk {
    pub data: Vec<u8>,
    /// The whole file's size.
    pub size: u64,
    /// This chunk reaches the end of the file.
    pub eof: bool,
}

/// Standard base64 (with padding), as `fs.readBytes` / `fs.writeBytes` / `bodyBase64` use.
pub mod base64 {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    const INVALID: u8 = 0xff;
    /// Each byte's value in [`ALPHABET`] ([`INVALID`] for others): a table, not a search, as
    /// plug-ins decode megabytes (`photo.pixels`, `fs.readBytes`) in an interpreter.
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

/// Calls into the host.
pub mod host {
    use super::*;

    /// Sends `{method, params}`; the host's reply or its error message.
    pub fn call(method: &str, params: Value) -> Result<Value, String> {
        parse_reply(&call_raw(method, params)?)
    }

    /// Sends `{method, params}`; the host's reply as it came, unparsed.
    fn call_raw(method: &str, params: Value) -> Result<Vec<u8>, String> {
        let req = serde_json::to_vec(&json!({"method": method, "params": params})).map_err(|e| e.to_string())?;
        let n = host_call(addr(&req), req.len() as i32);
        if n < 0 {
            return Err("no host".into());
        }
        let mut buf = vec![0u8; n as usize];
        host_response(buf.as_mut_ptr() as usize as i32);
        // the host wrote the reply into `buf`; read it through a black box so it isn't assumed zero
        Ok(std::hint::black_box(buf))
    }

    /// A host reply's value, or its error message.
    fn parse_reply(buf: &[u8]) -> Result<Value, String> {
        let mut reply: Value = serde_json::from_slice(buf).map_err(|e| format!("bad host reply: {e}"))?;
        if let Some(e) = reply.get("error") {
            return Err(e.as_str().map_or_else(|| e.to_string(), str::to_string));
        }
        Ok(reply.get_mut("ok").map(Value::take).unwrap_or(Value::Null))
    }

    /// A line in the plug-in's log (Plug-in Manager → Log).
    pub fn log(line: &str) {
        host_log(addr(line.as_bytes()), line.len() as i32);
    }

    /// `catalog.query` (needs the `catalog` permission).
    pub fn query(params: Value) -> Result<Value, String> {
        call("catalog.query", params)
    }

    /// This plug-in's own metadata for `photo`.
    pub fn ns_get(photo: &str) -> Result<Value, String> {
        call("ns.get", json!({"photo": photo}))
    }

    /// Sets (or with `Value::Null`, removes) a key in this plug-in's own metadata for `photo`.
    pub fn ns_set(photo: &str, key: &str, value: Value) -> Result<(), String> {
        call("ns.set", json!({"photo": photo, "key": key, "value": value})).map(|_| ())
    }

    /// This plug-in's settings (`settings` in the manifest): every key, defaults for those never set.
    pub fn settings() -> Result<Value, String> {
        call("settings.get", json!({}))
    }

    /// One setting (its default when never set, `Value::Null` when there is no host or no such key).
    pub fn setting(key: &str) -> Value {
        settings().ok().and_then(|mut s| s.get_mut(key).map(Value::take)).unwrap_or(Value::Null)
    }

    /// Changes a setting (`Value::Null`: back to its default); the host checks it against its
    /// field and returns the value kept (a number clamped to its range).
    pub fn set_setting(key: &str, value: Value) -> Result<Value, String> {
        call("settings.set", json!({"key": key, "value": value}))
    }

    /// The folder the user chose in `folder` setting `key` (needs `"folderSettings"` in `requires`),
    /// `None` while none is chosen. The folder is granted to this plug-in while it is chosen.
    pub fn chosen_folder(key: &str) -> Option<String> {
        setting(key).as_str().filter(|s| !s.is_empty()).map(str::to_string)
    }

    /// The host the user chose in `host` setting `key` (`"folderSettings"`), `None` while none is
    /// set. The host is granted to this plug-in while it is chosen.
    pub fn chosen_host(key: &str) -> Option<String> {
        chosen_folder(key)
    }

    /// This plug-in's secret `name` (a `secret` setting's key, or a name it keeps one under with
    /// [`secret_set`]), `None` when none is kept. Needs `"secrets"` in `requires` and
    /// `"secrets": true` in the permissions; the host hides the value in this plug-in's log.
    pub fn secret(name: &str) -> Result<Option<String>, String> {
        call("secrets.get", json!({"name": name})).map(|v| v.as_str().map(str::to_string))
    }

    /// Keeps secret `name` (a refreshed token, say) in the app's secret store, replacing one kept
    /// before. At most 16 KiB.
    pub fn secret_set(name: &str, value: &str) -> Result<(), String> {
        call("secrets.set", json!({"name": name, "value": value})).map(|_| ())
    }

    /// Deletes secret `name`; `true` when one was kept.
    pub fn secret_delete(name: &str) -> Result<bool, String> {
        call("secrets.delete", json!({"name": name})).map(|v| v.as_bool().unwrap_or(false))
    }

    pub fn read_text(path: &str) -> Result<String, String> {
        call("fs.readText", json!({"path": path})).map(|v| v.as_str().unwrap_or_default().to_string())
    }

    pub fn write_text(path: &str, text: &str) -> Result<(), String> {
        call("fs.writeText", json!({"path": path, "text": text})).map(|_| ())
    }

    /// A binary file (needs a readable root, or a file lent to this call such as an exported file).
    pub fn read_bytes(path: &str) -> Result<Vec<u8>, String> {
        call("fs.readBytes", json!({"path": path})).and_then(|v| crate::base64::decode(v.as_str().unwrap_or_default()))
    }

    /// Writes a binary file (needs a writable root, or a file lent to this call).
    pub fn write_bytes(path: &str, bytes: &[u8]) -> Result<(), String> {
        call("fs.writeBytes", json!({"path": path, "base64": crate::base64::encode(bytes)})).map(|_| ())
    }

    /// Removes a file below a writable root.
    pub fn remove(path: &str) -> Result<(), String> {
        call("fs.remove", json!({"path": path})).map(|_| ())
    }

    /// Does `path` exist (needs a readable root)?
    pub fn exists(path: &str) -> Result<bool, String> {
        call("fs.exists", json!({"path": path})).map(|v| v.as_bool().unwrap_or(false))
    }

    /// The entries of folder `path`, sorted by name (`fs.list`; needs a readable root).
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

    /// What is at `path`, `None` when nothing is (`fs.stat`; needs `"fsFiles"` in `requires` and
    /// a readable root, or a lent file).
    pub fn stat(path: &str) -> Result<Option<crate::Stat>, String> {
        let v = call("fs.stat", json!({"path": path}))?;
        if v.is_null() {
            return Ok(None);
        }
        Ok(Some(crate::Stat { size: v["size"].as_u64().unwrap_or(0), mtime: v["mtime"].as_i64(), dir: v["dir"].as_bool().unwrap_or(false) }))
    }

    /// At most `length` bytes (8 MiB a call) of file `path` from byte `offset` (`fs.read`; needs
    /// `"fsFiles"`). Read a large file in a loop until [`crate::Chunk::eof`].
    pub fn read(path: &str, offset: u64, length: u64) -> Result<crate::Chunk, String> {
        let v = call("fs.read", json!({"path": path, "offset": offset, "length": length}))?;
        Ok(crate::Chunk {
            data: crate::base64::decode(v["data"].as_str().unwrap_or_default())?,
            size: v["size"].as_u64().unwrap_or(0),
            eof: v["eof"].as_bool().unwrap_or(true),
        })
    }

    /// Bytes free on the drive that holds `path`, `None` when the host can't tell
    /// (`fs.freeSpace`; needs `"fsFiles"` and a readable root).
    pub fn free_space(path: &str) -> Result<Option<u64>, String> {
        call("fs.freeSpace", json!({"path": path})).map(|v| v.as_u64())
    }

    /// Makes folder `path` and any missing folders above it (`fs.mkdir`; needs `"fsFiles"` and a
    /// writable root).
    pub fn mkdir(path: &str) -> Result<(), String> {
        call("fs.mkdir", json!({"path": path})).map(|_| ())
    }

    /// Renames (moves) `from` to `to`, both below writable roots; a file at `to` is replaced only
    /// with `overwrite`, a folder never (`fs.rename`; needs `"fsFiles"`).
    pub fn rename(from: &str, to: &str, overwrite: bool) -> Result<(), String> {
        call("fs.rename", json!({"from": from, "to": to, "overwrite": overwrite})).map(|_| ())
    }

    /// Starts writing file `path` in pieces: the bytes go to a temp file that [`write_end`] puts in
    /// place at once (`fs.writeBegin`; needs `"fsFiles"`). → its handle, valid until the call ends.
    pub fn write_begin(path: &str, overwrite: bool) -> Result<u64, String> {
        let v = call("fs.writeBegin", json!({"path": path, "overwrite": overwrite}))?;
        v["handle"].as_u64().ok_or_else(|| "fs.writeBegin: no handle".to_string())
    }

    /// Appends at most 8 MiB to write `handle` (`fs.writeChunk`). → the bytes written so far.
    pub fn write_chunk(handle: u64, bytes: &[u8]) -> Result<u64, String> {
        let v = call("fs.writeChunk", json!({"handle": handle, "base64": crate::base64::encode(bytes)}))?;
        Ok(v["written"].as_u64().unwrap_or(0))
    }

    /// Ends write `handle`: synced, then renamed over its path (`fs.writeEnd`). → the file's size.
    pub fn write_end(handle: u64) -> Result<u64, String> {
        let v = call("fs.writeEnd", json!({"handle": handle}))?;
        Ok(v["size"].as_u64().unwrap_or(0))
    }

    /// Writes `bytes` (any size the plug-in's memory holds) to `path` with
    /// [`write_begin`] / [`write_chunk`] / [`write_end`], 4 MiB at a time.
    pub fn write_large(path: &str, bytes: &[u8], overwrite: bool) -> Result<u64, String> {
        let h = write_begin(path, overwrite)?;
        for chunk in bytes.chunks(4 << 20) {
            write_chunk(h, chunk)?;
        }
        write_end(h)
    }

    /// Copies file `from` to `to` on the host's side: no size cap, synced and verified (against
    /// `expect_hash`, a photo's 32-hex-digit content hash, when given, else the source), never
    /// leaving a partial copy; a file at `to` is replaced only with `overwrite` (`fs.copy`; needs
    /// `"fsFiles"`, `from` readable, `to` below a writable root). In a job its time doesn't count
    /// against the call's budget, it shows its bytes on the row and stops on cancel; outside a job
    /// it counts, and a copy still running when the budget runs out fails. → the bytes copied.
    pub fn copy(from: &str, to: &str, expect_hash: Option<&str>, overwrite: bool) -> Result<u64, String> {
        let v = call("fs.copy", json!({"from": from, "to": to, "expectHash": expect_hash, "overwrite": overwrite}))?;
        Ok(v["size"].as_u64().unwrap_or(0))
    }

    /// An HTTP request with a binary body (e.g. a WebDAV `PUT` of an exported file).
    pub fn http_bytes(method: &str, url: &str, headers: Value, content_type: &str, body: &[u8]) -> Result<Value, String> {
        call(
            "http.request",
            json!({"method": method, "url": url, "headers": headers, "contentType": content_type, "bodyBase64": crate::base64::encode(body)}),
        )
    }

    /// The programs this plug-in declares: `[{program, name, granted, installed: [{bundleId?, path?,
    /// version?}]}]`. Needs nothing; tells the user what to install or allow. `path` only once the
    /// program is granted.
    pub fn program_list() -> Result<Value, String> {
        call("program.list", json!({}))
    }

    /// Starts a granted program (`programs` permission): `files` (`{name: text}`) are written into
    /// a fresh folder for the run first, and `{tmpDir}` in `args` becomes its path. → `{run,
    /// tmpDir}`; the plug-in's `program.end` hook is called when it exits or the user stops
    /// waiting. `bundle_id` picks one of the entry's versions (macOS).
    pub fn program_start(program: &str, args: &[&str], files: Value, bundle_id: Option<&str>) -> Result<Value, String> {
        call("program.start", json!({"program": program, "args": args, "files": files, "bundleId": bundle_id}))
    }

    /// Runs a granted program to its end (`programs` permission, `"programRun"` in `requires`):
    /// as [`program_start`], then waits for it. → `{code, tmpDir}`: its exit code (null when the
    /// app can't tell, as on macOS) and its folder, which the plug-in may read until this call
    /// ends (copy what it needs out with [`copy`]). From a hook or a job only a program whose
    /// manifest entry says `"hooks": true` runs; in a job the wait doesn't count against the
    /// call's budget and a cancel stops it, elsewhere it stops when the budget runs out.
    pub fn program_run(program: &str, args: &[&str], files: Value, bundle_id: Option<&str>) -> Result<Value, String> {
        call("program.run", json!({"program": program, "args": args, "files": files, "bundleId": bundle_id}))
    }

    /// Writes the raw file at `path` (one the plug-in may read) as a lossless DNG at `out` (a new
    /// `.dng` where it may write, in a folder that exists), with the app's own converter
    /// (`"convert"` in `requires`): checked to hold the same raw data, never written over a file.
    /// → the DNG's size in bytes. In a job its time doesn't count against the call's budget.
    pub fn convert_to_dng(path: &str, out: &str) -> Result<u64, String> {
        let v = call("convert.toDng", json!({"path": path, "out": out}))?;
        Ok(v["size"].as_u64().unwrap_or(0))
    }

    /// Adds the file at `path`, made from photo `from`, to the library (`libraryAdd` permission).
    /// `path` must be in the folder of `from`'s original or below it. With `stack`, it is stacked
    /// on `from`; with `album`, it goes in that album, which must be a regular album holding
    /// `from`. A file the library already has is read again if it changed. → `{photo, added,
    /// reloaded}`
    pub fn library_add(path: &str, from: &str, stack: bool, album: Option<&str>) -> Result<Value, String> {
        call("library.add", json!({"path": path, "from": from, "stack": stack, "album": album}))
    }

    /// Moves photos to Recently Deleted (`libraryRemove` permission): `{removed, skipped}`. The
    /// files on disk are never touched; photos already there are skipped. The user empties
    /// Recently Deleted as they would any delete.
    pub fn library_remove(ids: &[&str]) -> Result<Value, String> {
        call("library.remove", json!({ "ids": ids }))
    }

    /// Imports files or folders (folders with what is below them) into the library
    /// (`libraryImport` permission, `"libraryImport"` in `requires`), as the user's own import
    /// does: `mode` `"add"` (where they are), `"copy"` or `"move"` into the library's folder; with
    /// `album`, the photos go in that regular album. Each path must be one the plug-in may read
    /// (to move: write). No plug-in's import hooks are asked about them. → `{imported, restored,
    /// duplicates: [{path, existing}], failed: [{path, error}]}` (photo ids as strings)
    pub fn library_import(paths: &[&str], mode: &str, album: Option<&str>) -> Result<Value, String> {
        call("library.import", json!({"paths": paths, "mode": mode, "album": album}))
    }

    /// A downsized copy of photo `photo` (`pixels` permission): the whole frame as the crop tool
    /// shows it before cropping (orientation, flips, lens and perspective; no crop, no
    /// straighten), long edge at most `long_edge` (the host keeps it within 64..=1536), 8-bit sRGB.
    /// A point's position in it, normalized, is where [`set_crop`] puts that point.
    pub fn photo_pixels(photo: &str, long_edge: u32) -> Result<crate::Pixels, String> {
        let mut buf = call_raw("photo.pixels", json!({"photo": photo, "longEdge": long_edge}))?;
        // the base64 is decoded straight from the reply and cut out of it before the rest is
        // parsed: parsing a megabyte into a JSON string first would double the work, which an
        // interpreted plug-in feels (base64 never needs escaping, so its string ends at a quote)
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
        // checked: on wasm32 a usize product of two reply numbers can overflow
        if width.checked_mul(height).and_then(|n| n.checked_mul(3)) != Some(rgb.len()) {
            return Err(format!("photo.pixels: {} bytes for {width} × {height}", rgb.len()));
        }
        Ok(crate::Pixels { width, height, rgb })
    }

    /// Makes a virtual copy of photo `photo` (`virtualCopy` permission): a new catalog entry
    /// sharing its file, with a copy of its settings, stacked after it, named `name` or "Copy N".
    /// → the copy's id. One History step; the selection stays as it was.
    pub fn virtual_copy(photo: &str, name: Option<&str>) -> Result<String, String> {
        let v = call("photo.virtualCopy", json!({"photo": photo, "name": name}))?;
        v["photo"].as_str().map(str::to_string).ok_or_else(|| "photo.virtualCopy: no `photo` in the reply".into())
    }

    /// Sets photo `photo`'s crop (`crop` permission): `rect` `[x0, y0, x1, y1]`, normalized (0..1)
    /// in the frame [`photo_pixels`] gives turned by `angle` (degrees, clockwise; `None` is 0) about
    /// its centre, so a box found in those pixels, turned to level them, is set as found. One
    /// History step; the user adjusts it in the crop tool like any crop. → `{rect, angle}` as set
    /// (the host fits it inside the photo).
    pub fn set_crop(photo: &str, rect: [f64; 4], angle: Option<f64>) -> Result<Value, String> {
        call("develop.setCrop", json!({"photo": photo, "rect": rect, "angle": angle}))
    }

    /// An HTTP request (needs the URL's host in the `network` permission) →
    /// `{status, contentType, location, body}`.
    pub fn http(method: &str, url: &str, headers: Value, body: Option<&str>) -> Result<Value, String> {
        call("http.request", json!({"method": method, "url": url, "headers": headers, "body": body}))
    }

    /// `http.request` with any of its parameters (`{url, method?, headers?, body? | bodyBase64? |
    /// bodyFile? | multipart?, contentType?, saveTo?, overwrite?, responseBase64?, timeout?}`; all
    /// but the basic ones need `"httpFiles"` in `requires`), its answer typed. A body sent as base64
    /// comes back as bytes.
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

/// Files on an SFTP server (`sftp.*`; needs `"sftp"` in `requires` and the server's host in the
/// `sftp` permission). The host logs in only when the server's host key is trusted: the one pinned
/// for a saved upload server, or one the user trusted for this plug-in when a command they started
/// met it; any other fails naming the key's fingerprint. One connection per server and login is
/// kept for the rest of the call. Transfers are streamed by the host (any size); in a job their
/// bytes show on its row and a cancel stops them.
pub mod sftp {
    use serde_json::{Value, json};

    /// Which server to reach and how to log in.
    #[derive(Clone, Debug, PartialEq)]
    pub struct Server(pub Value);

    impl Server {
        /// An upload server the user saved in the app (Web module, or `web.saveServer`): its
        /// login, folder and pinned host key are the app's; the plug-in never sees the password.
        pub fn saved(name: &str) -> Server {
            Server(json!(name))
        }
        /// `user` at `host`, logging in with the password kept as the plug-in's secret `secret`
        /// (`secrets.set`, or a `secret` setting; needs `secrets`).
        pub fn with_password(host: &str, user: &str, secret: &str) -> Server {
            Server(json!({"host": host, "user": user, "passwordSecret": secret}))
        }
        /// `user` at `host`, logging in with the private key in file `key_file` (a readable root
        /// or lent file), its passphrase the plug-in's secret `passphrase_secret` if it has one.
        pub fn with_key(host: &str, user: &str, key_file: &str, passphrase_secret: Option<&str>) -> Server {
            Server(json!({"host": host, "user": user, "keyFile": key_file, "passphraseSecret": passphrase_secret}))
        }
        /// Only where it is, for [`host_key`] (no login).
        pub fn at(host: &str) -> Server {
            Server(json!({"host": host}))
        }
        /// Another port than 22 (not for a saved server: it has its own).
        pub fn port(mut self, port: u16) -> Server {
            if let Value::Object(o) = &mut self.0 {
                o.insert("port".into(), json!(port));
            }
            self
        }
        /// The folder relative remote paths start from (not for a saved server: it has its own).
        pub fn path(mut self, folder: &str) -> Server {
            if let Value::Object(o) = &mut self.0 {
                o.insert("path".into(), json!(folder));
            }
            self
        }
    }

    /// What [`host_key`] found.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct HostKey {
        pub host: String,
        pub port: u16,
        /// `SHA256:…`, as OpenSSH prints it.
        pub fingerprint: String,
        /// Whether it is pinned for the server or trusted for this plug-in.
        pub trusted: bool,
    }

    /// A remote file or folder, from [`stat`] and [`list`].
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Entry {
        /// Its name (empty from [`stat`]).
        pub name: String,
        pub dir: bool,
        /// Bytes (0 for a folder).
        pub size: u64,
        /// Last modified, in seconds since 1970-01-01 UTC, when the server says.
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

    /// The server's host key, without logging in (`sftp.hostKey`).
    pub fn host_key(server: &Server) -> Result<HostKey, String> {
        let v = call("sftp.hostKey", server, json!({}))?;
        Ok(HostKey {
            host: v["host"].as_str().unwrap_or_default().to_string(),
            port: v["port"].as_u64().and_then(|p| u16::try_from(p).ok()).unwrap_or(22),
            fingerprint: v["fingerprint"].as_str().unwrap_or_default().to_string(),
            trusted: v["trusted"].as_bool().unwrap_or(false),
        })
    }

    /// What is at remote `path`, `None` when nothing is (`sftp.stat`).
    pub fn stat(server: &Server, path: &str) -> Result<Option<Entry>, String> {
        let v = call("sftp.stat", server, json!({"path": path}))?;
        Ok(if v.is_null() { None } else { Some(entry(&v)) })
    }

    /// The entries of remote folder `path`, sorted by name (`sftp.list`).
    pub fn list(server: &Server, path: &str) -> Result<Vec<Entry>, String> {
        let v = call("sftp.list", server, json!({"path": path}))?;
        Ok(v.as_array().map(|a| a.iter().map(entry).collect()).unwrap_or_default())
    }

    /// Makes remote folder `path`; with `parents`, each missing folder above it too, and one
    /// already there is fine (`sftp.mkdir`).
    pub fn mkdir(server: &Server, path: &str, parents: bool) -> Result<(), String> {
        call("sftp.mkdir", server, json!({"path": path, "parents": parents})).map(|_| ())
    }

    /// Renames remote `from` to `to`; a file at `to` is replaced only with `overwrite` (never lost
    /// on the way), a folder never (`sftp.rename`).
    pub fn rename(server: &Server, from: &str, to: &str, overwrite: bool) -> Result<(), String> {
        call("sftp.rename", server, json!({"from": from, "to": to, "overwrite": overwrite})).map(|_| ())
    }

    /// Deletes remote file `path`, or an empty folder (`sftp.remove`).
    pub fn remove(server: &Server, path: &str) -> Result<(), String> {
        call("sftp.remove", server, json!({"path": path})).map(|_| ())
    }

    /// Sends local file `from` (a readable root or lent file) to remote `to`, through a temporary
    /// name so `to` is never half a file; something already at `to` is replaced only with
    /// `overwrite` (`sftp.upload`). → the bytes sent.
    pub fn upload(server: &Server, from: &str, to: &str, overwrite: bool) -> Result<u64, String> {
        call("sftp.upload", server, json!({"from": from, "to": to, "overwrite": overwrite})).map(|v| v["size"].as_u64().unwrap_or(0))
    }

    /// Fetches remote file `from` into local `to` (below a writable root; its folder must exist),
    /// put in place once whole; a file already at `to` is replaced only with `overwrite`
    /// (`sftp.download`). → the bytes received.
    pub fn download(server: &Server, from: &str, to: &str, overwrite: bool) -> Result<u64, String> {
        call("sftp.download", server, json!({"from": from, "to": to, "overwrite": overwrite})).map(|v| v["size"].as_u64().unwrap_or(0))
    }
}

/// Printing ready-made PDF and JPEG files on IPP printers (`print.*`; needs `"print"` in
/// `requires` and the `print` permission). A printer is reached when it is on the local network
/// (`localhost`, a `.local` name, a private address, ...) or on one of the plug-in's `network`
/// hosts. An `ipps://` printer's certificate must be trusted: by the app (the Print module), or
/// for this plug-in when the user says so as a command they started meets it; any other fails
/// naming its fingerprint, and nothing is sent.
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

    /// The printers the CUPS server `server` (`host[:port]`; `None`: `localhost:631`) shares
    /// (`print.printers`).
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

    /// What the printer at `printer` says about itself (`print.info`): `{name, state: idle |
    /// processing | stopped, stateCode, formats, media: [{name, width, height, margins}] (points),
    /// mediaDefault, options: {mediaTypes, mediaTypeDefault, mediaSources, mediaSourceDefault,
    /// qualities, qualityDefault, sides, sidesDefault}}`.
    pub fn info(printer: &str) -> Result<Value, String> {
        crate::host::call("print.info", json!({"printer": printer}))
    }

    /// Prints `file` (a PDF or JPEG it may read, at most 256 MiB) on `printer` as it is, `copies`
    /// times (1-999), its queue showing it as `name` (`None`: the file's name) (`print.send`).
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

    /// The state of job `job` (what [`send`] gave) on `printer` (`print.status`).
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

/// A job's calls (a command with `"job": true`; needs `"jobs"` in `requires`): its row in the
/// activity stack and its cancel. Outside a job they fail (`cancelled()` is then false).
///
/// A job keeps each call short and goes on with [`continue_with`]:
///
/// ```ignore
/// fn handle(req: &Request) -> Result<Value, String> {
///     let photos = req.selection();
///     let mut next = req.state().as_u64().unwrap_or(0) as usize;
///     for photo in photos.iter().skip(next).take(20) {
///         if job::cancelled() {
///             return Ok(json!({"message": format!("Stopped after {next} photos")}));
///         }
///         job::detail(photo);
///         // … work on the photo …
///         job::item_done();
///         next += 1;
///     }
///     job::progress(next as u64, photos.len() as u64);
///     if next < photos.len() { Ok(job::continue_with(json!(next))) } else { Ok(json!({"message": "Done"})) }
/// }
/// ```
pub mod job {
    use super::*;

    /// `done` of `total` things (0 total: not known, the bar sweeps).
    pub fn progress(done: u64, total: u64) {
        let _ = host::call("job.progress", json!({"done": done, "total": total}));
    }

    /// [`progress`] in `unit`: `"count"`, `"bytes"` ("12 of 340 MB") or `"percent"`.
    pub fn progress_in(done: u64, total: u64, unit: &str) -> Result<(), String> {
        host::call("job.progress", json!({"done": done, "total": total, "unit": unit})).map(|_| ())
    }

    /// What the job is working on: a name (a file, a photo), not a sentence.
    pub fn detail(text: &str) {
        let _ = host::call("job.detail", json!({"text": text}));
    }

    /// One photo done: the row counts photos from now on, with the time left and a summary at the end.
    pub fn item_done() {
        let _ = host::call("job.itemDone", json!({}));
    }

    /// One photo failed; `why` names it and gives the reason (kept for the summary).
    pub fn item_failed(why: &str) {
        let _ = host::call("job.itemFailed", json!({"why": why}));
    }

    /// Whether the job was stopped: by the user (✕) or because the app is quitting ([`stop_reason`]). From then on
    /// every other host call fails with "cancelled" ("shutting down" when the app quits), and a reply asking to
    /// continue is not called again: stop, and say how far it got.
    pub fn cancelled() -> bool {
        host::call("job.cancelled", json!({})).ok().and_then(|v| v.as_bool()).unwrap_or(false)
    }

    /// Why the job was stopped: `Some("user")` (✕), `Some("shutdown")` (the app is quitting: it waits about two
    /// seconds for the reply, so stop at once and keep only what is safe), or `None` while it runs.
    pub fn stop_reason() -> Option<String> {
        host::call("job.stopReason", json!({})).ok().and_then(|v| v.as_str().map(str::to_string))
    }

    /// The reply that calls the job again, in a fresh instance with a fresh budget, with `state` as
    /// [`Request::state`](crate::Request::state). The next request must still fit in a message.
    pub fn continue_with(state: Value) -> Value {
        json!({"continue": state})
    }

    /// Queues work for the plug-in's job handler (`"hooks": {"job": true}`, `"jobSpawn"` in
    /// `requires`) from any call but a prepare step, a hook's included: it is called later with
    /// `{"hook": "job", "label", "state"}` on a worker, as a job (these calls work in it), after
    /// the plug-in's earlier queued work; `label` (1-128 characters) names its activity row. Its
    /// replies may [`continue_with`]: between two calls the plug-in's hooks get in, so keep each
    /// call short. → the row's id.
    pub fn spawn(label: &str, state: Value) -> Result<u64, String> {
        let v = host::call("job.spawn", json!({"label": label, "state": state}))?;
        Ok(v["job"].as_u64().unwrap_or(0))
    }
}

/// Background work (`"watch"` / `"timers"` in `requires`, `"hooks": {"watch": true}` /
/// `{"timer": true}`): folders the app watches for the plug-in and timers that call it. Started
/// from one of its commands only (the user chose it); kept and resumed when the app starts while
/// the plug-in is enabled (and, for a watch, may still read the folder); listed in the Plug-in
/// Manager, where the user can stop each.
///
/// ```ignore
/// fn handle(req: &Request) -> Result<Value, String> {
///     match req.hook() {
///         "command" => {
///             let folder = host::chosen_folder("inbox").ok_or("choose the inbox folder in Settings")?;
///             background::watch("inbox", &folder, false, &["*.cr3", "*.nef"])?;
///             Ok(json!({"message": "Watching the inbox"}))
///         }
///         "watch" => {
///             for f in req.watched_files() {
///                 job::spawn("Archive new files", json!({"path": f.path}))?;
///             }
///             Ok(json!({}))
///         }
///         _ => Ok(json!({})),
///     }
/// }
/// ```
pub mod background {
    use super::*;

    /// Watches `folder` (below one of the plug-in's readable folders) as `id` (1-64 characters of
    /// `A-Z a-z 0-9 . _ -`; an id in use is replaced): files that come in it (in its subfolders
    /// too with `recursive`) whose names match one of `patterns` (`*`, `?`; none: every file) are
    /// handed to `{"hook": "watch"}` ([`Request::watched_files`]) once their size settles. Files
    /// already there are not. From a command only; at most 16 per plug-in.
    pub fn watch(id: &str, folder: &str, recursive: bool, patterns: &[&str]) -> Result<Value, String> {
        host::call("watch.start", json!({"id": id, "path": folder, "recursive": recursive, "patterns": patterns}))
    }

    /// Stops watch `id`: whether it was there.
    pub fn stop_watch(id: &str) -> Result<bool, String> {
        Ok(host::call("watch.stop", json!({"id": id}))?["stopped"].as_bool().unwrap_or(false))
    }

    /// Calls `{"hook": "timer", "timer": id}` every `every_seconds` (at least 5; raised to it) until
    /// stopped. From a command only; at most 16 per plug-in. → the interval it runs at.
    pub fn timer(id: &str, every_seconds: f64) -> Result<u64, String> {
        let v = host::call("timer.start", json!({"id": id, "everySeconds": every_seconds}))?;
        Ok(v["everySeconds"].as_u64().unwrap_or(0))
    }

    /// Stops timer `id`: whether it was there.
    pub fn stop_timer(id: &str) -> Result<bool, String> {
        Ok(host::call("timer.stop", json!({"id": id}))?["stopped"].as_bool().unwrap_or(false))
    }

    /// What it runs: `{watches: [{id, path, recursive, patterns}], timers: [{id, everySeconds}]}`.
    pub fn list() -> Result<Value, String> {
        host::call("watch.list", json!({}))
    }
}

/// The plug-in crate's own `Cargo.toml` package fields, as [`package!`] reads them at compile
/// time (an unset field is empty).
#[derive(Clone, Copy, Debug, Default)]
pub struct Package {
    pub version: &'static str,
    pub description: &'static str,
    /// `authors`, `:`-separated as Cargo gives them.
    pub authors: &'static str,
    pub homepage: &'static str,
    pub repository: &'static str,
    pub license: &'static str,
}

/// The [`Package`] of the crate this is written in (it expands there, so `env!` reads that
/// crate's `Cargo.toml`).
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

/// Manifest JSON `manifest` with `version`, `description`, `author`, `homepage`, `repository` and
/// `license` filled from `package` where the JSON doesn't set them; a field `package` leaves empty
/// stays out (`author` joins Cargo's `authors` with ", "). Manifest text that isn't a JSON object
/// is returned as it is, for the host to report.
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

/// Exports the ABI: `export_plugin!(MANIFEST_JSON, handler)` with
/// `fn handler(&Request) -> Result<Value, String>`. `export_plugin!(package: MANIFEST_JSON,
/// handler)` fills the manifest's `version`, `description`, `author`, `homepage`, `repository` and
/// `license` from the plug-in crate's `Cargo.toml` where the JSON leaves them out ([`with_package`]).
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
