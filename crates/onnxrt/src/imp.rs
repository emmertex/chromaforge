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

struct Loaded {
    runtime: Runtime,
    env: ort::environment::Environment,
}

/// The runtime, once it has loaded: a shared library cannot be swapped, so this is kept for the whole process.
///
/// A **failed** load is not kept: the user may pick another library, and the next use tries again with it (#2330).
static LOADED: OnceLock<Loaded> = OnceLock::new();

/// The last failure, and the library path it was about: the same path gives the same answer, another one tries again.
static FAILED: Mutex<Option<(Option<PathBuf>, Error)>> = Mutex::new(None);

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

/// The path the library would be loaded from: the one the user chose, else the one the environment names.
fn wanted_path() -> Option<PathBuf> {
    crate::library_override().or_else(|| lcc_brand::env_os("ONNXRUNTIME").filter(|v| !v.is_empty()).map(PathBuf::from))
}

pub(crate) fn runtime() -> Result<&'static Runtime, Error> {
    if let Some(loaded) = LOADED.get() {
        return Ok(&loaded.runtime);
    }
    let wanted = wanted_path();
    // a failure is remembered for the path it was about: the same path gives the same answer, another one tries again
    {
        let failed = FAILED.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((path, error)) = failed.as_ref()
            && *path == wanted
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
        *FAILED.lock().unwrap_or_else(PoisonError::into_inner) = Some((wanted, error.clone()));
        return Err(error);
    }
    match load_runtime() {
        Ok(loaded) => {
            // remember where it came from: clearing the choice later means the next start looks elsewhere
            FROM_OVERRIDE.store(crate::library_override().is_some(), Ordering::Relaxed);
            Ok(&LOADED.get_or_init(|| loaded).runtime)
        }
        Err(error) => {
            *FAILED.lock().unwrap_or_else(PoisonError::into_inner) = Some((wanted, error.clone()));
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

fn load_runtime() -> Result<Loaded, Error> {
    if crate::switched_off() {
        return Err(Error::Unavailable(format!("switched off with {}", lcc_brand::env_var("ONNXRUNTIME"))));
    }
    let candidates = crate::library_candidates();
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
    let has = |r: ort::Result<bool>| matches!(r, Ok(true));
    let mut out = Vec::new();
    if webgpu_devices(env).next().is_some() {
        out.push(Provider::WebGpu);
    }
    if has(ep::DirectML::is_available()) {
        out.push(Provider::DirectMl);
    }
    if has(ep::CoreML::is_available()) {
        out.push(Provider::CoreMl);
    }
    if has(ep::TensorRT::is_available()) {
        out.push(Provider::TensorRt);
    }
    if has(ep::CUDA::is_available()) {
        out.push(Provider::Cuda);
    }
    out.push(Provider::Cpu);
    out
}

pub(crate) struct Session(Mutex<OrtSession>);

/// The session, its provider, input and output names, and each input's element type and declared dimensions (-1:
/// free).
type LoadedSession = (Session, Provider, Vec<String>, Vec<String>, Vec<(Elem, Vec<i64>)>, bool);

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
    let session = |p, threads, fp16| session(rt, env, src, p, threads, &fixed, shape, fp16);
    // TensorRT builds FP16 engines first. When ONNX Runtime cannot build one (a fused subgraph the FP16 builder
    // rejects), the same model is retried with FP32 engines, which are cached under their own key.
    let load_provider = |p: Provider| -> Result<LoadedSession, Error> {
        if p != Provider::TensorRt {
            return guarded("loading the model", || session(p, 0, true));
        }
        match guarded("loading the model", || session(p, 0, true)) {
            Ok(s) => Ok(s),
            Err(fp16_error) => {
                log::warn!("TensorRT could not build an FP16 engine for this model ({fp16_error}); retrying with FP32");
                guarded("loading the model", || session(p, 0, false))
                    .map_err(|fp32_error| Error::Load(format!("{fp16_error}; the FP32 retry failed too: {fp32_error}")))
            }
        }
    };
    match want {
        Want::Gpu => {
            let mut candidates = Vec::with_capacity(4);
            if crate::tensorrt_preferred() {
                candidates.push(Provider::TensorRt);
            }
            candidates.extend_from_slice(Provider::gpu_candidates());
            let mut why = Vec::new();
            for p in candidates {
                if !rt.providers.contains(&p) {
                    let reason = format!("{} is not in this ONNX Runtime", p.label());
                    if p == Provider::TensorRt {
                        log::warn!("{reason}; continuing with the configured GPU fallback");
                    }
                    why.push(reason);
                    continue;
                }
                match load_provider(p) {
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
        Want::TensorRt if rt.providers.contains(&Provider::TensorRt) => load_provider(Provider::TensorRt),
        Want::TensorRt => Err(Error::Load("TensorRT is not available in this ONNX Runtime".into())),
        Want::Cpu { threads } => guarded("loading the model", || session(Provider::Cpu, threads, true)),
    }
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
    if dims.len() != shape.len() {
        return Err(Error::Load(format!("`{}` has {} dimensions, the caller gives {}", first.name(), dims.len(), shape.len())));
    }
    let mut fixed: Vec<(String, i64)> = Vec::new();
    let mut clash: Vec<&str> = Vec::new();
    for ((&d, name), &want) in dims.iter().zip(dimension_symbols.iter()).zip(shape) {
        let want = i64::try_from(want).map_err(|_| Error::Load(format!("an input dimension of {want}")))?;
        if d >= 0 {
            if d != want {
                return Err(Error::Load(format!("`{}` is {:?}, the caller gives {shape:?}", first.name(), &dims[..])));
            }
            continue;
        }
        if name.is_empty() || clash.contains(&name.as_str()) {
            continue;
        }
        match fixed.iter().position(|(n, _)| n == name) {
            Some(i) if fixed.get(i).is_some_and(|(_, v)| *v != want) => {
                fixed.remove(i);
                clash.push(name);
            }
            Some(_) => {}
            None => fixed.push((name.clone(), want)),
        }
    }
    Ok(fixed)
}

/// Configure TensorRT engine caching. The cache prefix is content-addressed by the model, concrete input shape,
/// ONNX Runtime version, CUDA-visible device selection and precision. TensorRT also checks whether serialized engines
/// are compatible with the installed TensorRT/CUDA stack and hardware before reuse.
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
    key.update(b"tensorrt-engine-cache-v1\0");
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

fn tensorrt_provider(rt: &Runtime, bytes: &[u8], fixed: &[(String, i64)], shape: &[usize], fp16: bool) -> (ep::TensorRT, String) {
    const DEVICE_ID: u32 = 0;
    let visible_devices = format!(
        "cuda={};nvidia={}",
        std::env::var_os("CUDA_VISIBLE_DEVICES").unwrap_or_default().to_string_lossy(),
        std::env::var_os("NVIDIA_VISIBLE_DEVICES").unwrap_or_default().to_string_lossy()
    );
    let prefix =
        tensorrt_cache_prefix(bytes, rt.version.as_deref().unwrap_or("unknown-ort-version"), fixed, shape, &visible_devices, DEVICE_ID, fp16);
    let base = ep::TensorRT::default().with_device_id(DEVICE_ID as i32).with_fp16(fp16);
    let Some(dir) = tensorrt_cache_dir() else {
        return (base, "TensorRT engine caching is disabled; building engines for this session".into());
    };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        log::warn!("Cannot create TensorRT engine cache {}: {e}; caching disabled", dir.display());
        return (base, "TensorRT engine caching is unavailable; building engines for this session".into());
    }
    let cached =
        std::fs::read_dir(&dir).ok().is_some_and(|entries| entries.flatten().any(|entry| entry.file_name().to_string_lossy().starts_with(&prefix)));
    let message = if cached {
        format!("Loading cached TensorRT engine ({prefix})")
    } else {
        format!("Building TensorRT engine ({prefix}); later runs reuse the disk cache")
    };
    (base.with_engine_cache(true).with_engine_cache_path(dir.display().to_string()).with_engine_cache_prefix(prefix), message)
}

/// User override first; otherwise follow the platform's per-user cache convention. An explicit `off` opts out.
fn tensorrt_cache_dir() -> Option<PathBuf> {
    if let Some(value) = lcc_brand::env_os("ONNXRUNTIME_TENSORRT_CACHE") {
        let value = value.to_string_lossy();
        if value.eq_ignore_ascii_case("off") || value.eq_ignore_ascii_case("disabled") {
            return None;
        }
        if !value.trim().is_empty() {
            return Some(PathBuf::from(value.as_ref()));
        }
    }
    let root = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from).map(|p| p.join(lcc_brand::SETTINGS_DIR))
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(PathBuf::from).map(|p| p.join("Library/Caches").join(lcc_brand::SETTINGS_DIR))
    } else {
        std::env::var_os("XDG_CACHE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from).map(|p| p.join(".cache")))
            .map(|p| p.join(lcc_brand::SETTINGS_DIR))
    };
    root.map(|p| p.join("tensorrt-engines"))
}

#[allow(clippy::too_many_arguments)]
fn session(
    rt: &Runtime,
    env: &ort::environment::Environment,
    src: Source<'_>,
    provider: Provider,
    threads: usize,
    fixed: &[(String, i64)],
    shape: &[usize],
    fp16: bool,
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
            let (provider, cache_state) = tensorrt_provider(rt, bytes, fixed, shape, fp16);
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
                Ok((o.name().to_string(), elem, shape.iter().copied().take(MAX_RANK).collect()))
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
    Ok((Session(Mutex::new(s)), provider, inputs, outputs, types, fp16))
}

pub(crate) fn run(s: &Session, names: &[String], types: &[Elem], inputs: &[Input]) -> Result<Vec<Tensor>, Error> {
    guarded("running the model", || {
        let mut values: Vec<(&str, ort::value::DynValue)> = Vec::with_capacity(inputs.len());
        let input = |e: ort::Error| Error::Input(e.to_string());
        for ((name, t), ty) in names.iter().zip(inputs).zip(types) {
            let v = match (t, ty) {
                (Input::F32(t), Elem::F16) => {
                    let h: Vec<half::f16> = t.data.iter().map(|&v| half::f16::from_f32(v)).collect();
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
                Err(_) => {
                    let (shape, h) = value.try_extract_tensor::<half::f16>().map_err(|e| Error::Run(e.to_string()))?;
                    if h.len() > MAX_ELEMENTS {
                        return Err(Error::Run(format!("an output of {} values is larger than the runtime takes", h.len())));
                    }
                    halves = h.iter().map(|v| v.to_f32()).collect::<Vec<f32>>();
                    (shape, halves.as_slice())
                }
            };
            if shape.len() > MAX_RANK {
                return Err(Error::Run(format!("an output with {} dimensions", shape.len())));
            }
            let dims = shape
                .iter()
                .map(|&d| usize::try_from(d).map_err(|_| Error::Run(format!("an output dimension of {d}"))))
                .collect::<Result<Vec<_>, _>>()?;
            if data.len() > MAX_ELEMENTS {
                return Err(Error::Run(format!("an output of {} values is larger than the runtime takes", data.len())));
            }
            let mut copy = Vec::new();
            copy.try_reserve_exact(data.len()).map_err(|_| Error::Run("not enough memory for the model's answer".into()))?;
            copy.extend_from_slice(data);
            out.push(Tensor { shape: dims, data: copy });
        }
        Ok(out)
    })
}
