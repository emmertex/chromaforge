//! The `ort`-backed implementation (feature `ort`, desktop targets).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, PoisonError};

use sha2::{Digest, Sha256};

use ort::ep::{self, ExecutionProvider};
use ort::session::Session as OrtSession;
use ort::value::{Tensor as OrtTensor, TensorElementType, ValueType};

use crate::{Elem, Error, Input, MAX_ELEMENTS, MAX_RANK, Provider, Runtime, Tensor, Want};

pub(super) mod trt_options;

use trt_options::TensorRtOptions;

struct Loaded {
    runtime: Runtime,
    env: ort::environment::Environment,
}

/// The runtime, once it has loaded: a shared library cannot be swapped, so this is kept for the whole process.
///
/// A **failed** load is not kept: the user may pick another library, and the next use tries again with it (#2330).
static LOADED: OnceLock<Loaded> = OnceLock::new();

/// The last failure, and the library files it was about: the same files give the same answer, others (a path the user
/// chose, a library that appeared beside the app since) try again.
static FAILED: Mutex<Option<(Vec<PathBuf>, Error)>> = Mutex::new(None);

/// One thread loads the library at a time: the shared library must not be loaded twice.
static LOADING: Mutex<()> = Mutex::new(());

/// Whether a library is already mapped in this process (it loaded, but starting it failed): a second one must not
/// be loaded beside it, so the choice waits for the next start of the app.
static MAPPED: AtomicBool = AtomicBool::new(false);

/// Whether the library in this process was loaded from the path the user chose: clearing the choice then means the
/// next start looks for the library beside the app instead, so the app has to be started again.
static FROM_OVERRIDE: AtomicBool = AtomicBool::new(false);

/// Run `f`, turning a panic inside `ort` into an error.
fn guarded<T>(what: &str, f: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| Err(Error::Run(format!("ONNX Runtime gave up while {what}"))))
}

pub(crate) fn runtime() -> Result<&'static Runtime, Error> {
    if let Some(loaded) = LOADED.get() {
        return Ok(&loaded.runtime);
    }
    // what would be tried, as `load_runtime` will try it: the files that exist beside the app, or the path the
    // environment or the user named
    // (and whether they are the saved path's: decided together, by the one rule that decides the candidates)
    let (tried, from_override) = crate::library_plan();
    // a failure is remembered for the files it was about: the same files give the same answer, others try again
    {
        let failed = FAILED.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((files, error)) = failed.as_ref()
            && *files == tried
        {
            return Err(error.clone());
        }
    }
    let _loading = LOADING.lock().unwrap_or_else(PoisonError::into_inner);
    // another thread may have loaded it while this one waited
    if let Some(loaded) = LOADED.get() {
        return Ok(&loaded.runtime);
    }
    // a library that is mapped but did not start must not be joined by a second one
    if MAPPED.load(Ordering::Relaxed) {
        let error = Error::Unavailable("ONNX Runtime is loaded but did not start; restart the app to use another library".into());
        *FAILED.lock().unwrap_or_else(PoisonError::into_inner) = Some((tried, error.clone()));
        return Err(error);
    }
    match load_runtime(tried.clone()) {
        Ok(loaded) => {
            // remember where it came from: clearing the choice later means the next start looks elsewhere
            FROM_OVERRIDE.store(from_override, Ordering::Relaxed);
            Ok(&LOADED.get_or_init(|| loaded).runtime)
        }
        Err(error) => {
            *FAILED.lock().unwrap_or_else(PoisonError::into_inner) = Some((tried, error.clone()));
            Err(error)
        }
    }
}

pub(crate) fn peek() -> Option<Result<&'static Runtime, Error>> {
    if let Some(loaded) = LOADED.get() {
        return Some(Ok(&loaded.runtime));
    }
    let failed = FAILED.lock().unwrap_or_else(PoisonError::into_inner);
    failed.as_ref().map(|(_, error)| Err(error.clone()))
}

/// Whether a library is in this process for good: it loaded, or it is mapped and could not start. Another one
/// cannot be loaded beside it, so a choice waits for the next start of the app.
pub(crate) fn library_in_use() -> bool {
    LOADED.get().is_some() || MAPPED.load(Ordering::Relaxed)
}

/// Whether the library in this process was loaded from the path the user chose: clearing the choice then means the
/// next start looks for the library beside the app instead, so the app has to be started again.
pub(crate) fn loaded_from_override() -> bool {
    FROM_OVERRIDE.load(Ordering::Relaxed)
}

fn env() -> Result<&'static ort::environment::Environment, Error> {
    if let Some(loaded) = LOADED.get() {
        return Ok(&loaded.env);
    }
    // `runtime` loads it (and keeps it); the environment is then there
    runtime()?;
    LOADED.get().map(|loaded| &loaded.env).ok_or_else(|| Error::Unavailable("ONNX Runtime is not loaded".into()))
}

fn load_runtime(candidates: Vec<PathBuf>) -> Result<Loaded, Error> {
    if crate::switched_off() {
        return Err(Error::Unavailable(format!("switched off with {}", lcc_brand::env_var("ONNXRUNTIME"))));
    }
    if candidates.is_empty() {
        return Err(Error::Unavailable("no ONNX Runtime library was found".into()));
    }
    let mut why = Vec::new();
    for path in candidates {
        // `init_from` loads the library and checks its version; a failure leaves nothing loaded, so the next
        // candidate may be tried
        let builder = match catch_unwind(AssertUnwindSafe(|| ort::init_from(&path))) {
            Ok(Ok(b)) => b,
            Ok(Err(e)) => {
                why.push(format!("{}: {e}", path.display()));
                continue;
            }
            Err(_) => {
                why.push(format!("{}: loading it failed", path.display()));
                continue;
            }
        };
        // the library is loaded now (for the whole process): build the environment or give up
        return guarded("starting", || {
            let env = builder.with_name(lcc_brand::BINARY).with_telemetry(false).build().map_err(|e| Error::Unavailable(e.to_string()))?;
            let library = absolute(&path);
            let (webgpu, webgpu_missing) = match register_webgpu(&env, &library) {
                Ok(p) => (Some(p), None),
                Err(why) => (None, Some(why)),
            };
            let runtime = Runtime { version: version(), library, providers: providers(&env), webgpu, webgpu_missing };
            log::info!(
                "ONNX Runtime {} from {} ({})",
                runtime.version.as_deref().unwrap_or("(version not stated)"),
                runtime.library.display(),
                provider_list(&runtime.providers)
            );
            Ok(Loaded { runtime, env })
        })
        .inspect_err(|_| {
            // the library is mapped in this process even though it did not start: no second one beside it
            MAPPED.store(true, Ordering::Relaxed);
        });
    }
    let why = why.join("; ");
    log::info!("ONNX Runtime not used: {why}");
    Err(Error::Unavailable(why))
}

fn provider_list(p: &[Provider]) -> String {
    p.iter().map(|p| p.label()).collect::<Vec<_>>().join(", ")
}

fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() { path.to_path_buf() } else { std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()) }
}

/// "1.32.0" from the build-info string when it has one ("ORT Build Info: git-branch=rel-1.32.0, …"; Microsoft's PyPI
/// builds say `git-branch=HEAD`).
fn version() -> Option<String> {
    let info = catch_unwind(ort::info).unwrap_or("");
    parse_version(info)
}

pub(crate) fn parse_version(info: &str) -> Option<String> {
    let at = info.find("rel-")?;
    let rest = info.get(at + 4..)?;
    let v: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    (!v.is_empty()).then_some(v)
}

/// ONNX Runtime's name for the WebGPU plug-in's provider.
const WEBGPU_EP: &str = "WebGpuExecutionProvider";

/// Register the WebGPU plug-in found for `library`: its file, or why there is none.
fn register_webgpu(env: &ort::environment::Environment, library: &Path) -> Result<PathBuf, String> {
    let candidates = crate::webgpu_candidates(library);
    if candidates.is_empty() {
        return Err("the WebGPU plug-in was not found".into());
    }
    let mut why = Vec::new();
    for p in candidates {
        // a plug-in known to end the process is never handed to ONNX Runtime
        if let Some(refused) = crate::webgpu_refusal(&p, cfg!(windows), crate::webgpu_untested_allowed()) {
            why.push(refused);
            continue;
        }
        match catch_unwind(AssertUnwindSafe(|| env.register_ep_library("webgpu", &p))) {
            Ok(Ok(())) => {
                if webgpu_devices(env).next().is_none() {
                    return Err("the WebGPU plug-in found no graphics card (on Linux it needs the Vulkan loader)".into());
                }
                return Ok(p);
            }
            Ok(Err(e)) => why.push(format!("{}: {e}", p.display())),
            Err(_) => why.push(format!("{}: registering it failed", p.display())),
        }
    }
    Err(why.join("; "))
}

fn webgpu_devices(env: &ort::environment::Environment) -> impl Iterator<Item = ort::device::Device<'_>> {
    env.devices().filter(|d| matches!(d.ep(), Ok(WEBGPU_EP)))
}

fn providers(env: &ort::environment::Environment) -> Vec<Provider> {
    // a probe that fails is "not available" here, but the log says it failed rather than that it is missing
    let has = |name: &str, r: ort::Result<bool>| match r {
        Ok(available) => available,
        Err(e) => {
            log::debug!("ONNX Runtime: could not tell whether {name} is available: {e}");
            false
        }
    };
    let mut out = Vec::new();
    if webgpu_devices(env).next().is_some() {
        out.push(Provider::WebGpu);
    }
    if has("DirectML", ep::DirectML::is_available()) {
        out.push(Provider::DirectMl);
    }
    if has("CoreML", ep::CoreML::is_available()) {
        out.push(Provider::CoreMl);
    }
    if has("TensorRT", ep::TensorRT::is_available()) {
        out.push(Provider::TensorRt);
    }
    if has("CUDA", ep::CUDA::is_available()) {
        out.push(Provider::Cuda);
    }
    out.push(Provider::Cpu);
    out
}

pub(crate) struct Session(Mutex<OrtSession>);

/// The session, its provider, input and output names, and each input's element type and declared dimensions (-1:
/// free).
type LoadedSession = (Session, Provider, Vec<String>, Vec<String>, Vec<(Elem, Vec<i64>)>);

/// Where a model comes from: bytes read by the caller, or a file ONNX Runtime opens itself (so it finds the weight
/// files kept beside it).
#[derive(Clone, Copy)]
pub(crate) enum Source<'a> {
    Bytes(&'a [u8]),
    File(&'a Path),
}

pub(crate) fn load(rt: &Runtime, src: Source<'_>, want: Want, shape: &[usize]) -> Result<LoadedSession, Error> {
    let env = env()?;
    let fixed = match src {
        _ if shape.is_empty() => Vec::new(),
        Source::Bytes(bytes) => guarded("reading the model", || fixed_dimensions(env, bytes, shape))?,
        Source::File(_) => return Err(Error::Load("fixed input sizes are only taken with a model read into memory".into())),
    };
    let session = |p, threads| session(rt, env, src, p, threads, &fixed, shape);
    match want {
        Want::Gpu => {
            let (candidates, mut why) = gpu_plan(crate::tensorrt_preferred(), &rt.providers);
            for p in candidates {
                match guarded("loading the model", || session(p, 0)) {
                    Ok(s) => return Ok(s),
                    Err(e) => {
                        log::warn!("ONNX Runtime {} provider did not load this model: {e}", p.label());
                        why.push(format!("{}: {e}", p.label()));
                    }
                }
            }
            if why.is_empty() {
                why.push("no graphics-card provider on this system".into());
            }
            Err(Error::Load(why.join("; ")))
        }
        Want::TensorRt if rt.providers.contains(&Provider::TensorRt) => guarded("loading the model", || session(Provider::TensorRt, 0)),
        Want::TensorRt => Err(Error::Load("TensorRT is not available in this ONNX Runtime".into())),
        Want::Cpu { threads } => guarded("loading the model", || session(Provider::Cpu, threads)),
    }
}

/// The graphics-card providers to try, in order, and why each of the others is not: TensorRT first when it is
/// preferred, then this operating system's candidates; only those `available` in the loaded runtime are tried.
pub(super) fn gpu_plan(tensorrt_preferred: bool, available: &[Provider]) -> (Vec<Provider>, Vec<String>) {
    let mut wanted = Vec::with_capacity(4);
    if tensorrt_preferred {
        wanted.push(Provider::TensorRt);
    }
    wanted.extend_from_slice(Provider::gpu_candidates());
    let (mut tried, mut why) = (Vec::new(), Vec::new());
    for p in wanted {
        if available.contains(&p) {
            tried.push(p);
            continue;
        }
        let reason = format!("{} is not in this ONNX Runtime", p.label());
        if p == Provider::TensorRt {
            log::warn!("{reason}; continuing with the configured GPU fallback");
        }
        why.push(reason);
    }
    (tried, why)
}

/// The first input's named free dimensions and the sizes `shape` gives them. A name two different sizes would claim is
/// left free; a size the model fixes itself must match.
fn fixed_dimensions(env: &ort::environment::Environment, bytes: &[u8], shape: &[usize]) -> Result<Vec<(String, i64)>, Error> {
    let load = |e: ort::Error<_>| Error::Load(e.to_string());
    let probe = OrtSession::builder(env)
        .map_err(|e| Error::Load(e.to_string()))?
        .with_optimization_level(ort::session::builder::GraphOptimizationLevel::Disable)
        .map_err(load)?
        .commit_from_memory(bytes)
        .map_err(|e| Error::Load(e.to_string()))?;
    let Some(first) = probe.inputs().first() else { return Err(Error::Load("the model has no inputs".into())) };
    let ValueType::Tensor { shape: dims, dimension_symbols, .. } = first.dtype() else {
        return Err(Error::Load(format!("`{}` is not a tensor", first.name())));
    };
    let symbols: Vec<&str> = dimension_symbols.iter().map(|s| s.as_str()).collect();
    resolve_fixed(first.name(), &dims[..], &symbols, shape)
}

/// The decision of [`fixed_dimensions`], apart from the model: an input called `input` declares `dims` (-1: free)
/// with the dimension names `symbols` (empty: unnamed), and the caller gives `shape`.
pub(super) fn resolve_fixed(input: &str, dims: &[i64], symbols: &[&str], shape: &[usize]) -> Result<Vec<(String, i64)>, Error> {
    if dims.len() != shape.len() {
        return Err(Error::Load(format!("`{input}` has {} dimensions, the caller gives {}", dims.len(), shape.len())));
    }
    let mut fixed: Vec<(String, i64)> = Vec::new();
    let mut clash: Vec<&str> = Vec::new();
    for (i, (&d, &want)) in dims.iter().zip(shape).enumerate() {
        let name = symbols.get(i).copied().unwrap_or("");
        let want = i64::try_from(want).map_err(|_| Error::Load(format!("an input dimension of {want}")))?;
        if d >= 0 {
            if d != want {
                return Err(Error::Load(format!("`{input}` is {dims:?}, the caller gives {shape:?}")));
            }
            continue;
        }
        if name.is_empty() || clash.contains(&name) {
            continue;
        }
        match fixed.iter().position(|(n, _)| n == name) {
            Some(at) if fixed.get(at).is_some_and(|(_, v)| *v != want) => {
                fixed.remove(at);
                clash.push(name);
            }
            Some(_) => {}
            None => fixed.push((name.to_string(), want)),
        }
    }
    Ok(fixed)
}

/// Configure TensorRT engine caching. The cache prefix is content-addressed by the model, concrete input shape,
/// ONNX Runtime version, CUDA-visible device selection and precision. TensorRT also checks whether serialized engines
/// are compatible with the installed TensorRT/CUDA stack and hardware before reuse. The prefix starts with the
/// provider-options revision, so changing the TensorRT settings does not reuse engines built with the old ones.
pub(super) fn tensorrt_cache_prefix(
    model: &[u8],
    ort_version: &str,
    fixed: &[(String, i64)],
    shape: &[usize],
    visible_devices: &str,
    device_id: u32,
    fp16: bool,
) -> String {
    let mut key = Sha256::new();
    key.update(format!("tensorrt-engine-cache-v{}\0", trt_options::TENSORRT_OPTIONS_REVISION).as_bytes());
    key.update(model);
    key.update(ort_version.as_bytes());
    key.update(visible_devices.as_bytes());
    key.update(device_id.to_le_bytes());
    key.update([u8::from(fp16)]);
    key.update(shape.len().to_le_bytes());
    for dimension in shape {
        key.update(dimension.to_le_bytes());
    }
    key.update(fixed.len().to_le_bytes());
    for (name, size) in fixed {
        key.update(name.len().to_le_bytes());
        key.update(name.as_bytes());
        key.update(size.to_le_bytes());
    }
    let digest = key.finalize();
    digest.iter().take(16).map(|b| format!("{b:02x}")).collect::<Vec<_>>().join("")
}

/// The TensorRT options and the log message for one session.
pub(super) struct TensorRtPlan {
    pub(super) options: TensorRtOptions,
    pub(super) message: String,
}

impl TensorRtPlan {
    /// The TensorRT provider with these options, handed to a session builder.
    pub(super) fn into_provider(options: TensorRtOptions) -> ep::TensorRT {
        let mut provider = ep::TensorRT::default()
            .with_device_id(options.device_id as i32)
            .with_fp16(options.fp16)
            .with_layer_norm_fp32_fallback(options.layer_norm_fp32_fallback);
        if options.engine_cache {
            provider = provider.with_engine_cache(true);
            if let Some(path) = &options.cache_path {
                provider = provider.with_engine_cache_path(path);
            }
            if let Some(prefix) = &options.cache_prefix {
                provider = provider.with_engine_cache_prefix(prefix);
            }
        }
        provider
    }
}

/// The TensorRT provider options for a session, with the engine cache when `dir` is set. `visible_devices` is the
/// CUDA/NVIDIA visibility setting the prefix is keyed by.
pub(super) fn tensorrt_options_for(
    rt: &Runtime,
    bytes: &[u8],
    fixed: &[(String, i64)],
    shape: &[usize],
    dir: Option<&Path>,
    visible_devices: &str,
) -> TensorRtPlan {
    const DEVICE_ID: u32 = 0;
    const FP16: bool = true;
    let prefix = tensorrt_cache_prefix(bytes, rt.version.as_deref().unwrap_or("unknown-ort-version"), fixed, shape, visible_devices, DEVICE_ID, FP16);
    let base = TensorRtOptions::new(DEVICE_ID, FP16);
    let Some(dir) = dir else {
        return TensorRtPlan { options: base, message: "TensorRT engine caching is disabled; building engines for this session".into() };
    };
    // ONNX Runtime takes the folder as text: a name that is not valid UTF-8 cannot be handed over unchanged
    let Some(dir_text) = dir.to_str() else {
        log::warn!("The TensorRT engine cache {} is not valid UTF-8; caching disabled", dir.display());
        return TensorRtPlan { options: base, message: "TensorRT engine caching is unavailable; building engines for this session".into() };
    };
    if let Err(e) = std::fs::create_dir_all(dir) {
        log::warn!("Cannot create TensorRT engine cache {}: {e}; caching disabled", dir.display());
        return TensorRtPlan { options: base, message: "TensorRT engine caching is unavailable; building engines for this session".into() };
    }
    let cached = match std::fs::read_dir(dir) {
        Ok(entries) => entries.flatten().any(|entry| entry.file_name().to_string_lossy().starts_with(&prefix)),
        Err(e) => {
            log::warn!("Cannot read TensorRT engine cache {}: {e}; engines are built as if it were empty", dir.display());
            false
        }
    };
    let message = if cached {
        format!("Loading cached TensorRT engine ({prefix})")
    } else {
        format!("Building TensorRT engine ({prefix}); later runs reuse the disk cache")
    };
    TensorRtPlan { options: base.with_engine_cache(dir_text, &prefix), message }
}

fn tensorrt_provider(rt: &Runtime, bytes: &[u8], fixed: &[(String, i64)], shape: &[usize]) -> (ep::TensorRT, String) {
    let visible_devices = format!(
        "cuda={};nvidia={}",
        std::env::var_os("CUDA_VISIBLE_DEVICES").unwrap_or_default().to_string_lossy(),
        std::env::var_os("NVIDIA_VISIBLE_DEVICES").unwrap_or_default().to_string_lossy()
    );
    let plan = tensorrt_options_for(rt, bytes, fixed, shape, tensorrt_cache_dir().as_deref(), &visible_devices);
    (TensorRtPlan::into_provider(plan.options), plan.message)
}

/// What `<PREFIX>_ONNXRUNTIME_TENSORRT_CACHE` says about the engine cache.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum CacheSetting {
    /// Not set (or blank): the app's own cache folder.
    Default,
    /// `off` / `disabled`: no engine cache.
    Off,
    /// A folder to use, exactly as written (a name that is not valid UTF-8 is kept as it is).
    Dir(PathBuf),
}

pub(super) fn cache_setting(value: Option<&std::ffi::OsStr>) -> CacheSetting {
    let Some(value) = value else { return CacheSetting::Default };
    match value.to_str() {
        Some(text) if text.eq_ignore_ascii_case("off") || text.eq_ignore_ascii_case("disabled") => CacheSetting::Off,
        Some(text) if text.trim().is_empty() => CacheSetting::Default,
        _ => CacheSetting::Dir(PathBuf::from(value)),
    }
}

/// User override first; otherwise the app's per-user cache folder (`lcc_brand::cache_dir`). An explicit `off` opts out.
fn tensorrt_cache_dir() -> Option<PathBuf> {
    match cache_setting(lcc_brand::env_os("ONNXRUNTIME_TENSORRT_CACHE").as_deref()) {
        CacheSetting::Off => None,
        CacheSetting::Dir(dir) => Some(dir),
        CacheSetting::Default => lcc_brand::cache_dir().map(|root| root.join("tensorrt-engines")),
    }
}

fn session(
    rt: &Runtime,
    env: &ort::environment::Environment,
    src: Source<'_>,
    provider: Provider,
    threads: usize,
    fixed: &[(String, i64)],
    shape: &[usize],
) -> Result<LoadedSession, Error> {
    let load = |e: ort::Error<_>| Error::Load(e.to_string());
    let mut b = OrtSession::builder(env).map_err(|e| Error::Load(e.to_string()))?;
    for (name, size) in fixed {
        b = b.with_dimension_override(name, *size).map_err(load)?;
    }
    b = match provider {
        // the plug-in goes through the device API; it takes one device (Dawn picks the adapter: the high-performance one)
        Provider::WebGpu => b.with_devices(webgpu_devices(env).take(1), None).map_err(load)?,
        // DirectML runs one node at a time and can't reuse memory patterns
        Provider::DirectMl => b
            .with_memory_pattern(false)
            .map_err(load)?
            .with_parallel_execution(false)
            .map_err(load)?
            .with_execution_providers([ep::DirectML::default()
                .with_performance_preference(ep::directml::PerformancePreference::HighPerformance)
                .build()
                .error_on_failure()])
            .map_err(load)?,
        Provider::CoreMl => b
            .with_execution_providers([ep::CoreML::default().with_compute_units(ep::coreml::ComputeUnits::All).build().error_on_failure()])
            .map_err(load)?,
        Provider::TensorRt => {
            let Source::Bytes(bytes) = src else { return Err(Error::Load("TensorRT cache requires an in-memory model".into())) };
            let (provider, cache_state) = tensorrt_provider(rt, bytes, fixed, shape);
            log::info!("{cache_state}");
            b.with_execution_providers([provider.build().error_on_failure()]).map_err(load)?
        }
        Provider::Cuda => b.with_execution_providers([ep::CUDA::default().build().error_on_failure()]).map_err(load)?,
        Provider::Cpu if threads > 0 => b.with_intra_threads(threads).map_err(load)?,
        Provider::Cpu => b,
    };
    let s = match src {
        Source::Bytes(bytes) => b.commit_from_memory(bytes),
        Source::File(path) => b.commit_from_file(path),
    }
    .map_err(|e| Error::Load(e.to_string()))?;
    let typed = |outlets: &[ort::value::Outlet], ints: bool| -> Result<Vec<(String, Elem, Vec<i64>)>, Error> {
        outlets
            .iter()
            .map(|o| {
                let ValueType::Tensor { ty, shape, .. } = o.dtype() else {
                    return Err(Error::Load(format!("`{}` is a {}, which this app does not pass", o.name(), o.dtype())));
                };
                let elem = match ty {
                    TensorElementType::Float32 => Elem::F32,
                    TensorElementType::Float16 => Elem::F16,
                    TensorElementType::Int64 if ints => Elem::I64,
                    other => return Err(Error::Load(format!("`{}` holds {other} values, which this app does not pass", o.name()))),
                };
                check_declared_rank(o.name(), shape.len())?;
                Ok((o.name().to_string(), elem, shape.iter().copied().collect()))
            })
            .collect()
    };
    let inputs = typed(s.inputs(), true)?;
    let outputs = typed(s.outputs(), false)?;
    if inputs.is_empty() || outputs.is_empty() {
        return Err(Error::Load("the model has no inputs or no outputs".into()));
    }
    let types = inputs.iter().map(|(_, t, d)| (*t, d.clone())).collect();
    let inputs = inputs.into_iter().map(|(n, ..)| n).collect();
    let outputs = outputs.into_iter().map(|(n, ..)| n).collect();
    Ok((Session(Mutex::new(s)), provider, inputs, outputs, types))
}

pub(crate) fn run(s: &Session, names: &[String], types: &[Elem], inputs: &[Input]) -> Result<Vec<Tensor>, Error> {
    guarded("running the model", || {
        let mut values: Vec<(&str, ort::value::DynValue)> = Vec::with_capacity(inputs.len());
        let input = |e: ort::Error| Error::Input(e.to_string());
        for ((name, t), ty) in names.iter().zip(inputs).zip(types) {
            let v = match (t, ty) {
                (Input::F32(t), Elem::F16) => {
                    let h = to_f16(name, &t.data)?;
                    OrtTensor::from_array((t.shape.clone(), h)).map_err(input)?.into_dyn()
                }
                (Input::F32(t), _) => OrtTensor::from_array((t.shape.clone(), t.data.clone())).map_err(input)?.into_dyn(),
                (Input::I64 { shape, data }, _) => OrtTensor::from_array((shape.clone(), data.clone())).map_err(input)?.into_dyn(),
            };
            values.push((name.as_str(), v));
        }
        let mut session = s.0.lock().unwrap_or_else(PoisonError::into_inner);
        let outputs = session.run(values).map_err(|e| Error::Run(e.to_string()))?;
        let mut out = Vec::with_capacity(outputs.len());
        for (_, value) in &outputs {
            let halves;
            let (shape, data): (&ort::value::Shape, &[f32]) = match value.try_extract_tensor::<f32>() {
                Ok(t) => t,
                Err(not_f32) => {
                    let (shape, h) = value
                        .try_extract_tensor::<half::f16>()
                        .map_err(|not_f16| Error::Run(format!("an output that is neither f32 ({not_f32}) nor f16 ({not_f16})")))?;
                    check_output_len(h.len())?;
                    halves = h.iter().map(|v| v.to_f32()).collect::<Vec<f32>>();
                    (shape, halves.as_slice())
                }
            };
            let dims = output_dims_of(shape.iter().copied(), data.len())?;
            let mut copy = Vec::new();
            copy.try_reserve_exact(data.len()).map_err(|_| Error::Run("not enough memory for the model's answer".into()))?;
            copy.extend_from_slice(data);
            out.push(Tensor { shape: dims, data: copy });
        }
        Ok(out)
    })
}

/// `data` as half-precision values for an input called `name`. A value too large for half precision (beyond 65504)
/// is an error: converting it would hand the model an infinity.
pub(super) fn to_f16(name: &str, data: &[f32]) -> Result<Vec<half::f16>, Error> {
    let mut out = Vec::with_capacity(data.len());
    for &v in data {
        let h = half::f16::from_f32(v);
        if v.is_finite() && !h.is_finite() {
            return Err(Error::Input(format!("`{name}` holds {v}, which half precision cannot hold (at most 65504)")));
        }
        out.push(h);
    }
    Ok(out)
}

pub(super) fn check_output_len(len: usize) -> Result<(), Error> {
    if len > MAX_ELEMENTS {
        return Err(Error::Run(format!("an output of {len} values is larger than the runtime takes")));
    }
    Ok(())
}

/// [`output_dims`] for a shape given as it comes from the runtime. Only [`MAX_RANK`] + 1 dimensions are looked at: one
/// more than are allowed, so that a longer shape is seen as too long (cutting at [`MAX_RANK`] would let a 9-dimensional
/// output pass as an 8-dimensional one), and a hostile shape of any length costs no more than that.
pub(super) fn output_dims_of(shape: impl IntoIterator<Item = i64>, len: usize) -> Result<Vec<usize>, Error> {
    output_dims(&shape.into_iter().take(MAX_RANK + 1).collect::<Vec<i64>>(), len)
}

/// A model input or output called `name` that declares `rank` dimensions: at most [`MAX_RANK`] are taken.
pub(super) fn check_declared_rank(name: &str, rank: usize) -> Result<(), Error> {
    if rank > MAX_RANK {
        return Err(Error::Load(format!("`{name}` has {rank} dimensions, at most {MAX_RANK} are taken")));
    }
    Ok(())
}

/// The dimensions of an output the runtime gave, checked: at most [`MAX_RANK`] of them (see [`output_dims_of`] for
/// how a longer shape arrives), none negative, and `len` values at most [`MAX_ELEMENTS`].
pub(super) fn output_dims(shape: &[i64], len: usize) -> Result<Vec<usize>, Error> {
    if shape.len() > MAX_RANK {
        return Err(Error::Run(format!("an output with more than {MAX_RANK} dimensions")));
    }
    let dims =
        shape.iter().map(|&d| usize::try_from(d).map_err(|_| Error::Run(format!("an output dimension of {d}")))).collect::<Result<Vec<_>, _>>()?;
    check_output_len(len)?;
    Ok(dims)
}
