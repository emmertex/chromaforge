//! The wgpu device, the compiled kernels, buffers, dispatch and readback.

use crate::init::Progress;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

/// A kernel module: WGSL source, its storage bindings (name, writable, element type) after the
/// parameter block `P` (binding 0), and its entry points.
struct Module {
    src: &'static str,
    bindings: &'static [(&'static str, bool, &'static str)],
    entries: &'static [&'static str],
}

const MODULES: &[Module] = &[
    Module {
        src: include_str!("wgsl/demosaic.wgsl"),
        bindings: &[("mos", false, "f32"), ("gr", true, "f32"), ("lab", true, "f32"), ("homo", true, "u32"), ("rgb_out", true, "f32")],
        entries: &["ahd_green", "ahd_to_lab", "ahd_homogeneity", "ahd_choose"],
    },
    Module {
        src: include_str!("wgsl/finish.wgsl"),
        bindings: &[
            ("img", false, "f32"),
            ("log_l", false, "f32"),
            ("base_p", false, "f32"),
            ("clar", false, "f32"),
            ("tex", false, "f32"),
            ("dark", false, "f32"),
            ("masks", false, "f32"),
            ("aux", false, "f32"),
            ("out", true, "u32"),
        ],
        // (`main`, or its three parts on WARP: `built`)
        entries: &["main", "finish_a", "finish_a2", "finish_b"],
    },
    Module {
        src: include_str!("wgsl/blur.wgsl"),
        bindings: &[("src", false, "f32"), ("dst", true, "f32")],
        entries: &["box_h", "box_h_slide", "box_v", "median_h", "median_v", "min_h", "min_v", "minmax"],
    },
    Module {
        src: include_str!("wgsl/gauss.wgsl"),
        bindings: &[("src", false, "f32"), ("taps", false, "f32"), ("dst", true, "f32")],
        entries: &["gauss_h", "gauss_v"],
    },
    Module {
        src: include_str!("wgsl/resize.wgsl"),
        bindings: &[("src", false, "f32"), ("table", false, "u32"), ("dst", true, "f32")],
        entries: &["resize_h", "resize_v"],
    },
    Module { src: include_str!("wgsl/fit.wgsl"), bindings: &[("src", false, "u32"), ("dst", true, "f32")], entries: &["unpack_rgb8"] },
    Module { src: include_str!("wgsl/fit_pack.wgsl"), bindings: &[("src", false, "f32"), ("dst", true, "u32")], entries: &["pack_rgb8"] },
    Module { src: include_str!("wgsl/hdr_texels.wgsl"), bindings: &[("src", false, "u32"), ("dst", true, "u32")], entries: &["hdr_texels"] },
    Module {
        src: include_str!("wgsl/map.wgsl"),
        bindings: &[("a", false, "f32"), ("b", false, "f32"), ("c", false, "f32"), ("dst", true, "f32")],
        entries: &[
            "log_lum_k",
            "dark_k",
            "guided_pre",
            "guided_ab",
            "guided_apply",
            "wb_k",
            "wb_tables_k",
            "nr_lum",
            "chroma_k",
            "clamp0_k",
            "chroma_med",
            "nr_col",
            "subsample",
            "redeye_k",
            "xguided_pre",
            "xguided_ab",
            "xguided_apply",
            "fringe_lab",
            "fringe_apply",
        ],
    },
    Module {
        src: include_str!("wgsl/nrcj.wgsl"),
        bindings: &[("a", false, "f32"), ("b", false, "f32"), ("dst", true, "f32")],
        entries: &[
            "nrcj_yuv",
            "nrcj_uv",
            "nrcj_samples",
            "nrcj_speck",
            "nrcj_pilot",
            "nrcj_links1",
            "nrcj_paths",
            "nrcj_links",
            "nrcj_dh",
            "nrcj_dv",
            "nrcj_recon",
        ],
    },
    Module {
        src: include_str!("wgsl/spot.wgsl"),
        bindings: &[("img", true, "f32"), ("pts", false, "f32"), ("al", true, "f32"), ("sp", true, "f32"), ("df", true, "f32"), ("wt", true, "f32")],
        entries: &["spot_prep", "spot_apply", "spot_score"],
    },
    Module {
        src: include_str!("wgsl/mask.wgsl"),
        bindings: &[("img", false, "f32"), ("log_l", false, "f32"), ("aux", false, "f32"), ("c", true, "f32"), ("alpha", true, "f32")],
        entries: &["shape", "combine", "finalize"],
    },
    Module {
        src: include_str!("wgsl/stroke.wgsl"),
        bindings: &[("src", false, "f32"), ("packed", true, "u32"), ("dst", true, "f32")],
        entries: &["crop", "pack16", "combine16"],
    },
    Module {
        src: include_str!("wgsl/hist.wgsl"),
        bindings: &[("img", false, "u32"), ("cov", false, "u32"), ("hist", true, "atomic<u32>")],
        entries: &["hist_k"],
    },
    Module {
        src: include_str!("wgsl/skin.wgsl"),
        bindings: &[
            ("img", true, "f32"),
            ("cov", false, "f32"),
            ("lab", true, "f32"),
            ("fine", false, "f32"),
            ("mid", false, "f32"),
            ("low", false, "f32"),
        ],
        entries: &["skin_lab", "skin_reduce", "skin_combine"],
    },
    Module {
        src: include_str!("wgsl/present.wgsl"),
        bindings: &[("px", false, "u32"), ("dst", true, "u32"), ("count", true, "atomic<u32>")],
        entries: &["unwritten", "pad_rows"],
    },
    Module {
        src: include_str!("wgsl/geom.wgsl"),
        bindings: &[("src", false, "f32"), ("dst", true, "f32"), ("coverage", false, "u32"), ("field", false, "f32")],
        entries: &["orient", "sample_affine", "sample_warp"],
    },
];

struct Kernel {
    pipeline: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    nbuf: usize,
}

/// A module's shader and layouts, shared by the kernels of its entry points.
struct Prepared {
    module: wgpu::ShaderModule,
    layout: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    nbuf: usize,
}

/// Validation and internal error scopes. They belong to the thread that pushed them.
fn push_scopes(device: &wgpu::Device) -> [wgpu::ErrorScopeGuard; 2] {
    [device.push_error_scope(wgpu::ErrorFilter::Validation), device.push_error_scope(wgpu::ErrorFilter::Internal)]
}

/// The error the scopes caught, if any (popped innermost first).
fn pop_scopes(scopes: [wgpu::ErrorScopeGuard; 2]) -> Option<String> {
    let [validation, internal] = scopes;
    let (internal, validation) = (pollster::block_on(internal.pop()), pollster::block_on(validation.pop()));
    internal.or(validation).map(|e| e.to_string())
}

/// Whether `entry` is built: the finish kernel is either `main` or, on WARP (`split_finish`), its three parts, never
/// both, so a card's start-up compiles no more than before (#2550).
fn built(entry: &str, split_finish: bool) -> bool {
    match entry {
        "main" => !split_finish,
        "finish_a" | "finish_a2" | "finish_b" => split_finish,
        _ => true,
    }
}

/// Build every kernel. A kernel the driver's compiler refuses is a validation or an internal error,
/// and then there is no GPU, not a half-built one.
///
/// Issue #2936: built one after another, the 27 pipelines took ~2.2 s on an Intel iGPU under DX12
/// (device start-up 1.7–4.4 s in all, 7 s on the first run after an install), where FXC (issue #471)
/// compiles each one, single-threaded, inside `create_compute_pipeline`. The
/// device takes pipeline creation from any thread, so the entry points are shared out to worker
/// threads. This thread works too: every kernel is built even when no thread can be started.
///
/// Each module prepared and each kernel built is [`Progress`]: a first start compiles every kernel
/// (30 s on an RTX 4070 SUPER under DX12), longer than the start-up limit, and goes on as long as
/// kernels keep coming.
fn build_kernels(device: &wgpu::Device, split_finish: bool) -> Result<HashMap<&'static str, Kernel>, String> {
    let progress = Progress::current();
    let scopes = push_scopes(device);
    let consts = constants();
    let prepared: Vec<Prepared> = MODULES
        .iter()
        .map(|m| {
            let src = module_source(m, &consts);
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: None, source: wgpu::ShaderSource::Wgsl(src.into()) });
            let mut entries = vec![storage_entry(0, true)];
            entries.extend(m.bindings.iter().enumerate().map(|(i, (_, w, _))| storage_entry(i as u32 + 1, !w)));
            let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: None, entries: &entries });
            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: &[Some(&layout)],
                immediate_size: 0,
            });
            progress.tick();
            Prepared { module, layout, pipeline_layout, nbuf: m.bindings.len() }
        })
        .collect();
    if let Some(e) = pop_scopes(scopes) {
        return Err(e);
    }
    let jobs: Vec<(&Prepared, &'static str)> =
        MODULES.iter().zip(&prepared).flat_map(|(m, p)| m.entries.iter().filter(|e| built(e, split_finish)).map(move |e| (p, *e))).collect();
    let next = AtomicUsize::new(0);
    let built = std::sync::Mutex::new(HashMap::with_capacity(jobs.len()));
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get()).min(jobs.len()).saturating_sub(1);
    let errors: Vec<String> = std::thread::scope(|s| {
        let work = || build_jobs(device, &jobs, &next, &built, &progress);
        let threads: Vec<_> =
            (0..workers).filter_map(|_| std::thread::Builder::new().name("gpu-kernels".into()).spawn_scoped(s, work).ok()).collect();
        let mut errors: Vec<String> = work().into_iter().collect();
        for t in threads {
            match t.join() {
                Ok(e) => errors.extend(e),
                Err(_) => errors.push("a kernel build thread panicked".into()),
            }
        }
        errors
    });
    if let Some(e) = errors.into_iter().next() {
        return Err(e);
    }
    Ok(built.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner))
}

/// One worker of [`build_kernels`]: build kernels until none is left; the first error its scopes caught.
fn build_jobs(
    device: &wgpu::Device,
    jobs: &[(&Prepared, &'static str)],
    next: &AtomicUsize,
    built: &std::sync::Mutex<HashMap<&'static str, Kernel>>,
    progress: &Progress,
) -> Option<String> {
    let scopes = push_scopes(device);
    while let Some(&(p, entry)) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some(entry),
            layout: Some(&p.pipeline_layout),
            module: &p.module,
            entry_point: Some(entry),
            // Every kernel here writes all of its workgroup memory before reading it (`hist_k` zeroes its
            // bins), so the zeroing wgpu adds by default is not needed; on DX12 it is written out as one
            // assignment per element, and FXC took ~8 s over `hist_k`'s 1281 bins at every launch.
            compilation_options: wgpu::PipelineCompilationOptions { zero_initialize_workgroup_memory: false, ..Default::default() },
            cache: None,
        });
        let kernel = Kernel { pipeline, layout: p.layout.clone(), nbuf: p.nbuf };
        built.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(entry, kernel);
        progress.tick();
    }
    pop_scopes(scopes)
}

/// A device buffer of `len` 32-bit values.
///
/// Dropped buffers are recycled: they first wait in a per-thread list (commands recorded on this
/// thread may still use them) and become reusable once this thread submits ([`Gpu::submitted`]),
/// as the queue then runs every earlier use before any later one. Reuse matters: allocating (and
/// zero-filling) a fresh 100–300 MB buffer per pass costs as much as the pass itself.
pub struct Buf {
    buf: Option<Tracked>,
    pub len: usize,
}

impl Buf {
    /// A buffer of `len` words on no device (tests of what holds buffers, without a GPU).
    #[cfg(test)]
    pub(crate) fn detached(len: usize) -> Buf {
        Buf { buf: None, len }
    }

    /// The generation of the device the buffer was made on ([`Gpu::generation`]).
    pub fn generation(&self) -> u64 {
        self.buf.as_ref().map_or(0, |b| b.1)
    }

    pub fn raw(&self) -> &wgpu::Buffer {
        // `buf` is `Some` from construction (`Gpu::buffer`/`upload`) until `Drop` takes it back
        // for the pool, so a live `Buf` always has it.
        #[allow(clippy::expect_used)]
        &self.buf.as_ref().expect("live buffer").0
    }
}

impl Drop for Buf {
    fn drop(&mut self) {
        let Some(b) = self.buf.take() else { return };
        // Outside a render this thread has no commands recorded (only renders record), so the
        // buffer is reusable at once; without this, buffers dropped on threads that rarely
        // submit (the UI thread clearing a view's stages) would wait indefinitely.
        let Ok(in_render) = IN_RENDER.try_with(|c| c.get() > 0) else {
            // thread teardown: wgpu's thread-locals may be gone too, and dropping (or trimming
            // the pool, which drops) could abort — leak it (the device owns its memory)
            std::mem::forget(b);
            return;
        };
        if !in_render && let Some(g) = crate::existing_device() {
            g.pool([b]);
            return;
        }
        // during thread teardown the list may already be gone: then the buffer leaks
        let size = b.0.size();
        let mut b = Some(b);
        let _ = RETIRED.try_with(|r| r.0.borrow_mut().extend(b.take()));
        match b {
            // Leaking is deliberate during thread teardown — dropping a wgpu buffer whose device
            // thread-locals have already gone can abort the process. The device owns it.
            Some(b) => std::mem::forget(b), // NOSONAR
            None => {
                RETIRED_BYTES.fetch_add(size, Ordering::Relaxed);
            }
        }
    }
}

/// Buffers dropped on a thread since its last submit.
struct Retired(std::cell::RefCell<Vec<Tracked>>);

impl Drop for Retired {
    /// At thread exit wgpu's own thread-locals may already be destroyed, and dropping a buffer
    /// then aborts the process: leak the few buffers left instead (the device owns their memory).
    fn drop(&mut self) {
        for b in self.0.get_mut().drain(..) {
            RETIRED_BYTES.fetch_sub(b.0.size(), Ordering::Relaxed);
            std::mem::forget(b);
        }
    }
}

/// This thread's retired buffers (empty during thread teardown).
fn take_retired() -> Vec<Tracked> {
    let retired = RETIRED.try_with(|r| std::mem::take(&mut *r.0.borrow_mut())).unwrap_or_default();
    RETIRED_BYTES.fetch_sub(retired.iter().map(|b| b.0.size()).sum(), Ordering::Relaxed);
    retired
}

thread_local! {
    /// Renders running on this thread (they may hold recorded, unsubmitted commands).
    static IN_RENDER: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Marks a render on this thread; when it ends, the buffers it released join the pool (everything
/// it recorded has been submitted by then).
pub(crate) struct RenderScope<'a>(&'a Gpu);

impl<'a> RenderScope<'a> {
    pub fn new(g: &'a Gpu) -> RenderScope<'a> {
        IN_RENDER.with(|c| c.set(c.get() + 1));
        RenderScope(g)
    }
}

impl Drop for RenderScope<'_> {
    fn drop(&mut self) {
        let outer = IN_RENDER.with(|c| {
            c.set(c.get().saturating_sub(1));
            c.get() == 0
        });
        if outer {
            self.0.pool(take_retired());
        }
    }
}

/// A device buffer, counted in [`ALLOCATED`] while it exists, and the generation of the device it
/// was made on: a buffer of a device that was replaced ([`crate::device`] recovers from a lost one)
/// is never pooled for, or bound on, the new one.
pub(crate) struct Tracked(wgpu::Buffer, u64);

impl Tracked {
    fn new(b: wgpu::Buffer, generation: u64) -> Tracked {
        let now = ALLOCATED.fetch_add(b.size(), Ordering::Relaxed).saturating_add(b.size());
        PEAK.fetch_max(now, Ordering::Relaxed);
        Tracked(b, generation)
    }
}

impl Drop for Tracked {
    fn drop(&mut self) {
        ALLOCATED.fetch_sub(self.0.size(), Ordering::Relaxed);
    }
}

/// How a poll of this thread ends in a test (see [`simulate_poll`]): a timeout, another poll error, or a panic with
/// the given text (wgpu's do once a Vulkan or DX12 device is lost, #1858; the text is whatever the test says, because
/// nothing decides by it).
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) enum SimulatedPoll {
    Timeout,
    Other,
    Panic(&'static str),
}

/// What wgpu 30's poll panics with once a device is lost (a test's stand-in for the real text).
#[cfg(test)]
pub(crate) const LOST_POLL_PANIC: &str = "Error in Device::poll: Validation Error\n\nCaused by:\n  Parent device is lost (simulated)";

#[cfg(test)]
thread_local! {
    static SIMULATED_POLL: std::cell::Cell<Option<SimulatedPoll>> = const { std::cell::Cell::new(None) };
}

/// Polls on this thread end as `how` says until the guard is dropped: the device is polled for real first (the work
/// it was waited on finishes), then the result is replaced.
#[cfg(test)]
pub(crate) fn simulate_poll(how: SimulatedPoll) -> impl Drop {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            SIMULATED_POLL.with(|c| c.set(None));
        }
    }
    SIMULATED_POLL.with(|c| c.set(Some(how)));
    Reset
}

/// Why a [`Gpu::poll`] (or [`poll_device`]) failed. Typed, not text: what a failed wait means decides what happens to
/// the render and the device (a timeout is a busy GPU, this render only; a lost device is replaced), and the decision
/// used to compare the error's message with `PollError::Timeout.to_string()`, so a rewording in wgpu would have turned
/// every slow readback into a lost device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PollFailure {
    /// The wait ran out of time: the GPU is busy, not broken.
    Timeout,
    /// The device is lost: wgpu said so, or its poll panicked (as wgpu's do once a Vulkan or DX12 device is lost; any
    /// panic out of the poll is read this way, see [`poll_panic`]).
    Lost(String),
    /// Any other error of the poll.
    Other(String),
}

impl std::fmt::Display for PollFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PollFailure::Timeout => f.write_str(&wgpu::PollError::Timeout.to_string()),
            PollFailure::Lost(why) | PollFailure::Other(why) => f.write_str(why),
        }
    }
}

impl From<wgpu::PollError> for PollFailure {
    fn from(e: wgpu::PollError) -> Self {
        match e {
            wgpu::PollError::Timeout => PollFailure::Timeout,
            other => PollFailure::Other(other.to_string()),
        }
    }
}

/// Keep the first error text a device raised (the ones after it are usually its consequences).
fn record_device_error(into: &std::sync::Mutex<Option<String>>, text: &str) {
    let mut e = into.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if e.is_none() {
        *e = Some(text.to_string());
    }
}

/// `device.poll(t)` that never panics (#1858): wgpu 30 panics in `poll` once a device is lost, which is a
/// [`PollFailure::Lost`] here. For a device that is not a [`Gpu`] (the window's, [`read_texture`]); a [`Gpu`] goes through
/// [`Gpu::poll`], which also remembers the loss.
pub(crate) fn poll_device(device: &wgpu::Device, t: wgpu::PollType) -> Result<wgpu::PollStatus, PollFailure> {
    let polled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let polled = device.poll(t);
        #[cfg(test)]
        match SIMULATED_POLL.with(std::cell::Cell::get) {
            Some(SimulatedPoll::Timeout) => return Err(wgpu::PollError::Timeout),
            Some(SimulatedPoll::Other) => return Err(wgpu::PollError::WrongSubmissionIndex(0, 0)),
            Some(SimulatedPoll::Panic(text)) => panic!("{text}"),
            None => {}
        }
        polled
    }));
    match polled {
        Ok(r) => r.map_err(PollFailure::from),
        Err(payload) => Err(poll_panic(payload.as_ref())),
    }
}

/// What a panic out of `Device::poll` means: a lost device, always, WHATEVER raised it. wgpu 30 panics there once the
/// device is lost ("Parent device is lost") and gives no typed signal of it that is available at that point (the
/// device-lost callback of a [`Gpu`] and of the modules' devices runs on wgpu's own schedule, not before the panic), so
/// the payload is not read for a reason: its text is kept as the message and nothing decides by it.
///
/// That includes a panic that is not wgpu's: wgpu runs the application's own callbacks (the `map_async` closures, the
/// uncaptured-error and device-lost handlers) and a buffer's destructor on the polling thread, so a panic in one of
/// ours would unwind out of the poll and be read as a loss too, retiring a healthy device (a module's own, or the render
/// device, which is replaced and counts against `MAX_RECOVERIES`). Nothing in the poll tells the two apart. Ours do
/// nothing that panics (the closures lock with poison recovery, log, set flags and send on a channel whose result is
/// ignored, under the rule that production code has no `unwrap`/`expect`/`panic!`/indexing), so this is a reading for a
/// bug of ours that has none today, not a path a card can take. The other way round, a lost device that was taken for a
/// healthy one is polled and panics again for every job, so a lost device is the safe reading of any panic out of a
/// poll; a typed flag could only demote a real loss.
fn poll_panic(payload: &(dyn std::any::Any + Send)) -> PollFailure {
    let text = payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "Device::poll panicked (no message)".into());
    PollFailure::Lost(text)
}

/// The check every module that waits on its own device runs on its wait path (denoise, BM3D, faces, CLIP), with the
/// module's own job: `job` is a small real job of the module (it must work on a healthy device), `broken` says why the
/// module's device was given up on (the module's own flag, the one its closure to [`wait_outcome`] sets), `other_card` the
/// same for the module's device on the other card. A timeout and any other poll error fail that job and leave the device
/// in service; a poll that panics fails it and retires the device FOR REAL (the module's closure runs, so the flag flips,
/// with the poll's text in its reason, and the other card's device is not touched).
///
/// The retirement is process-wide, so call this only in a test process of its own ([`run_test_in_child`]): the module's
/// test is the parent, and the child runs this.
#[cfg(test)]
pub(crate) fn check_the_wait_of_a_module(
    module: &str,
    broken: impl Fn() -> Option<String>,
    other_card: impl Fn() -> Option<String>,
    job: impl Fn() -> Result<(), String>,
) {
    assert_eq!(broken(), None, "{module}: in service to begin with");
    assert_eq!(other_card(), None, "{module}: the other card's device is in service to begin with");
    assert_eq!(job(), Ok(()), "{module}: the job works on a healthy device");
    for how in [SimulatedPoll::Timeout, SimulatedPoll::Other] {
        let sim = simulate_poll(how);
        let r = job();
        drop(sim);
        assert!(r.is_err(), "{module}, {how:?}: the job whose wait failed fails");
        assert_eq!(broken(), None, "{module}, {how:?}: a failed wait that is not a loss leaves the device in service");
    }
    assert_eq!(job(), Ok(()), "{module}: the job works again once the waits do");
    let sim = simulate_poll(SimulatedPoll::Panic("an assertion that names no loss"));
    let r = job();
    drop(sim);
    assert!(r.is_err(), "{module}: the job whose poll panicked fails");
    let why = broken().unwrap_or_else(|| panic!("{module}: a poll that panics retires the module's device"));
    assert!(why.contains("an assertion that names no loss"), "{module}: the reason keeps the poll's text: {why}");
    assert_eq!(other_card(), None, "{module}: the other card's device is not retired with it");
}

/// Run `test` (the full path of an `#[ignore]`d test in this crate, `ctx::tests::name`) in a test process of its own, for
/// a test that changes what the whole process sees (a device lost, a card retired: no test running beside it may see
/// that). The child prints `CHILD: survived` when it ends well and `CHILD: no GPU` when it has nothing to run on.
/// Returns its stdout, or `None` without a GPU.
#[cfg(test)]
pub(crate) fn run_test_in_child(test: &str) -> Option<String> {
    run_test_in_child_with_env(test, &[])
}

/// [`run_test_in_child`] with environment variables set for the child (a switch that is read once per process).
#[cfg(test)]
pub(crate) fn run_test_in_child_with_env(test: &str, env: &[(&str, &str)]) -> Option<String> {
    let exe = std::env::current_exe().unwrap();
    // output goes to files: a pipe nobody reads while we wait could fill and stall the child
    let tag = test.replace("::", "-");
    let log = |stream: &str| std::env::temp_dir().join(format!("lc-gpu-{tag}-{}.{stream}", std::process::id()));
    let (out_path, err_path) = (log("out"), log("err"));
    let mut proc = std::process::Command::new(exe)
        .args(["--exact", test, "--ignored", "--nocapture", "--test-threads=1"])
        .envs(env.iter().copied())
        .stdout(std::fs::File::create(&out_path).unwrap())
        .stderr(std::fs::File::create(&err_path).unwrap())
        .spawn()
        .unwrap();
    // a driver that stalls must fail the test, not hang CI
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let status = loop {
        if let Some(status) = proc.try_wait().unwrap() {
            break status;
        }
        if std::time::Instant::now() > deadline {
            let _ = proc.kill();
            let _ = proc.wait();
            panic!("{test}: still running after 120 s");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let stdout = std::fs::read_to_string(&out_path).unwrap_or_default();
    let stderr = std::fs::read_to_string(&err_path).unwrap_or_default();
    let _ = (std::fs::remove_file(&out_path), std::fs::remove_file(&err_path));
    if stdout.contains("CHILD: no GPU") {
        return None;
    }
    // an abort (SIGABRT, "panic in a destructor during cleanup") has no exit code
    assert!(status.success(), "{test}: {status:?}\n{stdout}\n{stderr}");
    assert!(stdout.contains("CHILD: survived"), "{test}: {stdout}");
    Some(stdout)
}

/// What a failed wait of a module's own device (the denoisers', the face models', CLIP's) means for the job and the
/// device. Only a [`PollFailure::Lost`] is retired, through `retire` (with the reason): a typed poll error that is a
/// timeout or anything else is not, and neither fails more than this job (the `Err`, for the CPU to redo) -- but every
/// panic out of the poll is a `Lost` ([`poll_panic`]), so a panic that is not a lost device (one in a callback of ours
/// that wgpu runs inside the poll) retires the device too. A timeout is a busy GPU and any other poll error leaves the
/// device usable.
/// Every such wait used to retire the device on any error, so a slow job on a healthy card turned the card off.
pub(crate) fn wait_outcome(waited: Result<wgpu::PollStatus, PollFailure>, what: &str, retire: impl FnOnce(&str)) -> Result<(), String> {
    match waited {
        Ok(_) => Ok(()),
        Err(e) => {
            if matches!(e, PollFailure::Lost(_)) {
                let why = format!("the GPU did not finish {what}: {e}");
                retire(&why);
            }
            Err(format!("the GPU did not finish: {e}"))
        }
    }
}

/// The first axis of `groups` over `max` workgroups, as the failure text of a dispatch the device would reject.
pub(crate) fn groups_over_limit(max: u32, name: &str, groups: [u32; 3]) -> Option<String> {
    let over = groups.iter().find(|&&g| g > max)?;
    Some(format!("{name}: {over} workgroups along one axis is over the device's limit of {max}"))
}

/// `Ok` when every one of `groups` is within `limits`' workgroups per dimension; else the text that fails the job (this
/// job only, not the device: the device would have rejected the dispatch as a validation error, which reads as a failed
/// device). For a caller that wants to refuse a job's size before it allocates anything (CLIP's batches); what is
/// dispatched is checked by [`Groups`], which no pass can be given without.
pub(crate) fn check_groups(limits: &wgpu::Limits, name: &str, groups: &[[u32; 3]]) -> Result<(), String> {
    match groups.iter().find_map(|g| groups_over_limit(limits.max_compute_workgroups_per_dimension, name, *g)) {
        Some(why) => Err(why),
        None => Ok(()),
    }
}

/// `n` as a workgroup count: past `u32::MAX` it is `u32::MAX`, over every device's limit, so a size too large is refused
/// and never wrapped (`as u32` would turn 2^32 groups into none).
pub(crate) fn sat_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Workgroup counts within a device's limit per dimension: the only thing a module's compute pass is given to
/// [`dispatch`](Groups::dispatch), so the counts that were checked ARE the counts that are dispatched (a dispatch the
/// limit refuses is a validation error, which reads as a failed device and retires it; here it is this job's failure).
/// Every dispatch outside [`Gpu::run`]'s own (which goes through this too) takes one: BM3D, the denoise networks, the video
/// LUT, CLIP and the face models.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Groups([u32; 3]);

impl Groups {
    /// `groups`, if no axis is over `max` (the device's `max_compute_workgroups_per_dimension`); else the job's failure
    /// text, naming the pass `name`.
    pub(crate) fn new(max: u32, name: &str, groups: [u32; 3]) -> Result<Groups, String> {
        match groups_over_limit(limit_in_force(max), name, groups) {
            Some(why) => Err(why),
            None => Ok(Groups(groups)),
        }
    }

    /// [`Groups::new`] for counts as sizes: past `u32::MAX` is over any limit, not a wrapped small number.
    pub(crate) fn of(max: u32, name: &str, counts: [usize; 3]) -> Result<Groups, String> {
        Groups::new(max, name, counts.map(sat_u32))
    }

    /// Record the dispatch in `pass`.
    pub(crate) fn dispatch(self, pass: &mut wgpu::ComputePass<'_>) {
        pass.dispatch_workgroups(self.0[0], self.0[1], self.0[2]);
    }
}

/// The workgroup limit a [`Groups`] is held to: the device's `max`, and in a test also what [`simulate_max_groups`] says
/// (the early size checks, [`check_groups`], are held to the device's own).
fn limit_in_force(max: u32) -> u32 {
    #[cfg(test)]
    let max = SIMULATED_MAX_GROUPS.with(std::cell::Cell::get).map_or(max, |s| s.min(max));
    max
}

#[cfg(test)]
thread_local! {
    static SIMULATED_MAX_GROUPS: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

/// Until the guard is dropped, every [`Groups`] made on this thread is held to at most `max` workgroups per dimension (a
/// real device's limit is fixed, 65,535 or more, and no test image reaches it).
#[cfg(test)]
pub(crate) fn simulate_max_groups(max: u32) -> impl Drop {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            SIMULATED_MAX_GROUPS.with(|c| c.set(None));
        }
    }
    SIMULATED_MAX_GROUPS.with(|c| c.set(Some(max)));
    Reset
}

/// The check every module that dispatches on its own device runs on its dispatch path, with the module's own job: a job
/// whose dispatch the device's limit refuses (a limit of 0 workgroups: every dispatch is over it) fails with the limit's
/// text (returned, for the module to say more about), leaves the module's device in service, and the module works again
/// once the limit is back. `in_service` is the module's own flag; a module that keeps none (the video grader runs on the
/// window's device and has nothing to retire) passes `None`, and the job working again is what it proves.
#[cfg(test)]
pub(crate) fn check_the_limit_of_a_module(
    module: &str,
    in_service: Option<&dyn Fn() -> bool>,
    mut job: impl FnMut() -> Result<(), String>,
) -> String {
    let in_service = || in_service.is_none_or(|f| f());
    assert!(in_service(), "{module}: in service to begin with");
    assert_eq!(job(), Ok(()), "{module}: the job works within the limit");
    let limit = simulate_max_groups(0);
    let r = job();
    drop(limit);
    let why = r.expect_err(&format!("{module}: a dispatch over the limit is refused"));
    assert!(in_service(), "{module}: refusing the job did not retire the device");
    assert_eq!(job(), Ok(()), "{module}: the job works again");
    why
}

thread_local! {
    static RETIRED: Retired = const { Retired(std::cell::RefCell::new(Vec::new())) };
}

/// Bytes of device buffers that exist (in use, retired or pooled).
static ALLOCATED: AtomicU64 = AtomicU64::new(0);
/// The most [`ALLOCATED`] has been since [`reset_peak`].
static PEAK: AtomicU64 = AtomicU64::new(0);

/// Measure [`GpuMemory::peak`] again from what exists now.
pub(crate) fn reset_peak() {
    PEAK.store(ALLOCATED.load(Ordering::Relaxed), Ordering::Relaxed);
}

/// Bytes waiting in per-thread retired lists.
static RETIRED_BYTES: AtomicU64 = AtomicU64::new(0);
/// The generation the next device gets ([`Gpu::generation`]).
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);
/// Bytes in the free pool.
static POOLED: AtomicU64 = AtomicU64::new(0);
/// Most bytes kept in the free pool (see [`crate::set_pool_limit`]).
pub(crate) static POOL_LIMIT: AtomicU64 = AtomicU64::new(DEFAULT_POOL_BYTES);

/// Default for the most bytes kept in the free pool (apps derive it from their memory budget).
pub(crate) const DEFAULT_POOL_BYTES: u64 = 256 << 20;

/// The share of a card's own memory its pool may hold when that is more than [`POOL_LIMIT`]: 1/n,
/// 0 for none ([`crate::set_pool_vram_share`]).
pub(crate) static POOL_VRAM_SHARE: AtomicU64 = AtomicU64::new(0);

/// The most bytes a device keeps pooled while it works: `limit` ([`POOL_LIMIT`]), or `1/share` of
/// the card's own memory when that is more (`share` 0: `limit`). An app's limit that follows its RAM
/// budget (2 GiB at most) is small for the 1:1 tiles of a 45 MP photo, whose source buffers are
/// some 720 MiB: the pool freed them as fast as renders made new ones, and on NVIDIA's Vulkan
/// driver each free holds a lock for the whole process for 140-300 ms, which the window's frames
/// waited for (2026-11-10). The idle trim still empties the pool a few seconds after the last render.
pub(crate) fn pool_limit(limit: u64, vram: Option<u64>, share: u64) -> u64 {
    match (vram, share) {
        (Some(v), n) if n > 0 => limit.max(v / n),
        _ => limit,
    }
}

/// Whether the GPU's memory is the system's own RAM: its buffers are taken from the same memory as
/// the app's caches, the system and every other app, so the pool never grows past the app's limit
/// for the card's size ([`crate::set_unified_memory`]; off by default). A phone sets it (Adreno, Mali
/// and the rest map system memory; Vulkan reports its "device-local" heap as about the whole RAM:
/// 7 GB on the 7 GB S23, which with the card share let the pool keep 2.3 GB, 820 MB of it idle). A
/// computer leaves it off, an integrated GPU included, and keeps the share of its card's memory.
pub(crate) static UNIFIED_MEMORY: AtomicBool = AtomicBool::new(false);

/// The memory a device's pool may take a share of: the card's own (`vram`), none on unified memory.
pub(crate) fn own_memory(vram: Option<u64>, unified: bool) -> Option<u64> {
    if unified { None } else { vram }
}

/// Device buffers held by the renderer (bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuMemory {
    /// Every buffer that exists (in use + retired + pooled).
    pub allocated: u64,
    /// Of which recycled buffers waiting in the free pool.
    pub pooled: u64,
    /// Of which buffers dropped since their thread's last submit (pooled at its next submit).
    pub retired: u64,
    /// The most that existed at once since [`crate::reset_memory_peak`].
    pub peak: u64,
}

pub(crate) fn memory() -> GpuMemory {
    GpuMemory {
        allocated: ALLOCATED.load(Ordering::Relaxed),
        pooled: POOLED.load(Ordering::Relaxed),
        retired: RETIRED_BYTES.load(Ordering::Relaxed),
        peak: PEAK.load(Ordering::Relaxed),
    }
}

pub struct Gpu {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub info: wgpu::AdapterInfo,
    kernels: HashMap<&'static str, Kernel>,
    /// An unused binding's placeholder, one per binding slot.
    dummy: Vec<wgpu::Buffer>,
    /// Recycled buffers (see [`Buf`]).
    free: std::sync::Mutex<Vec<Tracked>>,
    /// Recycled staging buffers of uploads and readbacks ([`Staging`]).
    staging: Staging,
    /// Largest storage buffer the device accepts (bytes).
    pub max_buffer: u64,
    /// Most workgroups a dispatch may name along one axis (65,535 on Metal, DX12 and Mesa): [`Gpu::run`] refuses more.
    max_groups: u32,
    /// Which device this is: each one created in the process gets the next number, so buffers and
    /// cached stages of a device that was replaced are told apart.
    pub generation: u64,
    /// The adapter's own memory (bytes), when its backend tells ([`lcc_gpumem::adapter_memory`]).
    pub vram: Option<u64>,
    /// This device is lost: wgpu's `poll` panics from then on, so [`Gpu::poll`] stops calling it.
    /// Other failures leave the device usable for releasing its buffers.
    lost: Arc<AtomicBool>,
    /// The first error this device raised outside a render's error scopes (on another thread, or after the render's
    /// scopes were popped), as the uncaptured-error handler saw it: such a render's picture can't be trusted
    /// ([`Gpu::has_device_error`]). This device's own record, so a second card's error never discards this card's render.
    device_error: Arc<std::sync::Mutex<Option<String>>>,
    /// The device is the window's (eframe's): renders can hand it textures to draw directly.
    pub window: bool,
}

/// `const NAME = array<vec3<f32>, 3>(row, row, row);` for a 3 x 3 matrix.
fn mat3_const(name: &str, m: &[[f32; 3]; 3]) -> String {
    let rows: Vec<String> = m.iter().map(|r| format!("vec3<f32>({:?}, {:?}, {:?})", r[0], r[1], r[2])).collect();
    format!("const {name} = array<vec3<f32>, 3>({});\n", rows.join(", "))
}

/// `const NAME = vec2<f32>(a, b);`: a pair of the CPU's numbers (the two edges of a smoothstep, as a rule).
fn vec2_const(name: &str, v: [f32; 2]) -> String {
    format!("const {name} = vec2<f32>({:?}, {:?});\n", v[0], v[1])
}

/// `const NAME = vec4<f32>(a, b, c, d);`
fn vec4_const(name: &str, v: [f32; 4]) -> String {
    format!("const {name} = vec4<f32>({:?}, {:?}, {:?}, {:?});\n", v[0], v[1], v[2], v[3])
}

/// WGSL constants shared by every module (generated from the CPU pipeline's values).
fn constants() -> String {
    use lcc_pipeline::finish::{GRAIN_HASH, MASK_SUMS, MASK_TERMS, MASK_TONE, SRGB_LUT_N};
    use lcc_pipeline::tone::{CHROMA_N, LUT_MAX_EV, LUT_MIN_EV, LUT_N, RGB_CONTRAST_N};
    // Same bits on every GPU (#1938): compilers fuse multiply-adds differently per card (Blackwell vs Ada), so exports
    // differed. This constant asks the translator (`vendor/naga`) to leave float math unfused and dot products in a
    // fixed order.
    let mut s = String::from("const NO_CONTRACTION: bool = true;\n");
    let [to_lms, from_lms, to_lab, from_lab] = lcc_color::perceptual::oklab_matrices();
    for (name, m) in [("OK_TO_LMS", to_lms), ("OK_FROM_LMS", from_lms), ("OK_TO_LAB", to_lab), ("OK_FROM_LAB", from_lab)] {
        s += &mat3_const(name, &m);
    }
    // the base curve's per-channel share (`ToneMap::colour`) runs in linear Rec.709: BT.2087 matrices and the process-V10
    // wide curve space's gamma (`finish::CURVE_SPACE_GAMMA`), one source with the CPU's
    for (name, m) in [("TO_709", lcc_pipeline::tone::TO_709), ("FROM_709", lcc_pipeline::tone::FROM_709)] {
        s += &mat3_const(name, &m);
    }
    s += &format!("const CURVE_SPACE_GAMMA: f32 = {:?};\n", lcc_pipeline::finish::CURVE_SPACE_GAMMA);
    // mid grey (`tone::GREY`), the hue clip's fade (`finish::hue_fade`) and the colour map's chroma fade (`colour_map`): the
    // CPU's numbers, read by `common.wgsl` and the finish kernel by name
    s += &format!(
        "const GREY: f32 = {:?};\nconst HUE_FADE_FROM: f32 = {:?};\nconst HUE_FADE_EV: f32 = {:?};\n",
        lcc_pipeline::tone::GREY,
        lcc_pipeline::finish::HUE_FADE_FROM,
        lcc_pipeline::finish::HUE_FADE_EV
    );
    s += &vec2_const("COLOUR_MAP_FADE", [lcc_pipeline::colour_map::FADE_FROM, lcc_pipeline::colour_map::FADE_TO]);
    s += &format!(
        "const TONE_MIN_EV: f32 = {LUT_MIN_EV:?};\nconst TONE_MAX_EV: f32 = {LUT_MAX_EV:?};\nconst TONE_N: u32 = {LUT_N}u;\nconst CHROMA_N: u32 = {CHROMA_N}u;\nconst RGB_CONTRAST_N: u32 = {RGB_CONTRAST_N}u;\n"
    );
    s += &format!("const TONE_MIN_GAIN: f32 = {:?};\n", 2f32.powf(LUT_MIN_EV));
    let b = lcc_pipeline::geometry::BLANK;
    s += &format!("const BLANK_R: f32 = {:?};\nconst BLANK_G: f32 = {:?};\nconst BLANK_B: f32 = {:?};\n", b[0], b[1], b[2]);
    s += &format!(
        "const SRGB_N: u32 = {SRGB_LUT_N}u;\nconst CURVE_N: u32 = {}u;\nconst MASK_TERMS: u32 = {MASK_TERMS}u;\nconst MASK_SUMS: u32 = {MASK_SUMS}u;\nconst MASK_TONE: u32 = {MASK_TONE}u;\nconst MASK_RECOLOR: u32 = {}u;\n",
        crate::params::CURVE_N,
        lcc_pipeline::finish::MASK_RECOLOR
    );
    // Recolor's constants (`lcc_pipeline::recolor`), shared with the kernel's `recolor_one`
    use lcc_pipeline::recolor::{DARK_FADE, GREY_CHROMA, HUE_ONLY_CHROMA, LIGHT_FADE, MAX_CHROMA_RATIO, MAX_HUE_OFFSET, MIN_CHROMA, MIN_REF_L};
    s += &vec2_const("GREY_CHROMA", GREY_CHROMA);
    s += &vec2_const("MIN_CHROMA", MIN_CHROMA);
    s += &vec4_const("HUE_ONLY", HUE_ONLY_CHROMA);
    s += &vec2_const("DARK_FADE", DARK_FADE);
    s += &vec2_const("LIGHT_FADE", LIGHT_FADE);
    s += &format!(
        "const MAX_CHROMA_RATIO: f32 = {MAX_CHROMA_RATIO:?};\nconst MAX_HUE_OFFSET: f32 = {MAX_HUE_OFFSET:?};\nconst MIN_REF_L: f32 = {MIN_REF_L:?};\n"
    );
    s += &format!("const POINT_WORDS: u32 = {}u;\n", lcc_pipeline::colorops::POINT_WORDS);
    // the HSL curves' table length and Smooth Skin's face limit: one source with the CPU's (`HslK`, the settings' limit)
    s += &format!("const HSL_N: u32 = {}u;\nconst SKIN_FACES: u32 = {}u;\n", lcc_pipeline::colorops::HSL_LUT_N, lcc_develop::MAX_SKIN_FACES);
    // Smooth Skin's combine numbers (`skin::SHINE_RAMP` and the others), shared with the kernel's `skin_combine`
    {
        use lcc_pipeline::skin::{AMOUNT_COLOUR, MIN_BAND_WEIGHT, SHINE_COLOUR, SHINE_RAMP};
        s += &format!(
            "const SKIN_SHINE_RAMP: f32 = {SHINE_RAMP:?};\nconst SKIN_SHINE_COLOUR: f32 = {SHINE_COLOUR:?};\nconst SKIN_AMOUNT_COLOUR: f32 = {AMOUNT_COLOUR:?};\nconst SKIN_MIN_BAND_WEIGHT: f32 = {MIN_BAND_WEIGHT:?};\n"
        );
    }
    // the narrowest input domain a LUT has, as `Lut3d::apply` clamps it (the kernel's `lut_apply` does the same)
    s += &format!("const LUT_MIN_SPAN: f32 = {:?};\n", lcc_pipeline::lut::MIN_DOMAIN_SPAN);
    s += &format!("const LOCAL_POINT_WORDS: u32 = {}u;\n", crate::params::LOCAL_POINT_WORDS);
    s += &format!("const LOCAL_POINT_SAMPLES: u32 = {}u;\n", crate::params::LOCAL_POINT_SAMPLES);
    {
        use lcc_pipeline::mixer_measured::{HUES, NODES, SATS, VALS};
        s += &format!(
            "const MT_HUES: u32 = {HUES}u;\nconst MT_SATS: u32 = {SATS}u;\nconst MT_VALS: u32 = {VALS}u;\nconst MT_STEP: u32 = {}u;\n",
            1 + NODES * 3
        );
    }
    s += &format!("const EYE_WORDS: u32 = {}u;\n", lcc_pipeline::redeye::EYE_WORDS);
    // the fitted numbers of the red / pet eye, shared with `redeye::eye_pixel`
    {
        use lcc_pipeline::redeye::{CATCH_EDGE, CATCH_LEVEL, PET_BLACK, PET_DARKEN, PET_DISC, RED_DARKEN, RED_DISC, RED_GATE};
        s += &vec2_const("EYE_RED_DISC", RED_DISC);
        s += &vec2_const("EYE_PET_DISC", PET_DISC);
        s += &vec2_const("EYE_RED_GATE", RED_GATE);
        s += &vec2_const("EYE_CATCH_EDGE", CATCH_EDGE);
        s += &format!(
            "const EYE_PET_BLACK: f32 = {PET_BLACK:?};\nconst EYE_PET_DARKEN: f32 = {PET_DARKEN:?};\nconst EYE_RED_DARKEN: f32 = {RED_DARKEN:?};\nconst EYE_CATCH_LEVEL: f32 = {CATCH_LEVEL:?};\n"
        );
    }
    // defringe's decision numbers (`optics::defringe`), shared with the kernel's `fringe_apply`
    {
        use lcc_pipeline::optics::{DEFRINGE_CHROMA, DEFRINGE_EDGE, DEFRINGE_HUE_FEATHER};
        s += &vec2_const("DEFRINGE_EDGE", DEFRINGE_EDGE);
        s += &vec2_const("DEFRINGE_CHROMA", DEFRINGE_CHROMA);
        s += &format!("const DEFRINGE_FEATHER: f32 = {DEFRINGE_HUE_FEATHER:?};\n");
    }
    use lcc_pipeline::masks::{AUTO_LRC_CHROMA, AUTO_LRC_EV, AUTO_TOL_CHROMA, AUTO_TOL_EV};
    s += &format!("const AUTO_TOL_EV: f32 = {AUTO_TOL_EV:?};\nconst AUTO_TOL_CHROMA: f32 = {AUTO_TOL_CHROMA:?};\n");
    s += &format!("const NCAND: u32 = {}u;\n", lcc_pipeline::spots::candidates(1.0).len());
    // the spot score's rings (`spots::ring_stats`, `spots::score`): spokes x radii samples, and the inside's weight
    {
        use lcc_pipeline::spots::{RING_RADII, RING_SPOKES, SCORE_INSIDE_WEIGHT};
        s += &format!(
            "const RING_RADII: u32 = {RING_RADII}u;\nconst RING_N: u32 = {}u;\nconst SCORE_INSIDE_WEIGHT: f32 = {SCORE_INSIDE_WEIGHT:?};\n",
            RING_SPOKES * RING_RADII
        );
    }
    // the joint colour NR's own numbers (`nrc_joint`), read by the `nrcj` kernels by name
    {
        use lcc_pipeline::nrc_joint::{ALONE_REACH, BRAKE_REACH, COMPACT_FROM, COMPACT_SPAN, DISTANCE_ALLOWANCE, NOISE_FLOOR, PILOT_FADE};
        s += &format!("const NRCJ_NOISE_FLOOR: f32 = {:?};\nconst NRCJ_ALLOWANCE: f32 = {DISTANCE_ALLOWANCE:?};\n", NOISE_FLOOR as f32);
        s += &vec2_const("NRCJ_PILOT_FADE", [PILOT_FADE.0, PILOT_FADE.1]);
        s += &format!(
            "const NRCJ_ALONE_REACH: f32 = {ALONE_REACH:?};\nconst NRCJ_COMPACT_FROM: f32 = {COMPACT_FROM:?};\nconst NRCJ_COMPACT_SPAN: f32 = {COMPACT_SPAN:?};\nconst NRCJ_BRAKE_REACH: f32 = {BRAKE_REACH:?};\n"
        );
    }
    {
        use lcc_pipeline::spots::{GAIN_OWN_FLOOR, GAIN_RANGE, OUTSIDE_ALPHA, WEIGHT_FLOOR};
        s += &format!(
            "const SPOT_OUTSIDE_ALPHA: f32 = {OUTSIDE_ALPHA:?};\nconst SPOT_WEIGHT_FLOOR: f32 = {WEIGHT_FLOOR:?};\nconst SPOT_GAIN_FLOOR: f32 = {GAIN_OWN_FLOOR:?};\n"
        );
        s += &vec2_const("SPOT_GAIN_RANGE", GAIN_RANGE);
    }
    // where each word of the warp, spot, spot-score and skin-combine blocks lives (`layout`: the host's writers fill the
    // blocks by the same table)
    s += &crate::layout::wgsl();
    s += &format!(
        "const AUTO_LRC_EV0: f32 = {:?};\nconst AUTO_LRC_EV1: f32 = {:?};\nconst AUTO_LRC_CH0: f32 = {:?};\nconst AUTO_LRC_CH1: f32 = {:?};\n",
        AUTO_LRC_EV.0, AUTO_LRC_EV.1, AUTO_LRC_CHROMA.0, AUTO_LRC_CHROMA.1
    );
    s += &format!("const SHADOW_TINT_K: f32 = {:?};\n", lcc_pipeline::colorops::SHADOW_TINT);
    {
        use lcc_pipeline::split_v9::{SPLIT_CENTRE, SPLIT_ZONE_DL, SPLIT_ZONE_L0, SPLIT_ZONE_SH};
        s += &format!(
            "const SPLIT_L0: f32 = {SPLIT_ZONE_L0:?};
const SPLIT_DL: f32 = {SPLIT_ZONE_DL:?};
const SPLIT_CENTRE: f32 = {SPLIT_CENTRE:?};
const SPLIT_N: u32 = {}u;
",
            SPLIT_ZONE_SH.len()
        );
    }
    // value noise of processes V1–V6
    for (i, h) in GRAIN_HASH.iter().enumerate() {
        s += &format!("const GRAIN_VH{i}: u32 = {h}u;\n");
    }
    // the particle grain of process V7 (`lcc_pipeline::grain`)
    {
        use lcc_pipeline::grain::{CHANNEL_SALT, MAX_PER_CELL, MAX_REACH, MAX_SUB, P_MAX, P_MIN};
        for (i, h) in lcc_pipeline::grain::GRAIN_HASH.iter().enumerate() {
            s += &format!("const GRAIN_H{i}: u32 = {h}u;\n");
        }
        s += &format!(
            "const GRAIN_P_MIN: f32 = {P_MIN:?};\nconst GRAIN_P_MAX: f32 = {P_MAX:?};\nconst GRAIN_MAX_PER_CELL: u32 = {MAX_PER_CELL}u;\nconst GRAIN_MAX_SUB: u32 = {MAX_SUB}u;\nconst GRAIN_MAX_REACH: i32 = {MAX_REACH};\n"
        );
        let phases: Vec<String> = lcc_pipeline::grain::PHASES.iter().map(|p| format!("vec2<f32>({:?}, {:?})", p[0], p[1])).collect();
        // a switch, not an array: a private array shares naga's strided array type, which Vulkan's validation layer
        // refuses ("explicit layout in the Private storage class"), and a const array may not be indexed at run time
        s += "fn grain_phase(i: u32) -> vec2<f32> {\n    switch i {\n";
        for (i, ph) in phases.iter().enumerate().take(15) {
            s += &format!("        case {i}u: {{ return {ph}; }}\n");
        }
        s += &format!("        default: {{ return {}; }}\n    }}\n}}\n", phases.get(15).map(String::as_str).unwrap_or("vec2<f32>(0.0, 0.0)"));
        for (name, salt) in ["R", "G", "B"].iter().zip(CHANNEL_SALT) {
            s += &format!("const GRAIN_SALT_{name}: u32 = {salt}u;\n");
        }
    }
    for (name, idx) in crate::params::finish_fields() {
        s += &format!("const F_{name}: u32 = {idx}u;\n");
    }
    s += &median8_wgsl();
    s
}

/// `med8`: the joint colour NR's median of 8, generated from the CPU's sorting network
/// (`nrc_joint::MEDIAN8_NETWORK`, `MEDIAN8_MIDDLE`) on plain variables a to h (elements 0 to 7): a private array indexed in
/// a loop ends up in slow local memory on some GPUs, so the network is unrolled here rather than written by hand a
/// second time. Each comparator reads `let tN = min(X, Y); Y = max(X, Y); X = tN;`.
fn median8_wgsl() -> String {
    use lcc_pipeline::nrc_joint::{MEDIAN8_MIDDLE, MEDIAN8_NETWORK};
    let letter = |i: usize| ["a", "b", "c", "d", "e", "f", "g", "h"].get(i).copied().unwrap_or("a");
    let mut s = String::from("fn med8(v0: f32, v1: f32, v2: f32, v3: f32, v4: f32, v5: f32, v6: f32, v7: f32) -> f32 {\n");
    for (i, name) in ["a", "b", "c", "d", "e", "f", "g", "h"].iter().enumerate() {
        s += &format!("    var {name} = v{i};\n");
    }
    for (k, &(i, j)) in MEDIAN8_NETWORK.iter().enumerate() {
        let (x, y) = (letter(i), letter(j));
        s += &format!("    let t{k} = min({x}, {y});\n    {y} = max({x}, {y});\n    {x} = t{k};\n");
    }
    s += &format!("    return 0.5 * ({} + {});\n}}\n", letter(MEDIAN8_MIDDLE.0), letter(MEDIAN8_MIDDLE.1));
    s
}

fn module_source(m: &Module, consts: &str) -> String {
    let mut s = String::from(consts);
    s += "@group(0) @binding(0) var<storage, read> P: array<u32>;\n";
    for (i, (name, write, ty)) in m.bindings.iter().enumerate() {
        let access = if *write { "read_write" } else { "read" };
        s += &format!("@group(0) @binding({}) var<storage, {access}> {name}: array<{ty}>;\n", i + 1);
    }
    s += include_str!("wgsl/common.wgsl");
    s += m.src;
    s
}

/// A wgpu instance that loads only `backends`' drivers (`crate::backend`: never Vulkan on Windows
/// unless asked), with the DX12 shader compiler and validation flags the renderer needs.
pub(crate) fn instance(backends: wgpu::Backends) -> wgpu::Instance {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = backends;
    // DX12 shaders compile with FXC (issue #471)
    desc.backend_options = crate::backend::backend_options();
    // no indirect-call validation pipeline: Intel Metal fails to compile it (#250)
    desc.flags = crate::backend::instance_flags_from_env(desc.flags);
    crate::new_instance(desc)
}

/// Staging buffers kept between renders. Every render used to create its own: a buffer for each
/// upload plus the staging copy `queue.write_buffer` makes of it, and one for each readback. With
/// a 45 MP photo those are hundreds of MiB each, and NVIDIA's Vulkan driver holds a lock for the
/// whole process while it allocates or frees one (80-250 ms): the window's swapchain view and
/// submit waited behind it, and drags at 100 % stuttered on Vulkan but not on DX12 (2026-11-10).
#[derive(Default)]
struct Staging {
    /// For uploads ([`Gpu::upload`]), each with the submission that last copied out of it.
    up: std::sync::Mutex<Vec<(wgpu::Buffer, wgpu::SubmissionIndex)>>,
    /// For readbacks ([`Gpu::finish_and_read_parts`]), unmapped.
    down: std::sync::Mutex<Vec<wgpu::Buffer>>,
}

/// At most this many bytes of each kind of staging buffer are kept per device (host memory): two
/// uploads of a 45 MP photo's source (537 MB each) at once fit.
const STAGING_KEEP: u64 = 3 << 29;

/// The index of the smallest buffer in `bufs` (by `size`) that holds `want` bytes with at most
/// 25 % to spare.
fn best_fit<T>(bufs: &[T], want: u64, size: impl Fn(&T) -> u64) -> Option<usize> {
    bufs.iter().enumerate().filter(|(_, b)| size(b) >= want && size(b) <= want.saturating_add(want / 4)).min_by_key(|(_, b)| size(b)).map(|(i, _)| i)
}

/// Keep `buf` in `pool` unless that would hold more than [`STAGING_KEEP`] bytes.
fn keep_staging<T>(pool: &std::sync::Mutex<Vec<T>>, buf: T, size: impl Fn(&T) -> u64) {
    let mut p = pool.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let held: u64 = p.iter().map(&size).sum();
    if held.saturating_add(size(&buf)) <= STAGING_KEEP {
        p.push(buf);
    }
}

/// Why a device with `limits` on the card `name` can't be opened (too few storage buffers per shader stage), or `None`.
/// Both device-opening paths ([`Gpu::on_adapter`], [`Gpu::with_device`]) ask this, and it asks the one rule the cards
/// listing uses ([`crate::cards::too_few_storage_buffers`]), so listing "usable" and opening cannot disagree.
fn refuse_for_storage_buffers(name: &str, limits: &wgpu::Limits) -> Option<String> {
    crate::cards::too_few_storage_buffers(limits.max_storage_buffers_per_shader_stage).map(|why| format!("{name} has {why}"))
}

impl Gpu {
    /// Create a device on the best available adapter (no software fallback), or why there is none.
    pub fn new(backends: wgpu::Backends) -> Result<Gpu, crate::backend::CreateFailure> {
        let instance = instance(backends);
        // the card `<PREFIX>_GPU_ADAPTER` names, else the high-performance one
        let adapter = crate::backend::pick_adapter(&instance, backends)?;
        Ok(Gpu::on_adapter(&adapter)?)
    }

    /// Create a device on `adapter` (not a software one), or why it can't be.
    pub fn on_adapter(adapter: &wgpu::Adapter) -> Result<Gpu, String> {
        let info = adapter.get_info();
        if info.device_type == wgpu::DeviceType::Cpu && !crate::backend::software_forced() {
            log::info!("gpu: only a software adapter ({}), using the CPU pipeline", info.name);
            return Err(format!("software adapter ({}) skipped: the CPU pipeline is faster", info.name));
        }
        let mut limits = adapter.limits();
        if let Some(why) = refuse_for_storage_buffers(&info.name, &limits) {
            log::info!("gpu: {why}");
            return Err(why);
        }
        limits = capped(limits, limits_override());
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some(lcc_brand::BINARY),
            required_limits: limits.clone(),
            ..Default::default()
        }))
        .map_err(|e| format!("{}: device creation failed ({e})", info.name))?;
        let vram = lcc_gpumem::adapter_memory(adapter);
        Gpu::with_device(device, queue, info, limits, vram, false)
    }

    /// The renderer on the window's device ([`crate::adopt_window_device`]), within its limits
    /// lowered by `<PREFIX>_GPU_LIMITS` as a device of its own would be.
    pub fn adopt(device: wgpu::Device, queue: wgpu::Queue, info: wgpu::AdapterInfo, vram: Option<u64>) -> Result<Gpu, String> {
        Gpu::adopt_capped(device, queue, info, vram, limits_override())
    }

    /// [`Gpu::adopt`] with the limits override given (`<PREFIX>_GPU_LIMITS`, parsed).
    fn adopt_capped(
        device: wgpu::Device,
        queue: wgpu::Queue,
        info: wgpu::AdapterInfo,
        vram: Option<u64>,
        cap: Option<(u64, u64)>,
    ) -> Result<Gpu, String> {
        let limits = capped(device.limits(), cap);
        Gpu::with_device(device, queue, info, limits, vram, true)
    }

    /// The renderer on an existing device: the window's (`window`, see [`crate::adopt_window_device`])
    /// or one [`Gpu::new`] created with `limits`. Builds the kernels (~0.4–2 s: not on the UI thread).
    pub fn with_device(
        device: wgpu::Device,
        queue: wgpu::Queue,
        info: wgpu::AdapterInfo,
        limits: wgpu::Limits,
        vram: Option<u64>,
        window: bool,
    ) -> Result<Gpu, String> {
        if let Some(why) = refuse_for_storage_buffers(&info.name, &limits) {
            return Err(why);
        }
        let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        let lost = Arc::new(AtomicBool::new(false));
        let device_error = Arc::new(std::sync::Mutex::new(None));
        // Errors outside a render's error scopes (see `ErrorScopes`): log, and replace the device,
        // unless it is the window's own surface failing on the window's device (adapted from upstream #4032).
        let recorded = device_error.clone();
        device.on_uncaptured_error(std::sync::Arc::new(move |e| {
            let text = e.to_string();
            if stops_renderer(window, &text) {
                log::error!("gpu: {text}");
                record_device_error(&recorded, &text);
                crate::mark_broken(generation, &format!("device error: {text}"));
            } else {
                log::warn!("gpu: the window's surface: {text}");
            }
        }));
        // wgpu reports a lost device (driver reset, GPU hang, watchdog) only here — never as an
        // error — so without this callback a lost device went unnoticed. (A device dropped after
        // it was replaced reports `Destroyed`: not a failure.)
        let flag = lost.clone();
        let lost_recorded = device_error.clone();
        device.set_device_lost_callback(move |reason, msg| {
            flag.store(true, Ordering::Relaxed);
            if reason == wgpu::DeviceLostReason::Destroyed {
                return;
            }
            record_device_error(&lost_recorded, &format!("device lost ({reason:?}): {msg}"));
            log::error!("gpu: device lost ({reason:?}): {msg}");
            crate::mark_broken(generation, &format!("device lost ({reason:?}): {msg}"));
        });
        let started = std::time::Instant::now();
        // WARP, DX12's software adapter, goes wrong on the finish kernel in one piece (#2550)
        let warp = info.device_type == wgpu::DeviceType::Cpu && info.backend == wgpu::Backend::Dx12;
        let kernels = match build_kernels(&device, warp) {
            Ok(kernels) => kernels,
            Err(e) => {
                log::error!("gpu: kernels failed to build on {}: {e}", info.name);
                return Err(format!("{}: kernels failed to build ({e})", info.name));
            }
        };
        let build_ms = started.elapsed().as_millis();
        // one placeholder per binding slot: a kernel may leave a read-only and a read-write
        // binding unused, and one buffer can't be both in a dispatch
        let nbuf = kernels.values().map(|k| k.nbuf).max().unwrap_or(0);
        let dummy = (0..nbuf)
            .map(|_| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("dummy"),
                    size: 16,
                    usage: wgpu::BufferUsages::STORAGE,
                    mapped_at_creation: false,
                })
            })
            .collect();
        let max_buffer = limits.max_storage_buffer_binding_size.min(limits.max_buffer_size);
        log::info!(
            "gpu: {} ({:?}), {} kernels in {build_ms} ms, buffers ≤ {} MiB{}",
            info.name,
            info.backend,
            kernels.len(),
            max_buffer >> 20,
            if window { ", the window's device" } else { "" }
        );
        Ok(Gpu {
            device,
            queue,
            info,
            kernels,
            dummy,
            free: Default::default(),
            staging: Staging::default(),
            max_buffer,
            max_groups: limits.max_compute_workgroups_per_dimension,
            generation,
            vram,
            lost,
            device_error,
            window,
        })
    }

    /// A buffer of `len` 32-bit values with undefined contents (a recycled one when possible).
    ///
    /// A buffer over the device limit fails the render ([`FailKind::Limit`]) instead of raising a
    /// validation error: the caller gets a placeholder and the render is redone on the CPU.
    pub fn buffer(&self, len: usize) -> Buf {
        let size = (len.max(1) * 4) as u64;
        if size > self.limit() {
            self.over_limit(size);
            return Buf { buf: Some(Tracked::new(self.placeholder(), self.generation)), len };
        }
        if simulated_oom() {
            fail(FailKind::OutOfMemory, "out of device memory (simulated)".into());
            return Buf { buf: Some(Tracked::new(self.placeholder(), self.generation)), len };
        }
        let recycled = {
            let mut f = self.free.lock().unwrap_or_else(|e| e.into_inner());
            // the smallest pooled buffer that holds `size` with at most 25 % to spare: photos of
            // slightly different sizes reuse each other's buffers instead of piling up new ones
            let b = f
                .iter()
                .enumerate()
                .filter(|(_, b)| b.0.size() >= size && b.0.size() <= size + size / 4)
                .min_by_key(|(_, b)| b.0.size())
                .map(|(i, _)| i)
                .map(|i| f.swap_remove(i));
            if let Some(b) = &b {
                POOLED.fetch_sub(b.0.size(), Ordering::Relaxed);
            }
            b
        };
        let buf = match recycled {
            Some(b) => b,
            None => {
                let created = self.checked(size, || {
                    self.device.create_buffer(&wgpu::BufferDescriptor {
                        label: None,
                        size,
                        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    })
                });
                Tracked::new(created.unwrap_or_else(|| self.placeholder()), self.generation)
            }
        };
        Buf { buf: Some(buf), len }
    }

    /// Submit command buffers, then make the buffers this thread dropped before reusable.
    /// Returns the submission, to wait for it alone ([`Gpu::finish_and_read`]).
    pub fn submit(&self, cmds: impl IntoIterator<Item = wgpu::CommandBuffer>) -> wgpu::SubmissionIndex {
        let index = self.queue.submit(cmds);
        crate::busy::submitted(&self.queue);
        let retired = take_retired();
        self.pool(retired);
        index
    }

    /// Put reusable buffers into the free pool (trimmed to its limit).
    fn pool(&self, bufs: impl IntoIterator<Item = Tracked>) {
        let mut added = false;
        {
            let mut f = self.free.lock().unwrap_or_else(|e| e.into_inner());
            // (buffers of a device this one replaced are freed instead)
            for b in bufs.into_iter().filter(|b| b.1 == self.generation) {
                POOLED.fetch_add(b.0.size(), Ordering::Relaxed);
                f.push(b);
                added = true;
            }
        }
        if added {
            self.trim(self.pool_limit());
        }
    }

    /// The most bytes this device keeps pooled while it works ([`pool_limit`]): the app's limit,
    /// and on a card with memory of its own a share of that too (never on unified memory: [`UNIFIED_MEMORY`]).
    pub fn pool_limit(&self) -> u64 {
        let own = own_memory(self.vram, UNIFIED_MEMORY.load(Ordering::Relaxed));
        pool_limit(POOL_LIMIT.load(Ordering::Relaxed), own, POOL_VRAM_SHARE.load(Ordering::Relaxed))
    }

    /// Free pooled buffers (oldest first) until at most `keep` bytes stay pooled; emptying the pool
    /// (`keep` 0: idle, or the device replaced) frees the staging buffers kept for uploads and
    /// readbacks too ([`Staging`]). (Every submission trims to the pool's limit: those keep them.)
    pub fn trim(&self, keep: u64) {
        let staged = keep == 0 && {
            let up = std::mem::take(&mut *self.staging.up.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
            let down = std::mem::take(&mut *self.staging.down.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
            !up.is_empty() || !down.is_empty()
        };
        let mut f = self.free.lock().unwrap_or_else(|e| e.into_inner());
        let mut total: u64 = f.iter().map(|b| b.0.size()).sum();
        let mut dropped = Vec::new();
        while total > keep && !f.is_empty() {
            let b = f.remove(0);
            total -= b.0.size();
            POOLED.fetch_sub(b.0.size(), Ordering::Relaxed);
            dropped.push(b);
        }
        drop(f);
        if !dropped.is_empty() || staged {
            drop(dropped);
            // let wgpu release the memory now rather than at its next maintenance
            let _ = self.poll(wgpu::PollType::Poll);
        }
    }

    /// Whether this device has been lost (the device-lost callback or a poll that panicked set it): the device of a
    /// render, not whichever the process uses for editing.
    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }

    /// Whether this device raised an error outside a render's error scopes, or was lost (the callbacks record both): a
    /// render that ran on it meanwhile is not to be trusted. Per device (a second card's error says nothing of this one),
    /// and, unlike [`crate::unavailable_reason`], not the editing slot's state.
    pub fn has_device_error(&self) -> bool {
        self.device_error().is_some()
    }

    /// The first error this device raised or lost it by, as its own handlers recorded it.
    pub fn device_error(&self) -> Option<String> {
        self.device_error.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// Process finished GPU work: `device.poll`, with its failure typed ([`PollFailure`]). Never panics (#1858): once a
    /// device is lost, wgpu 30 panics in `poll` rather than returning an error (a device error is
    /// not a `PollError`), and the buffer pool polls from destructors ([`Gpu::trim`]), where a
    /// second panic while a failed render unwinds aborts the process. A lost device is not polled
    /// again; a poll that panics counts as a lost device too (whatever its text says: [`poll_panic`]) and stops the GPU.
    pub(crate) fn poll(&self, t: wgpu::PollType) -> Result<wgpu::PollStatus, PollFailure> {
        if self.lost.load(Ordering::Relaxed) {
            return Err(PollFailure::Lost("the device is lost".into()));
        }
        let polled = poll_device(&self.device, t);
        if let Err(PollFailure::Lost(why)) = &polled {
            self.lost.store(true, Ordering::Relaxed);
            record_device_error(&self.device_error, why);
            crate::mark_broken(self.generation, "device lost: Device::poll failed");
        }
        polled
    }

    /// Upload 32-bit values.
    pub fn upload<T: bytemuck::Pod>(&self, data: &[T]) -> Buf {
        let bytes: &[u8] = bytemuck::cast_slice(data);
        let len = bytes.len() / 4;
        // A failed render runs no further GPU work (the render is redone on the CPU): staging the
        // bytes would only queue a copy for a submission nobody needs, so the caller gets the
        // placeholder with the requested length instead.
        if failed() {
            return Buf { buf: Some(Tracked::new(self.placeholder(), self.generation)), len };
        }
        if bytes.is_empty() {
            return self.buffer(1);
        }
        if bytes.len() as u64 > self.limit() {
            self.over_limit(bytes.len() as u64);
            return Buf { buf: Some(Tracked::new(self.placeholder(), self.generation)), len };
        }
        // a recycled buffer when there is one (out of memory: the placeholder, failure recorded)
        let size = (bytes.len() as u64).next_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT);
        let mut dst = self.buffer((size / 4) as usize);
        dst.len = len;
        if dst.raw().size() < size {
            return dst;
        }
        // the copy is of whole 4-byte words
        let padded;
        let bytes = if bytes.len() as u64 == size {
            bytes
        } else {
            let mut p = bytes.to_vec();
            p.resize(size as usize, 0);
            padded = p;
            &padded
        };
        if !self.write_staged(dst.raw(), bytes) {
            self.queue.write_buffer(dst.raw(), 0, bytes);
        }
        dst
    }

    /// Copy `bytes` (a multiple of 4) into `dst` through a recycled staging buffer ([`Staging`]),
    /// submitted at once: it runs before any later submission that reads `dst`. `false` when no
    /// staging buffer could be had (the caller writes through the queue instead).
    fn write_staged(&self, dst: &wgpu::Buffer, bytes: &[u8]) -> bool {
        let size = bytes.len() as u64;
        let reused = {
            let mut p = self.staging.up.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            best_fit(&p, size, |b| b.0.size()).map(|i| p.swap_remove(i))
        };
        let staging = match reused {
            Some((b, last)) => {
                // mapped again once the GPU has copied out of it
                if self.poll(wgpu::PollType::Wait { submission_index: Some(last), timeout: Some(READBACK_TIMEOUT) }).is_err() {
                    return false;
                }
                let (tx, rx) = std::sync::mpsc::channel();
                let answer = answers_maps();
                b.slice(..size).map_async(wgpu::MapMode::Write, move |r| {
                    if answer {
                        let _ = tx.send(r);
                    }
                });
                let started = std::time::Instant::now();
                loop {
                    if self.poll(wgpu::PollType::Poll).is_err() {
                        return false;
                    }
                    match rx.recv_timeout(std::time::Duration::from_millis(1)) {
                        Ok(Ok(())) => break,
                        Ok(Err(_)) => return false,
                        // dropped unanswered (see `mapped`): the mapping is there, or the view below fails
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(_) if started.elapsed() < MAP_WAIT => {}
                        Err(_) => return false,
                    }
                }
                b
            }
            None => {
                let created = self.checked(size, || {
                    self.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("upload"),
                        size,
                        usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
                        mapped_at_creation: true,
                    })
                });
                let Some(b) = created else { return false };
                b
            }
        };
        match staging.slice(..size).get_mapped_range_mut() {
            Ok(mut view) => view.copy_from_slice(bytes),
            Err(_) => return false,
        }
        staging.unmap();
        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("upload") });
        enc.copy_buffer_to_buffer(&staging, 0, dst, 0, size);
        // straight to the queue, not `Gpu::submit`: that also pools the buffers this thread dropped
        // since its last submission, which an encoder not yet submitted may still use
        let index = self.queue.submit([enc.finish()]);
        crate::busy::submitted(&self.queue);
        keep_staging(&self.staging.up, (staging, index), |b| b.0.size());
        true
    }

    /// Create a buffer, or record [`FailKind::OutOfMemory`] and return `None` when the device has
    /// no memory for it. wgpu hands back an invalid buffer on out of memory; caught here, it never
    /// reaches the free pool or the shared source, where another thread's render would pick it up
    /// and fail with "Buffer is invalid", a validation error that retired the GPU (upstream #1764).
    fn checked(&self, size: u64, create: impl FnOnce() -> wgpu::Buffer) -> Option<wgpu::Buffer> {
        if simulated_oom() {
            fail(FailKind::OutOfMemory, "out of device memory (simulated)".into());
            return None;
        }
        let scope = self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let buf = create();
        match pollster::block_on(scope.pop()) {
            None => Some(buf),
            Some(e) => {
                fail(FailKind::OutOfMemory, format!("out of device memory for a {} MiB buffer: {e}", size.div_ceil(1 << 20)));
                None
            }
        }
    }

    fn over_limit(&self, size: u64) {
        fail(
            FailKind::Limit,
            format!("a {} MiB buffer exceeds the device's {} MiB storage-buffer limit", size.div_ceil(1 << 20), self.limit() >> 20),
        );
    }

    /// Stands in for a buffer that could not be created (the render has failed already).
    fn placeholder(&self) -> wgpu::Buffer {
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("placeholder"),
            size: 16,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    /// Whether a buffer of `len` 32-bit values fits the device limits.
    pub fn fits(&self, len: usize) -> bool {
        (len as u64) * 4 <= self.limit()
    }

    /// Largest buffer a render may use (bytes): the device limit, or a lower one set for the
    /// render on this thread ([`LimitOverride`]).
    pub fn limit(&self) -> u64 {
        LIMIT.try_with(|l| l.get()).ok().flatten().map_or(self.max_buffer, |l| l.min(self.max_buffer))
    }

    pub fn encoder(&self) -> wgpu::CommandEncoder {
        self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None })
    }

    /// Whether the finish stage runs as `finish_a`, `finish_a2`, `finish_b` instead of `main` (WARP, #2550).
    pub(crate) fn split_finish(&self) -> bool {
        self.kernels.contains_key("finish_a")
    }

    /// Record kernel `name` with parameters `p` over buffers `bufs` (None = unused binding).
    pub fn run(&self, enc: &mut wgpu::CommandEncoder, name: &str, p: &[u32], bufs: &[Option<&Buf>], groups: [u32; 3]) {
        if failed() {
            return; // the render is redone on the CPU: don't spend the GPU on it
        }
        // A dispatch over the device's limit is a validation error, which a render takes for a failed device (and
        // retires it): an image of a million pixels on one side is a Limit for this render, as an oversized buffer is.
        let groups = match Groups::new(self.max_groups, name, groups) {
            Ok(g) => g,
            Err(why) => {
                fail(FailKind::Limit, why);
                return;
            }
        };
        let Some(k) = self.kernels.get(name) else {
            // a kernel name typo: fail this render over to the CPU instead of crashing
            fail(FailKind::Caller, format!("unknown kernel {name}"));
            return;
        };
        if bufs.len() != k.nbuf {
            // a caller/kernel mismatch would bind the wrong buffers: fail this render over to the
            // CPU instead of crashing
            fail(FailKind::Caller, format!("{name}: binding count {} != {}", bufs.len(), k.nbuf));
            return;
        }
        let params = crate::upload::buffer_init(
            &self.device,
            &self.queue,
            None,
            bytemuck::cast_slice(if p.is_empty() { &[0u32] } else { p }),
            wgpu::BufferUsages::STORAGE,
        );
        let mut entries = vec![wgpu::BindGroupEntry { binding: 0, resource: params.as_entire_binding() }];
        for (i, b) in bufs.iter().enumerate() {
            let Some(buf) = b.map(|b| b.raw()).or_else(|| self.dummy.get(i)) else {
                fail(FailKind::Caller, format!("{name}: no placeholder for binding {i}"));
                return;
            };
            entries.push(wgpu::BindGroupEntry { binding: i as u32 + 1, resource: buf.as_entire_binding() });
        }
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &k.layout, entries: &entries });
        let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some(name), timestamp_writes: None });
        pass.set_pipeline(&k.pipeline);
        pass.set_bind_group(0, &bg, &[]);
        groups.dispatch(&mut pass);
    }

    /// Submit `enc`, then read back the first `len` 32-bit values of `src`.
    ///
    /// A failed readback (device lost, map error, a poll error) fails the render ([`FailKind::Fatal`]: the device is
    /// replaced) and returns zeros, which the caller discards; a timeout is only a busy GPU and fails the render without
    /// the device. After an earlier failure in the same render nothing more is submitted. (A module's own device, whose
    /// waits go through [`wait_outcome`], is retired only when its poll says it is lost or panics; the render device is
    /// replaced for any wait failure but a timeout.)
    pub fn finish_and_read<T: bytemuck::Pod>(&self, enc: wgpu::CommandEncoder, src: &Buf, len: usize) -> Vec<T> {
        self.finish_and_read_parts(enc, src, &[len]).pop().unwrap_or_default()
    }

    /// [`Self::finish_and_read`] of consecutive parts of `src` (the first `lens[0]` values, the
    /// `lens[1]` after them, …), each into its own vector, with one submission and one mapping.
    pub fn finish_and_read_parts<T: bytemuck::Pod>(&self, mut enc: wgpu::CommandEncoder, src: &Buf, lens: &[usize]) -> Vec<Vec<T>> {
        // (lengths are in 32-bit values, as for `finish_and_read`; a part holds as many `T` as fit)
        let count = |l: usize| l.saturating_mul(4) / std::mem::size_of::<T>().max(1);
        // the parts' total, and its size in bytes, must be representable: a caller's sizes that are not fail the render
        // (the CPU redoes it; the device did nothing wrong), with no allocation sized by them
        let Some(len) = lens.iter().try_fold(0usize, |n, &l| n.checked_add(l)).filter(|n| n.checked_mul(4).is_some_and(|b| u64::try_from(b).is_ok()))
        else {
            fail(FailKind::Caller, format!("readback of {} parts does not fit in memory", lens.len()));
            return lens.iter().map(|_| Vec::new()).collect();
        };
        let zeros = || lens.iter().map(|&l| vec![<T as bytemuck::Zeroable>::zeroed(); count(l)]).collect::<Vec<_>>();
        if failed() {
            return zeros();
        }
        // a zero-length readback would issue a `copy_buffer_to_buffer` of size 0, which wgpu
        // rejects as an invalid copy: submit the (possibly staged) work untouched and return
        // zeros instead
        if len == 0 {
            self.submit([enc.finish()]);
            return zeros();
        }
        if len > src.len {
            // a caller bug would read past the buffer: fail this render over to the CPU
            fail(FailKind::Caller, format!("readback of {len} values from a buffer of {}", src.len));
            return zeros();
        }
        let size = (len * 4) as u64;
        // a recycled staging buffer ([`Staging`]); out of memory here is the render's failure, not
        // a broken readback
        let reused = {
            let mut p = self.staging.down.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            best_fit(&p, size, wgpu::Buffer::size).map(|i| p.swap_remove(i))
        };
        let staging = match reused {
            Some(b) => b,
            None => {
                let Some(b) = self.checked(size, || {
                    self.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("readback"),
                        size: size.max(4),
                        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    })
                }) else {
                    return zeros();
                };
                b
            }
        };
        enc.copy_buffer_to_buffer(src.raw(), 0, &staging, 0, size);
        let index = self.submit([enc.finish()]);
        let slice = staging.slice(..size);
        let (tx, rx) = std::sync::mpsc::channel();
        let answer = answers_maps();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            if answer {
                let _ = tx.send(r);
            }
        });
        let failed = |why: String| {
            fail(FailKind::Fatal, format!("readback failed: {why}"));
            zeros()
        };
        // A lost device makes the wait fail ([`Gpu::poll`] turns wgpu's panic into the error) and
        // the map callback never run: checking both keeps this from blocking forever (or handing
        // back an unwritten buffer as the image).
        // The wait is for this render's own submission: waiting for the whole queue (every other
        // render's work too) timed out when several exports shared the GPU, and turned it off.
        match self.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: Some(READBACK_TIMEOUT) }) {
            Ok(_) => {}
            // the GPU is busy, not broken: this render goes to the CPU, the GPU stays in use
            Err(PollFailure::Timeout) => {
                fail(FailKind::Busy, format!("the GPU did not finish within {} s (busy)", READBACK_TIMEOUT.as_secs()));
                return zeros();
            }
            Err(e) => return failed(e.to_string()),
        }
        // another thread's poll may be the one that runs the callback: allow it a moment
        let dropped = match mapped(rx.recv_timeout(std::time::Duration::from_secs(10))) {
            Mapped::Yes => false,
            Mapped::Dropped => true,
            Mapped::Failed(e) => return failed(e),
        };
        let data = match slice.get_mapped_range() {
            Ok(d) => d,
            // the answer was dropped and the buffer isn't mapped after all: this render only (the
            // device answered the wait, so it is not lost)
            Err(e) if dropped && !self.lost.load(Ordering::Relaxed) => {
                fail(FailKind::Busy, format!("the GPU's readback was dropped ({e:?}); this render only"));
                return zeros();
            }
            Err(e) => return failed(format!("{e:?}")),
        };
        let mut at = 0usize;
        let out = lens
            .iter()
            .map(|&l| {
                let end = l.checked_mul(4).and_then(|b| at.checked_add(b));
                let part = end.and_then(|e| data.get(at..e)).and_then(|b| bytemuck::try_cast_slice::<u8, T>(b).ok()).map(<[T]>::to_vec);
                at = end.unwrap_or(at);
                part.unwrap_or_else(|| {
                    // (cannot happen with the sizes above; if it did, zeros must not pass for samples: the render is redone)
                    fail(FailKind::Caller, format!("readback part of {l} values does not fit what was mapped"));
                    vec![<T as bytemuck::Zeroable>::zeroed(); count(l)]
                })
            })
            .collect();
        drop(data);
        staging.unmap();
        keep_staging(&self.staging.down, staging, wgpu::Buffer::size);
        out
    }
}

/// Longest wait for a render's GPU work: beyond it the render fails over to the CPU (drivers
/// normally reset a hung GPU much sooner).
const READBACK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Longest wait for a recycled upload buffer to be mapped again once the GPU is done with it.
const MAP_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// How the wait for a `map_async` callback ended.
#[derive(Debug, PartialEq, Eq)]
enum Mapped {
    Yes,
    /// The callback was dropped without being called. wgpu-core 30 does this when the window's
    /// surface is configured on the device while another thread submits work: `configure` waits for
    /// the GPU, collects every mapping that finished meanwhile, and when the queue is not empty
    /// after the wait it returns `GpuWaitTimeout` ("Failed to wait for GPU to come idle before
    /// reconfiguring the Surface") without calling them. The mappings themselves are done, so the
    /// buffer is read as usual. Taken for a lost device, it replaced the window's healthy device in
    /// the middle of a slider drag, and two devices then held the card's memory (2026-11-28).
    Dropped,
    Failed(String),
}

fn mapped(r: Result<Result<(), wgpu::BufferAsyncError>, std::sync::mpsc::RecvTimeoutError>) -> Mapped {
    match r {
        Ok(Ok(())) => Mapped::Yes,
        Ok(Err(e)) => Mapped::Failed(e.to_string()),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Mapped::Dropped,
        Err(e) => Mapped::Failed(format!("map callback: {e}")),
    }
}

#[cfg(test)]
thread_local! {
    /// Map callbacks on this thread drop their answer, as wgpu-core's surface configure does (see
    /// [`Mapped::Dropped`]).
    static DROPPED_MAP_ANSWERS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether map callbacks made on this thread send their answer (tests drop it).
fn answers_maps() -> bool {
    #[cfg(test)]
    {
        !DROPPED_MAP_ANSWERS.with(std::cell::Cell::get)
    }
    #[cfg(not(test))]
    {
        true
    }
}

/// `{ENV_PREFIX}_GPU_LIMITS`: lower the device limits, e.g. to reproduce a smaller adapter.
/// `webgpu` / `downlevel` = 128 MiB storage bindings and 256 MiB buffers (the WebGPU defaults),
/// `<n>` = n MiB storage bindings and 2n MiB buffers. Returns (binding bytes, buffer bytes).
fn limits_override() -> Option<(u64, u64)> {
    parse_limits(&lcc_brand::env("GPU_LIMITS")?)
}

/// The most bytes one buffer or storage binding may hold here: just under 4 GiB, on every backend.
///
/// wgpu's Metal backend passes each binding's length to the shader bounds checks as a 32-bit number, so the part
/// of a larger buffer past 4 GiB reads as out of bounds (zeros: a very large photo came out half blue). Keeping
/// every buffer under this size sends such a photo down the existing "too big for the GPU" path, which renders it
/// on the CPU. Idea from upstream #5090 (issue #5086); written here independently.
const MAX_INDEXABLE_BUFFER: u64 = u32::MAX as u64 + 1 - wgpu::COPY_BUFFER_ALIGNMENT;

/// `limits` lowered to [`MAX_INDEXABLE_BUFFER`] and to `cap` ([`limits_override`]: storage binding bytes, buffer
/// bytes).
fn capped(mut limits: wgpu::Limits, cap: Option<(u64, u64)>) -> wgpu::Limits {
    limits.max_buffer_size = limits.max_buffer_size.min(MAX_INDEXABLE_BUFFER);
    limits.max_storage_buffer_binding_size = limits.max_storage_buffer_binding_size.min(MAX_INDEXABLE_BUFFER);
    if let Some((binding, buffer)) = cap {
        limits.max_storage_buffer_binding_size = limits.max_storage_buffer_binding_size.min(binding);
        limits.max_buffer_size = limits.max_buffer_size.min(buffer);
        log::info!("gpu: {}: storage bindings ≤ {} MiB, buffers ≤ {} MiB", lcc_brand::env_var("GPU_LIMITS"), binding >> 20, buffer >> 20);
    }
    limits
}

/// See [`crate::read_texture`].
pub(crate) fn read_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    width: usize,
    height: usize,
) -> Result<lcc_raster::Rgba8, String> {
    if width == 0 || height == 0 {
        return Err("an empty texture".into());
    }
    let (Ok(w32), Ok(h32)) = (u32::try_from(width), u32::try_from(height)) else { return Err("texture too large".into()) };
    if w32 > texture.width() || h32 > texture.height() || texture.format() != wgpu::TextureFormat::Rgba8Unorm {
        return Err("not an 8-bit view texture of that size".into());
    }
    // texture copies take rows of a multiple of 256 bytes
    let stride = width.checked_mul(4).ok_or("texture too large")?.next_multiple_of(256);
    let size = stride.checked_mul(height).ok_or("texture too large")?;
    let (Ok(stride32), Ok(size64)) = (u32::try_from(stride), u64::try_from(size)) else { return Err("texture too large".into()) };
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("view readback"),
        size: size64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("view readback") });
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo { texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        wgpu::TexelCopyBufferInfo {
            buffer: &staging,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(stride32), rows_per_image: Some(h32) },
        },
        wgpu::Extent3d { width: w32, height: h32, depth_or_array_layers: 1 },
    );
    let submitted = queue.submit([enc.finish()]);
    if let Some(e) = pollster::block_on(scope.pop()) {
        return Err(format!("texture copy failed: {e}"));
    }
    let slice = staging.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    let answer = answers_maps();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        if answer {
            let _ = tx.send(r);
        }
    });
    // (the render path's wait: queued work ahead of the copy can take that long too)
    let wait = READBACK_TIMEOUT;
    // (for this copy's own submission, not the whole queue: exports sharing the device queue work ahead of it that this
    // wait would sit through; and never a panic on a lost device, as `Gpu::poll`)
    poll_device(device, wgpu::PollType::Wait { submission_index: Some(submitted), timeout: Some(wait) }).map_err(|e| e.to_string())?;
    if let Mapped::Failed(e) = mapped(rx.recv_timeout(wait)) {
        return Err(e);
    }
    let bytes = slice.get_mapped_range().map_err(|e| format!("{e:?}"))?;
    let mut data = Vec::with_capacity(width * height);
    for row in bytes.chunks(stride).take(height) {
        let row = row.get(..width * 4).ok_or("short readback row")?;
        data.extend(row.as_chunks::<4>().0.iter().copied());
    }
    drop(bytes);
    staging.unmap();
    if data.len() != width * height {
        return Err("incomplete readback".into());
    }
    Ok(lcc_raster::Rgba8 { width, height, data })
}

fn parse_limits(v: &str) -> Option<(u64, u64)> {
    let v = v.trim().to_ascii_lowercase();
    match v.as_str() {
        "" => None,
        "webgpu" | "downlevel" | "default" => {
            let d = wgpu::Limits::default();
            Some((d.max_storage_buffer_binding_size, d.max_buffer_size))
        }
        n => {
            let mb: u64 = n.trim_end_matches("mib").trim_end_matches("mb").trim().parse().ok()?;
            let b = mb.max(1).checked_mul(1 << 20)?;
            Some((b, b.checked_mul(2)?))
        }
    }
}

/// How a GPU render failed (it is then redone on the CPU).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FailKind {
    /// A buffer over the device limits: this render only.
    Limit,
    /// The device ran out of memory: this render only (the buffer pool is emptied).
    OutOfMemory,
    /// The image came back entirely black: redone on the CPU in case the GPU dropped work.
    Blank,
    /// The GPU took too long (busy with other work): this render only.
    Busy,
    /// A request the host itself got wrong (a readback longer than its buffer, sizes that overflow, a copy past a buffer, a
    /// kernel that does not exist, a binding count or a table of the wrong length): this render goes to the CPU, and the
    /// device, which did nothing wrong, is kept (and no recovery of [`crate::MAX_RECOVERIES`] is spent on a bug of ours).
    Caller,
    /// Device error or loss, readback failure, incomplete image: the device is replaced
    /// ([`crate::device`] recovers after a pause), the render redone on the CPU.
    Fatal,
}

#[derive(Clone, Debug)]
pub(crate) struct Failure {
    pub kind: FailKind,
    pub reason: String,
}

thread_local! {
    /// A lower buffer limit for the render on this thread (fault injection in tests).
    static LIMIT: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// Lowers [`Gpu::limit`] on this thread while it lives.
pub(crate) struct LimitOverride;

impl LimitOverride {
    pub fn new(bytes: u64) -> LimitOverride {
        LIMIT.with(|l| l.set(Some(bytes)));
        LimitOverride
    }
}

impl Drop for LimitOverride {
    fn drop(&mut self) {
        let _ = LIMIT.try_with(|l| l.set(None));
    }
}

thread_local! {
    /// Every allocation of the render on this thread finds the device out of memory (tests).
    static SIMULATED_OOM: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn simulated_oom() -> bool {
    SIMULATED_OOM.try_with(|c| c.get()).unwrap_or(false)
}

/// Makes allocations on this thread run out of device memory while it lives ([`crate::Fault::OutOfMemory`]).
pub(crate) struct SimulatedOom;

impl SimulatedOom {
    pub fn new() -> SimulatedOom {
        SIMULATED_OOM.with(|c| c.set(true));
        SimulatedOom
    }
}

impl Drop for SimulatedOom {
    fn drop(&mut self) {
        let _ = SIMULATED_OOM.try_with(|c| c.set(false));
    }
}

thread_local! {
    /// The first failure of the render running on this thread.
    static FAILURE: std::cell::RefCell<Option<Failure>> = const { std::cell::RefCell::new(None) };
}

/// Record a failure of the render running on this thread (the first one is kept).
pub(crate) fn fail(kind: FailKind, reason: String) {
    let _ = FAILURE.try_with(|f| {
        let mut f = f.borrow_mut();
        if f.is_none() {
            *f = Some(Failure { kind, reason });
        }
    });
}

/// Has the render on this thread failed?
pub(crate) fn failed() -> bool {
    FAILURE.try_with(|f| f.borrow().is_some()).unwrap_or(false)
}

/// The render's failure, clearing it.
pub(crate) fn take_failure() -> Option<Failure> {
    FAILURE.try_with(|f| f.borrow_mut().take()).ok().flatten()
}

/// wgpu error scopes around a render: out-of-memory, validation and internal errors raised by
/// this thread's calls are captured (instead of reaching the uncaptured-error handler) and fail
/// the render.
pub(crate) struct ErrorScopes([wgpu::ErrorScopeGuard; 3]);

impl ErrorScopes {
    pub fn push(g: &Gpu) -> ErrorScopes {
        ErrorScopes([
            g.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory),
            g.device.push_error_scope(wgpu::ErrorFilter::Validation),
            g.device.push_error_scope(wgpu::ErrorFilter::Internal),
        ])
    }

    /// Pop the scopes: the most telling error captured (out of memory first — an allocation
    /// failure makes later commands invalid too — then internal, then validation).
    pub fn pop(self) -> Option<Failure> {
        let [oom, validation, internal] = self.0;
        // scopes pop in reverse order of their creation
        let internal = pollster::block_on(internal.pop());
        let validation = pollster::block_on(validation.pop());
        let oom = pollster::block_on(oom.pop());
        if let Some(e) = oom {
            return Some(Failure { kind: FailKind::OutOfMemory, reason: format!("out of device memory: {e}") });
        }
        internal.or(validation).map(|e| Failure { kind: FailKind::Fatal, reason: format!("device error: {e}") })
    }
}

fn storage_entry(binding: u32, read_only: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only }, has_dynamic_offset: false, min_binding_size: None },
        count: None,
    }
}

/// Workgroups covering a `w × h` grid with `wg`-sized groups.
pub fn groups2(w: usize, h: usize, wg: [usize; 2]) -> [u32; 3] {
    // (saturating, not `as u32`: a grid of 2^32 groups is over every limit, not none)
    [sat_u32(w.div_ceil(wg[0]).max(1)), sat_u32(h.div_ceil(wg[1]).max(1)), 1]
}

/// Workgroups for a 1-D kernel of `n` threads (256 per group) on a 2-D grid (see `lin_index`).
pub fn groups1(n: usize) -> [u32; 3] {
    let g = n.div_ceil(256).max(1);
    let x = g.min(32768);
    [sat_u32(x), sat_u32(g.div_ceil(x)), 1]
}

/// Whether an uncaptured error on the renderer's device stops the GPU renderer. The renderer's own
/// work runs inside error scopes, so on the window's device ([`Gpu::adopt`]) an uncaptured error
/// naming a `Surface` is the window's swapchain: one failed `Surface::configure` (a resize or desktop
/// switch) leaves the device fine, and eframe configures it again. A device that is really gone is
/// reported by the device-lost callback.
///
/// The frame eframe draws right after such a failure is the window's too: egui-wgpu still draws at
/// the size it asked for, and wgpu rejects its scissor rectangle against the smaller surface it
/// kept ("Scissor Rect { … } is not contained in the render target", in egui-wgpu's encoder
/// labelled `encoder` and its `egui_*` resources). Taken for the renderer's failure, it replaced the
/// window's healthy device during a slider drag (reproduced with resizes while renders ran,
/// 2026-11-29).
pub(crate) fn stops_renderer(window: bool, error: &str) -> bool {
    !(window && window_frame_error(error))
}

/// Whether an uncaptured error is the window's own drawing: its surface, or egui-wgpu's frame.
fn window_frame_error(error: &str) -> bool {
    error.contains("Surface::") || error.contains("label = 'encoder'") || error.contains("set_scissor_rect") || error.contains("'egui")
}

#[cfg(test)]
mod tests {
    /// The listing and both device-opening paths share one storage-buffer rule and wording: at, just below and just
    /// above the limit, opening is refused exactly when the listing says "not usable", with the listing's reason.
    #[test]
    fn opening_a_device_follows_the_cards_listing_rule() {
        use crate::cards::{MIN_STORAGE_BUFFERS, too_few_storage_buffers};
        for storage in [0, MIN_STORAGE_BUFFERS - 1, MIN_STORAGE_BUFFERS, MIN_STORAGE_BUFFERS + 1, u32::MAX] {
            let limits = wgpu::Limits { max_storage_buffers_per_shader_stage: storage, ..wgpu::Limits::downlevel_defaults() };
            let open = super::refuse_for_storage_buffers("Card", &limits);
            let listed = too_few_storage_buffers(storage);
            assert_eq!(open.is_some(), listed.is_some(), "{storage}");
            if let (Some(open), Some(listed)) = (open, listed) {
                assert_eq!(open, format!("Card has {listed}"));
            }
        }
    }

    /// Neither device-opening path (`Gpu::on_adapter`, `Gpu::with_device`) compares the limit itself: both call
    /// `refuse_for_storage_buffers`. (A device can't be made here to run them, so the source is checked.)
    #[test]
    fn device_opening_paths_use_the_shared_storage_buffer_rule() {
        // a Windows checkout may hold CRLF line endings
        let source = include_str!("ctx.rs").replace("\r\n", "\n");
        let production = source.split("#[cfg(test)]\nmod tests").next().unwrap_or(&source);
        assert_eq!(production.matches("refuse_for_storage_buffers(&info.name").count(), 2, "both paths ask the shared rule");
        assert!(!production.contains("max_storage_buffers_per_shader_stage <"), "no private comparison of the limit");
    }

    /// #1938: develop kernels reach the driver with every float op marked `NoContraction` and no built-in sum of
    /// products; a naga upgrade losing the `vendor/naga` patch fails here (needs no GPU).
    #[test]
    fn develop_kernels_ask_for_unfused_math() {
        use naga::back::spv;
        // SPIR-V opcodes: float arithmetic; and instructions the driver fuses itself (matrix products, dot, float rem)
        const ARITHMETIC: [u32; 7] = [127, 129, 131, 133, 136, 142, 143];
        const SUMS: [u32; 5] = [140, 144, 145, 146, 148];
        const DECORATE: u32 = 71;
        const NO_CONTRACTION: u32 = 42;
        let consts = super::constants();
        let probe = "@compute @workgroup_size(1) fn probe() {
            var m = mat3x3<f32>(); var v = vec3<f32>(f32(P[0]));
            v = m * v + v * m + vec3<f32>(dot(v, v) + length(v) + distance(v, v));
            m = m * m;
            v = v % vec3<f32>(3.0);
        }";
        let mut sources: Vec<String> = super::MODULES.iter().map(|m| super::module_source(m, &consts)).collect();
        sources.push(format!(
            "{consts}@group(0) @binding(0) var<storage, read> P: array<u32>;
{probe}"
        ));
        let mut seen = 0usize;
        for (i, source) in sources.iter().enumerate() {
            let module = naga::front::wgsl::parse_str(source).unwrap();
            let info = naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all()).validate(&module).unwrap();
            let words = spv::write_vec(&module, &info, &spv::Options::default(), None).unwrap();
            let (mut marked, mut results) = (std::collections::HashSet::new(), Vec::new());
            let mut at = 5; // past the header
            while at < words.len() {
                let (op, len) = (words[at] & 0xffff, (words[at] >> 16) as usize);
                assert!(len > 0, "kernel module {i}: malformed SPIR-V");
                assert!(!SUMS.contains(&op), "kernel module {i}: the driver orders the sum in instruction {op}");
                if op == DECORATE && words[at + 2] == NO_CONTRACTION {
                    marked.insert(words[at + 1]);
                } else if ARITHMETIC.contains(&op) {
                    results.push(words[at + 2]);
                }
                at += len;
            }
            seen += results.len();
            let loose = results.iter().filter(|id| !marked.contains(id)).count();
            assert_eq!(loose, 0, "kernel module {i}: float operations the driver may fuse");
        }
        assert!(seen > 100, "only {seen} float operations found");
    }

    /// On the window's device, the window's surface failing to configure is logged, not a reason to stop the GPU
    /// renderer; any other uncaptured error still stops it, and on a device of the renderer's own every one does.
    #[test]
    fn only_the_window_surface_failing_leaves_the_renderer_on_the_gpu() {
        let surface =
            "Validation Error\n\nCaused by:\n  In Surface::configure\n    Failed to wait for GPU to come idle before reconfiguring the Surface";
        assert!(!super::stops_renderer(true, surface));
        assert!(super::stops_renderer(false, surface));
        assert!(super::stops_renderer(true, "Validation Error\n  In Queue::submit\n    Buffer is destroyed"));
    }

    /// The frame egui draws right after a failed `Surface::configure` (at the old size) is the
    /// window's error too, on the window's device only (seen 2026-11-29: it replaced the device).
    #[test]
    fn the_window_frame_after_a_failed_configure_leaves_the_renderer_on_the_gpu() {
        let scissor = "Validation Error\n\nCaused by:\n  In a CommandEncoder, label = 'encoder'\n    In a set_scissor_rect command\n      Scissor Rect { x: 0, y: 0, w: 1600, h: 42 } is not contained in the render target (1500, 950, 1)";
        let submit = "Validation Error\n\nCaused by:\n  In Queue::submit\n    In a set_scissor_rect command\n      Scissor Rect { x: 0, y: 0, w: 1600, h: 42 } is not contained in the render target (1500, 950, 1)";
        assert!(!super::stops_renderer(true, scissor));
        assert!(!super::stops_renderer(true, submit));
        assert!(super::stops_renderer(false, scissor), "a device of the renderer's own has no window frames");
    }

    #[test]
    fn limits_override_is_in_mebibytes_and_never_overflows() {
        assert_eq!(super::parse_limits("512MiB"), Some((512 << 20, 1024 << 20)));
        assert_eq!(super::parse_limits("0"), Some((1 << 20, 2 << 20)));
        assert_eq!(super::parse_limits(""), None);
        assert_eq!(super::parse_limits("lots"), None);
        assert_eq!(super::parse_limits("9223372036854775807"), None);
        assert_eq!(super::parse_limits("17592186044416"), None);
    }

    /// Every kernel module, as it is handed to the device (the generated constants, the bindings, `common.wgsl`, the
    /// module), parses and validates without a GPU.
    #[test]
    fn every_kernel_module_validates_without_a_gpu() {
        let consts = super::constants();
        for m in super::MODULES {
            let name = m.entries.first().copied().unwrap_or("?");
            assert_eq!(crate::validate_wgsl(name, &super::module_source(m, &consts)), Ok(()));
        }
    }

    /// The red / pet eye's fitted numbers, the spot score's rings and the warp block's length are the pipeline's own,
    /// written into the prelude, and the kernels use them by name: a literal typed back into a kernel (which would agree
    /// by luck until the CPU's number moved, with no GPU runner to see it) leaves a name unused and fails here. The
    /// values are the CPU's because they are read from it (`constants()`); that is also what a drift test needs.
    #[test]
    fn the_eye_the_spot_score_and_the_warp_block_numbers_are_injected_and_used_by_name() {
        let consts = super::constants();
        let kernel = |entry: &str| code_only(super::MODULES.iter().find(|m| m.entries.contains(&entry)).map(|m| m.src).unwrap_or_default());
        let eye = kernel("redeye_k");
        for name in
            ["EYE_RED_DISC", "EYE_PET_DISC", "EYE_RED_GATE", "EYE_CATCH_EDGE", "EYE_PET_BLACK", "EYE_PET_DARKEN", "EYE_RED_DARKEN", "EYE_CATCH_LEVEL"]
        {
            assert!(consts.contains(&format!("const {name}")), "{name} is not injected");
            assert!(tokens(&eye).contains(name), "redeye_k does not use {name} in its code");
        }
        let spot = kernel("spot_score");
        for name in ["RING_RADII", "RING_N", "SCORE_INSIDE_WEIGHT", "SPOT_OUTSIDE_ALPHA", "SPOT_WEIGHT_FLOOR", "SPOT_GAIN_FLOOR", "SPOT_GAIN_RANGE"] {
            assert!(consts.contains(&format!("const {name}")), "{name} is not injected");
            assert!(tokens(&spot).contains(name), "spot.wgsl does not use {name} in its code (a comment naming it does not count)");
        }
        // (a sample count typed into the score kernel: 24 spokes of 3 radii)
        assert!(!tokens(&spot).contains("72u") && !tokens(&spot).contains("72"), "a ring sample count is typed in spot.wgsl");
        assert!(consts.contains(&format!("const RING_N: u32 = {}u;", lcc_pipeline::spots::ring_dirs().len() * 3)));
        assert!(consts.contains(&format!("const WP_N: u32 = {}u;", crate::layout::WARP.words())));
        // the numbers the CPU draws with are the ones written
        assert!(consts.contains(&format!("const EYE_PET_BLACK: f32 = {:?};", lcc_pipeline::redeye::PET_BLACK)));
    }

    /// The narrowest LUT domain the kernel resolves is the CPU's constant, injected with the others (a literal of its own
    /// in `finish.wgsl` agreed with it by luck). That the kernel USES it is not read off its source: a domain narrower than
    /// the floor is rendered on both and compared (`lut_profiles_with_a_domain_at_the_floor_match`, in
    /// `tests/it/equivalence.rs`, whose flat black/white cases fail for any other floor in the kernel).
    #[test]
    fn the_luts_domain_floor_is_injected_from_the_pipelines_constant() {
        let consts = super::constants();
        let floor = lcc_pipeline::lut::MIN_DOMAIN_SPAN;
        assert!(consts.contains(&format!("const LUT_MIN_SPAN: f32 = {floor:?};")), "{consts}");
    }

    /// Defringe's decision numbers (the edge and chroma gates, the hue shoulder) are the CPU's constants, injected with
    /// the others, and the kernel uses them by name: a literal typed back into `fringe_apply` (which agrees by luck until
    /// the CPU's number moves, with no GPU runner to see it) leaves a name unused or a number in the source and fails here.
    #[test]
    fn defringes_decision_numbers_are_injected_and_used_by_name() {
        use lcc_pipeline::optics::{DEFRINGE_CHROMA, DEFRINGE_EDGE, DEFRINGE_HUE_FEATHER};
        let consts = super::constants();
        let src = code_only(super::MODULES.iter().find(|m| m.entries.contains(&"fringe_apply")).map(|m| m.src).unwrap_or_default());
        // (the defringe kernels are the tail of their module, from the hue weight on)
        let fringe = src.split("fn fringe_hue_weight").nth(1).unwrap_or_default();
        assert!(!fringe.is_empty(), "the defringe kernels moved");
        for name in ["DEFRINGE_EDGE", "DEFRINGE_CHROMA", "DEFRINGE_FEATHER"] {
            assert!(consts.contains(&format!("const {name}")), "{name} is not injected");
            assert!(tokens(fringe).contains(name), "the defringe kernel does not use {name} in its code");
        }
        for typed in [DEFRINGE_EDGE[0], DEFRINGE_EDGE[1], DEFRINGE_CHROMA[0], DEFRINGE_CHROMA[1], DEFRINGE_HUE_FEATHER] {
            assert!(!fringe.contains(&format!("{typed:?}")), "the number {typed:?} is typed into the defringe kernel");
        }
        assert!(consts.contains(&format!("const DEFRINGE_FEATHER: f32 = {DEFRINGE_HUE_FEATHER:?};")));
        assert!(consts.contains(&format!("const DEFRINGE_EDGE = vec2<f32>({:?}, {:?});", DEFRINGE_EDGE[0], DEFRINGE_EDGE[1])));
    }

    /// The BT.2087 matrices of a base curve's channel share and the wide curve space's gamma are the pipeline's constants,
    /// injected with the others, and the kernel uses them by name: a matrix row or `1.8` typed back into `finish.wgsl`
    /// (which agrees by luck until the CPU's number moves, with no GPU runner to see it) fails here.
    #[test]
    fn the_709_matrices_and_the_curve_space_gamma_are_injected_and_used_by_name() {
        let consts = super::constants();
        let src = code_only(include_str!("wgsl/finish.wgsl"));
        for name in ["TO_709", "FROM_709", "CURVE_SPACE_GAMMA"] {
            assert!(consts.contains(&format!("const {name}")), "{name} is not injected");
            assert!(tokens(&src).contains(name), "finish.wgsl does not use {name} in its code");
        }
        let gamma = lcc_pipeline::finish::CURVE_SPACE_GAMMA;
        assert!(consts.contains(&format!("const CURVE_SPACE_GAMMA: f32 = {gamma:?};")));
        for row in lcc_pipeline::tone::TO_709.iter().chain(&lcc_pipeline::tone::FROM_709) {
            let typed = format!("{:?}, {:?}, {:?}", row[0], row[1], row[2]);
            assert!(consts.contains(&typed), "the row {typed} is not injected");
            for v in row {
                assert!(!src.contains(&format!("{:?}", v.abs())), "the number {v:?} is typed into finish.wgsl");
            }
        }
        assert!(!src.contains("1.8"), "the curve space's gamma is typed into finish.wgsl");
    }

    /// Smooth Skin's combine numbers (the shine ramp and colour pull, Amount's colour term, the band weight floor) are the
    /// pipeline's own, written into the prelude, and `skin.wgsl` uses them by name: a literal typed back into the kernel
    /// (which agrees by luck until the CPU's number moves, with no GPU runner to see it) leaves a name unused or a number
    /// in the source and fails here. The dl / da / db formula itself is the same text on both sides, held by the GPU tests
    /// (`tests/skin_gpu.rs`) where there is an adapter.
    #[test]
    fn smooth_skins_combine_numbers_are_injected_and_used_by_name() {
        use lcc_pipeline::skin::{AMOUNT_COLOUR, MIN_BAND_WEIGHT, SHINE_COLOUR, SHINE_RAMP};
        let consts = super::constants();
        let src = code_only(include_str!("wgsl/skin.wgsl"));
        for (name, value) in [
            ("SKIN_SHINE_RAMP", SHINE_RAMP),
            ("SKIN_SHINE_COLOUR", SHINE_COLOUR),
            ("SKIN_AMOUNT_COLOUR", AMOUNT_COLOUR),
            ("SKIN_MIN_BAND_WEIGHT", MIN_BAND_WEIGHT),
        ] {
            assert!(consts.contains(&format!("const {name}: f32 = {value:?};")), "{name} is not injected");
            assert!(tokens(&src).contains(name), "skin.wgsl does not use {name} in its code");
            // (a literal of the number in a line that holds the combine step's other terms)
            let typed = format!("{value:?}");
            assert!(
                !src.lines().any(|l| !l.trim_start().starts_with("//")
                    && l.contains(&typed)
                    && (l.contains("shine") || l.contains("amount") || l.contains("v.w"))),
                "{typed} is typed into skin.wgsl"
            );
        }
        assert!(!src.contains("1e-3"), "the band weight floor is typed into skin.wgsl");
    }

    /// Mid grey, the hue clip's fade and the colour map's chroma fade are the pipeline's constants (`tone::GREY`,
    /// `finish::HUE_FADE_*`, `colour_map::FADE_*`), injected, and the kernels use them by name: the typed copies
    /// (`const GREY = 0.18` in `common.wgsl`, `HUE_FADE_FROM` in `finish.wgsl`, 0.18 and 0.008 / 0.035 in the code) are gone.
    /// Read from the code, comments removed.
    #[test]
    fn grey_the_hue_fade_and_the_colour_map_fade_are_injected_and_used_by_name() {
        use lcc_pipeline::{colour_map, finish, tone};
        let consts = super::constants();
        let finish_code = code_only(include_str!("wgsl/finish.wgsl"));
        let common_code = code_only(include_str!("wgsl/common.wgsl"));
        assert!(consts.contains(&format!("const GREY: f32 = {:?};", tone::GREY)));
        assert!(consts.contains(&format!("const HUE_FADE_FROM: f32 = {:?};", finish::HUE_FADE_FROM)));
        assert!(consts.contains(&format!("const HUE_FADE_EV: f32 = {:?};", finish::HUE_FADE_EV)));
        assert!(consts.contains(&format!("const COLOUR_MAP_FADE = vec2<f32>({:?}, {:?});", colour_map::FADE_FROM, colour_map::FADE_TO)));
        for (name, code) in [
            ("GREY", &finish_code),
            ("GREY", &common_code),
            ("HUE_FADE_FROM", &finish_code),
            ("HUE_FADE_EV", &finish_code),
            ("COLOUR_MAP_FADE", &finish_code),
        ] {
            assert!(tokens(code).contains(name), "the kernel code does not use {name}");
        }
        // no definition of their own, and the numbers are not typed beside the names
        for (name, code) in [("finish.wgsl", &finish_code), ("common.wgsl", &common_code)] {
            for def in ["const GREY", "const HUE_FADE_FROM", "const HUE_FADE_EV", "const COLOUR_MAP_FADE"] {
                assert!(!code.contains(def), "{name} defines {def} itself");
            }
            for typed in [format!("{:?}", tone::GREY), format!("{:?}", colour_map::FADE_FROM), format!("{:?}", colour_map::FADE_TO)] {
                assert!(!code.contains(&typed), "{name} types {typed}");
            }
        }
    }

    /// The joint colour NR's pilot fade, distance allowance, speck brake and noise floor are `nrc_joint`'s constants, injected
    /// (`NRCJ_*`), and `nrcj.wgsl` uses them by name; none of the numbers is typed in its code. Comments removed.
    #[test]
    fn the_joint_colour_nrs_numbers_are_injected_and_used_by_name() {
        use lcc_pipeline::nrc_joint::{ALONE_REACH, BRAKE_REACH, COMPACT_FROM, COMPACT_SPAN, DISTANCE_ALLOWANCE, NOISE_FLOOR, PILOT_FADE};
        let consts = super::constants();
        let code = code_only(include_str!("wgsl/nrcj.wgsl"));
        let toks = tokens(&code);
        for (name, value) in [
            ("NRCJ_NOISE_FLOOR", format!("{:?}", NOISE_FLOOR as f32)),
            ("NRCJ_ALLOWANCE", format!("{DISTANCE_ALLOWANCE:?}")),
            ("NRCJ_ALONE_REACH", format!("{ALONE_REACH:?}")),
            ("NRCJ_COMPACT_FROM", format!("{COMPACT_FROM:?}")),
            ("NRCJ_COMPACT_SPAN", format!("{COMPACT_SPAN:?}")),
            ("NRCJ_BRAKE_REACH", format!("{BRAKE_REACH:?}")),
        ] {
            assert!(consts.contains(&format!("const {name}: f32 = {value};")), "{name} is not injected as {value}");
            assert!(toks.contains(name), "nrcj.wgsl does not use {name} in its code");
        }
        assert!(consts.contains(&format!("const NRCJ_PILOT_FADE = vec2<f32>({:?}, {:?});", PILOT_FADE.0, PILOT_FADE.1)));
        assert!(toks.contains("NRCJ_PILOT_FADE"), "nrcj.wgsl does not use NRCJ_PILOT_FADE");
        // none of the numbers typed in the code (each is a literal the old kernel carried)
        for typed in ["1e-14", "0.025", "1.25", "0.3,", "2.0 * threshold", "1.5 * excess", "0.8 - "] {
            assert!(!code.contains(typed), "nrcj.wgsl types `{typed}`");
        }
    }

    /// 300 deterministic 8-tuples of the kinds a median meets: spread, tied, all equal, negative and already sorted.
    fn median_inputs() -> Vec<[f32; 8]> {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((state >> 33) as u32 % 2001) as f32 / 1000.0 - 1.0
        };
        let mut v: Vec<[f32; 8]> = (0..280).map(|_| std::array::from_fn(|_| next())).collect();
        v.push([0.5; 8]);
        v.push([0.0, 0.0, 1.0, 1.0, 2.0, 2.0, 3.0, 3.0]);
        v.push([1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]);
        v.push([8.0, 7.0, 6.0, 5.0, 4.0, 3.0, 2.0, 1.0]);
        v.push([-1.0, -1.0, -1.0, 0.0, 0.0, 1.0, 1.0, 1.0]);
        v.push([0.0, f32::INFINITY, -1.0, 1.0, 2.0, 3.0, 4.0, 5.0]);
        v
    }

    /// The joint colour NR's median of 8 is written into the prelude from the CPU's comparator table
    /// (`nrc_joint::MEDIAN8_NETWORK`), and the kernel defines none of its own. Without an adapter the generated text is
    /// run line by line (`var`, `let tN = min`, `Y = max`, `X = tN`, `return`) and gives the CPU's `median8` bit for bit on
    /// every input; the adapter test below runs the compiled function.
    #[test]
    fn the_median_of_8_is_generated_from_the_cpus_network() {
        let code = code_only(include_str!("wgsl/nrcj.wgsl"));
        assert!(!code.contains("fn med8"), "nrcj.wgsl defines its own med8");
        assert!(code.contains("med8("), "nrcj.wgsl no longer calls med8");
        let text = super::median8_wgsl();
        assert!(super::constants().contains(&text), "med8 is not in the prelude");
        for input in median_inputs() {
            let mut vars = std::collections::HashMap::new();
            let mut temps = std::collections::HashMap::new();
            let mut result = None;
            for line in text.lines().map(str::trim) {
                let get = |vars: &std::collections::HashMap<String, f32>, n: &str| vars.get(n).copied().expect("variable");
                if let Some(rest) = line.strip_prefix("var ") {
                    let (name, src) = rest.trim_end_matches(';').split_once(" = v").expect("var line");
                    vars.insert(name.to_string(), input[src.parse::<usize>().expect("index")]);
                } else if let Some(rest) = line.strip_prefix("let t") {
                    let (k, call) = rest.trim_end_matches(';').split_once(" = min(").expect("min line");
                    let (x, y) = call.trim_end_matches(')').split_once(", ").expect("args");
                    temps.insert(k.to_string(), get(&vars, x).min(get(&vars, y)));
                } else if let Some((y, call)) = line.split_once(" = max(") {
                    let (x, y2) = call.trim_end_matches(");").split_once(", ").expect("args");
                    assert_eq!(y, y2, "a comparator puts the larger into its second element");
                    let m = get(&vars, x).max(get(&vars, y));
                    vars.insert(y.to_string(), m);
                } else if let Some((x, t)) = line.split_once(" = t") {
                    vars.insert(x.to_string(), temps[t.trim_end_matches(';')]);
                } else if let Some(rest) = line.strip_prefix("return 0.5 * (") {
                    let (m, n) = rest.trim_end_matches(");").split_once(" + ").expect("mean");
                    result = Some(0.5 * (get(&vars, m) + get(&vars, n)));
                }
            }
            let want = lcc_pipeline::nrc_joint::median8(input);
            assert_eq!(result.map(f32::to_bits), Some(want.to_bits()), "median of {input:?}");
        }
    }

    /// On the adapter: the compiled `med8` answers as the CPU's `median8` on every input.
    #[test]
    fn the_kernels_med8_is_the_cpus_median8() {
        let inputs = median_inputs();
        let params: Vec<u32> = inputs.iter().flatten().map(|v| v.to_bits()).collect();
        let body = "let o = 8u * g.x; if (g.x < arrayLength(&out)) { out[g.x] = med8(pf(o), pf(o + 1u), pf(o + 2u), pf(o + 3u), pf(o + 4u), pf(o + 5u), pf(o + 6u), pf(o + 7u)); }";
        let Some(got) = run_snippet(body, &params, inputs.len()) else {
            lcc_testkit::skip!(Gpu, "no GPU adapter");
            return;
        };
        for (input, g) in inputs.iter().zip(&got) {
            let want = lcc_pipeline::nrc_joint::median8(*input);
            assert_eq!(g.to_bits(), want.to_bits(), "median of {input:?}: kernel {g}, CPU {want}");
        }
    }

    /// The WGSL of `src` without its comments (`//` to the end of the line, `/* */` blocks): what the compiler sees. A
    /// name or a number that appears only in a comment is not used by the kernel, so a test of what the kernels "use" reads
    /// this, never the raw text.
    pub(super) fn code_only(src: &str) -> String {
        let mut out = String::with_capacity(src.len());
        let mut chars = src.chars().peekable();
        while let Some(c) = chars.next() {
            match (c, chars.peek()) {
                ('/', Some('/')) => {
                    for d in chars.by_ref() {
                        if d == '\n' {
                            out.push('\n');
                            break;
                        }
                    }
                }
                ('/', Some('*')) => {
                    chars.next();
                    let mut prev = ' ';
                    for d in chars.by_ref() {
                        if prev == '*' && d == '/' {
                            break;
                        }
                        if d == '\n' {
                            out.push('\n');
                        }
                        prev = d;
                    }
                }
                _ => out.push(c),
            }
        }
        out
    }

    /// Every kernel module's source (the module, without the prelude) and the shared `common.wgsl`, comments removed.
    pub(super) fn all_code() -> Vec<(&'static str, String)> {
        let mut v: Vec<(&'static str, String)> =
            super::MODULES.iter().map(|m| (m.entries.first().copied().unwrap_or("?"), code_only(m.src))).collect();
        v.push(("common", code_only(include_str!("wgsl/common.wgsl"))));
        v
    }

    #[test]
    fn comments_are_not_code() {
        let src = "a // SPOT_GAIN_FLOOR\nb /* SPOT_GAIN_FLOOR\n 1.8 */ c // 72 /* x\nd";
        let code = code_only(src);
        assert!(!code.contains("SPOT") && !code.contains("1.8") && !code.contains("72") && !code.contains('x'), "{code:?}");
        assert!(code.contains('a') && code.contains('b') && code.contains('c') && code.contains('d'));
        assert_eq!(code.lines().count(), src.lines().count(), "lines are kept, so a position still names its line");
        // (a division is not a comment)
        assert_eq!(code_only("x / y /z"), "x / y /z");
    }

    /// Run the one-thread-per-output kernel `body` (the text of `fn t(@builtin(global_invocation_id) g: vec3<u32>)`'s
    /// body, writing `out[g.x]`, with `P` the words of `params`) over `n` outputs on the render device, in the module
    /// prelude every real kernel has (the constants, `P`, `common.wgsl`). `None` without an adapter.
    pub(super) fn run_snippet(body: &str, params: &[u32], n: usize) -> Option<Vec<f32>> {
        let g = crate::device()?;
        let module = super::Module {
            src: Box::leak(
                format!("@compute @workgroup_size(64)\nfn t(@builtin(global_invocation_id) g: vec3<u32>) {{\n{body}\n}}\n").into_boxed_str(),
            ),
            bindings: &[("out", true, "f32")],
            entries: &["t"],
        };
        let src = super::module_source(&module, &super::constants());
        let shader = g.device.create_shader_module(wgpu::ShaderModuleDescriptor { label: None, source: wgpu::ShaderSource::Wgsl(src.into()) });
        let layout = g.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[super::storage_entry(0, true), super::storage_entry(1, false)],
        });
        let pipeline_layout =
            g.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let pipeline = g.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("t"),
            layout: Some(&pipeline_layout),
            module: &shader,
            entry_point: Some("t"),
            compilation_options: Default::default(),
            cache: None,
        });
        let p = g.upload(if params.is_empty() { &[0u32] } else { params });
        let out = g.buffer(n);
        let bg = g.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: p.raw().as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: out.raw().as_entire_binding() },
            ],
        });
        let mut enc = g.encoder();
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("t"), timestamp_writes: None });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(n.div_ceil(64) as u32, 1, 1);
        }
        Some(g.finish_and_read(enc, &out, n))
    }

    /// `(e0, e1, x)` at the cases `lcc_raster::smoothstep` documents: distinct, meeting (on, below, above, zero, at the
    /// edge's own neighbours), descending, a NaN edge, a NaN `x`, infinities. The one table both sides are held to.
    fn smoothstep_cases() -> Vec<[f32; 3]> {
        let n = f32::NAN;
        let mut v = Vec::new();
        for (e0, e1) in [(0.0f32, 1.0f32), (0.2, 0.2001), (-4.8, 0.3), (0.5, 0.0), (3.0, -2.0)] {
            for k in -3..=13 {
                v.push([e0, e1, e0 + (e1 - e0) * k as f32 / 10.0]);
            }
        }
        for e in [0.0f32, 0.3, -2.0, 1e30] {
            for x in [e - 1.0, f32::from_bits(e.to_bits().wrapping_add(1)), e, e + 1.0, f32::INFINITY, f32::NEG_INFINITY, n] {
                v.push([e, e, x]);
            }
        }
        for x in [-5.0f32, 0.5, 1.5, f32::INFINITY, f32::NEG_INFINITY, n] {
            v.push([n, 1.0, x]);
            v.push([0.0, n, x]);
            v.push([n, n, x]);
            v.push([0.0, 1.0, x]);
        }
        v
    }

    /// The kernels' `sstep` (`common.wgsl`, the one every kernel calls) answers as `lcc_raster::smoothstep` at every case
    /// the CPU documents, including the ones the old unguarded kernel got wrong (edges that meet: 0/0; a NaN: unspecified
    /// `clamp`). Run on the adapter; the text-level check below holds without one.
    #[test]
    fn the_kernels_sstep_is_the_cpus_smoothstep_at_meeting_descending_and_nan_edges() {
        let cases = smoothstep_cases();
        let params: Vec<u32> = cases.iter().flatten().map(|v| v.to_bits()).collect();
        let Some(got) = run_snippet(
            "if (g.x < arrayLength(&out)) { out[g.x] = sstep(pf(3u * g.x), pf(3u * g.x + 1u), pf(3u * g.x + 2u)); }",
            &params,
            cases.len(),
        ) else {
            lcc_testkit::skip!(Gpu, "no GPU adapter");
            return;
        };
        assert_eq!(got.len(), cases.len());
        let mut wrong = Vec::new();
        for (c, g) in cases.iter().zip(&got) {
            let want = lcc_raster::smoothstep(c[0], c[1], c[2]);
            let same = (want.is_nan() && g.is_nan()) || (!want.is_nan() && (want - g).abs() <= 2e-6);
            if !same {
                wrong.push(format!("smoothstep({}, {}, {}) = {want} on the CPU, {g} in the kernel", c[0], c[1], c[2]));
            }
        }
        assert!(wrong.is_empty(), "{} of {} differ:\n{}", wrong.len(), cases.len(), wrong.join("\n"));
    }

    /// Without an adapter: no kernel has a smoothstep of its own. `sstep` (guarded as the CPU's, NaN by bits) is the
    /// only cubic in any module's code, and the WGSL builtin `smoothstep` (undefined for edges that meet) is called
    /// nowhere; the spot kernel's own `spot_smooth` is gone. Read from the code with comments removed.
    #[test]
    fn no_kernel_has_a_smoothstep_of_its_own() {
        for (name, code) in all_code() {
            assert!(!code.contains("smoothstep("), "{name}: calls the builtin smoothstep, undefined for edges that meet: use sstep");
            assert!(!code.contains("spot_smooth"), "{name}: its own smoothstep");
            let cubics = code.matches("(3.0 - 2.0 *").count();
            // (`common`: `sstep` itself; `main` (finish.wgsl): the grain's value-noise interpolant in x and y, which has no edges)
            let allowed = match name {
                "common" => 1,
                "main" => 2,
                _ => 0,
            };
            assert_eq!(cubics, allowed, "{name}: a cubic smoothstep typed outside `sstep`");
        }
        let common = code_only(include_str!("wgsl/common.wgsl"));
        let sstep = common.split("fn sstep(").nth(1).and_then(|b| b.split("\n}\n").next()).unwrap_or_default();
        assert!(!sstep.is_empty(), "sstep moved");
        for part in ["width == 0.0", "is_nan(width)", "x < e1", "is_nan(x)"] {
            assert!(sstep.contains(part), "sstep lost its guard `{part}`");
        }
    }

    /// The identifiers and numbers of WGSL `code` (split at everything that is not a letter, digit or underscore).
    fn tokens(code: &str) -> std::collections::HashSet<&str> {
        code.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).filter(|t| !t.is_empty()).collect()
    }

    /// Word indices typed into `code`: `pu(<digits>u...` / `pf(<digits>u...` and `P[<digits>`. A block read goes by an
    /// injected `<PREFIX>_<FIELD>` (`layout`), never by a number.
    fn literal_indices(code: &str) -> Vec<String> {
        let mut found = Vec::new();
        for key in ["pu(", "pf(", "P["] {
            for (at, _) in code.match_indices(key) {
                let rest = &code[at + key.len()..];
                if rest.trim_start().starts_with(|c: char| c.is_ascii_digit()) {
                    found.push(code[at..].lines().next().unwrap_or_default().trim().to_string());
                }
            }
        }
        found
    }

    /// The arguments (split at top-level commas) of every call of function `name` in `code`, definitions excluded.
    fn call_args(code: &str, name: &str) -> Vec<Vec<String>> {
        let mut calls = Vec::new();
        for (at, _) in code.match_indices(&format!("{name}(")) {
            let before = code[..at].trim_end();
            if before.ends_with("fn") || code[..at].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
                continue;
            }
            let (mut depth, mut args, mut cur) = (0usize, Vec::new(), String::new());
            for c in code[at + name.len() + 1..].chars() {
                match c {
                    '(' => {
                        depth += 1;
                        cur.push(c);
                    }
                    ')' if depth == 0 => break,
                    ')' => {
                        depth -= 1;
                        cur.push(c);
                    }
                    ',' if depth == 0 => args.push(std::mem::take(&mut cur).trim().to_string()),
                    _ => cur.push(c),
                }
            }
            args.push(cur.trim().to_string());
            calls.push(args);
        }
        calls
    }

    /// The warp, spot, spot-score and Smooth Skin kernels read their parameter blocks by the offsets `layout` injects
    /// (`WP_*`, `SP_*`, `SC_*`, `SKL_*`, `SKR_*`, `SK_*`), the host's writers fill the same tables by name, and the
    /// constants add up to the block the writer makes. Read from the code with comments removed: a name that only a
    /// comment mentions is not used, and a word index typed back in (which agrees by luck until a field moves) is caught.
    /// (`sample_affine` and `orient`, in the first half of `geom.wgsl`, read their ten-word block by number.)
    #[test]
    fn the_kernels_read_their_parameter_blocks_by_the_injected_offsets() {
        let consts = super::constants();
        let code = |first_entry: &str| {
            let m = super::MODULES.iter().find(|m| m.entries.contains(&first_entry)).map(|m| m.src).unwrap_or_default();
            code_only(m)
        };
        let geom = code("sample_warp");
        let warp_part = geom.split("fn field_ev(").nth(1).unwrap_or_default().to_string();
        assert!(!warp_part.is_empty(), "the warp kernel moved");
        let uses: [(&crate::layout::Layout, String); 5] = [
            (&crate::layout::WARP, warp_part),
            (&crate::layout::SPOT, code("spot_prep")),
            (&crate::layout::SCORE, code("spot_score")),
            (&crate::layout::SKIN_LAB, code("skin_lab")),
            (&crate::layout::SKIN_COMBINE, code("skin_combine")),
        ];
        for (layout, kernel) in &uses {
            let toks = tokens(kernel);
            for (name, at, len) in layout.spans() {
                assert!(consts.contains(&format!("const {}_{name}: u32 = {at}u;", layout.prefix)), "{}_{name} is not injected", layout.prefix);
                // (the score kernel reads the image's size through the helpers it shares with `spot_prep`, as `SP_W` / `SP_H`:
                // `layout`'s test holds the two blocks' W and H together)
                if layout.prefix == "SC" && (name == "W" || name == "H") {
                    continue;
                }
                assert!(
                    toks.contains(format!("{}_{name}", layout.prefix).as_str()),
                    "the {} kernel does not read {}_{name} ({len} words)",
                    layout.prefix,
                    layout.prefix
                );
            }
            assert_eq!(literal_indices(kernel), Vec::<String>::new(), "a word index is typed into a {} kernel", layout.prefix);
        }
        // (a block offset passed to a helper is a name too: `ring_fits(src, 7u)` reads a literal that no `pu(7u)` shows)
        for (kernel, call, last, prefix) in
            [(&uses[2].1, "ring_fits", true, "SC_"), (&uses[2].1, "ring_sample", true, "SC_"), (&uses[4].1, "owner", true, "SK_")]
        {
            let calls = call_args(kernel, call);
            assert!(!calls.is_empty(), "{call} is not called any more");
            for args in calls {
                let arg = if last { args.last() } else { args.first() }.cloned().unwrap_or_default();
                assert!(arg.starts_with(prefix) || arg == "radii", "{call}(..) is given `{arg}`, not a {prefix}* offset");
            }
        }
        // skin_reduce shares skin.wgsl with the two above
        let reduce = code("skin_reduce");
        let toks = tokens(&reduce);
        for (name, _, _) in crate::layout::SKIN_REDUCE.spans() {
            assert!(toks.contains(format!("SKR_{name}").as_str()), "skin_reduce does not read SKR_{name}");
        }
        assert_eq!(literal_indices(&reduce), Vec::<String>::new(), "a word index is typed into skin.wgsl");
        // the constants carry the blocks' lengths: the writers' blocks are exactly that long (`layout`'s tests fill each
        // writer completely; `warp_params`' test checks the real one)
        for l in crate::layout::ALL {
            assert!(consts.contains(&format!("const {}_N: u32 = {}u;", l.prefix, l.words())), "{}_N", l.prefix);
        }
    }

    /// Issue #2936: the kernels are built on several threads; every entry point of every module has one.
    #[test]
    fn every_entry_point_has_a_kernel() {
        let Some(g) = crate::device() else {
            lcc_testkit::skip!(Gpu, "no GPU device");
            return;
        };
        let warp = g.info.device_type == wgpu::DeviceType::Cpu && g.info.backend == wgpu::Backend::Dx12;
        let entries: Vec<&str> = super::MODULES.iter().flat_map(|m| m.entries.iter().copied()).filter(|e| super::built(e, warp)).collect();
        assert_eq!(g.kernels.len(), entries.len());
        for e in entries {
            assert!(g.kernels.contains_key(e), "no kernel for {e}");
        }
    }

    /// Issue #2550: WARP gets the finish kernel in three parts and no `main`; every other adapter gets `main` alone.
    #[test]
    fn the_finish_kernel_is_split_on_warp_only() {
        let Some(g) = crate::device() else {
            lcc_testkit::skip!(Gpu, "no GPU device");
            return;
        };
        let warp = g.info.device_type == wgpu::DeviceType::Cpu && g.info.backend == wgpu::Backend::Dx12;
        let has = |e: &str| g.kernels.contains_key(e);
        assert_eq!([has("main"), has("finish_a"), has("finish_a2"), has("finish_b")], [!warp, warp, warp, warp], "{}", g.info.name);
        assert_eq!(g.split_finish(), warp);
    }

    /// Caller mistakes the render used to panic on fail the render over to the CPU instead: a
    /// readback past the buffer, a kernel run with the wrong number of bindings, and an upload
    /// after a failure (which returns the placeholder with the requested length). A zero-length
    /// readback is no failure.
    /// Uploads and readbacks through recycled staging buffers ([`super::Staging`]): the data arrives
    /// intact round after round, and the idle trim frees them.
    #[test]
    fn uploads_and_readbacks_reuse_their_staging_buffers() {
        let Some(g) = crate::device() else {
            lcc_testkit::skip!(Gpu, "no GPU device");
            return;
        };
        let words = 777_773; // a size no other test uses: the device's pools are shared
        let bytes = (words * 4) as u64;
        let kept = |g: &super::Gpu| {
            let up = g.staging.up.lock().unwrap().iter().filter(|b| b.0.size() == bytes).count();
            let down = g.staging.down.lock().unwrap().iter().filter(|b| b.size() == bytes).count();
            (up, down)
        };
        for round in 0..3u32 {
            let data: Vec<u32> = (0..words as u32).map(|i| i.wrapping_mul(2_654_435_761).wrapping_add(round)).collect();
            let b = g.upload(&data);
            let back: Vec<u32> = g.finish_and_read(g.encoder(), &b, words);
            assert!(back == data, "round {round}: the data comes back intact");
            assert!(!super::failed());
        }
        // (how many are kept is not checked here: the tests share the device, and another test's
        // upload of a similar size may borrow one; `staging_pools_fit_closely_and_stay_bounded`)
        g.trim(0);
        assert_eq!(kept(&g), (0, 0), "the idle trim frees them");
    }

    /// With a share of the card's memory set, a device keeps up to that share pooled while it
    /// works, never less than the app's limit; without one, or with its memory unknown, the limit.
    #[test]
    fn the_pool_may_hold_a_share_of_the_cards_memory() {
        let gib = 1u64 << 30;
        assert_eq!(super::pool_limit(2 * gib, Some(12 * gib), 3), 4 * gib);
        assert_eq!(super::pool_limit(2 * gib, Some(3 * gib), 3), 2 * gib, "never below the app's limit");
        assert_eq!(super::pool_limit(2 * gib, None, 3), 2 * gib);
        assert_eq!(super::pool_limit(2 * gib, Some(12 * gib), 0), 2 * gib, "no share: the limit");
        assert_eq!(super::pool_limit(0, Some(u64::MAX), 3), u64::MAX / 3, "no overflow");
    }

    /// Only a phone, which says so ([`crate::set_unified_memory`]), sizes its pool from the app's limit
    /// alone. A computer, an integrated GPU included, keeps the share of its card's memory: on a Ryzen
    /// Vega with 13.6 GiB of RAM the limit is 434 MiB and the Vulkan heap 5.86 GiB, so the pool may
    /// hold 2 GiB, as before the phone's rule.
    #[test]
    fn only_a_phone_sizes_its_pool_without_the_cards_memory() {
        let mib = 1u64 << 20;
        let (limit, heap) = (434 * mib, 6000 * mib);
        assert!(!super::UNIFIED_MEMORY.load(std::sync::atomic::Ordering::Relaxed), "off unless an app sets it");
        assert_eq!(super::pool_limit(limit, super::own_memory(Some(heap), false), 3), 2000 * mib, "a computer's iGPU");
        assert_eq!(super::pool_limit(limit, super::own_memory(Some(heap), true), 3), limit, "a phone");
    }

    /// The staging pools take the smallest buffer that fits with at most 25 % to spare, and hold
    /// at most [`super::STAGING_KEEP`] bytes.
    #[test]
    fn staging_pools_fit_closely_and_stay_bounded() {
        let sizes = [100u64, 130, 124, 1000];
        assert_eq!(super::best_fit(&sizes, 100, |b| *b), Some(0), "an exact fit first");
        assert_eq!(super::best_fit(&sizes, 101, |b| *b), Some(2), "then the smallest within 25 %");
        assert_eq!(super::best_fit(&sizes, 900, |b| *b), Some(3));
        assert_eq!(super::best_fit(&sizes, 700, |b| *b), None, "1000 is too big for 700");
        assert_eq!(super::best_fit(&sizes, u64::MAX, |b| *b), None, "no overflow");
        let pool = std::sync::Mutex::new(Vec::new());
        let half = super::STAGING_KEEP / 2;
        super::keep_staging(&pool, half, |b| *b);
        super::keep_staging(&pool, half, |b| *b);
        super::keep_staging(&pool, 1, |b| *b);
        assert_eq!(pool.lock().unwrap().len(), 2, "the third would pass the limit");
    }

    /// A map callback that wgpu drops unanswered (the window's surface configured while renders
    /// submit, see [`super::Mapped::Dropped`]) leaves the mapping done: uploads and readbacks still
    /// come back intact, and the render does not fail (it used to fail as `Fatal` and replace the
    /// device).
    #[test]
    fn a_dropped_map_answer_is_read_not_taken_for_a_lost_device() {
        let Some(g) = crate::device() else {
            lcc_testkit::skip!(Gpu, "no GPU device");
            return;
        };
        let words = 777_001; // a size no other test uses
        let data: Vec<u32> = (0..words as u32).map(|i| i.wrapping_mul(2_246_822_519)).collect();
        // once to fill the staging pools, then with the answers dropped (a recycled upload buffer
        // is mapped for writing again)
        let b = g.upload(&data);
        let _: Vec<u32> = g.finish_and_read(g.encoder(), &b, words);
        let _ = super::take_failure();
        super::DROPPED_MAP_ANSWERS.with(|d| d.set(true));
        let b = g.upload(&data);
        let back: Vec<u32> = g.finish_and_read(g.encoder(), &b, words);
        super::DROPPED_MAP_ANSWERS.with(|d| d.set(false));
        let failure = super::take_failure();
        assert!(failure.is_none(), "no failure: {failure:?}");
        assert!(back == data, "the data comes back intact");
        assert_eq!(super::mapped(Err(std::sync::mpsc::RecvTimeoutError::Disconnected)), super::Mapped::Dropped);
        assert!(matches!(super::mapped(Err(std::sync::mpsc::RecvTimeoutError::Timeout)), super::Mapped::Failed(_)));
    }

    #[test]
    fn caller_mistakes_fail_the_render_instead_of_panicking() {
        let Some(g) = crate::device() else {
            lcc_testkit::skip!(Gpu, "no GPU device");
            return;
        };
        let b = g.upload(&[1u32; 8]);
        let none: Vec<u32> = g.finish_and_read(g.encoder(), &b, 0);
        assert!(none.is_empty() && !super::failed(), "an empty readback is not a failure");

        let past: Vec<u32> = g.finish_and_read(g.encoder(), &b, 1 << 20);
        assert!(past.iter().all(|v| *v == 0));
        assert_eq!(
            super::take_failure().map(|f| f.kind),
            Some(super::FailKind::Caller),
            "a readback past the buffer fails the render, not the device"
        );
        assert!(crate::available(), "and the device stays in use: {:?}", crate::unavailable());
        // sizes that overflow fail the render the same way, without a huge allocation of zeros
        let huge: Vec<Vec<u32>> = g.finish_and_read_parts(g.encoder(), &b, &[usize::MAX, 2]);
        assert!(huge.iter().all(Vec::is_empty), "nothing sized by the overflowing lengths");
        assert_eq!(super::take_failure().map(|f| f.kind), Some(super::FailKind::Caller), "overflowing part lengths fail the render");
        let huge: Vec<Vec<u32>> = g.finish_and_read_parts(g.encoder(), &b, &[usize::MAX / 4 + 1]);
        assert!(huge.iter().all(Vec::is_empty));
        assert_eq!(super::take_failure().map(|f| f.kind), Some(super::FailKind::Caller), "a byte size past usize fails it too");
        assert!(crate::available(), "{:?}", crate::unavailable());

        let mut enc = g.encoder();
        let kernel = super::MODULES.iter().flat_map(|m| m.entries.iter().copied()).next().unwrap_or("?");
        g.run(&mut enc, kernel, &[], &[], [1, 1, 1]);
        assert_eq!(super::take_failure().map(|f| f.kind), Some(super::FailKind::Caller), "a binding count mismatch fails the render, not the device");
        g.run(&mut g.encoder(), "no such kernel", &[], &[], [1, 1, 1]);
        assert_eq!(super::take_failure().map(|f| f.kind), Some(super::FailKind::Caller), "an unknown kernel too");
        // (a failure that is the device's own stays the device's)

        super::fail(super::FailKind::Fatal, "simulated failure before an upload".into());
        let up = g.upload(&[7u32; 1024]);
        assert_eq!(up.len, 1024, "the requested length is preserved");
        assert_eq!(up.raw().size(), 16, "the placeholder, not a staged 4 KiB buffer");
        assert_eq!(super::take_failure().map(|f| f.kind), Some(super::FailKind::Fatal));
    }

    /// Run `child` (an ignored test in this module) in its own process: it loses the device, which
    /// no other test running beside it may see. Returns its stdout, or `None` without a GPU.
    fn run_child(child: &str) -> Option<String> {
        super::run_test_in_child(&format!("ctx::tests::{child}"))
    }

    /// Issue #1858: once a Vulkan or DX12 device is lost, wgpu 30 panics in `Device::poll` instead of
    /// returning an error. A render's readback panicked; while it unwound, a buffer's way back to
    /// the pool polls again from a destructor, and that second panic aborted the app.
    #[test]
    fn a_poll_on_a_lost_device_neither_panics_nor_aborts() {
        if run_child("lost_poll_child").is_none() {
            lcc_testkit::skip!(Gpu, "no GPU device");
        }
    }

    /// A Metal device really lost (its command buffers exhausted) is never polled again.
    #[test]
    fn a_really_lost_device_is_not_polled_again() {
        if run_child("really_lost_child").is_none() {
            lcc_testkit::skip!(Gpu, "no GPU device, or one that can't be lost on purpose here");
        }
    }

    /// A GPU retired by another failure (a validation error) keeps a live device: its buffers are
    /// still released, which takes a poll.
    #[test]
    fn a_retired_but_live_device_is_still_polled() {
        if run_child("retired_child").is_none() {
            lcc_testkit::skip!(Gpu, "no GPU device");
        }
    }

    #[test]
    #[ignore = "run in its own process by a_retired_but_live_device_is_still_polled"]
    fn retired_child() {
        let Some(g) = crate::device() else {
            println!("CHILD: no GPU");
            return;
        };
        crate::mark_broken(0, "device error: simulated validation error");
        assert!(!crate::available());
        drop(g.upload(&[1u32; 1024]));
        g.poll(wgpu::PollType::Poll).unwrap();
        println!("CHILD: survived");
    }

    /// Empties the buffer pool when dropped, as the UI does (`trim_pool(0)`) and as returning a
    /// buffer to a full pool does.
    struct TrimOnDrop(std::sync::Arc<super::Gpu>);

    impl Drop for TrimOnDrop {
        fn drop(&mut self) {
            self.0.trim(0);
        }
    }

    #[test]
    #[ignore = "run in its own process by a_poll_on_a_lost_device_neither_panics_nor_aborts"]
    fn lost_poll_child() {
        let Some(g) = crate::device() else {
            println!("CHILD: no GPU");
            return;
        };
        let src = g.upload(&[1u32; 1024]);
        drop(g.upload(&[2u32; 1024])); // pooled: trimming it polls
        let _sim = super::simulate_poll(super::SimulatedPoll::Panic(super::LOST_POLL_PANIC));
        // a render (caught as `try_render` catches it) whose readback finds the device lost
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _trim = TrimOnDrop(g.clone());
            let v: Vec<u32> = g.finish_and_read(g.encoder(), &src, 1024);
            assert!(v.iter().all(|x| *x == 0), "a failed readback hands back zeros");
        }));
        assert!(r.is_ok(), "the lost device fails the render without a panic");
        assert!(super::failed(), "the render failed, so it is redone on the CPU");
        assert!(!crate::available(), "the GPU is not used again");
        // a render that panics for another reason still unwinds through a destructor that polls
        drop(g.upload(&[3u32; 1024]));
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _trim = TrimOnDrop(g.clone());
            panic!("a render panics (expected in this test)");
        }));
        assert!(r.is_err());
        println!("CHILD: survived");
    }

    #[test]
    #[ignore = "run in its own process by a_really_lost_device_is_not_polled_again"]
    fn really_lost_child() {
        let Some(g) = crate::device().filter(|g| g.info.backend == wgpu::Backend::Metal) else {
            println!("CHILD: no GPU");
            return;
        };
        // wgpu-hal's Metal backend treats a command buffer past its 4096 unsubmitted as a lost device
        let b = g.upload(&[1u32; 16]);
        let held: Vec<wgpu::CommandBuffer> = (0..4200)
            .map(|_| {
                let mut e = g.encoder();
                e.clear_buffer(b.raw(), 0, None);
                e.finish()
            })
            .collect();
        assert!(
            matches!(crate::unavailable(), Some(crate::Unavailable::Stopped(r) | crate::Unavailable::Paused(r)) if r.contains("device lost")),
            "{:?}",
            crate::unavailable()
        );
        let e = g.poll(wgpu::PollType::Poll).unwrap_err();
        assert!(matches!(e, super::PollFailure::Lost(_)) && e.to_string().contains("lost"), "{e}");
        drop(held);
        println!("CHILD: survived");
    }

    /// A device that reports buffers past 4 GiB is held under what a shader can index, so a photo whose float
    /// buffer would cross 4 GiB takes the CPU path instead of rendering with its far part read as zeros.
    #[test]
    fn buffers_stay_where_a_shader_can_index_them() {
        let huge = wgpu::Limits { max_storage_buffer_binding_size: 64 << 30, max_buffer_size: 64 << 30, ..wgpu::Limits::default() };
        let c = super::capped(huge, None);
        assert!(c.max_storage_buffer_binding_size <= u64::from(u32::MAX));
        assert!(c.max_buffer_size <= u64::from(u32::MAX));
        assert_eq!(c.max_buffer_size % wgpu::COPY_BUFFER_ALIGNMENT, 0, "a capped size is still a legal buffer size");
        // A 400 MP RGB float image (about 4.8 GB) no longer fits, so it goes to the CPU.
        let rgb_f32_400mp = 400_000_000u64 * 3 * 4;
        assert!(rgb_f32_400mp > c.max_storage_buffer_binding_size);
        // An adapter already under the cap keeps its own limits.
        let small = wgpu::Limits { max_storage_buffer_binding_size: 1 << 29, max_buffer_size: 1 << 30, ..wgpu::Limits::default() };
        let c = super::capped(small, None);
        assert_eq!((c.max_storage_buffer_binding_size, c.max_buffer_size), (1 << 29, 1 << 30));
    }

    /// ``<PREFIX>_GPU_LIMITS`` caps the window's device as it caps a device of its own (review of
    /// PR #1065: adopting the window's device skipped it, so a 1024 × 1024 RGB float buffer — 12 MiB —
    /// was taken under an 8 MiB cap).
    #[test]
    fn the_limits_override_caps_an_adopted_device() {
        let big = wgpu::Limits { max_storage_buffer_binding_size: 1 << 30, max_buffer_size: 1 << 31, ..wgpu::Limits::default() };
        let c = super::capped(big.clone(), super::parse_limits("8"));
        assert_eq!((c.max_storage_buffer_binding_size, c.max_buffer_size), (8 << 20, 16 << 20));
        let c = super::capped(big.clone(), None);
        assert_eq!((c.max_storage_buffer_binding_size, c.max_buffer_size), (1 << 30, 1 << 31));

        let Some((device, queue, info)) = test_device() else {
            lcc_testkit::skip!(Gpu, "no GPU adapter");
            return;
        };
        let full = device.limits().max_storage_buffer_binding_size.min(device.limits().max_buffer_size);
        if full <= 12 << 20 {
            lcc_testkit::skip!(Gpu, "the adapter's buffers are already ≤ 12 MiB");
            return;
        }
        let g = super::Gpu::adopt_capped(device, queue, info, None, super::parse_limits("8")).expect("kernels build");
        assert!(g.window);
        assert_eq!(g.limit(), 8 << 20, "the cap applies to the adopted device");
        assert!(1024 * 1024 * 3 * 4 > g.limit(), "a 12 MiB buffer is over it");
    }

    /// A device as eframe makes the window's (the adapter's own limits).
    fn test_device() -> Option<(wgpu::Device, wgpu::Queue, wgpu::AdapterInfo)> {
        let backends = crate::backend::compute_backends()?;
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = backends;
        desc.backend_options = crate::backend::backend_options();
        let instance = crate::new_instance(desc);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).ok()?;
        let info = adapter.get_info();
        if info.device_type == wgpu::DeviceType::Cpu {
            return None;
        }
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("test window"),
            required_limits: adapter.limits(),
            ..Default::default()
        }))
        .ok()?;
        Some((device, queue, info))
    }

    /// An error a device raises outside a render's error scopes (on another thread) is that device's own record: a render
    /// that ran on it is redone on the CPU, one that ran on another card is kept. `Gpu::is_lost` alone missed it (only the
    /// device-lost callback and a panicking poll set that), so the render of a device that had raised an error was accepted.
    #[test]
    fn an_uncaptured_error_is_recorded_on_the_device_that_raised_it_only() {
        let (Some((da, qa, ia)), Some((db, qb, ib))) = (test_device(), test_device()) else {
            lcc_testkit::skip!(Gpu, "no GPU adapter");
            return;
        };
        let a = super::Gpu::adopt_capped(da, qa, ia, None, None).expect("kernels build");
        let b = super::Gpu::adopt_capped(db, qb, ib, None, None).expect("kernels build");
        assert!(!a.has_device_error() && !a.is_lost() && crate::device_failure_of(&a, false).is_none());
        // a buffer with no usage: a validation error the device reports to its uncaptured-error handler (no scope is open)
        let _bad = a.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("bad"),
            size: 16,
            usage: wgpu::BufferUsages::empty(),
            mapped_at_creation: false,
        });
        for _ in 0..200 {
            if a.has_device_error() {
                break;
            }
            let _ = a.poll(wgpu::PollType::Poll);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(a.has_device_error(), "the uncaptured error is recorded on its device");
        assert!(!a.is_lost(), "an error is not a loss: the test would have passed on `is_lost` alone otherwise");
        // (the device's own record of what it raised, whatever wgpu words it as)
        let raised = a.device_error().expect("the error is recorded");
        assert!(!raised.trim().is_empty(), "the record says something");
        assert_eq!(a.device_error().as_deref(), Some(raised.as_str()), "and keeps it");
        assert!(crate::device_failure_of(&a, false).is_some_and(|w| !w.is_empty()), "a render on it is not accepted");
        assert!(!b.has_device_error() && crate::device_failure_of(&b, false).is_none(), "the other card's render is kept");
        assert!(crate::device_failure_of(&b, true).is_some(), "the injected fault stands for the error");
    }

    /// What a failed wait does to a module's own device (the denoisers', the face models', CLIP's): a timeout is a busy GPU
    /// and fails the job only; a lost device is retired (and replaced); another poll error leaves the device be.
    #[test]
    fn a_failed_wait_retires_the_device_only_when_it_is_lost() {
        use super::{PollFailure, wait_outcome};
        let run = |waited: Result<wgpu::PollStatus, PollFailure>| {
            let mut retired = Vec::new();
            let r = wait_outcome(waited, "a tile", |why| retired.push(why.to_string()));
            (r, retired)
        };
        assert_eq!(run(Ok(wgpu::PollStatus::QueueEmpty)), (Ok(()), vec![]));
        let (r, retired) = run(Err(PollFailure::Timeout));
        assert!(r.is_err_and(|e| e.contains("did not finish")), "the job still fails");
        assert!(retired.is_empty(), "a slow job on a healthy card does not retire it: {retired:?}");
        let (r, retired) = run(Err(PollFailure::Other("wrong submission index".into())));
        assert!(r.is_err() && retired.is_empty(), "{retired:?}");
        let (r, retired) = run(Err(PollFailure::Lost("the device is lost".into())));
        assert!(r.is_err_and(|e| e.contains("lost")));
        assert_eq!(retired.len(), 1, "a lost device is retired once");
        assert!(retired[0].contains("a tile") && retired[0].contains("lost"), "{retired:?}");
    }

    /// The workgroup counts a pass is given are checked against the limit: exactly the limit is a dispatch, one more along
    /// any axis is not (the device would reject it, and that reads as a failed device). Counts as sizes saturate: 2^32
    /// groups is over the limit, not none.
    #[test]
    fn workgroup_counts_are_held_to_the_limit_at_below_and_above() {
        use super::{Groups, sat_u32};
        let limits = wgpu::Limits { max_compute_workgroups_per_dimension: 65535, ..wgpu::Limits::default() };
        let max = limits.max_compute_workgroups_per_dimension;
        assert_eq!(Groups::new(max, "k", [65535, 65535, 65535]), Ok(Groups([65535, 65535, 65535])), "at the limit");
        assert!(Groups::new(max, "k", [65534, 1, 1]).is_ok(), "below it");
        for over in [[65536, 1, 1], [1, 65536, 1], [1, 1, 65536], [1, 1, u32::MAX]] {
            let e = Groups::new(max, "k", over).expect_err("over the limit");
            assert!(e.starts_with("k: ") && e.contains("65535"), "{over:?}: {e}");
        }
        assert!(Groups::new(u32::MAX, "k", [u32::MAX; 3]).is_ok(), "no count is over a limit of u32::MAX");
        // as sizes
        assert_eq!(Groups::of(max, "k", [65535, 1, 1]), Ok(Groups([65535, 1, 1])));
        assert!(Groups::of(max, "k", [65536, 1, 1]).is_err());
        assert!(Groups::of(max, "k", [1usize << 32, 1, 1]).is_err(), "2^32 groups wrapped to none would pass");
        assert!(Groups::of(max, "k", [(1usize << 32) + 1, 1, 1]).is_err(), "and 2^32 + 1 to one");
        assert_eq!(sat_u32(u32::MAX as usize), u32::MAX);
        assert_eq!(sat_u32(u32::MAX as usize + 1), u32::MAX, "saturates, does not wrap");
        assert_eq!(sat_u32(usize::MAX), u32::MAX);
        assert_eq!(sat_u32(7), 7);
        // the early size check (CLIP's batches) is the same rule
        assert_eq!(super::check_groups(&limits, "k", &[[65535, 65535, 65535], [1, 1, 1]]), Ok(()), "at the limit");
        assert_eq!(super::check_groups(&limits, "k", &[]), Ok(()), "nothing to dispatch");
        let e = super::check_groups(&limits, "k", &[[1, 1, 1], [1, 65536, 1]]).expect_err("over the limit");
        assert!(e.starts_with("k: ") && e.contains("65535"), "{e}");
        // the grids the renderer builds saturate too
        assert_eq!(super::groups2(usize::MAX, 16, [1, 16]), [u32::MAX, 1, 1], "a grid of 2^64 columns is over every limit");
        assert_eq!(super::groups2((1 << 32) + 16, 16, [1, 16]), [u32::MAX, 1, 1], "and one of 2^32 + 16 is not 16");
        assert_eq!(super::groups2(33, 17, [16, 16]), [3, 2, 1], "an ordinary grid is rounded up");
        assert_eq!(super::groups1(1), [1, 1, 1]);
        assert_eq!(super::groups1(256 * 32768 + 1), [32768, 2, 1], "a long 1-D kernel wraps onto rows");
    }

    /// A panic out of `Device::poll` is a lost device whatever its text says (nothing decides by wgpu's wording: a
    /// reworded "lost" must not leave a lost device in service): the text is only the message.
    #[test]
    fn a_poll_panic_is_a_lost_device_whatever_it_says() {
        use super::{PollFailure, poll_panic};
        let lost = "Error in Device::poll: Validation Error\n\nCaused by:\n  Parent device is lost";
        assert_eq!(poll_panic(&lost), PollFailure::Lost(lost.into()), "a &str payload");
        assert_eq!(poll_panic(&lost.to_string()), PollFailure::Lost(lost.into()), "a String payload");
        let other = "index out of bounds: the len is 3 but the index is 7";
        assert_eq!(poll_panic(&other), PollFailure::Lost(other.into()), "an unrelated text: still a lost device, text kept");
        assert_eq!(poll_panic(&"wgpu says the adapter went away"), PollFailure::Lost("wgpu says the adapter went away".into()), "a reworded loss");
        assert!(matches!(poll_panic(&42u32), PollFailure::Lost(_)), "a payload that is no text");
    }

    /// End to end on a real device: a poll that panics with text that names no loss retires a module's own device (one with
    /// no lost flag of its own to ask), a typed timeout or other poll error does not.
    #[test]
    fn a_panicking_poll_on_a_module_device_retires_it_whatever_the_text() {
        use super::{SimulatedPoll, poll_device, simulate_poll, wait_outcome};
        let Some(g) = crate::device() else {
            lcc_testkit::skip!(Gpu, "no GPU device");
            return;
        };
        for (how, retires) in [
            (SimulatedPoll::Panic("index out of bounds: the len is 3 but the index is 7"), true),
            (SimulatedPoll::Panic(super::LOST_POLL_PANIC), true),
            (SimulatedPoll::Timeout, false),
            (SimulatedPoll::Other, false),
        ] {
            let sim = simulate_poll(how);
            let waited = poll_device(&g.device, wgpu::PollType::Poll);
            drop(sim);
            let mut retired = 0;
            let r = wait_outcome(waited, "a tile", |_| retired += 1);
            assert!(r.is_err(), "{how:?}: the job fails");
            assert_eq!(retired, usize::from(retires), "{how:?}");
        }
        // and a poll that is not simulated is no failure
        let mut retired = 0;
        assert!(wait_outcome(poll_device(&g.device, wgpu::PollType::Poll), "a tile", |_| retired += 1).is_ok());
        assert_eq!(retired, 0);
    }

    /// A device keeps the FIRST error it raised (the ones after it are usually its consequences).
    #[test]
    fn a_device_keeps_the_first_error_it_raised() {
        let into = std::sync::Mutex::new(None);
        super::record_device_error(&into, "first");
        super::record_device_error(&into, "a consequence");
        assert_eq!(into.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_deref(), Some("first"));
    }

    /// A timeout is its own kind of failure, not a message to be compared: the readback decides between a busy GPU (this
    /// render goes to the CPU) and a lost device (replaced) on it. Whatever wgpu words its errors, the kind survives.
    #[test]
    fn poll_failures_are_typed_not_matched_by_their_text() {
        use super::PollFailure;
        assert_eq!(PollFailure::from(wgpu::PollError::Timeout), PollFailure::Timeout);
        assert!(matches!(PollFailure::from(wgpu::PollError::WrongSubmissionIndex(1, 2)), PollFailure::Other(_)));
        // the text a person reads is unchanged
        assert_eq!(PollFailure::Timeout.to_string(), wgpu::PollError::Timeout.to_string());
        assert_eq!(PollFailure::Lost("the device is lost".into()).to_string(), "the device is lost");
    }

    /// The window's device is polled like the renderer's: a poll that panics (wgpu's do once a Vulkan or DX12 device is
    /// lost) is an error out of `read_texture`, not a panic through the screenshot that asked for it.
    #[test]
    fn read_texture_on_a_lost_device_is_an_error_not_a_panic() {
        let Some(g) = crate::device() else {
            lcc_testkit::skip!(Gpu, "no GPU device");
            return;
        };
        let texture = g.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("test frame"),
            size: wgpu::Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        assert!(super::read_texture(&g.device, &g.queue, &texture, 8, 8).is_ok(), "a healthy device reads it");
        let sim = super::simulate_poll(super::SimulatedPoll::Panic(super::LOST_POLL_PANIC));
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| super::read_texture(&g.device, &g.queue, &texture, 8, 8)));
        drop(sim);
        let r = r.expect("read_texture did not panic");
        assert!(r.as_ref().is_err_and(|e| e.contains("lost")), "{r:?}");
    }

    /// A dispatch over the device's workgroup limit is refused as a Limit for this render (the CPU redoes it), not
    /// recorded for the device to reject: that validation error read as a failed device, and retired the GPU for the session.
    #[test]
    fn a_dispatch_over_the_device_limit_fails_the_render_not_the_device() {
        let Some(g) = crate::device() else {
            lcc_testkit::skip!(Gpu, "no GPU device");
            return;
        };
        let (a, out) = (g.upload(&[0u32; 64]), g.upload(&[0u32; 64]));
        let max = g.device.limits().max_compute_workgroups_per_dimension;
        // (an adapter that reports u32::MAX has no count over its limit: nothing to refuse, and `max + 1` would overflow)
        let Some(over) = max.checked_add(1) else {
            lcc_testkit::skip!(Gpu, "the adapter's workgroup limit is u32::MAX: no dispatch is over it");
            return;
        };
        let _ = super::take_failure();
        let mut enc = g.encoder();
        g.run(&mut enc, "box_h", &[0; 5], &[Some(&a), Some(&out)], [max, 1, 1]);
        assert!(super::take_failure().is_none(), "exactly the limit is a dispatch");
        for groups in [[over, 1, 1], [1, over, 1], [1, 1, over], [u32::MAX, 1, 1]] {
            g.run(&mut enc, "box_h", &[0; 5], &[Some(&a), Some(&out)], groups);
            let f = super::take_failure().unwrap_or_else(|| panic!("{groups:?} was recorded"));
            assert_eq!(f.kind, super::FailKind::Limit, "{groups:?}: {}", f.reason);
        }
        assert!(crate::available(), "the device is still in use: {:?}", crate::unavailable());
        // (dropped unsubmitted: the test asks only what is recorded)
        drop(enc);
    }

    #[test]
    fn dispatches_stay_within_the_workgroup_limit() {
        // 1-D kernels over a 100 MP image and 2-D ones over 16k × 16k stay under 65535 per axis
        assert!(super::groups1(100_000_000 * 3).iter().all(|g| *g <= 65535));
        assert!(super::groups2(16384, 16384, [16, 16]).iter().all(|g| *g <= 65535));
    }
}
