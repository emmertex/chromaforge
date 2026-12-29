//! ONNX Runtime for the AI features (issue #491): runs an `.onnx` model on the graphics card through one of ONNX
//! Runtime's execution providers, or on its CPU kernels. The graphics card is reached through ONNX Runtime's WebGPU
//! plug-in (Dawn: Direct3D 12 on Windows, Vulkan on Linux, Metal on macOS; MIT/BSD, open source), which works with any
//! card; Core ML (macOS), CUDA (NVIDIA, when installed) and DirectML (only when the loaded library has it built in;
//! the packages don't ship the closed `DirectML.dll`) are used when present.
//!
//! Rust first: every model also has a pure-Rust runner, the reference and fallback and all the web and Android builds
//! have. This crate is the one place ONNX Runtime (C++, MIT) enters the product:
//!
//! - **Feature `ort`** (desktop only) pulls in the [`ort`](https://crates.io/crates/ort) wrapper with `load-dynamic`:
//!   nothing is linked or downloaded at build time. Without the feature every call returns [`Error::Unavailable`].
//! - **The library is found at run time** ([`library_candidates`]): `<PREFIX>_ONNXRUNTIME` (a file, or `off`), next to
//!   the executable, in the package's `lib/` or macOS `Frameworks/`, then (not on Windows) the system's library path.
//!   No library, one older than ONNX Runtime 1.24, or one that fails to start: [`runtime`] says why, once, and callers
//!   keep their pure-Rust runners. The WebGPU plug-in ([`webgpu_names`]) is looked for beside the library, or named by
//!   `<PREFIX>_ONNXRUNTIME_WEBGPU`, and registered when found.
//! - **Never crash:** every call into `ort` runs under `catch_unwind`, tensors are bounded and checked, and the model
//!   file is read with a size cap. A fault inside the C++ library can't be caught, which is why callers check a
//!   session's answer against their own runner before trusting it.
//! - **A library chosen by the user is always saved** ([`set_library_override`]): a shared library cannot be swapped
//!   once it is loaded, so the choice takes effect at the next start ([`LibraryChange::AfterRestart`]) rather than
//!   being refused; [`library_change_pending`] says whether a restart is needed.
//!
//! The `unsafe` lives in `ort` (FFI and `libloading`); this crate is safe code only.

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod graph;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

static PREFER_TENSORRT: AtomicBool = AtomicBool::new(false);
static LIBRARY_OVERRIDE: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Prefer ONNX Runtime's TensorRT execution provider for subsequent GPU sessions. If it is missing,
/// cannot load a model, or fails at run time, the normal provider chain is tried instead.
pub fn set_tensorrt_preferred(preferred: bool) {
    PREFER_TENSORRT.store(preferred, Ordering::Relaxed);
}

/// Whether TensorRT is preferred for new GPU sessions.
pub fn tensorrt_preferred() -> bool {
    PREFER_TENSORRT.load(Ordering::Relaxed)
}

/// What became of a chosen library path: it is in force now, or it waits for the next start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryChange {
    /// Nothing was loaded yet, or the path names the library in use: the path is in force from now on.
    Now,
    /// ONNX Runtime is already loaded in this process (a shared library cannot be swapped): the path is saved and
    /// takes effect at the next start of the app.
    AfterRestart,
}

/// Select a separately installed ONNX Runtime shared library or a folder containing it. The path is not copied into
/// the app; ONNX Runtime and any provider dependencies remain externally installed. `None` restores normal library
/// discovery.
///
/// The path is always saved, even when ONNX Runtime is already loaded in this process: a shared library cannot be
/// swapped once it is loaded, so the answer is then [`LibraryChange::AfterRestart`] and the caller tells the user the
/// app must be started again. Only a path that does not exist is refused.
pub fn set_library_override(path: Option<PathBuf>) -> Result<LibraryChange, Error> {
    if let Some(path) = path.as_ref()
        && !path.is_file()
        && !path.is_dir()
    {
        return Err(Error::Unavailable(format!("ONNX Runtime library or folder does not exist: {}", path.display())));
    }
    *LIBRARY_OVERRIDE.lock().unwrap_or_else(PoisonError::into_inner) = path;
    // the library in this process cannot be swapped: a path that is not the one in use waits for the next start.
    // A load that **failed** does not count: the next use tries again with the path just saved.
    Ok(if library_change_pending() { LibraryChange::AfterRestart } else { LibraryChange::Now })
}

/// The externally selected runtime library, without loading it.
pub fn library_override() -> Option<PathBuf> {
    LIBRARY_OVERRIDE.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// The library file the saved path names: the path itself when it is a file, or the library's name inside it when it
/// is a folder. `None` when the path is a folder that holds no library.
fn override_library_file(path: &Path) -> Option<PathBuf> {
    if path.is_dir() { library_names().iter().map(|name| path.join(name)).find(|p| p.is_file()) } else { Some(path.to_path_buf()) }
}

/// Whether the saved path is not the library this process runs on: the app has to be started again for it to take
/// effect.
///
/// `false` when nothing is loaded yet (the saved path is in force as soon as it is), or when the saved path names
/// the loaded library. `true` when the choice was cleared while the chosen library is still in use: the next start
/// looks for the library beside the app again.
pub fn library_change_pending() -> bool {
    if !compiled_in() {
        return false;
    }
    let Some(loaded) = imp::peek().and_then(|rt| rt.ok()).map(|rt| rt.library.clone()) else {
        // a library is in this process but did not start: another one cannot be loaded beside it
        return imp::library_in_use();
    };
    change_pending(library_override().as_deref(), Some(&loaded), imp::loaded_from_override())
}

/// The decision itself, apart from the process it is made in: the saved path, the library in use, and whether the
/// library in use came from a path the user chose.
///
/// The library in use is `None` when no library is loaded (the saved path is then in force at once). A saved path
/// that names the library in use is not a change: the same library under another name is the same library.
fn change_pending(saved: Option<&Path>, loaded: Option<&Path>, from_override: bool) -> bool {
    let Some(loaded) = loaded else {
        // no library is loaded: the saved path is in force as soon as it is
        return false;
    };
    match saved {
        // no path saved: the next start looks for the library beside the app, which is not the one in use when the
        // library in use came from a path the user chose
        None => from_override,
        Some(saved) => match override_library_file(saved) {
            Some(file) => !same_file(&file, loaded),
            // a folder without the library in it: the saved path cannot be the loaded one
            None => true,
        },
    }
}

/// Whether two paths name the same file: the same path, or two paths to one file.
///
/// The file system says what a file is, not its name: a hard link or a symlink to the loaded library is the same
/// library, and on Windows the canonical path alone cannot tell (two links have two names).
fn same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    let (Ok(ma), Ok(mb)) = (std::fs::metadata(a), std::fs::metadata(b)) else { return false };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ma.dev() == mb.dev() && ma.ino() == mb.ino()
    }
    #[cfg(not(unix))]
    {
        // on ReFS two files can share the 64-bit file index, so the lengths are compared first
        if ma.len() != mb.len() {
            return false;
        }
        #[cfg(windows)]
        {
            if file_ids(a, b).is_ok_and(|(ia, ib)| same_file_id(ia, ib)) {
                return true;
            }
        }
        // elsewhere the canonical path is what says whether two paths name one file
        match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            (Ok(x), Ok(y)) => x == y || x.to_string_lossy().to_lowercase() == y.to_string_lossy().to_lowercase(),
            _ => false,
        }
    }
}

/// The volume serial number and the file index of a file on Windows: what the file system calls it.
#[cfg(windows)]
fn file_ids(a: &Path, b: &Path) -> std::io::Result<((u64, u64), (u64, u64))> {
    use winapi_util::{Handle, file::information};
    let (ha, hb) = (Handle::from_path_any(a)?, Handle::from_path_any(b)?);
    let (ia, ib) = (information(&ha)?, information(&hb)?);
    Ok(((ia.volume_serial_number(), ia.file_index()), (ib.volume_serial_number(), ib.file_index())))
}

/// A file index of 0 is not a valid identity.
#[cfg(windows)]
fn same_file_id(a: (u64, u64), b: (u64, u64)) -> bool {
    a.1 != 0 && b.1 != 0 && a == b
}

#[cfg(all(feature = "ort", not(any(target_arch = "wasm32", target_os = "android"))))]
mod imp;
#[cfg(not(all(feature = "ort", not(any(target_arch = "wasm32", target_os = "android")))))]
mod stub;
#[cfg(not(all(feature = "ort", not(any(target_arch = "wasm32", target_os = "android")))))]
use stub as imp;

/// Largest model file read (bytes).
pub const MAX_MODEL_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Most elements one input or output tensor may have.
pub const MAX_ELEMENTS: usize = 256 * 1024 * 1024;
/// Most dimensions a tensor may have.
pub const MAX_RANK: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Not in this build, no library found, or it failed to start.
    #[error("ONNX Runtime is not available: {0}")]
    Unavailable(String),
    /// A bad file, an operator the runtime lacks, or no usable execution provider.
    #[error("ONNX Runtime could not load the model: {0}")]
    Load(String),
    /// Running the model failed.
    #[error("ONNX Runtime failed while running the model: {0}")]
    Run(String),
    /// The tensors don't fit the model, or its answer is not what was promised.
    #[error("{0}")]
    Input(String),
}

/// Where a session's work runs: ONNX Runtime's name for its execution provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Provider {
    /// ONNX Runtime's WebGPU plug-in (Dawn on Direct3D 12, Vulkan or Metal: any graphics card).
    WebGpu,
    /// DirectX 12 (any Windows graphics card).
    DirectMl,
    /// Core ML (Apple GPU and Neural Engine).
    CoreMl,
    /// NVIDIA TensorRT (needs TensorRT and CUDA libraries installed).
    TensorRt,
    /// NVIDIA CUDA (needs the CUDA and cuDNN libraries installed).
    Cuda,
    /// ONNX Runtime's own CPU kernels.
    Cpu,
}

impl Provider {
    /// The name shown to people ("DirectML").
    pub fn label(self) -> &'static str {
        match self {
            Provider::WebGpu => "WebGPU",
            Provider::DirectMl => "DirectML",
            Provider::CoreMl => "Core ML",
            Provider::TensorRt => "TensorRT",
            Provider::Cuda => "CUDA",
            Provider::Cpu => "CPU",
        }
    }

    /// A stable id for status JSON (`webgpu`, `directml`, `coreml`, `cuda`, `cpu`).
    pub fn id(self) -> &'static str {
        match self {
            Provider::WebGpu => "webgpu",
            Provider::DirectMl => "directml",
            Provider::CoreMl => "coreml",
            Provider::TensorRt => "tensorrt",
            Provider::Cuda => "cuda",
            Provider::Cpu => "cpu",
        }
    }

    pub fn is_gpu(self) -> bool {
        self != Provider::Cpu
    }

    /// The graphics-card providers worth trying on this operating system, best first.
    pub fn gpu_candidates() -> &'static [Provider] {
        if cfg!(windows) {
            &[Provider::WebGpu, Provider::DirectMl, Provider::Cuda]
        } else if cfg!(target_vendor = "apple") {
            &[Provider::CoreMl, Provider::WebGpu]
        } else {
            &[Provider::WebGpu, Provider::Cuda]
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    /// The first graphics-card provider that loads the model; when [`set_tensorrt_preferred`] is on, TensorRT is
    /// tried before [`Provider::gpu_candidates`]. An error when none does lets the caller keep its own GPU or CPU runner.
    Gpu,
    /// TensorRT only. Callers should retain their own verified GPU/CPU runner as the fallback.
    TensorRt,
    /// ONNX Runtime's CPU kernels, with at most this many threads (0: ONNX Runtime's choice).
    Cpu { threads: usize },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Runtime {
    /// ONNX Runtime's version ("1.32.0") when its build says it: Microsoft's release builds name no branch
    /// (`git-branch=HEAD`), and the version call needs `unsafe`.
    pub version: Option<String>,
    /// The library file it was loaded from.
    pub library: PathBuf,
    /// Providers this build of the library was compiled with, or registered as plug-ins, of those the app uses.
    pub providers: Vec<Provider>,
    /// The WebGPU plug-in's file, when one was registered.
    pub webgpu: Option<PathBuf>,
    /// Why the WebGPU plug-in is not used, when it isn't.
    pub webgpu_missing: Option<String>,
}

impl Runtime {
    /// Whether some graphics-card provider was compiled into the library.
    pub fn has_gpu(&self) -> bool {
        self.providers.iter().any(|p| p.is_gpu())
    }
}

/// ONNX Runtime, loaded on first use (later calls get the same answer); `Err` says why it can't be used.
pub fn runtime() -> Result<&'static Runtime, Error> {
    imp::runtime()
}

/// The runtime if something already loaded it (or tried to), without loading: `None` until the first [`runtime`]
/// call. For status displays, which must not stall on loading a library.
pub fn peek() -> Option<Result<&'static Runtime, Error>> {
    imp::peek()
}

/// For status JSON: `{state: "notLoaded" | "ready" | "unavailable", compiledIn, version?, library?, providers?,
/// webgpu?, webgpuMissing?, reason?, configuredLibrary?, restartRequired?}`. Never loads anything.
pub fn status() -> std::collections::BTreeMap<&'static str, String> {
    let mut m = std::collections::BTreeMap::new();
    m.insert("compiledIn", compiled_in().to_string());
    if let Some(path) = library_override() {
        m.insert("configuredLibrary", path.display().to_string());
    }
    // the saved path is not the library this process runs on: the app has to be started again for it to take effect
    m.insert("restartRequired", library_change_pending().to_string());
    match peek() {
        None => {
            m.insert("state", "notLoaded".into());
        }
        Some(Ok(rt)) => {
            m.insert("state", "ready".into());
            if let Some(v) = &rt.version {
                m.insert("version", v.clone());
            }
            m.insert("library", rt.library.display().to_string());
            m.insert("providers", rt.providers.iter().map(|p| p.id()).collect::<Vec<_>>().join(","));
            if let Some(p) = &rt.webgpu {
                m.insert("webgpu", p.display().to_string());
            }
            if let Some(w) = &rt.webgpu_missing {
                m.insert("webgpuMissing", w.clone());
            }
        }
        Some(Err(e)) => {
            m.insert("state", "unavailable".into());
            m.insert("reason", e.to_string());
        }
    }
    m
}

/// Whether this build can use ONNX Runtime at all (the `ort` feature on a desktop target), library or not.
pub fn compiled_in() -> bool {
    cfg!(all(feature = "ort", not(any(target_arch = "wasm32", target_os = "android"))))
}

/// A tensor of `f32`s, row-major.
#[derive(Debug, Clone, PartialEq)]
pub struct Tensor {
    pub shape: Vec<usize>,
    pub data: Vec<f32>,
}

impl Tensor {
    /// A checked tensor: the shape's product is `data.len()`, at most [`MAX_ELEMENTS`] and [`MAX_RANK`], no zero
    /// dimension.
    pub fn new(shape: Vec<usize>, data: Vec<f32>) -> Result<Tensor, Error> {
        check_shape(&shape, data.len())?;
        Ok(Tensor { shape, data })
    }
}

/// `Ok` when `shape` is non-empty, has no zero dimension and at most [`MAX_RANK`] dimensions, and holds exactly `len`
/// (≤ [`MAX_ELEMENTS`]) values.
pub fn check_shape(shape: &[usize], len: usize) -> Result<(), Error> {
    if shape.is_empty() || shape.len() > MAX_RANK || shape.contains(&0) {
        return Err(Error::Input(format!("a tensor shape {shape:?} the runtime does not take")));
    }
    let n = shape.iter().try_fold(1usize, |a, d| a.checked_mul(*d));
    match n {
        Some(n) if n == len && n <= MAX_ELEMENTS => Ok(()),
        Some(n) if n > MAX_ELEMENTS => Err(Error::Input(format!("a tensor of {n} values is larger than the runtime takes"))),
        Some(n) => Err(Error::Input(format!("{len} values do not fill the shape {shape:?} ({n})"))),
        None => Err(Error::Input(format!("the shape {shape:?} overflows"))),
    }
}

/// A tensor element type a model's inputs and outputs may have. Callers hand over `f32` (converted to `f16` where the
/// model wants half precision) or `i64`; outputs come back as `f32` whatever the model stores.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Elem {
    F32,
    F16,
    I64,
}

/// One input of [`Session::run_inputs`].
#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    /// Floating point (sent as `f16` to a model input declared half precision).
    F32(Tensor),
    /// 64-bit integers (token ids, positions).
    I64 { shape: Vec<usize>, data: Vec<i64> },
}

impl Input {
    pub fn shape(&self) -> &[usize] {
        match self {
            Input::F32(t) => &t.shape,
            Input::I64 { shape, .. } => shape,
        }
    }

    fn len(&self) -> usize {
        match self {
            Input::F32(t) => t.data.len(),
            Input::I64 { data, .. } => data.len(),
        }
    }

    /// A checked integer input (see [`Tensor::new`]).
    pub fn i64(shape: Vec<usize>, data: Vec<i64>) -> Result<Input, Error> {
        check_shape(&shape, data.len())?;
        Ok(Input::I64 { shape, data })
    }
}

/// A model loaded into ONNX Runtime. Runs are serialised (one per session at a time), as DirectML needs.
pub struct Session {
    inner: imp::Session,
    provider: Provider,
    inputs: Vec<String>,
    outputs: Vec<String>,
    /// Each input's element type and declared dimensions (-1: free).
    input_types: Vec<(Elem, Vec<i64>)>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session").field("provider", &self.provider).field("inputs", &self.inputs).field("outputs", &self.outputs).finish()
    }
}

impl Session {
    pub fn load(path: &Path, want: Want) -> Result<Session, Error> {
        Session::load_for_shape(path, want, &[])
    }

    /// Load `path` for `want`, fixing the first input's named free dimensions to `shape` (empty: any shape). Some
    /// exports name an output's dimensions after the input's even when the output is larger (Real-ESRGAN's
    /// `realesr-general-x4v3` says its 4× output is `height × width`); the WebGPU provider then plans the output into
    /// the input's buffer and fails. Fixed sizes let it work the real sizes out.
    pub fn load_for_shape(path: &Path, want: Want, shape: &[usize]) -> Result<Session, Error> {
        let bytes = read_model(path)?;
        Session::from_bytes_for_shape(&bytes, want, shape)
    }

    pub fn from_bytes(bytes: &[u8], want: Want) -> Result<Session, Error> {
        Session::from_bytes_for_shape(bytes, want, &[])
    }

    /// [`Session::load_for_shape`] from bytes.
    pub fn from_bytes_for_shape(bytes: &[u8], want: Want, shape: &[usize]) -> Result<Session, Error> {
        if bytes.is_empty() {
            return Err(Error::Load("the model file is empty".into()));
        }
        if shape.len() > MAX_RANK {
            return Err(Error::Load(format!("an input shape with {} dimensions", shape.len())));
        }
        let rt = runtime()?;
        let (inner, provider, inputs, outputs, input_types) = imp::load(rt, imp::Source::Bytes(bytes), want, shape)?;
        Ok(Session { inner, provider, inputs, outputs, input_types })
    }

    /// Load the model at `path` with ONNX Runtime reading the file itself, so weights kept in files beside it
    /// (external data: `model.onnx.data`, `model-00000.data`…, named inside the model) are found and memory-mapped.
    /// For models larger than [`MAX_MODEL_BYTES`]; the `.onnx` file itself is still capped at that size.
    pub fn load_file(path: &Path, want: Want) -> Result<Session, Error> {
        let meta = std::fs::metadata(path).map_err(|e| Error::Load(format!("{}: {e}", path.display())))?;
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_MODEL_BYTES {
            return Err(Error::Load(format!("{} is not a model file of at most {} MiB", path.display(), MAX_MODEL_BYTES / (1024 * 1024))));
        }
        let rt = runtime()?;
        let (inner, provider, inputs, outputs, input_types) = imp::load(rt, imp::Source::File(path), want, &[])?;
        Ok(Session { inner, provider, inputs, outputs, input_types })
    }

    /// The element type of each input, in the model's order.
    pub fn input_types(&self) -> Vec<Elem> {
        self.input_types.iter().map(|(t, _)| *t).collect()
    }

    /// Input `name`'s declared dimensions (-1 where the model leaves one free), if the model has that input.
    pub fn input_dims(&self, name: &str) -> Option<&[i64]> {
        let i = self.inputs.iter().position(|n| n == name)?;
        self.input_types.get(i).map(|(_, d)| d.as_slice())
    }

    pub fn provider(&self) -> Provider {
        self.provider
    }

    pub fn inputs(&self) -> &[String] {
        &self.inputs
    }

    pub fn outputs(&self) -> &[String] {
        &self.outputs
    }

    /// "ONNX Runtime (WebGPU)", with the version when the library says it ("ONNX Runtime 1.32.0 (WebGPU)").
    pub fn describe(&self) -> String {
        match runtime().ok().and_then(|rt| rt.version.as_deref()) {
            Some(v) => format!("ONNX Runtime {v} ({})", self.provider.label()),
            None => format!("ONNX Runtime ({})", self.provider.label()),
        }
    }

    /// Run on `inputs` (the model's input order); every output, in the model's order.
    pub fn run(&self, inputs: &[Tensor]) -> Result<Vec<Tensor>, Error> {
        let inputs: Vec<Input> = inputs.iter().cloned().map(Input::F32).collect();
        self.run_inputs(&inputs)
    }

    /// [`Session::run`] with inputs of any [`Input`] type; each must match the model's declared type
    /// ([`Session::input_types`]: `f32` goes to an `f32` or `f16` input, `i64` to an `i64` one).
    pub fn run_inputs(&self, inputs: &[Input]) -> Result<Vec<Tensor>, Error> {
        if inputs.len() != self.inputs.len() {
            return Err(Error::Input(format!("the model takes {} inputs, {} were given", self.inputs.len(), inputs.len())));
        }
        for (i, (t, (want, _))) in inputs.iter().zip(&self.input_types).enumerate() {
            check_shape(t.shape(), t.len())?;
            let fits = matches!((t, want), (Input::F32(_), Elem::F32 | Elem::F16) | (Input::I64 { .. }, Elem::I64));
            if !fits {
                let name = self.inputs.get(i).map_or("?", String::as_str);
                return Err(Error::Input(format!("input `{name}` takes {want:?} values")));
            }
        }
        let types = self.input_types();
        let out = imp::run(&self.inner, &self.inputs, &types, inputs)?;
        if out.len() != self.outputs.len() {
            return Err(Error::Run(format!("the model gave {} outputs, it names {}", out.len(), self.outputs.len())));
        }
        for t in &out {
            check_shape(&t.shape, t.data.len())?;
        }
        Ok(out)
    }

    pub fn run_one(&self, input: Tensor) -> Result<Tensor, Error> {
        self.run(std::slice::from_ref(&input))?.into_iter().next().ok_or_else(|| Error::Run("the model gave no output".into()))
    }
}

/// Read a model file, refusing one that is empty or larger than [`MAX_MODEL_BYTES`].
fn read_model(path: &Path) -> Result<Vec<u8>, Error> {
    let too_big = || Error::Load(format!("the model file is empty or larger than {} MiB", MAX_MODEL_BYTES / (1024 * 1024)));
    // (a FIFO or a device is not opened, and a file that grew past the cap is refused, not cut)
    let bytes = lcc_readcap::read(path, MAX_MODEL_BYTES).map_err(|e| match e {
        lcc_readcap::ReadError::TooLarge(_) => too_big(),
        lcc_readcap::ReadError::Io(e) => Error::Load(format!("{}: {e}", path.display())),
        lcc_readcap::ReadError::NotAFile => Error::Load(format!("{}: not a regular file", path.display())),
    })?;
    if bytes.is_empty() {
        return Err(too_big());
    }
    Ok(bytes)
}

/// The library's file names on this operating system, most specific first.
pub fn library_names() -> &'static [&'static str] {
    if cfg!(windows) {
        &["onnxruntime.dll"]
    } else if cfg!(target_vendor = "apple") {
        &["libonnxruntime.dylib"]
    } else {
        &["libonnxruntime.so", "libonnxruntime.so.1"]
    }
}

/// The WebGPU plug-in's file names on this operating system.
pub fn webgpu_names() -> &'static [&'static str] {
    if cfg!(windows) {
        &["onnxruntime_providers_webgpu.dll"]
    } else if cfg!(target_vendor = "apple") {
        &["libonnxruntime_providers_webgpu.dylib"]
    } else {
        &["libonnxruntime_providers_webgpu.so"]
    }
}

/// Where the WebGPU plug-in is looked for: `<PREFIX>_ONNXRUNTIME_WEBGPU` (a file, or `off`), else beside `library`.
pub fn webgpu_candidates(library: &Path) -> Vec<PathBuf> {
    let set = lcc_brand::env_os("ONNXRUNTIME_WEBGPU").filter(|v| !v.is_empty());
    let dir = library.parent().filter(|d| !d.as_os_str().is_empty()).map(Path::to_path_buf);
    candidates(set.as_deref(), dir.as_deref(), webgpu_names(), false)
}

/// The newest ONNX Runtime release a Windows WebGPU plug-in was tested against (plug-in 0.5.0 is built from 1.31).
/// Plug-in 0.6.0 (1.32) ends the process on Windows (docs/onnxruntime.md), which nothing in-process can catch, so a
/// newer plug-in is refused unless `<PREFIX>_ONNXRUNTIME_WEBGPU_UNTESTED=1` (for retesting before the pin moves).
pub const WEBGPU_TESTED_WINDOWS: (u16, u16) = (1, 31);

/// Largest file [`pe_file_version`] reads.
const MAX_PE_BYTES: u64 = 256 * 1024 * 1024;

/// Why a DLL's file version is not known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeVersionUnknown {
    /// There is no such file.
    Missing,
    /// The file could not be read (locked, for example by a virus scan; no permission; not a plain file).
    Unreadable,
    /// Read, but larger than the cap, so the version resource may lie past what was read.
    TooLarge,
    /// Read whole, but it has no `VS_VERSION_INFO` resource this code understands.
    NoVersionResource,
}

impl PeVersionUnknown {
    fn describe(self) -> &'static str {
        match self {
            PeVersionUnknown::Missing => "the file is not there",
            PeVersionUnknown::Unreadable => "the file could not be read; another program may be holding it, such as a virus scan: try again",
            PeVersionUnknown::TooLarge => "the file is too large to read its version",
            PeVersionUnknown::NoVersionResource => "the file has no version",
        }
    }
}

/// The file version (`major.minor.build.revision`) in a Windows DLL's `VS_VERSION_INFO` resource, read as plain bytes
/// (the library is not loaded); `None` when the file has none or can't be read ([`pe_version_of`] says which).
pub fn pe_file_version(path: &Path) -> Option<[u16; 4]> {
    pe_version_of(path).ok()
}

/// [`pe_file_version`] with the reason there is no version.
pub fn pe_version_of(path: &Path) -> Result<[u16; 4], PeVersionUnknown> {
    // (a FIFO or a device is not opened)
    let bytes = match lcc_readcap::read_prefix(path, MAX_PE_BYTES, lcc_readcap::Follow::Links) {
        Ok(bytes) => bytes,
        Err(lcc_readcap::ReadError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return Err(PeVersionUnknown::Missing),
        Err(_) => return Err(PeVersionUnknown::Unreadable),
    };
    pe_version_in(&bytes, MAX_PE_BYTES)
}

/// [`pe_version_of`] on what was read of a file, with the cap it was read under: a file that fills the cap was cut
/// there, so a version not found in it proves nothing about the rest.
fn pe_version_in(bytes: &[u8], cap: u64) -> Result<[u16; 4], PeVersionUnknown> {
    let cut = u64::try_from(bytes.len()).is_ok_and(|n| n >= cap);
    file_version_in(bytes).ok_or(if cut { PeVersionUnknown::TooLarge } else { PeVersionUnknown::NoVersionResource })
}

/// [`pe_file_version`] on bytes: the `VS_FIXEDFILEINFO` (signature `0xFEEF04BD`) that follows the `VS_VERSION_INFO`
/// key, within its padding.
pub fn file_version_in(bytes: &[u8]) -> Option<[u16; 4]> {
    let key: Vec<u8> = "VS_VERSION_INFO".encode_utf16().flat_map(u16::to_le_bytes).collect();
    let at = bytes.windows(key.len()).position(|w| w == key.as_slice())?;
    let after = at.checked_add(key.len())?;
    let window = bytes.get(after..after.saturating_add(16).min(bytes.len()))?;
    let sig = window.windows(4).position(|w| w == [0xbd, 0x04, 0xef, 0xfe])?;
    let fixed = after.checked_add(sig)?;
    let word = |off: usize| -> Option<u32> {
        let b = bytes.get(fixed.checked_add(off)?..fixed.checked_add(off + 4)?)?;
        Some(u32::from_le_bytes([*b.first()?, *b.get(1)?, *b.get(2)?, *b.get(3)?]))
    };
    let (ms, ls) = (word(8)?, word(12)?);
    Some([(ms >> 16) as u16, (ms & 0xffff) as u16, (ls >> 16) as u16, (ls & 0xffff) as u16])
}

/// Why the Windows WebGPU plug-in at `path` must not be registered: it was built from an ONNX Runtime newer than
/// [`WEBGPU_TESTED_WINDOWS`], or its version cannot be told, and `untested` (the setting) does not allow it. `None`:
/// go ahead (other systems, the setting, a tested version, or no such file: there is nothing to register, and ONNX
/// Runtime says so itself).
///
/// This gate keeps out of ONNX Runtime a plug-in known to end the process, which nothing in-process can catch, so it
/// fails **closed**: a file that cannot be read (a virus scan may hold it for a moment), is too large to be read whole
/// or has no version is refused too, with the reason and what to do about it.
pub fn webgpu_refusal(path: &Path, windows: bool, untested: bool) -> Option<String> {
    if !windows || untested {
        return None;
    }
    webgpu_verdict(path, pe_version_of(path))
}

/// The decision of [`webgpu_refusal`] for a Windows system that has not set the override, apart from the file read:
/// `version` is what reading the plug-in's file version gave. The same decision on every platform, so it is tested
/// where the Windows file read itself cannot be.
fn webgpu_verdict(path: &Path, version: Result<[u16; 4], PeVersionUnknown>) -> Option<String> {
    let setting = lcc_brand::env_var("ONNXRUNTIME_WEBGPU_UNTESTED");
    match version {
        Ok([major, minor, ..]) => ((major, minor) > WEBGPU_TESTED_WINDOWS).then(|| {
            format!(
                "{}: this WebGPU plug-in (ONNX Runtime {major}.{minor}) is newer than the tested one ({}.{}), and newer ones \
                 have ended the app on Windows; set {setting}=1 to try it anyway",
                path.display(),
                WEBGPU_TESTED_WINDOWS.0,
                WEBGPU_TESTED_WINDOWS.1,
            )
        }),
        Err(PeVersionUnknown::Missing) => None,
        Err(why) => Some(format!(
            "{}: this WebGPU plug-in is not used because its ONNX Runtime version cannot be checked ({}), and a plug-in newer \
             than {}.{} has ended the app on Windows; set {setting}=1 to use it anyway",
            path.display(),
            why.describe(),
            WEBGPU_TESTED_WINDOWS.0,
            WEBGPU_TESTED_WINDOWS.1,
        )),
    }
}

/// Whether `<PREFIX>_ONNXRUNTIME_WEBGPU_UNTESTED` allows an untested Windows WebGPU plug-in.
pub fn webgpu_untested_allowed() -> bool {
    lcc_brand::env_os("ONNXRUNTIME_WEBGPU_UNTESTED").is_some_and(|v| matches!(v.to_str().map(str::trim), Some("1" | "yes" | "true" | "on")))
}

/// Where the library is looked for, in order: `<PREFIX>_ONNXRUNTIME` when it names a file or folder (`off`/`0`:
/// nowhere), then the path saved with [`set_library_override`], then beside the executable (Windows), its `lib/`, the
/// Linux packages' `../lib/<binary>/` and `../lib/`, the macOS bundle's `../Frameworks/`, then (not on Windows, where
/// a bare name would search the current folder) the bare names for the system's loader.
pub fn library_candidates() -> Vec<PathBuf> {
    library_plan().0
}

/// [`library_candidates`] and whether they come from the saved path: the answer the "restart needed" bookkeeping
/// needs, decided in the one place that decides the candidates (a second copy of the precedence rule could drift from
/// it). Reads the environment and the saved path once.
pub(crate) fn library_plan() -> (Vec<PathBuf>, bool) {
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
    library_plan_of(lcc_brand::env_os("ONNXRUNTIME").as_deref(), library_override().as_deref(), exe_dir.as_deref())
}

/// The decision of [`library_plan`], apart from the process it runs in: `env` is `<PREFIX>_ONNXRUNTIME`, `saved` the
/// saved path, `exe_dir` the executable's folder. A non-empty environment setting wins over the saved path (an empty
/// one names nothing), and the saved path wins over looking beside the app. The flag is `true` exactly when the
/// candidates are the saved path's.
fn library_plan_of(env: Option<&std::ffi::OsStr>, saved: Option<&Path>, exe_dir: Option<&Path>) -> (Vec<PathBuf>, bool) {
    let set = env.filter(|v| !v.is_empty());
    match (set, saved) {
        (None, Some(path)) => (candidates(Some(path.as_os_str()), None, library_names(), false), true),
        _ => (candidates(set, exe_dir, library_names(), !cfg!(windows)), false),
    }
}

/// Whether ONNX Runtime was switched off with `<PREFIX>_ONNXRUNTIME=off`.
pub fn switched_off() -> bool {
    lcc_brand::env_os("ONNXRUNTIME").is_some_and(|v| is_off(&v))
}

fn is_off(v: &std::ffi::OsStr) -> bool {
    matches!(v.to_str().map(|s| s.trim().to_ascii_lowercase()).as_deref(), Some("off" | "0" | "no" | "false"))
}

fn candidates(set: Option<&std::ffi::OsStr>, exe_dir: Option<&Path>, names: &[&str], bare: bool) -> Vec<PathBuf> {
    if let Some(v) = set {
        if is_off(v) {
            return Vec::new();
        }
        let p = PathBuf::from(v);
        // a folder: the library's names in it
        if p.is_dir() {
            return names.iter().map(|n| p.join(n)).collect();
        }
        return vec![p];
    }
    let mut out = Vec::new();
    if let Some(dir) = exe_dir {
        let packaged = format!("../lib/{}", lcc_brand::BINARY);
        for sub in [None, Some("lib"), Some(packaged.as_str()), Some("../lib"), Some("../Frameworks")] {
            let base = match sub {
                Some(s) => dir.join(s),
                None => dir.to_path_buf(),
            };
            out.extend(names.iter().map(|n| base.join(n)).filter(|p| p.is_file()));
        }
    }
    if bare {
        out.extend(names.iter().map(PathBuf::from));
    }
    out
}

#[cfg(test)]
mod tests;
