//! `wasmi` host for ABI v1: exports `memory`, `lcc_abi_version`, `lcc_manifest`, `lcc_alloc`, `lcc_handle`
//! (`i64` = `len << 32 | ptr`). Imports: `host.{call, response, log}`.
//! `host.call` uses a resumable host trap so requests execute outside `wasmi` while fuel/deadline keep running.

use std::fmt;

use lcc_pluginkit::sandbox::{self, FUEL_SLICE, Fault, Stop, call_sliced, guarded};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use wasmi::{
    Caller, Engine, Extern, Instance, Linker, Memory, Module, Store, StoreLimits, TypedFunc, TypedResumableCallHostTrap, Val, WasmParams, WasmResults,
};

use crate::context::CallContext;
use crate::manifest::{MAX_MANIFEST_BYTES, Manifest};
use crate::signature::Signature;
use crate::{Error, Result};

pub const ABI_VERSION: i32 = 1;

/// Neutral custom section name for stamped manifests (matches `lcc_manifest()`).
pub const MANIFEST_SECTION: &str = "photo-plugin.manifest";

const MAX_LOG_LINES: usize = 200;
const MAX_LOG_LINE: usize = 2048;
const IMPORTS: &[&str] = &["call", "response", "log"];

#[derive(Clone, Debug, PartialEq)]
pub struct Limits {
    pub max_module_bytes: usize,
    pub max_memory_bytes: usize,
    pub fuel: u64,
    pub max_recursion_depth: usize,
    pub wall_time_ms: u64,
    pub max_message_bytes: usize,
    pub max_host_calls: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_module_bytes: 32 << 20,
            max_memory_bytes: 256 << 20,
            fuel: 2_000_000_000,
            max_recursion_depth: 1024,
            wall_time_ms: 120_000,
            max_message_bytes: 16 << 20,
            max_host_calls: 10_000,
        }
    }
}

/// Loaded, validated plug-in; each call gets a fresh store and instance.
pub struct Plugin {
    manifest: Manifest,
    engine: Engine,
    module: Module,
    limits: Limits,
    size: usize,
    digest: [u8; 32],
    /// `None` or `Valid`; `Plugin::load` rejects `Invalid`.
    signature: Signature,
    stamped: bool,
}

impl fmt::Debug for Plugin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Plugin").field("manifest", &self.manifest).field("size", &self.size).finish()
    }
}

/// Where [`Plugin::inspect`] read a module's manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManifestSource {
    /// The stamped [`MANIFEST_SECTION`], read without running the module: the file's claim, which
    /// [`Plugin::load`] checks against `lcc_manifest`.
    Section,
    /// `lcc_manifest`, run in the sandbox.
    Export,
}

impl ManifestSource {
    /// `"section"` or `"export"`, as `plugin.inspectFile` gives it.
    pub fn as_str(self) -> &'static str {
        match self {
            ManifestSource::Section => "section",
            ManifestSource::Export => "export",
        }
    }
}

/// A module's manifest, read without installing it ([`Plugin::inspect`]).
#[derive(Clone, Debug)]
pub struct Inspection {
    /// The manifest, from where [`Inspection::source`] says.
    pub manifest: Manifest,
    /// The stamped section (the file's claim) or `lcc_manifest`'s answer.
    pub source: ManifestSource,
    /// SHA-256 of the module's bytes, as [`Plugin::digest`].
    pub digest: [u8; 32],
    /// Its author signature, an invalid one included (installing refuses it).
    pub signature: Signature,
}

impl Inspection {
    /// The manifest is `lcc_manifest`'s answer, not only the file's claim.
    pub fn verified(&self) -> bool {
        self.source == ManifestSource::Export
    }
}

/// Who wrote a log line: the host (its own notes on a plug-in) or the plug-in (`host.log`). The host sets it; a
/// plug-in can't choose it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogSource {
    Host,
    Plugin,
}

impl LogSource {
    /// The name in `plugin.log` and the prefix of a copied line.
    pub fn name(self) -> &'static str {
        match self {
            LogSource::Host => "host",
            LogSource::Plugin => "plugin",
        }
    }
}

/// One line of a plug-in's log, on one line of text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogLine {
    pub source: LogSource,
    pub text: String,
}

impl LogLine {
    pub fn host(text: impl Into<String>) -> Self {
        Self { source: LogSource::Host, text: text.into() }
    }

    /// A line the plug-in wrote: each line break (also Unicode's separators) becomes a space, so it stays one line.
    pub fn plugin(text: impl AsRef<str>) -> Self {
        let text = text.as_ref().replace(['\r', '\n', '\u{b}', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}'], " ");
        Self { source: LogSource::Plugin, text }
    }

    /// Whether the plug-in wrote it.
    pub fn by_plugin(&self) -> bool {
        self.source == LogSource::Plugin
    }

    /// `host: text` or `plugin: text`, as the Log tab shows and copies it.
    pub fn prefixed(&self) -> String {
        format!("{}: {}", self.source.name(), self.text)
    }

    /// The line in `plugin.log`.
    pub fn json(&self) -> Value {
        serde_json::json!({"source": self.source.name(), "text": self.text})
    }
}

/// What one call returned, and what it logged (also when it failed).
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub value: Result<Value>,
    pub logs: Vec<LogLine>,
}

struct Deadline {
    #[cfg(not(target_arch = "wasm32"))]
    at: std::cell::Cell<std::time::Instant>,
}

impl Deadline {
    fn new(limits: &Limits) -> Self {
        #[cfg(target_arch = "wasm32")]
        let _ = limits;
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            at: std::cell::Cell::new(std::time::Instant::now() + std::time::Duration::from_millis(limits.wall_time_ms)),
        }
    }
    /// Moves the deadline `by` later: time the call spent in host work that doesn't count (a
    /// long `fs.copy` in a job).
    fn extend(&self, by: std::time::Duration) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(at) = self.at.get().checked_add(by) {
            self.at.set(at);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = by;
    }
    /// When the budget runs out now (`None` in the web build, which has no clock).
    fn at(&self) -> Option<std::time::Instant> {
        #[cfg(not(target_arch = "wasm32"))]
        return Some(self.at.get());
        #[cfg(target_arch = "wasm32")]
        None
    }
    fn check(&self) -> Result<()> {
        #[cfg(not(target_arch = "wasm32"))]
        if std::time::Instant::now() >= self.at.get() {
            return Err(Error::Limit("time budget".into()));
        }
        Ok(())
    }
}

/// Per-instance state: the memory limiter, the pending reply and the log.
struct Data {
    limits: StoreLimits,
    pending: Vec<u8>,
    logs: Vec<String>,
}

/// A `host.call` on its way out of the interpreter.
#[derive(Debug)]
struct HostCall {
    ptr: i32,
    len: i32,
}
impl fmt::Display for HostCall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "host.call")
    }
}
impl wasmi::errors::HostError for HostCall {}

struct Live {
    store: Store<Data>,
    instance: Instance,
    memory: Memory,
}

impl Live {
    fn func<P: WasmParams, R: WasmResults>(&self, name: &str) -> Result<TypedFunc<P, R>> {
        self.instance.get_typed_func::<P, R>(&self.store, name).map_err(|e| Error::Abi(format!("export `{name}`: {e}")))
    }
    fn read(&self, ptr: i32, len: usize, what: &str) -> Result<Vec<u8>> {
        read(self.memory, &self.store, ptr, len, what)
    }
}

/// `len` bytes of the module's memory at `ptr`.
fn read(memory: Memory, store: &Store<Data>, ptr: i32, len: usize, what: &str) -> Result<Vec<u8>> {
    let ptr = ptr as u32 as usize;
    memory.data(store).get(ptr..ptr.saturating_add(len)).map(<[u8]>::to_vec).ok_or_else(|| Error::Abi(format!("{what} points outside memory")))
}

fn wasm_err(e: wasmi::Error) -> Error {
    match sandbox::fault(&e) {
        Fault::Fuel => Error::Limit("instruction budget".into()),
        Fault::Memory => Error::Limit("memory cap".into()),
        Fault::Trap(why) => Error::Trap(why),
    }
}

/// Runs `f`, which hands a module to the runtime: a panic there is an error like any other misbehaviour.
fn guarded_run<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    guarded(f).unwrap_or_else(|_| Err(Error::Trap("the runtime panicked".into())))
}

fn memory_of(caller: &Caller<'_, Data>) -> std::result::Result<Memory, wasmi::Error> {
    caller.get_export("memory").and_then(Extern::into_memory).ok_or_else(|| wasmi::Error::new("module exports no memory"))
}

fn unpack(packed: i64) -> (i32, usize) {
    let p = packed as u64;
    ((p & 0xffff_ffff) as u32 as i32, (p >> 32) as usize)
}

impl Plugin {
    /// Validates and loads a module: checks its imports, the ABI version and the manifest. A module
    /// with a stamped [`MANIFEST_SECTION`] is refused unless the section is exactly what
    /// `lcc_manifest` returns, so an installed plug-in's section is always true. One with an author
    /// signature that doesn't hold up ([`Signature::Invalid`]) is refused, before anything runs.
    pub fn load(bytes: &[u8], limits: Limits) -> Result<Plugin> {
        guarded_run(|| {
            let (engine, module) = compile(bytes, &limits)?;
            let signature = crate::signature::read(&module, bytes);
            if let Signature::Invalid(why) = signature {
                return Err(Error::Signature(why));
            }
            Plugin::load_compiled(bytes, limits, engine, module, signature)
        })
    }

    /// [`Plugin::load`] for a module [`compile`] has already validated, signed as `signature`
    /// ([`crate::signature::read`], read once: it hashes the whole module).
    fn load_compiled(bytes: &[u8], limits: Limits, engine: Engine, module: Module, signature: Signature) -> Result<Plugin> {
        let section = stamped_section(&module)?.map(<[u8]>::to_vec);
        let digest = Sha256::digest(bytes).into();
        let stamped = section.is_some();
        let mut p = Plugin { manifest: placeholder_manifest(), engine, module, limits, size: bytes.len(), digest, signature, stamped };
        let deadline = Deadline::new(&p.limits);
        let mut live = p.instantiate()?;
        #[cfg(test)]
        tests_load_panic::maybe_panic();
        let version: TypedFunc<(), i32> = live.func("lcc_abi_version")?;
        let v = p.call(&mut live, &version, (), &deadline, None)?;
        if v != ABI_VERSION {
            return Err(Error::Abi(format!("lcc_abi_version returned {v}; this host implements version {ABI_VERSION}")));
        }
        let manifest: TypedFunc<(), i64> = live.func("lcc_manifest")?;
        let (ptr, len) = unpack(p.call(&mut live, &manifest, (), &deadline, None)?);
        if len > MAX_MANIFEST_BYTES {
            return Err(Error::Manifest(format!("manifest is {len} bytes (limit {MAX_MANIFEST_BYTES})")));
        }
        let answer = live.read(ptr, len, "lcc_manifest")?;
        if let Some(section) = section
            && section != answer
        {
            return Err(Error::Manifest(stale_section(&section, &answer)));
        }
        p.manifest = Manifest::parse(&answer)?;
        live.func::<i32, i32>("lcc_alloc")?;
        live.func::<(i32, i32), i64>("lcc_handle")?;
        Ok(p)
    }

    /// Reads a module's manifest without installing it. A module with a stamped
    /// [`MANIFEST_SECTION`] is validated but never instantiated: the manifest is the section's, a
    /// claim [`Plugin::load`] checks on install ([`ManifestSource::Section`]). One without a section,
    /// or any module when `verify` is set, is loaded as [`Plugin::load`] loads it and gives
    /// `lcc_manifest`'s answer ([`ManifestSource::Export`]). Its author signature is read either
    /// way, an invalid one included (installing refuses it; inspecting says why).
    pub fn inspect(bytes: &[u8], limits: Limits, verify: bool) -> Result<Inspection> {
        guarded_run(|| Plugin::inspect_unguarded(bytes, limits, verify))
    }

    fn inspect_unguarded(bytes: &[u8], limits: Limits, verify: bool) -> Result<Inspection> {
        let (engine, module) = compile(bytes, &limits)?;
        if !verify && let Some(section) = stamped_section(&module)? {
            check_exports(&module)?;
            let manifest = Manifest::parse(section)?;
            let signature = crate::signature::read(&module, bytes);
            return Ok(Inspection { manifest, source: ManifestSource::Section, digest: Sha256::digest(bytes).into(), signature });
        }
        let signature = crate::signature::read(&module, bytes);
        let p = Plugin::load_compiled(bytes, limits, engine, module, signature)?;
        Ok(Inspection { manifest: p.manifest, source: ManifestSource::Export, digest: p.digest, signature: p.signature })
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }
    pub fn id(&self) -> &str {
        &self.manifest.id
    }
    pub fn limits(&self) -> &Limits {
        &self.limits
    }
    /// Module size in bytes.
    pub fn size(&self) -> usize {
        self.size
    }
    /// SHA-256 of the module's bytes.
    pub fn digest(&self) -> &[u8; 32] {
        &self.digest
    }
    /// Its author signature: [`Signature::None`] or [`Signature::Valid`].
    pub fn signature(&self) -> &Signature {
        &self.signature
    }
    /// Its file carries a stamped manifest section, the same as `lcc_manifest`'s answer: what its
    /// update's permissions are read from before anything of the update runs.
    pub fn stamped(&self) -> bool {
        self.stamped
    }
    /// [`Plugin::digest`] as lowercase hex, as `plugin.list` gives it (`moduleHash`, like a pixel filter's).
    pub fn module_hash(&self) -> String {
        self.digest.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn instantiate(&self) -> Result<Live> {
        let limits = sandbox::store_limits(self.limits.max_memory_bytes);
        let mut store = Store::new(&self.engine, Data { limits, pending: Vec::new(), logs: Vec::new() });
        store.limiter(|d| &mut d.limits);
        store.set_fuel(self.limits.fuel).map_err(wasm_err)?;
        let mut linker = Linker::<Data>::new(&self.engine);
        let def = |e: wasmi::errors::LinkerError| Error::Abi(e.to_string());
        linker
            .func_wrap("host", "call", |ptr: i32, len: i32| -> std::result::Result<i32, wasmi::Error> {
                Err(wasmi::Error::host(HostCall { ptr, len }))
            })
            .map_err(def)?;
        linker
            .func_wrap("host", "response", |mut caller: Caller<'_, Data>, ptr: i32| -> std::result::Result<(), wasmi::Error> {
                let memory = memory_of(&caller)?;
                let reply = std::mem::take(&mut caller.data_mut().pending);
                memory.write(&mut caller, ptr as u32 as usize, &reply).map_err(|_| wasmi::Error::new("host.response: buffer outside memory"))
            })
            .map_err(def)?;
        linker
            .func_wrap("host", "log", |mut caller: Caller<'_, Data>, ptr: i32, len: i32| -> std::result::Result<(), wasmi::Error> {
                let memory = memory_of(&caller)?;
                let (ptr, len) = (ptr as u32 as usize, (len as u32 as usize).min(MAX_LOG_LINE));
                let line = memory.data(&caller).get(ptr..ptr.saturating_add(len)).map(|b| String::from_utf8_lossy(b).into_owned());
                let line = line.ok_or_else(|| wasmi::Error::new("host.log: text outside memory"))?;
                let logs = &mut caller.data_mut().logs;
                if logs.len() < MAX_LOG_LINES {
                    logs.push(line);
                }
                Ok(())
            })
            .map_err(def)?;
        let instance = linker.instantiate_and_start(&mut store, &self.module).map_err(wasm_err)?;
        let memory =
            instance.get_memory(&store, "memory").ok_or_else(|| Error::Abi("the module must export its linear memory as `memory`".into()))?;
        Ok(Live { store, instance, memory })
    }

    /// Calls `f` under the call's fuel, in slices, serving `host.call`s through `ctx` (none during
    /// loading: a module that calls the host from its manifest fails).
    fn call<P: WasmParams, R: WasmResults>(
        &self,
        live: &mut Live,
        f: &TypedFunc<P, R>,
        params: P,
        deadline: &Deadline,
        mut ctx: Option<&mut CallContext<'_>>,
    ) -> Result<R> {
        let fuel = live.store.get_fuel().map_err(wasm_err)?;
        let memory = live.memory;
        let mut calls = 0u32;
        let host = |store: &mut Store<Data>, inv: TypedResumableCallHostTrap<R>| {
            let Some(&HostCall { ptr, len }) = inv.host_error().downcast_ref::<HostCall>() else {
                return Err(Error::Trap(inv.host_error().to_string()));
            };
            let Some(ctx) = ctx.as_deref_mut() else {
                return Err(Error::Abi("host.call is not available while loading".into()));
            };
            calls += 1;
            if calls > self.limits.max_host_calls {
                return Err(Error::Limit("host call budget".into()));
            }
            let len = len as u32 as usize;
            if len > self.limits.max_message_bytes {
                return Err(Error::Limit("message size".into()));
            }
            let request = read(memory, store, ptr, len, "host.call")?;
            ctx.deadline = deadline.at();
            let reply = match serde_json::from_slice::<Value>(&request) {
                Ok(req) => match req.get("method").and_then(Value::as_str) {
                    Some(method) => match ctx.dispatch(method, req.get("params").unwrap_or(&Value::Null)) {
                        Ok(v) => json!({"ok": v}),
                        // (paths in it as the plug-in was lent them: plain, never verbatim ones)
                        Err(e) => json!({"error": crate::paths::plain_in_text(&e)}),
                    },
                    None => json!({"error": "request needs a `method`"}),
                },
                Err(e) => json!({"error": format!("request is not JSON: {e}")}),
            };
            deadline.extend(std::mem::take(&mut ctx.paused));
            let mut bytes = serde_json::to_vec(&reply).map_err(|e| Error::Failed(e.to_string()))?;
            if bytes.len() > self.limits.max_message_bytes {
                bytes = serde_json::to_vec(&json!({"error": "reply too large"})).map_err(|e| Error::Failed(e.to_string()))?;
            }
            deadline.check()?;
            let n = i32::try_from(bytes.len()).map_err(|_| Error::Limit("message size".into()))?;
            store.data_mut().pending = bytes;
            inv.resume(store, &[Val::I32(n)]).map_err(wasm_err)
        };
        match call_sliced(&mut live.store, f, params, fuel, FUEL_SLICE, || deadline.check(), host) {
            Ok((r, unused)) => {
                // the rest of the budget serves the invocation's next call
                live.store.set_fuel(unused).map_err(wasm_err)?;
                Ok(r)
            }
            Err(Stop::Fuel) => Err(Error::Limit("instruction budget".into())),
            Err(Stop::Wasm(e)) => Err(wasm_err(e)),
            Err(Stop::Host(e)) => Err(e),
        }
    }

    /// Sends `request` to `lcc_handle` in a fresh instance; returns the reply and the log.
    /// A reply `{"error": "…"}` is an [`Error::Failed`].
    pub(crate) fn invoke(&self, request: &Value, ctx: &mut CallContext<'_>) -> Outcome {
        let mut logs = Vec::new();
        let value = self.invoke_inner(request, ctx, &mut logs);
        Outcome { value, logs: logs.iter().map(LogLine::plugin).collect() }
    }

    fn invoke_inner(&self, request: &Value, ctx: &mut CallContext<'_>, logs: &mut Vec<String>) -> Result<Value> {
        let deadline = Deadline::new(&self.limits);
        let mut live = self.instantiate()?;
        let bytes = serde_json::to_vec(request).map_err(|e| Error::Params(e.to_string()))?;
        if bytes.len() > self.limits.max_message_bytes {
            return Err(Error::Limit("message size".into()));
        }
        let n = i32::try_from(bytes.len()).map_err(|_| Error::Limit("message size".into()))?;
        let alloc: TypedFunc<i32, i32> = live.func("lcc_alloc")?;
        let handle: TypedFunc<(i32, i32), i64> = live.func("lcc_handle")?;
        let ptr = self.call(&mut live, &alloc, n.max(1), &deadline, None)?;
        if ptr == 0 {
            return Err(Error::Failed("lcc_alloc returned 0 (out of memory)".into()));
        }
        let start = ptr as u32 as usize;
        live.memory
            .data_mut(&mut live.store)
            .get_mut(start..start.saturating_add(bytes.len()))
            .ok_or_else(|| Error::Abi("lcc_alloc returned a block outside memory".into()))?
            .copy_from_slice(&bytes);
        let result = self.call(&mut live, &handle, (ptr, n), &deadline, Some(ctx));
        *logs = std::mem::take(&mut live.store.data_mut().logs);
        let (rptr, rlen) = unpack(result?);
        if rlen > self.limits.max_message_bytes {
            return Err(Error::Limit("message size".into()));
        }
        let reply = live.read(rptr, rlen, "lcc_handle")?;
        let value: Value = serde_json::from_slice(&reply).map_err(|e| Error::Abi(format!("lcc_handle reply is not JSON: {e}")))?;
        if let Some(e) = value.get("error") {
            let msg = e.as_str().map_or_else(|| e.to_string(), str::to_string);
            return Err(Error::Failed(msg));
        }
        Ok(value.get("ok").cloned().unwrap_or(value))
    }
}

/// Validates `bytes` as a plug-in module (size, header, wasmi's validation, imports) without
/// instantiating it.
fn compile(bytes: &[u8], limits: &Limits) -> Result<(Engine, Module)> {
    if bytes.len() > limits.max_module_bytes {
        return Err(Error::Module(format!("module is {} bytes (limit {})", bytes.len(), limits.max_module_bytes)));
    }
    if !bytes.starts_with(b"\0asm") {
        return Err(Error::Module("not a WebAssembly binary (missing \\0asm header)".into()));
    }
    let engine = sandbox::engine(limits.max_recursion_depth);
    let module = Module::new(&engine, bytes).map_err(|e| Error::Module(e.to_string()))?;
    if let Some(imp) = module.imports().find(|i| i.module() != "host" || !IMPORTS.contains(&i.name())) {
        return Err(Error::Abi(format!(
            "the module imports `{}.{}`; plug-ins may import only host.call, host.response and host.log (no WASI)",
            imp.module(),
            imp.name()
        )));
    }
    Ok((engine, module))
}

/// The module's [`MANIFEST_SECTION`], `None` when it wasn't stamped. More than one, or one over
/// [`MAX_MANIFEST_BYTES`], is an error.
fn stamped_section(module: &Module) -> Result<Option<&[u8]>> {
    let mut found = module.custom_sections().filter(|s| s.name() == MANIFEST_SECTION).map(|s| s.data());
    let Some(section) = found.next() else { return Ok(None) };
    let more = found.count();
    if more > 0 {
        return Err(Error::Manifest(format!(
            "the module has {} {MANIFEST_SECTION} sections; a stamped plug-in has exactly one (stamp it again)",
            more.saturating_add(1)
        )));
    }
    if section.len() > MAX_MANIFEST_BYTES {
        return Err(Error::Manifest(format!("the {MANIFEST_SECTION} section is {} bytes (limit {MAX_MANIFEST_BYTES})", section.len())));
    }
    Ok(Some(section))
}

/// The ABI's exports, by type, read from the module without running it: what [`Plugin::load`]
/// would look up after instantiating.
fn check_exports(module: &Module) -> Result<()> {
    use wasmi::ValType::{I32, I64};
    let wanted: [(&str, &[wasmi::ValType], &[wasmi::ValType]); 4] =
        [("lcc_abi_version", &[], &[I32]), ("lcc_manifest", &[], &[I64]), ("lcc_alloc", &[I32], &[I32]), ("lcc_handle", &[I32, I32], &[I64])];
    for (name, params, results) in wanted {
        let ok = module.get_export(name).and_then(|t| t.func().cloned()).is_some_and(|f| f.params() == params && f.results() == results);
        if !ok {
            return Err(Error::Abi(format!("export `{name}`: missing, or not the ABI's function type")));
        }
    }
    if module.get_export("memory").and_then(|t| t.memory().cloned()).is_none() {
        return Err(Error::Abi("the module must export its linear memory as `memory`".into()));
    }
    Ok(())
}

/// Why a stamped section isn't `lcc_manifest`'s answer, naming the top-level fields that differ.
fn stale_section(section: &[u8], answer: &[u8]) -> String {
    let object = |b: &[u8]| match serde_json::from_slice::<Value>(b) {
        Ok(Value::Object(m)) => Some(m),
        _ => None,
    };
    let head = format!("the {MANIFEST_SECTION} section differs from what lcc_manifest returns");
    let (Some(a), Some(b)) = (object(section), object(answer)) else {
        return format!("{head} (it isn't the same JSON object); the plug-in must be stamped again");
    };
    let keys: std::collections::BTreeSet<&String> = a.keys().chain(b.keys()).collect();
    let fields: Vec<String> = keys.into_iter().filter(|k| a.get(*k) != b.get(*k)).map(|k| format!("`{k}`")).collect();
    if fields.is_empty() {
        return format!("{head} byte for byte (the same fields, written differently); the plug-in must be stamped again");
    }
    format!("{head} in {}; the plug-in must be stamped again", fields.join(", "))
}

fn placeholder_manifest() -> Manifest {
    Manifest {
        id: String::new(),
        name: String::new(),
        version: String::new(),
        requires: Vec::new(),
        description: String::new(),
        author: String::new(),
        permissions: Default::default(),
        commands: Vec::new(),
        hooks: Default::default(),
        publish: None,
        export_destinations: Vec::new(),
        metadata_fields: Vec::new(),
        settings: Vec::new(),
        unknown_fields: Vec::new(),
        icon: None,
        header: None,
        about: Default::default(),
        update_url: None,
        dropped: Vec::new(),
        advice: Vec::new(),
    }
}

/// A stand-in for a bug in the runtime while a module loads.
#[cfg(test)]
mod tests_load_panic {
    use super::*;

    thread_local!(static PANIC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });

    pub(super) fn maybe_panic() {
        if PANIC.get() {
            std::panic::panic_any("runtime bug");
        }
    }

    #[test]
    fn a_panic_of_the_runtime_while_loading_is_an_error() {
        let manifest = r#"{"id":"a.b","name":"A"}"#;
        let module = wat::parse_str(format!(
            r#"(module (memory (export "memory") 1) (data (i32.const 16) "{}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 1024))
  (func (export "lcc_handle") (param i32 i32) (result i64) (i64.const 0)))"#,
            manifest.replace('"', "\\\""),
            manifest.len()
        ))
        .unwrap();
        Plugin::load(&module, Limits::default()).expect("loads");
        PANIC.set(true);
        let loaded = Plugin::load(&module, Limits::default()).map(|_| ());
        let inspected = Plugin::inspect(&module, Limits::default(), true).map(|_| ());
        PANIC.set(false);
        for out in [loaded, inspected] {
            assert!(matches!(&out, Err(Error::Trap(m)) if m.contains("panicked")), "{out:?}");
        }
    }
}
