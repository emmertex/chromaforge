//! Stamps manifest custom section ([`SECTION`]) from sandboxed `lcc_manifest` export and signs with ed25519 ([`SIGNATURE_SECTION`]).
//! Hostile input returns [`Error`], never panics.

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::collections::BTreeSet;
use std::fmt;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer as _, SigningKey, VerifyingKey};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use wasmi::{Config, EnforcedLimits, Engine, ExternType, Linker, Module, Store, StoreLimits, StoreLimitsBuilder, TypedFunc};

/// Neutral custom section name stored in plug-in files.
pub const SECTION: &str = "photo-plugin.manifest";
/// Expected `lcc_abi_version` return value.
pub const ABI_VERSION: i32 = 1;
/// Max module size (host default).
pub const MAX_MODULE_BYTES: usize = 32 << 20;
/// Max manifest/section size (host limit).
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
/// Neutral signature section name ([`sign`]).
pub const SIGNATURE_SECTION: &str = "photo-plugin.signature";
/// Max signature section size (host limit).
pub const MAX_SIGNATURE_BYTES: usize = 1024;
/// Signature format version.
pub const SIGNATURE_VERSION: u64 = 1;
/// Secret key file prefix ([`secret_key_text`]).
pub const SECRET_KEY_PREFIX: &str = "photo-plugin-secret-key:";

/// Allowed `host` module imports.
const HOST_IMPORTS: &[&str] = &["call", "response", "log"];

const HEADER: &[u8] = b"\0asm\x01\0\0\0";

/// Sandbox limits for `lcc_manifest`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Fuel budget for instantiation + calls.
    pub fuel: u64,
    /// Max linear memory bytes.
    pub max_memory_bytes: usize,
    /// Max call recursion depth.
    pub max_recursion_depth: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self { fuel: 2_000_000_000, max_memory_bytes: 256 << 20, max_recursion_depth: 1024 }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Malformed WASM (header, size, framing, validation).
    Module(String),
    /// Execution failure (missing export, trap, host import called, fuel exhausted).
    Run(String),
    /// Invalid manifest (size, non-UTF-8, non-JSON-object).
    Manifest(String),
    /// Missing [`SECTION`].
    Missing,
    /// Multiple [`SECTION`]s (expected 1).
    Duplicate(usize),
    /// Section differs from `lcc_manifest` output; holds differing top-level keys (empty if non-object).
    Stale(Vec<String>),
    /// File I/O error.
    Io(String),
    /// Invalid secret key (bad prefix, base64, or length != 32).
    Key(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Module(m) => write!(f, "not a usable WebAssembly module: {m}"),
            Error::Run(m) => write!(f, "running lcc_manifest failed: {m}"),
            Error::Manifest(m) => write!(f, "not a usable manifest: {m}"),
            Error::Missing => write!(f, "no {SECTION} section: the plug-in wasn't stamped"),
            Error::Duplicate(n) => write!(f, "{n} {SECTION} sections; a stamped plug-in has exactly one (stamp it again)"),
            Error::Stale(fields) if fields.is_empty() => write!(f, "the {SECTION} section differs from what lcc_manifest returns (stamp it again)"),
            Error::Stale(fields) => {
                write!(f, "the {SECTION} section differs from what lcc_manifest returns in {} (stamp it again)", fields.join(", "))
            }
            Error::Io(m) => write!(f, "{m}"),
            Error::Key(m) => write!(f, "not a usable secret key: {m}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// Run `lcc_manifest` in sandbox; returns UTF-8 JSON object <= [`MAX_MANIFEST_BYTES`].
pub fn manifest(wasm: &[u8], limits: &Limits) -> Result<Vec<u8>> {
    check_size(wasm)?;
    let mut config = Config::default();
    config.consume_fuel(true).enforced_limits(EnforcedLimits::strict()).set_max_recursion_depth(limits.max_recursion_depth.max(16));
    config.compilation_mode(wasmi::CompilationMode::Eager);
    let engine = Engine::new(&config);
    let module = Module::new(&engine, wasm).map_err(|e| Error::Module(e.to_string()))?;
    let store_limits =
        StoreLimitsBuilder::new().memory_size(limits.max_memory_bytes).memories(1).tables(4).table_elements(100_000).instances(1).build();
    let mut store = Store::new(&engine, store_limits);
    store.limiter(|l| l);
    store.set_fuel(limits.fuel).map_err(run_err)?;
    // Host imports trap when called; all other imports rejected.
    let mut linker = Linker::<StoreLimits>::new(&engine);
    let mut defined = BTreeSet::new();
    for import in module.imports() {
        let name = format!("{}.{}", import.module(), import.name());
        if import.module() != "host" || !HOST_IMPORTS.contains(&import.name()) {
            return Err(Error::Module(format!("it imports `{name}`; plug-ins may import only host.call, host.response and host.log (no WASI)")));
        }
        let ExternType::Func(ty) = import.ty() else {
            return Err(Error::Module(format!("it imports `{name}`, which isn't a function; plug-ins import only host functions")));
        };
        if !defined.insert(name.clone()) {
            continue;
        }
        linker
            .func_new(import.module(), import.name(), ty.clone(), move |_, _, _| Err(wasmi::Error::host(ImportCalled(name.clone()))))
            .map_err(|e| Error::Module(e.to_string()))?;
    }
    let instance = linker.instantiate_and_start(&mut store, &module).map_err(|e| {
        // Traps/fuel = Run error; setup failures = Module error.
        if e.as_trap_code().is_some() || e.downcast_ref::<ImportCalled>().is_some() {
            run_err(e)
        } else {
            Error::Module(format!("it can't be instantiated: {e}"))
        }
    })?;
    let version: TypedFunc<(), i32> = instance
        .get_typed_func(&store, "lcc_abi_version")
        .map_err(|_| Error::Run("the module exports no `lcc_abi_version() -> i32`: is it a plug-in?".into()))?;
    let v = version.call(&mut store, ()).map_err(run_err)?;
    if v != ABI_VERSION {
        return Err(Error::Run(format!("lcc_abi_version returned {v}; this tool reads version {ABI_VERSION}")));
    }
    let lcc_manifest: TypedFunc<(), i64> =
        instance.get_typed_func(&store, "lcc_manifest").map_err(|_| Error::Run("the module exports no `lcc_manifest() -> i64`".into()))?;
    let packed = lcc_manifest.call(&mut store, ()).map_err(run_err)? as u64;
    let (ptr, len) = ((packed & 0xffff_ffff) as usize, (packed >> 32) as usize);
    if len > MAX_MANIFEST_BYTES {
        return Err(Error::Manifest(format!("lcc_manifest returned {len} bytes (limit {MAX_MANIFEST_BYTES})")));
    }
    let memory = instance.get_memory(&store, "memory").ok_or_else(|| Error::Run("the module must export its linear memory as `memory`".into()))?;
    let bytes =
        memory.data(&store).get(ptr..ptr.saturating_add(len)).ok_or_else(|| Error::Manifest("lcc_manifest points outside memory".into()))?.to_vec();
    parse_manifest(&bytes)?;
    // the rest of the ABI, so a module stamped here is one the host can load
    instance.get_typed_func::<i32, i32>(&store, "lcc_alloc").map_err(|_| Error::Run("the module exports no `lcc_alloc(i32) -> i32`".into()))?;
    instance
        .get_typed_func::<(i32, i32), i64>(&store, "lcc_handle")
        .map_err(|_| Error::Run("the module exports no `lcc_handle(i32, i32) -> i64`".into()))?;
    Ok(bytes)
}

/// Return `wasm` with one [`SECTION`] (appended last) holding `lcc_manifest` output; drops prior [`SECTION`] and [`SIGNATURE_SECTION`]. Deterministic.
pub fn stamp(wasm: &[u8], limits: &Limits) -> Result<Vec<u8>> {
    stamp_and_manifest(wasm, limits).map(|(stamped, _)| stamped)
}

/// [`stamp`], also returning the manifest it stamped.
fn stamp_and_manifest(wasm: &[u8], limits: &Limits) -> Result<(Vec<u8>, Vec<u8>)> {
    check_size(wasm)?;
    // Validate framing before executing module.
    for s in sections(wasm)? {
        s?;
    }
    let manifest = manifest(wasm, limits)?;
    let mut out = Vec::with_capacity(wasm.len().saturating_add(manifest.len()).saturating_add(32));
    out.extend_from_slice(HEADER);
    for s in sections(wasm)? {
        let s = s?;
        if s.name != Some(SECTION) && s.name != Some(SIGNATURE_SECTION) {
            out.extend_from_slice(s.raw);
        }
    }
    let mut payload = Vec::with_capacity(manifest.len().saturating_add(SECTION.len()).saturating_add(5));
    leb128(&mut payload, SECTION.len());
    payload.extend_from_slice(SECTION.as_bytes());
    payload.extend_from_slice(&manifest);
    out.push(0);
    leb128(&mut out, payload.len());
    out.extend_from_slice(&payload);
    if out.len() > MAX_MODULE_BYTES {
        return Err(Error::Module(format!("stamped, it would be {} bytes (limit {MAX_MODULE_BYTES})", out.len())));
    }
    Ok((out, manifest))
}

/// Read [`SECTION`] without executing; `None` if absent. Errors on >1 section or >[`MAX_MANIFEST_BYTES`].
pub fn read_section(wasm: &[u8]) -> Result<Option<&[u8]>> {
    check_size(wasm)?;
    let mut found = None;
    let mut count = 0usize;
    for s in sections(wasm)? {
        let s = s?;
        if s.name == Some(SECTION) {
            count = count.saturating_add(1);
            found.get_or_insert(s.data);
        }
    }
    if count > 1 {
        return Err(Error::Duplicate(count));
    }
    if let Some(data) = found
        && data.len() > MAX_MANIFEST_BYTES
    {
        return Err(Error::Manifest(format!("the {SECTION} section is {} bytes (limit {MAX_MANIFEST_BYTES})", data.len())));
    }
    Ok(found)
}

/// Verify [`SECTION`] == `lcc_manifest` output; returns manifest.
pub fn check(wasm: &[u8], limits: &Limits) -> Result<Vec<u8>> {
    let section = read_section(wasm)?.ok_or(Error::Missing)?;
    let manifest = manifest(wasm, limits)?;
    if section == manifest.as_slice() { Ok(manifest) } else { Err(Error::Stale(differing_fields(section, &manifest))) }
}

/// Atomically stamp `input` to `output` (or in-place if `None`), preserving permissions. Returns manifest.
pub fn stamp_file(input: &Path, output: Option<&Path>, limits: &Limits) -> Result<Vec<u8>> {
    let wasm = read_file(input)?;
    let (stamped, manifest) = stamp_and_manifest(&wasm, limits)?;
    let target = output.unwrap_or(input);
    let file = |p: &Path| std::fs::metadata(p).ok().filter(std::fs::Metadata::is_file);
    let permissions = file(target).or_else(|| file(input)).map(|m| m.permissions());
    write_file(target, &stamped, permissions)?;
    Ok(manifest)
}

/// [`check`] on a file; writes nothing.
pub fn check_file(path: &Path, limits: &Limits) -> Result<Vec<u8>> {
    check(&read_file(path)?, limits)
}

/// Author signature status ([`signature`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signature {
    /// No [`SIGNATURE_SECTION`].
    None,
    /// Valid signature by this ed25519 public key.
    Valid { key: [u8; 32] },
    /// Invalid [`SIGNATURE_SECTION`] (refused by host).
    Invalid(String),
}

/// Verify [`SIGNATURE_SECTION`] without executing: single last section, <= [`MAX_SIGNATURE_BYTES`], `{"v":1,"key","sig"}` (base64 32B/64B), valid ed25519 over preceding bytes.
pub fn signature(wasm: &[u8]) -> Result<Signature> {
    check_size(wasm)?;
    let mut count = 0usize;
    let mut data = None;
    for s in sections(wasm)? {
        let s = s?;
        if s.name == Some(SIGNATURE_SECTION) {
            count = count.saturating_add(1);
            data.get_or_insert(s.data);
        }
    }
    let Some(data) = data else { return Ok(Signature::None) };
    Ok(match verify(wasm, data, count) {
        Ok(key) => Signature::Valid { key },
        Err(why) => Signature::Invalid(why),
    })
}

/// [`signature`]'s checks on a module whose first signature section holds `data`.
fn verify(wasm: &[u8], data: &[u8], count: usize) -> std::result::Result<[u8; 32], String> {
    if count > 1 {
        return Err(format!("the file has {count} {SIGNATURE_SECTION} sections; a signed plug-in has one"));
    }
    if data.len() > MAX_SIGNATURE_BYTES {
        return Err(format!("the {SIGNATURE_SECTION} section is {} bytes (limit {MAX_SIGNATURE_BYTES})", data.len()));
    }
    let tail = signature_section(data);
    let signed = wasm
        .strip_suffix(tail.as_slice())
        .ok_or_else(|| format!("the {SIGNATURE_SECTION} section isn't the file's last section: the file was changed after signing"))?;
    let (key, sig) = parse_signature(data)?;
    let key = VerifyingKey::from_bytes(&key).map_err(|_| "its key isn't an ed25519 public key".to_string())?;
    key.verify_strict(signed, &ed25519_dalek::Signature::from_bytes(&sig))
        .map_err(|_| "the signature doesn't match the file: it was changed after signing, or signed with another key".to_string())?;
    Ok(key.to_bytes())
}

/// The key and signature in a signature section's JSON.
fn parse_signature(data: &[u8]) -> std::result::Result<([u8; 32], [u8; 64]), String> {
    let object = match serde_json::from_slice::<Value>(data) {
        Ok(Value::Object(m)) => m,
        Ok(_) => return Err("its content isn't a JSON object".into()),
        Err(e) => return Err(format!("its content isn't JSON ({e})")),
    };
    match object.get("v").and_then(Value::as_u64) {
        Some(SIGNATURE_VERSION) => {}
        Some(v) => return Err(format!("it is format version {v}; this tool reads version {SIGNATURE_VERSION}")),
        None => return Err("it has no format version `v`".into()),
    }
    let field = |name: &str| -> std::result::Result<Vec<u8>, String> {
        let text = object.get(name).and_then(Value::as_str).ok_or_else(|| format!("it has no `{name}` string"))?;
        STANDARD.decode(text).map_err(|_| format!("its `{name}` isn't base64"))
    };
    let key: [u8; 32] = field("key")?.try_into().map_err(|_| "its `key` isn't 32 bytes".to_string())?;
    let sig: [u8; 64] = field("sig")?.try_into().map_err(|_| "its `sig` isn't 64 bytes".to_string())?;
    Ok((key, sig))
}

/// The whole signature section holding `data`: id, size, name and data, with the shortest lengths.
fn signature_section(data: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(data.len().saturating_add(SIGNATURE_SECTION.len()).saturating_add(5));
    leb128(&mut payload, SIGNATURE_SECTION.len());
    payload.extend_from_slice(SIGNATURE_SECTION.as_bytes());
    payload.extend_from_slice(data);
    let mut out = Vec::with_capacity(payload.len().saturating_add(6));
    out.push(0);
    leb128(&mut out, payload.len());
    out.extend_from_slice(&payload);
    out
}

/// Sign a checked module with 32-byte ed25519 `secret` seed; appends [`SIGNATURE_SECTION`] last (drops prior). Deterministic.
pub fn sign(wasm: &[u8], secret: &[u8; 32], limits: &Limits) -> Result<Vec<u8>> {
    check(wasm, limits)?;
    let mut out = Vec::with_capacity(wasm.len().saturating_add(256));
    out.extend_from_slice(HEADER);
    for s in sections(wasm)? {
        let s = s?;
        if s.name != Some(SIGNATURE_SECTION) {
            out.extend_from_slice(s.raw);
        }
    }
    let signing = SigningKey::from_bytes(secret);
    let sig = signing.sign(&out);
    let data = json!({"v": SIGNATURE_VERSION, "key": STANDARD.encode(signing.verifying_key().as_bytes()), "sig": STANDARD.encode(sig.to_bytes())});
    let data = serde_json::to_vec(&data).map_err(|e| Error::Io(e.to_string()))?;
    out.extend_from_slice(&signature_section(&data));
    if out.len() > MAX_MODULE_BYTES {
        return Err(Error::Module(format!("signed, it would be {} bytes (limit {MAX_MODULE_BYTES})", out.len())));
    }
    Ok(out)
}

/// [`sign`] on the file `input`, written to `output` (`input` itself when `None`) as
/// [`stamp_file`] writes. Returns the public key it signed with.
pub fn sign_file(input: &Path, output: Option<&Path>, secret: &[u8; 32], limits: &Limits) -> Result<[u8; 32]> {
    let wasm = read_file(input)?;
    let signed = sign(&wasm, secret, limits)?;
    let target = output.unwrap_or(input);
    let file = |p: &Path| std::fs::metadata(p).ok().filter(std::fs::Metadata::is_file);
    let permissions = file(target).or_else(|| file(input)).map(|m| m.permissions());
    write_file(target, &signed, permissions)?;
    Ok(public_key(secret))
}

/// [`signature`] of a file; writes nothing.
pub fn signature_file(path: &Path) -> Result<Signature> {
    signature(&read_file(path)?)
}

/// The public key of the secret key `secret`.
pub fn public_key(secret: &[u8; 32]) -> [u8; 32] {
    SigningKey::from_bytes(secret).verifying_key().to_bytes()
}

/// Public key SHA-256 fingerprint: first 16 hex digits in 4-char groups.
pub fn fingerprint(key: &[u8; 32]) -> String {
    let digest = Sha256::digest(key);
    let hex: Vec<String> = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    hex.chunks(2).map(|c| c.concat()).collect::<Vec<_>>().join(" ")
}

/// Generate new secret key at `out` (0600 on Unix, fails if exists). Returns public key.
pub fn new_key_file(out: &Path) -> Result<[u8; 32]> {
    let named = |e: std::io::Error| Error::Io(format!("writing {}: {e}", out.display()));
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|e| Error::Key(format!("no randomness from the system: {e}")))?;
    let text = zeroize::Zeroizing::new(secret_key_text(&seed));
    let public = public_key(&seed);
    zeroize::Zeroize::zeroize(&mut seed);
    let mut options = std::fs::OpenOptions::new();
    // create_new: an existing file (perhaps a key) is never overwritten
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(out).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            Error::Io(format!("{} already exists: a key file is never overwritten", out.display()))
        } else {
            named(e)
        }
    })?;
    if let Err(e) = file.write_all(text.as_bytes()).and_then(|()| file.sync_all()) {
        // a partial key is no key: gone, so trying again isn't refused as "already exists"
        drop(file);
        let _ = std::fs::remove_file(out);
        return Err(named(e));
    }
    Ok(public)
}

/// A secret key file's text: [`SECRET_KEY_PREFIX`], the key in standard base64, a newline.
pub fn secret_key_text(secret: &[u8; 32]) -> String {
    format!("{SECRET_KEY_PREFIX}{}\n", STANDARD.encode(secret))
}

/// The secret key in a key file's text ([`secret_key_text`]; surrounding white space is ignored).
pub fn secret_key_from_text(text: &str) -> Result<[u8; 32]> {
    let body = text.trim().strip_prefix(SECRET_KEY_PREFIX).ok_or_else(|| Error::Key(format!("it doesn't start with `{SECRET_KEY_PREFIX}`")))?;
    let bytes = zeroize::Zeroizing::new(STANDARD.decode(body.trim()).map_err(|_| Error::Key("it isn't base64".into()))?);
    bytes.as_slice().try_into().map_err(|_| Error::Key("it isn't 32 bytes".into()))
}

fn read_file(path: &Path) -> Result<Vec<u8>> {
    let io = |e: std::io::Error| Error::Io(format!("reading {}: {e}", path.display()));
    let len = std::fs::metadata(path).map_err(io)?.len();
    if len > MAX_MODULE_BYTES as u64 {
        return Err(Error::Module(format!("{} is {len} bytes (limit {MAX_MODULE_BYTES})", path.display())));
    }
    std::fs::read(path).map_err(io)
}

fn write_file(path: &Path, bytes: &[u8], permissions: Option<std::fs::Permissions>) -> Result<()> {
    let io = |e: std::io::Error| Error::Io(format!("writing {}: {e}", path.display()));
    let name = path.file_name().ok_or_else(|| Error::Io(format!("writing {}: not a file name", path.display())))?;
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(format!(".plugin-stamp-{}.tmp", std::process::id()));
    let tmp = dir.join(tmp_name);
    let written = std::fs::File::create(&tmp).and_then(|mut f| {
        f.write_all(bytes)?;
        f.sync_all()
    });
    let kept = written.and_then(|()| permissions.map_or(Ok(()), |p| std::fs::set_permissions(&tmp, p)));
    let renamed = kept.and_then(|()| std::fs::rename(&tmp, path));
    if let Err(e) = renamed {
        // Windows: clear read-only before removing temp file.
        if let Ok(m) = std::fs::metadata(&tmp) {
            let mut p = m.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            p.set_readonly(false);
            let _ = std::fs::set_permissions(&tmp, p);
        }
        let _ = std::fs::remove_file(&tmp);
        return Err(io(e));
    }
    Ok(())
}

fn check_size(wasm: &[u8]) -> Result<()> {
    if wasm.len() > MAX_MODULE_BYTES {
        return Err(Error::Module(format!("the module is {} bytes (limit {MAX_MODULE_BYTES})", wasm.len())));
    }
    Ok(())
}

fn parse_manifest(bytes: &[u8]) -> Result<Map<String, Value>> {
    let text = std::str::from_utf8(bytes).map_err(|e| Error::Manifest(format!("lcc_manifest's answer isn't UTF-8 ({e})")))?;
    match serde_json::from_str(text) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(_) => Err(Error::Manifest("lcc_manifest's answer isn't a JSON object".into())),
        Err(e) => Err(Error::Manifest(format!("lcc_manifest's answer isn't JSON ({e})"))),
    }
}

/// The top-level fields whose values differ between the section and the manifest, sorted.
fn differing_fields(section: &[u8], manifest: &[u8]) -> Vec<String> {
    let (Ok(a), Ok(b)) = (parse_manifest(section), parse_manifest(manifest)) else { return Vec::new() };
    let keys: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
    keys.into_iter().filter(|k| a.get(*k) != b.get(*k)).cloned().collect()
}

fn run_err(e: wasmi::Error) -> Error {
    if e.as_trap_code() == Some(wasmi::TrapCode::OutOfFuel) {
        Error::Run("it ran out of fuel (instruction budget)".into())
    } else if let Some(ImportCalled(name)) = e.downcast_ref::<ImportCalled>() {
        Error::Run(format!("it called the host import `{name}`; the manifest must not need the host"))
    } else {
        Error::Run(format!("it trapped: {e}"))
    }
}

/// A call to one of the module's imports, which the sandbox turns into a trap.
#[derive(Debug)]
struct ImportCalled(String);

impl fmt::Display for ImportCalled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "called {}", self.0)
    }
}

impl wasmi::errors::HostError for ImportCalled {}

/// One section of a module, as it is in the file.
struct Section<'a> {
    /// The whole section: id, size and payload.
    raw: &'a [u8],
    /// A custom section's name; `None` for the other sections.
    name: Option<&'a str>,
    /// A custom section's data after its name.
    data: &'a [u8],
}

/// Walk WASM sections lazily (avoids OOM on hostile modules with millions of sections).
fn sections(wasm: &[u8]) -> Result<impl Iterator<Item = Result<Section<'_>>>> {
    let mut rest = wasm.strip_prefix(HEADER).ok_or_else(|| Error::Module("no WebAssembly version 1 header (\\0asm, 1)".into()))?;
    let mut index = 0usize;
    let mut failed = false;
    Ok(std::iter::from_fn(move || {
        if failed || rest.is_empty() {
            return None;
        }
        let section = next_section(rest, index);
        index = index.saturating_add(1);
        match section {
            Ok((s, after)) => {
                rest = after;
                Some(Ok(s))
            }
            Err(e) => {
                failed = true;
                Some(Err(e))
            }
        }
    }))
}

fn next_section(rest: &[u8], index: usize) -> Result<(Section<'_>, &[u8])> {
    let bad = |what: &str| Error::Module(format!("section {index}: {what}"));
    let (&id, after_id) = rest.split_first().ok_or_else(|| bad("missing"))?;
    let (size, after_size) = read_leb128(after_id).ok_or_else(|| bad("bad length"))?;
    let payload = after_size.get(..size).ok_or_else(|| bad("its length runs past the end of the module"))?;
    let after = after_size.get(size..).ok_or_else(|| bad("its length runs past the end of the module"))?;
    let raw = rest.get(..rest.len().saturating_sub(after.len())).ok_or_else(|| bad("bad length"))?;
    if id != 0 {
        return Ok((Section { raw, name: None, data: &[] }, after));
    }
    let (name_len, after_len) = read_leb128(payload).ok_or_else(|| bad("a custom section with a bad name length"))?;
    let name = after_len.get(..name_len).ok_or_else(|| bad("a custom section whose name runs past its end"))?;
    let name = std::str::from_utf8(name).map_err(|_| bad("a custom section whose name isn't UTF-8"))?;
    let data = after_len.get(name_len..).ok_or_else(|| bad("a custom section whose name runs past its end"))?;
    Ok((Section { raw, name: Some(name), data }, after))
}

/// An unsigned LEB128 `u32` (at most five bytes) and the bytes after it.
fn read_leb128(bytes: &[u8]) -> Option<(usize, &[u8])> {
    let mut value = 0u32;
    for (i, &b) in bytes.iter().enumerate().take(5) {
        let part = u32::from(b & 0x7f);
        // the fifth byte holds only the top four bits
        if i == 4 && (b & 0x80 != 0 || part > 0x0f) {
            return None;
        }
        value |= part << (7 * i);
        if b & 0x80 == 0 {
            return Some((usize::try_from(value).ok()?, bytes.get(i + 1..)?));
        }
    }
    None
}

fn leb128(out: &mut Vec<u8>, mut value: usize) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leb128_round_trips_and_refuses_overlong_input() {
        for v in [0usize, 1, 127, 128, 300, 65_535, 1 << 21, u32::MAX as usize] {
            let mut b = Vec::new();
            leb128(&mut b, v);
            assert_eq!(read_leb128(&b), Some((v, &[][..])), "{v}");
        }
        assert_eq!(read_leb128(&[0x80, 0x80, 0x80, 0x80, 0x10]), None, "more than 32 bits");
        assert_eq!(read_leb128(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x00]), None, "more than five bytes");
        assert_eq!(read_leb128(&[0x80]), None, "unterminated");
        assert_eq!(read_leb128(&[]), None, "empty");
    }
}
