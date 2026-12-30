//! The window's renderer and its fallback chain (crash report: on some Windows machines FXC fails
//! to compile egui's own shaders on DX12 — "The parameter is incorrect. (0x80070057)" in
//! `egui_pipeline` — and wgpu's default error handler panicked, killing the app at start-up).
//!
//! - **Windows:** each renderer of [`backend::window_renderer_order`] (Vulkan, DX12, GL, then
//!   eframe's glow; DX12 first on Windows on ARM, issue #1029) is *probed* before the window opens: a device is created with an error handler
//!   that logs instead of panicking, and egui's pipeline is built inside error scopes. The first
//!   that builds cleanly is handed to eframe as an existing device (so its error handler stays).
//! - **A probe that never returns** (issue #2503): while there is another renderer to go to, a probe gets twice
//!   [`lcc_engine::gpu::stall_limit`]; then it is recorded in `<config>/window-hung` and the app starts again, so
//!   the next renderer isn't kept waiting by the thread still inside the driver. The last one left is waited for.
//!   Renderers that hung or died are tried after the others until the next version, except one the environment
//!   names. `<PREFIX>_GPU_HANG=<backend>` acts such a driver out.
//! - **Everywhere:** a marker file names the renderer being started and is emptied once the
//!   window's renderer is up. Left behind — the start died or panicked — the next launch tries that
//!   renderer last; [`relaunch_after_failure`] starts that next launch right away. The copy that
//!   starts holds an OS lock on the marker, so a second copy starting at the same time sees a live
//!   start, not a dead one, and leaves the marker alone; a crash or kill releases the lock. A copy
//!   whose start hangs without dying still holds it: end it to clear the way.
//! - The renderer that worked is remembered (`<config>/window-renderer-2`, Windows only; the `-2`
//!   drops the DX12 that 26.45.4 remembered, so Vulkan is tried again: issue #934) and tried
//!   first next time. `<PREFIX>_GPU_BACKEND=dx12|vulkan|gl|glow` (or `WGPU_BACKEND`) forces one;
//!   Settings ▸ Performance ▸ Graphics interface puts DX12 or Vulkan first (issue #1736).
//! - **A device lost while running (issue #1194):** egui-wgpu skips a frame it cannot draw instead
//!   of panicking (#1098), so a window whose device is gone would skip every frame forever. The
//!   window's frames are watched ([`LossWatch`]): a long unbroken run of failed frames — shorter
//!   after the GPU reported a lost device — means the device is gone for good. The renderer is then
//!   recorded as lost (`<config>/window-lost`: later starts try it last for a week or until the
//!   next version, issue #1736), the library
//!   and settings are saved, the user is told in a native message box, and the app ends. eframe
//!   cannot rebuild a window's device in place (its painter, egui's textures and the GPU renderer's
//!   textures all live on the one device).

use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup, WgpuSetupExisting};
use eframe::wgpu;
use lcc_engine::gpu::backend::{self, Backends, WindowRenderer};
use lcc_engine::gpu::deadline::{self, Waited};
use lcc_engine::gpu::steps::Step;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Seek, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// Environment variable counting automatic relaunches after a failed start (bounds the chain). The
/// updater reads it too (`lcc_updater` `zipswap::WINDOW_RETRY`): a relaunch carries on the start of
/// a new version a zip update put in place.
const RETRY_VAR: &str = "WINDOW_RETRY";
/// Never more relaunches than renderers to try.
const MAX_RETRIES: u32 = 4;
/// Most bytes read from the marker (a renderer name is a few; the file is not trusted).
const MARKER_MAX: u64 = 256;

/// The window's renderer for this start.
pub struct Chosen {
    pub renderer: eframe::Renderer,
    pub wgpu_options: WgpuConfiguration,
    pub which: WindowRenderer,
    /// For the user: the last start failed with another renderer, or one failed now.
    pub notice: Option<String>,
}

/// Files under the settings folder (`None` dir: write nothing — `--memory`, `<PREFIX>_NO_PREFS`).
pub struct Files {
    dir: Option<PathBuf>,
    /// The marker this copy armed, with its lock held: the lock says "a start is in flight here".
    held: Mutex<Option<File>>,
}

impl Files {
    pub fn new(dir: Option<PathBuf>) -> Self {
        Self { dir, held: Mutex::new(None) }
    }
    fn held(&self) -> MutexGuard<'_, Option<File>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn marker(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|d| d.join("window-init.marker"))
    }
    fn lost(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|d| d.join("window-lost"))
    }
    /// The renderer whose device was lost while running, while that record is current (see
    /// [`lost_record`]). A stale record is deleted with the remembered renderer, which may only be
    /// the fallback the loss forced (issue #1736), so the platform order applies again.
    pub fn lost_renderer(&self) -> Option<WindowRenderer> {
        let p = self.lost()?;
        let text = read_capped(&p)?;
        match lost_record(&text, env!("CARGO_PKG_VERSION"), chrono::Utc::now().timestamp()) {
            LostRecord::Current(r) => Some(r),
            LostRecord::Stale(r) => {
                log::info!("window: the {} renderer's lost device is old news; trying the usual order again", r.name());
                let _ = std::fs::remove_file(p);
                if let Some(m) = self.remembered() {
                    let _ = std::fs::remove_file(m);
                }
                None
            }
            LostRecord::Unreadable => None,
        }
    }
    /// The window's device was lost for good with `r`: tried last until the record goes stale, and
    /// no longer the remembered one.
    pub fn record_lost(&self, r: WindowRenderer) {
        if let Some(p) = self.lost() {
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let text = format!("{}\n{}\n{}\n", r.name(), env!("CARGO_PKG_VERSION"), chrono::Utc::now().timestamp());
            let written = std::fs::File::create(&p).and_then(|mut f| {
                std::io::Write::write_all(&mut f, text.as_bytes())?;
                f.sync_all()
            });
            if let Err(e) = written {
                log::warn!("window: could not write {}: {e}", p.display());
            }
        }
        if let Some(p) = self.remembered()
            && Self::read(Some(p.clone())) == Some(r)
        {
            let _ = std::fs::remove_file(p);
        }
    }
    fn hung(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|d| d.join("window-hung"))
    }
    /// The renderers a start of this version hung or died in, `failed` (the last start's) added. Kept across starts so
    /// processing leaves their drivers alone ([`backend::avoid_compute_backends`]); a new version tries them again.
    pub fn hung_renderers(&self, failed: Option<WindowRenderer>) -> Vec<WindowRenderer> {
        let Some(p) = self.hung() else { return failed.into_iter().collect() };
        let text = read_capped(&p).unwrap_or_default();
        let version = env!("CARGO_PKG_VERSION");
        let mut hung: Vec<WindowRenderer> = text
            .lines()
            .filter_map(|l| l.split_once(' '))
            .filter(|(_, v)| v.trim() == version)
            .filter_map(|(name, _)| WindowRenderer::parse(name))
            .collect();
        if let Some(r) = failed.filter(|r| !hung.contains(r)) {
            hung.push(r);
            let text: String = hung.iter().map(|r| format!("{} {version}\n", r.name())).collect();
            let written = p.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&p, text));
            if let Err(e) = written {
                log::warn!("window: could not write {}: {e}", p.display());
            }
        }
        hung
    }
    fn remembered(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|d| d.join("window-renderer-2"))
    }
    fn read(p: Option<PathBuf>) -> Option<WindowRenderer> {
        lcc_readcap::read_text(&p?, MARKER_MAX, lcc_readcap::Follow::Links).ok().as_deref().and_then(WindowRenderer::parse)
    }
    fn write(p: Option<PathBuf>, r: WindowRenderer) {
        let Some(p) = p else { return };
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        // on disk before the driver is touched: a driver fault can take the machine down with it
        let written = std::fs::File::create(&p).and_then(|mut f| {
            std::io::Write::write_all(&mut f, format!("{}\n", r.name()).as_bytes())?;
            f.sync_all()
        });
        if let Err(e) = written {
            log::warn!("window: could not write {}: {e}", p.display());
        }
    }
    /// The renderer the last start died in (marker left behind), clearing the marker. A marker
    /// whose lock another running copy holds is that copy's start in flight: not a failure, not
    /// touched. A marker without a lock holder (a crash, an older version's) is a failed start.
    /// An empty or unparseable marker names no failed start.
    pub fn take_failed(&self) -> Option<WindowRenderer> {
        let m = self.marker()?;
        // a marker that can't be written is still read (and `clear` deletes it if it can't be emptied)
        let mut f = OpenOptions::new().read(true).write(true).open(&m).or_else(|_| File::open(&m)).ok()?;
        match f.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return None,
            // a file system without locks: read it as before
            Err(TryLockError::Error(e)) => log::warn!("window: can't lock {}: {e}", m.display()),
        }
        // through the locked handle (on Windows a lock refuses reads through any other); capped:
        // a renderer name is a few bytes and the file may hold anything
        let mut bytes = Vec::new();
        // (what was read before an error is kept, as it always was)
        let _ = lcc_readcap::read_to_end_at_most(&mut f, &mut bytes, MARKER_MAX);
        if !bytes.is_empty() {
            Self::clear(&f, Some(m));
        }
        let _ = f.unlock();
        WindowRenderer::parse(&String::from_utf8_lossy(&bytes))
    }
    /// Empty the marker through its locked handle; only if that fails, delete it.
    fn clear(f: &File, path: Option<PathBuf>) {
        if f.set_len(0).is_err()
            && let Some(p) = path
        {
            let _ = std::fs::remove_file(p);
        }
    }
    /// Before the window opens: record what is being started, holding the marker's lock until
    /// the start finishes. Another copy's start in flight keeps its marker (this one writes none).
    pub fn arm(&self, r: WindowRenderer) {
        let Some(p) = self.marker() else { return };
        let mut held = self.held();
        if held.is_none() {
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let f = match OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&p) {
                Ok(f) => f,
                Err(e) => return log::warn!("window: could not write {}: {e}", p.display()),
            };
            match f.try_lock() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => {
                    return log::info!("window: another copy is starting its window; no marker written");
                }
                Err(TryLockError::Error(e)) => log::warn!("window: can't lock {}: {e}", p.display()),
            }
            *held = Some(f);
        }
        let Some(f) = held.as_mut() else { return };
        // on disk before the driver is touched: a driver fault can take the machine down with it
        let written =
            f.set_len(0).and_then(|()| f.rewind()).and_then(|()| f.write_all(format!("{}\n", r.name()).as_bytes())).and_then(|()| f.sync_all());
        if let Err(e) = written {
            log::warn!("window: could not write {}: {e}", p.display());
        }
    }
    /// The window's renderer is up: empty the marker (it is never deleted, so every copy locks the
    /// same file; an empty one names no failed start) and (Windows) remember the renderer.
    pub fn started(&self, r: WindowRenderer) {
        if let Some(f) = self.held().take() {
            Self::clear(&f, self.marker());
            let _ = f.unlock();
        }
        // a renderer started only because another lost its device is not remembered: once that
        // record goes stale the usual order applies again (issue #1736)
        if cfg!(windows) && self.lost_renderer().is_none_or(|l| l == r) {
            Self::write(self.remembered(), r);
        }
    }
    /// Whether this copy armed the marker and the start has not come up.
    pub fn armed(&self) -> bool {
        self.held().is_some()
    }
    /// Hand the marker on: keep the file, drop the lock, so the copy started next reads it as the
    /// failed start (this copy is still alive, and would otherwise look like a start in flight).
    fn release_for_relaunch(&self) {
        if let Some(f) = self.held().take() {
            let _ = f.unlock();
        }
    }
}

/// How long a lost device keeps its renderer last (issue #1736: a GPU reset caused by other work,
/// such as face recognition, says little about the window's renderer); a new version also retries it.
const LOST_FOR_SECS: i64 = 7 * 24 * 60 * 60;

/// What `<config>/window-lost` says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LostRecord {
    /// Lost with this version, less than [`LOST_FOR_SECS`] ago: tried last.
    Current(WindowRenderer),
    /// Lost with another version (or one that wrote no version), or long ago: tried again.
    Stale(WindowRenderer),
    Unreadable,
}

/// Reads a lost record (`name`, `version`, `unix seconds`, one per line) at `now`. The file is
/// not trusted: anything that doesn't parse names no renderer; a time in the future counts as now.
fn lost_record(text: &str, version: &str, now: i64) -> LostRecord {
    let mut lines = text.lines().map(str::trim);
    let Some(r) = lines.next().and_then(WindowRenderer::parse) else { return LostRecord::Unreadable };
    let same_version = lines.next() == Some(version);
    let at = lines.next().and_then(|t| t.parse::<i64>().ok());
    match at {
        Some(at) if same_version && now.saturating_sub(at) < LOST_FOR_SECS => LostRecord::Current(r),
        _ => LostRecord::Stale(r),
    }
}

/// A small settings file as text (at most [`MARKER_MAX`] bytes; the file is not trusted).
fn read_capped(p: &std::path::Path) -> Option<String> {
    let bytes = lcc_readcap::read_prefix(p, MARKER_MAX, lcc_readcap::Follow::Links).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The graphics APIs behind `renderers` (glow is none of them).
fn wgpu_backends(renderers: &[WindowRenderer]) -> wgpu::Backends {
    renderers.iter().fold(wgpu::Backends::empty(), |all, r| match r {
        WindowRenderer::Wgpu(b) => all | *b,
        WindowRenderer::Glow => all,
    })
}

/// The renderer for this start: see the module docs. `preferred` is Settings ▸ Performance ▸
/// Graphics interface (issue #1736): first unless the environment forces another or a start hung or
/// died in it, and never moved last by a lost device.
pub fn choose(files: &Files, compose_window: bool, preferred: Option<WindowRenderer>) -> Chosen {
    let forced = backend::forced_window_renderer(lcc_brand::env("GPU_BACKEND").as_deref(), std::env::var("WGPU_BACKEND").ok().as_deref());
    let failed = files.take_failed();
    // only Windows probes the window's renderer, and only there is there another to go to
    let mut hung = if cfg!(windows) { files.hung_renderers(failed) } else { Vec::new() };
    // before the remembered renderer is read: a stale lost record deletes it
    let lost = files.lost_renderer();
    let remembered = if cfg!(windows) { Files::read(files.remembered()) } else { None };
    let compiled = wgpu::Instance::enabled_backend_features();
    let os = backend::this_platform();
    let order = backend::window_renderer_order(forced, remembered, failed, os, compiled, true);
    let order = demote_hung(prefer(demote_lost(order, forced.or(preferred), lost), forced, preferred, failed), &hung, forced);
    let mut problems = Vec::new();
    let chosen = if cfg!(windows) {
        let probing = Probing {
            forced,
            // twice what a listing gets: a cold shader compile on DX12 takes half a minute on some machines
            limit: lcc_engine::gpu::stall_limit().saturating_mul(2),
            probe: Arc::new(move |b| {
                backend::simulate_hang(b);
                probe(b, compose_window)
            }),
            // a new process: the thread still in the driver may hold the loader lock, which another driver would wait for
            give_up: &|| {
                if relaunch_after_failure(files, Vec::new()) {
                    // not `exit`: unloading libraries waits for that lock too
                    std::process::abort();
                }
                false
            },
        };
        pick_probed(files, &order, &mut problems, &mut hung, probing)
    } else if forced == Some(WindowRenderer::Glow) || (forced.is_none() && failed.is_some_and(|f| f != WindowRenderer::Glow)) {
        // elsewhere eframe's own wgpu set-up stays the default; glow after a failed start
        Some((WindowRenderer::Glow, None))
    } else {
        Some((WindowRenderer::Wgpu(backend::window_backends()), None))
    };
    let (which, existing) = chosen.unwrap_or((WindowRenderer::Glow, None));
    if cfg!(windows) {
        // with the ones given up on in this start, when it went on in this process
        backend::avoid_compute_backends(wgpu_backends(&hung));
    }
    let notice = user_notice(failed, forced, &problems, which);
    log::info!("window: renderer {} (order {:?})", which.name(), order.iter().map(|r| r.name()).collect::<Vec<_>>());
    let mut wgpu_options = base_options();
    let renderer = match (which, existing) {
        (WindowRenderer::Glow, _) => eframe::Renderer::Glow,
        (WindowRenderer::Wgpu(_), Some(e)) => {
            wgpu_options.wgpu_setup = WgpuSetup::Existing(e);
            eframe::Renderer::Wgpu
        }
        (WindowRenderer::Wgpu(b), None) => {
            if let WgpuSetup::CreateNew(n) = &mut wgpu_options.wgpu_setup {
                n.instance_descriptor.backends = b;
            }
            eframe::Renderer::Wgpu
        }
    };
    Chosen { renderer, wgpu_options, which, notice }
}

/// The renderer chosen in Settings goes first, unless the environment forces one or the last
/// start died in it (then the fallback chain takes over, as for the remembered renderer).
fn prefer(
    mut order: Vec<WindowRenderer>,
    forced: Option<WindowRenderer>,
    preferred: Option<WindowRenderer>,
    failed: Option<WindowRenderer>,
) -> Vec<WindowRenderer> {
    if forced.is_none()
        && let Some(p) = preferred.filter(|p| Some(*p) != failed)
        && let Some(i) = order.iter().position(|r| *r == p)
    {
        let r = order.remove(i);
        order.insert(0, r);
    }
    order
}

/// A renderer whose device was lost while running goes last (unless the environment or the
/// Settings choice names it).
fn demote_lost(mut order: Vec<WindowRenderer>, forced: Option<WindowRenderer>, lost: Option<WindowRenderer>) -> Vec<WindowRenderer> {
    if let Some(l) = lost.filter(|l| Some(*l) != forced)
        && let Some(i) = order.iter().position(|r| *r == l)
    {
        let r = order.remove(i);
        order.push(r);
    }
    order
}

/// Watches the window's frames for a device that is gone for good (issue #1194). A skipped frame
/// is harmless: any frame that gets its surface texture starts the count again.
#[derive(Debug, Default)]
pub struct LossWatch {
    streak: u32,
    since: Option<std::time::Instant>,
    tripped: bool,
}

/// Failed frames in a row, and for how long, that mean the device is gone: after the GPU reported
/// a lost device, and without such a report (a device of its own, or GPU rendering off).
const AFTER_LOSS: (u32, std::time::Duration) = (30, std::time::Duration::from_secs(2));
const WITHOUT_LOSS: (u32, std::time::Duration) = (600, std::time::Duration::from_secs(20));

impl LossWatch {
    /// A frame got its surface texture.
    pub fn acquired(&mut self) {
        self.streak = 0;
        self.since = None;
    }
    /// The window got a new device: its frames count from nothing again, even after the watch tripped.
    pub fn recovered(&mut self) {
        *self = LossWatch::default();
    }
    /// A frame was dropped at `now` (`device_lost`: the GPU reported a lost device). `true` once,
    /// when the window's device is judged gone for good.
    pub fn dropped(&mut self, now: std::time::Instant, device_lost: bool) -> bool {
        self.streak = self.streak.saturating_add(1);
        let since = *self.since.get_or_insert(now);
        let (n, d) = if device_lost { AFTER_LOSS } else { WITHOUT_LOSS };
        if !self.tripped && self.streak >= n && now.saturating_duration_since(since) >= d {
            self.tripped = true;
            return true;
        }
        false
    }
}

/// Whether a dropped frame counts towards a lost device: not a hidden window (`Occluded`), one
/// being resized (`Outdated`, reconfigured right away), or a compositor that hands out no frame
/// for now (`Timeout`: a minimised or covered window can time out for as long as it stays hidden,
/// and the device is fine).
fn counts_as_failure(status: &wgpu::CurrentSurfaceTexture) -> bool {
    !matches!(
        status,
        wgpu::CurrentSurfaceTexture::Occluded
            | wgpu::CurrentSurfaceTexture::Outdated
            | wgpu::CurrentSurfaceTexture::Timeout
            | wgpu::CurrentSurfaceTexture::Success(_)
            | wgpu::CurrentSurfaceTexture::Suboptimal(_)
    )
}

static WATCH: std::sync::Mutex<LossWatch> = std::sync::Mutex::new(LossWatch { streak: 0, since: None, tripped: false });
static LOST: std::sync::Mutex<Option<WindowRenderer>> = std::sync::Mutex::new(None);
static CTX: std::sync::OnceLock<eframe::egui::Context> = std::sync::OnceLock::new();

fn watch() -> std::sync::MutexGuard<'static, LossWatch> {
    WATCH.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn is_device_lost_status(status: &wgpu::CurrentSurfaceTexture, engine_lost: bool) -> bool {
    engine_lost || matches!(status, wgpu::CurrentSurfaceTexture::Lost)
}

/// Watch the window's frames (see [`LossWatch`]); `which` is recorded in `files` when its device
/// is judged lost. egui-wgpu's own handling of each dropped frame is kept.
pub fn watch_device_loss(options: &mut WgpuConfiguration, files: std::sync::Arc<Files>, which: WindowRenderer) {
    let inner = options.on_surface_status.clone();
    options.on_surface_status = std::sync::Arc::new(move |status| {
        let action = inner(status);
        let device_lost = is_device_lost_status(status, lcc_engine::gpu::last_loss().is_some());
        if counts_as_failure(status) && watch().dropped(std::time::Instant::now(), device_lost) {
            log::error!("window: the {} renderer has drawn nothing since its GPU device was lost ({status:?}); ending the run", which.name());
            // on disk now: the process may yet be ended by hand
            files.record_lost(which);
            *LOST.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(which);
            if let Some(ctx) = CTX.get() {
                ctx.request_repaint();
            }
        }
        action
    });
    // (glow has no surface to wait for)
    FRAME_ACQUIRED.store(which == WindowRenderer::Glow, Ordering::Relaxed);
    options.on_frame_acquired = Some(std::sync::Arc::new(|| {
        FRAME_ACQUIRED.store(true, Ordering::Relaxed);
        watch().acquired();
    }));
}

static FRAME_ACQUIRED: AtomicBool = AtomicBool::new(false);

/// Whether a frame has had something to be painted into, so it can have reached the screen: the first
/// frames are dropped while the window is still hidden.
pub fn frame_acquired() -> bool {
    FRAME_ACQUIRED.load(Ordering::Relaxed)
}

static REPLACED: std::sync::Mutex<Option<usize>> = std::sync::Mutex::new(None);

/// A window whose device ran out of memory or was lost gets a new one instead of staying blank (a 748-photo import ran
/// the device out of memory and the window never drew again): egui-wgpu makes the device after a run of failed frames
/// and re-uploads egui's textures (`vendor/egui-wgpu/src/recover.rs`); the app is told by [`take_device_replaced`].
/// Not while the GPU renderer works on the window's device (it holds the old one; its recovery is renderer-wide): the
/// window then ends the run as before ([`LossWatch`]).
pub fn recover_window_device(options: &mut WgpuConfiguration) {
    options.replace_device = Some(std::sync::Arc::new(|adapter, desc| {
        if lcc_engine::gpu::on_window_device() {
            return Err("the GPU renderer works on the window's device".to_string());
        }
        let (device, queue) = pollster::block_on(adapter.request_device(desc)).map_err(|e| e.to_string())?;
        install_error_handler(&device);
        Ok((device, queue))
    }));
    options.on_device_replaced = Some(std::sync::Arc::new(|replaced| {
        // the new device starts a new count (and a lost-device verdict on the old one no longer holds)
        watch().recovered();
        LOST.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        *REPLACED.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(replaced.lost_textures.len());
        if let Some(ctx) = CTX.get() {
            ctx.request_repaint();
        }
    }));
}

/// `Some(n)` once after the window got a new device: `n` textures the app had put on the old one itself are gone.
pub fn take_device_replaced() -> Option<usize> {
    REPLACED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
}

/// The window's context, so a lost device can wake the app (see [`watch_device_loss`]).
pub fn set_context(ctx: &eframe::egui::Context) {
    let _ = CTX.set(ctx.clone());
}

/// The renderer whose device was judged lost for good (once): the app should save and end.
pub fn take_device_lost() -> Option<WindowRenderer> {
    LOST.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
}

/// What to tell the user when the window's device was lost with `which`.
pub fn lost_text(which: WindowRenderer) -> String {
    format!(
        "its window stopped drawing: the graphics driver lost the {} renderer's GPU device. The library and settings were saved. \
         {app} draws its window with another renderer from its next start; {var}=dx12, vulkan, gl or glow chooses one \
         (see docs/gpu-pipeline.md → Troubleshooting)",
        which.name(),
        app = lcc_brand::DISPLAY_NAME,
        var = lcc_brand::env_var("GPU_BACKEND"),
    )
}

/// What to tell the user about the window's renderer. A renderer that failed its probe is skipped
/// silently (it is logged, and the one that worked is remembered): the app works, so a pop-up with
/// wgpu's error only alarms (#1624). Shown: the last start died, or the forced renderer failed.
fn user_notice(failed: Option<WindowRenderer>, forced: Option<WindowRenderer>, problems: &[String], which: WindowRenderer) -> Option<String> {
    let mut notice = failed.map(|f| format!("The window could not start with its {} renderer last time.", f.name()));
    if forced.is_some() && !problems.is_empty() {
        notice = Some(format!("{} {}", notice.unwrap_or_default(), problems.join(" ")).trim().to_string());
    }
    notice.map(|n| {
        format!(
            "{n} {app} now draws its window with {}. To choose another, start {app} with {var}=dx12, vulkan, gl or glow \
             (see docs/gpu-pipeline.md → Troubleshooting).",
            which.name(),
            app = lcc_brand::DISPLAY_NAME,
            var = lcc_brand::env_var("GPU_BACKEND"),
        )
    })
}

/// eframe's defaults with the app's backends and DX12 shader compiler (issues #136, #471).
///
/// Taken from `NativeOptions::default()`, whose surface is egui-wgpu's `LOW_LATENCY` (one frame in
/// flight; two drawables on Metal). `WgpuConfiguration::default()` is `HIGH_THROUGHPUT` instead (two
/// frames queued, three drawables): every drag, slider and crop handle reached the screen a frame
/// later than eframe's default. Live window resizing still gets three drawables from egui-wgpu.
pub fn base_options() -> WgpuConfiguration {
    let mut c = eframe::NativeOptions::default().wgpu_options;
    if let WgpuSetup::CreateNew(n) = &mut c.wgpu_setup {
        n.instance_descriptor.backends = backend::window_backends();
        n.instance_descriptor.backend_options = backend::backend_options();
        // no indirect-call validation pipeline: Intel Metal fails to compile it and the window never opens (#250)
        n.instance_descriptor.flags = backend::instance_flags_from_env(n.instance_descriptor.flags);
        // the GPU renderer may run on this device (`lcc_gpu::adopt_window_device`): it needs the
        // adapter's buffer limits (a 24 MP photo is a 275 MiB buffer), not wgpu's defaults
        let default = n.device_descriptor.clone();
        n.device_descriptor = std::sync::Arc::new(move |adapter| {
            if adapter.get_info().backend == wgpu::Backend::Gl {
                return default(adapter);
            }
            wgpu::DeviceDescriptor { label: Some("window"), required_limits: adapter.limits(), ..Default::default() }
        });
    }
    c
}

/// How [`pick_probed`] tries the renderers.
struct Probing<'a, E> {
    /// The renderer the environment names: waited for however long it takes.
    forced: Option<WindowRenderer>,
    /// How long a probe is given while there is another renderer to go to.
    limit: Duration,
    probe: Arc<dyn Fn(Backends) -> Result<E, String> + Send + Sync>,
    /// A probe was given up on: `true` when this process is done with the start (another takes over).
    give_up: &'a dyn Fn() -> bool,
}

/// The first renderer of `order` whose probe passes, or glow. `None`: none did, or another process takes over.
fn pick_probed<E: Send + 'static>(
    files: &Files,
    order: &[WindowRenderer],
    problems: &mut Vec<String>,
    // those that hung or died in earlier starts; the ones given up on here are added
    hung: &mut Vec<WindowRenderer>,
    probing: Probing<'_, E>,
) -> Option<(WindowRenderer, Option<E>)> {
    for &r in order {
        match r {
            WindowRenderer::Glow => return Some((r, None)),
            WindowRenderer::Wgpu(b) => {
                // name the renderer being probed before the crash-prone device
                // creation and egui pipeline compile: if the driver kills the
                // start, the marker survives so the next launch tries it last
                files.arm(r);
                // the last one left is never given up on for time alone: a very slow machine still starts
                let another = order.iter().any(|o| *o != r && !hung.contains(o));
                let limit = (probing.forced != Some(r) && another).then_some(probing.limit);
                let step = Step::begin(format!("probing the {} renderer", r.name()));
                let probe = Arc::clone(&probing.probe);
                let probed = match deadline::within(limit, move || probe(b)) {
                    Waited::Done(probed) => probed,
                    Waited::Failed => Err("panicked".into()),
                    Waited::TimedOut => {
                        step.ended("timed out");
                        let secs = probing.limit.as_secs();
                        log::error!("window: the {} renderer did not answer in {secs} s; giving up on it", r.name());
                        problems.push(format!("The {} renderer did not answer.", r.name()));
                        hung.push(r);
                        files.hung_renderers(Some(r));
                        if (probing.give_up)() {
                            return None;
                        }
                        continue;
                    }
                };
                step.ended(if probed.is_ok() { "passed" } else { "failed" });
                match probed {
                    Ok(e) => return Some((r, Some(e))),
                    Err(e) => {
                        log::error!("window: the {} renderer failed: {e}", r.name());
                        problems.push(format!("The {} renderer failed ({e}).", r.name()));
                    }
                }
            }
        }
    }
    None
}

/// Renderers that hung or died go after the others, keeping their order, except the one the environment names.
fn demote_hung(order: Vec<WindowRenderer>, hung: &[WindowRenderer], forced: Option<WindowRenderer>) -> Vec<WindowRenderer> {
    let (mut first, last): (Vec<_>, Vec<_>) = order.into_iter().partition(|r| forced == Some(*r) || !hung.contains(r));
    first.extend(last);
    first
}

/// Create a device on `backends` and build egui's pipeline on it; any wgpu error is returned.
fn probe(backends: Backends, compose_window: bool) -> Result<WgpuSetupExisting, String> {
    let instance = lcc_engine::gpu::new_instance(wgpu::InstanceDescriptor {
        backends,
        flags: backend::instance_flags_from_env(wgpu::InstanceFlags::from_build_config().with_env()),
        backend_options: presentation_options(backends, compose_window),
        memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
        display: None,
    });
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::from_env().unwrap_or(wgpu::PowerPreference::HighPerformance),
        ..Default::default()
    }))
    .map_err(|e| format!("no adapter: {e}"))?;
    // (not GL: the adapter's own limits, which the GPU renderer needs when it adopts this device)
    let base = if adapter.get_info().backend == wgpu::Backend::Gl { wgpu::Limits::downlevel_webgl2_defaults() } else { adapter.limits() };
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("egui wgpu device"),
        // (GL takes the conservative defaults for everything else, whose 2048 is too small for a window)
        required_limits: wgpu::Limits { max_texture_dimension_2d: adapter.limits().max_texture_dimension_2d, ..base },
        ..Default::default()
    }))
    .map_err(|e| format!("{}: no device: {e}", adapter.get_info().name))?;
    install_error_handler(&device);
    check_pipeline(&device, |d| {
        drop(eframe::egui_wgpu::Renderer::new(d, wgpu::TextureFormat::Bgra8Unorm, eframe::egui_wgpu::RendererOptions::default()));
    })?;
    Ok(WgpuSetupExisting { instance, adapter, device, queue })
}

/// wgpu's default handler for errors outside an error scope panics ("Handling wgpu errors as
/// fatal by default"); this one logs.
pub fn install_error_handler(device: &wgpu::Device) {
    device.on_uncaptured_error(std::sync::Arc::new(|e| log::error!("window: wgpu error: {e}")));
}

/// Run `build` inside validation, internal and out-of-memory error scopes: the first error is
/// returned instead of reaching the uncaptured-error handler.
pub fn check_pipeline(device: &wgpu::Device, build: impl FnOnce(&wgpu::Device)) -> Result<(), String> {
    let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    build(device);
    let errors = [pollster::block_on(validation.pop()), pollster::block_on(internal.pop()), pollster::block_on(oom.pop())];
    match errors.into_iter().flatten().next() {
        Some(e) => Err(e.to_string()),
        None => Ok(()),
    }
}

/// The start failed (error or panic) before the window's renderer came up: start the app again,
/// which then tries the next renderer. `false`: not relaunched (it came up, nothing written to
/// disk, or the retries are used up).
pub fn relaunch_after_failure(files: &Files, opened: Vec<String>) -> bool {
    if !files.armed() {
        return false;
    }
    // this start failed: the marker now belongs to the next one (relaunched, or started later while
    // this copy shows its error), and a lock still held here would hide it from that one
    files.release_for_relaunch();
    let tries = lcc_brand::env(RETRY_VAR).and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
    if tries >= MAX_RETRIES {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else { return false };
    log::warn!("window: the renderer failed to start; starting again with the next one");
    std::process::Command::new(exe)
        .args(std::env::args_os().skip(1))
        // files the system handed this launch (macOS: opened from Finder), so the next one imports them
        .args(opened)
        .env(lcc_brand::env_var(RETRY_VAR), (tries + 1).to_string())
        .spawn()
        .map_err(|e| log::error!("window: could not start again: {e}"))
        .is_ok()
}

/// Only DX12 windows use the compositor; fallback renderers retain their normal presentation.
/// Adapted from kmnkv1's PhotoCraft PR #7035.
pub fn composes_window(enabled: bool, renderer: WindowRenderer) -> bool {
    cfg!(target_os = "windows") && enabled && renderer == WindowRenderer::Wgpu(Backends::DX12)
}

/// Select DirectComposition for opted-in Windows DX12 windows, preserving
/// the default presentation options for other renderers.
fn presentation_options(backends: Backends, enabled: bool) -> wgpu::BackendOptions {
    let mut options = backend::backend_options();
    if composes_window(enabled, WindowRenderer::Wgpu(backends)) {
        options.dx12.presentation_system = wgpu::Dx12SwapchainKind::DxgiFromVisual;
    }
    options
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("app-window-gpu-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// Bytes in the marker, `None` when the file is gone (metadata, not a read: on Windows a held
    /// lock refuses reads).
    fn marker_len(f: &Files) -> Option<u64> {
        std::fs::metadata(f.marker().unwrap()).ok().map(|m| m.len())
    }

    /// The marker names the renderer being started; left behind by a copy that is gone, the next
    /// start reads it as the failed one (and clears it); a good start clears it and remembers
    /// the renderer (Windows).
    #[test]
    fn marker_records_the_failed_renderer() {
        let d = dir("marker");
        let f = Files::new(Some(d.clone()));
        let dx = WindowRenderer::Wgpu(Backends::DX12);
        f.arm(dx);
        assert!(f.armed() && marker_len(&f) > Some(0));
        // the start died: the OS releases its lock, the marker stays (unlocked by hand: a sibling
        // test spawning a process can hold a copy of our descriptor, and a flock lasts while one is open)
        f.release_for_relaunch();
        drop(f);
        let next = Files::new(Some(d.clone()));
        assert_eq!(next.take_failed(), Some(dx));
        assert_eq!(marker_len(&next), Some(0), "taken: the marker is emptied, not deleted");
        assert_eq!(next.take_failed(), None);
        next.arm(WindowRenderer::Glow);
        next.started(WindowRenderer::Glow);
        assert!(!next.armed() && marker_len(&next) == Some(0));
        assert_eq!(Files::read(next.remembered()), cfg!(windows).then_some(WindowRenderer::Glow));
        // nothing written without a settings folder
        let none = Files::new(None);
        none.arm(dx);
        assert!(!none.armed() && !relaunch_after_failure(&none, Vec::new()));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A second copy started on the same settings folder while the first is still starting finds
    /// the first's marker: that is a start in flight, not a failure. It leaves the marker (and
    /// the first's later clean start) alone, and writes none of its own.
    #[test]
    fn a_marker_of_a_live_copy_is_not_a_failure() {
        let d = dir("live-marker");
        let first = Files::new(Some(d.clone()));
        let vk = WindowRenderer::Wgpu(Backends::VULKAN);
        first.arm(vk);
        let second = Files::new(Some(d.clone()));
        assert_eq!(second.take_failed(), None, "the first copy is still starting");
        assert!(marker_len(&second) > Some(0), "its marker is not cleared");
        second.arm(WindowRenderer::Glow);
        assert!(!second.armed(), "the second copy does not take over the first's marker");
        second.started(WindowRenderer::Glow);
        assert!(marker_len(&second) > Some(0), "nor does its start clear it");
        first.started(vk);
        assert_eq!(marker_len(&first), Some(0));
        assert_eq!(Files::new(Some(d.clone())).take_failed(), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The relaunch after a failed start hands the marker on while the failed copy is still alive:
    /// the copy it starts reads the failed renderer from it.
    #[test]
    fn the_relaunched_copy_reads_the_marker_of_its_failed_parent() {
        let d = dir("relaunch-marker");
        let parent = Files::new(Some(d.clone()));
        let dx = WindowRenderer::Wgpu(Backends::DX12);
        parent.arm(dx);
        parent.release_for_relaunch();
        assert!(!parent.armed());
        assert_eq!(Files::new(Some(d.clone())).take_failed(), Some(dx));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A marker that can be read but not written (its permissions changed, a settings folder
    /// copied from another account) still names the failed start: the next start does not retry
    /// the renderer that died.
    #[test]
    fn a_read_only_marker_still_names_the_failed_start() {
        let d = dir("read-only-marker");
        let first = Files::new(Some(d.clone()));
        let vk = WindowRenderer::Wgpu(Backends::VULKAN);
        first.arm(vk);
        first.release_for_relaunch();
        drop(first);
        let path = d.join("window-init.marker");
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&path, perms).unwrap();
        assert_eq!(Files::new(Some(d.clone())).take_failed(), Some(vk));
        if let Ok(m) = std::fs::metadata(&path) {
            let mut perms = m.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            let _ = std::fs::set_permissions(&path, perms);
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_hung_renderer_is_remembered_until_the_next_version() {
        let d = dir("hung");
        let vk = WindowRenderer::Wgpu(Backends::VULKAN);
        let dx = WindowRenderer::Wgpu(Backends::DX12);
        let files = Files::new(Some(d.clone()));
        assert_eq!(files.hung_renderers(None), []);
        assert_eq!(files.hung_renderers(Some(vk)), [vk]);
        // later starts that fail at nothing still know
        assert_eq!(Files::new(Some(d.clone())).hung_renderers(None), [vk]);
        assert_eq!(files.hung_renderers(Some(dx)), [vk, dx]);
        assert_eq!(wgpu_backends(&files.hung_renderers(Some(WindowRenderer::Glow))), Backends::VULKAN | Backends::DX12);
        std::fs::write(d.join("window-hung"), "vulkan 0.0.1\n").unwrap();
        assert_eq!(files.hung_renderers(None), [], "another version tries it again");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_damaged_or_unwritable_hung_record_never_stops_the_start() {
        let d = dir("hung-damaged");
        std::fs::create_dir_all(&d).unwrap();
        let path = d.join("window-hung");
        let vk = WindowRenderer::Wgpu(Backends::VULKAN);
        let files = Files::new(Some(d.clone()));
        for bytes in [&b""[..], b"vulkan", b"nonsense 1\n", &[0xff, 0xfe, 0x00], &vec![b'x'; 1 << 20]] {
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(files.hung_renderers(None), [], "{} bytes", bytes.len());
            assert_eq!(files.hung_renderers(Some(vk)), [vk]);
        }
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_eq!(files.hung_renderers(Some(vk)), [vk], "this start still leaves it alone");
        assert_eq!(Files::new(None).hung_renderers(Some(vk)), [vk]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A stand-in for the drivers: `hangs` never answers, the rest pass.
    fn stand_in(hangs: Backends) -> Arc<dyn Fn(Backends) -> Result<(), String> + Send + Sync> {
        Arc::new(move |b| {
            // (`contains` would take the empty set for every one)
            if hangs.intersects(b) {
                // far longer than the limit: a driver that never answers
                std::thread::sleep(Duration::from_secs(5));
            }
            Ok(())
        })
    }

    fn probing<'a>(hangs: Backends, give_up: &'a dyn Fn() -> bool) -> Probing<'a, ()> {
        Probing { forced: None, limit: Duration::from_millis(30), probe: stand_in(hangs), give_up }
    }

    #[test]
    fn a_probe_that_never_returns_is_given_up_on_and_the_next_renderer_is_used() {
        let d = dir("probe-hung");
        let vk = WindowRenderer::Wgpu(Backends::VULKAN);
        let dx = WindowRenderer::Wgpu(Backends::DX12);
        let files = Files::new(Some(d.clone()));
        // another process takes over: the marker stays, naming the hung one
        let mut problems = Vec::new();
        let got = pick_probed(&files, &[vk, dx, WindowRenderer::Glow], &mut problems, &mut Vec::new(), probing(Backends::VULKAN, &|| true));
        assert_eq!(got, None);
        assert_eq!(problems.len(), 1, "{problems:?}");
        files.release_for_relaunch();
        assert_eq!(Files::new(Some(d.clone())).take_failed(), Some(vk));
        // none can: this one goes on
        let mut given_up = Vec::new();
        let got = pick_probed(&files, &[vk, dx, WindowRenderer::Glow], &mut Vec::new(), &mut given_up, probing(Backends::VULKAN, &|| false));
        assert_eq!(got, Some((dx, Some(()))));
        assert_eq!(given_up, [vk], "processing is told, with or without a folder to write it in");
        assert_eq!(files.hung_renderers(None), [vk], "kept for the next start and for processing");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_slow_probe_is_kept_and_the_last_one_left_is_waited_for() {
        let d = dir("probe-slow");
        let vk = WindowRenderer::Wgpu(Backends::VULKAN);
        let dx = WindowRenderer::Wgpu(Backends::DX12);
        let files = Files::new(Some(d.clone()));
        let slow = |limit: u64, order: &[WindowRenderer], mut hung: Vec<WindowRenderer>, forced| {
            let probing = Probing {
                forced,
                limit: Duration::from_millis(limit),
                probe: Arc::new(|_| {
                    std::thread::sleep(Duration::from_millis(60));
                    Ok(())
                }),
                give_up: &|| panic!("gave up"),
            };
            pick_probed(&files, order, &mut Vec::new(), &mut hung, probing)
        };
        assert_eq!(slow(60_000, &[vk, dx], Vec::new(), None), Some((vk, Some(()))));
        assert_eq!(files.hung_renderers(None), [], "slow is no failure");
        // every other one already hung, or the environment's own choice: no limit
        assert_eq!(slow(1, &[dx, vk], vec![vk], None), Some((dx, Some(()))));
        assert_eq!(slow(1, &[vk, dx], Vec::new(), Some(vk)), Some((vk, Some(()))));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn renderers_that_hung_are_tried_after_the_others_until_one_starts() {
        let vk = WindowRenderer::Wgpu(Backends::VULKAN);
        let dx = WindowRenderer::Wgpu(Backends::DX12);
        let gl = WindowRenderer::Wgpu(Backends::GL);
        assert_eq!(demote_hung(vec![vk, dx, gl], &[vk, dx], None), [gl, vk, dx]);
        assert_eq!(demote_hung(vec![vk, dx, gl], &[], None), [vk, dx, gl]);
        assert_eq!(demote_hung(vec![vk, dx, gl], &[vk], Some(vk)), [vk, dx, gl], "the environment's choice stays first");
    }

    /// Hostile marker contents (empty, blank, garbage, invalid UTF-8, huge) name no failed start and
    /// never panic, nor does a directory where the marker should be; the start still arms normally.
    #[test]
    fn a_corrupt_marker_names_no_failed_start() {
        let d = dir("corrupt-marker");
        let path = d.join("window-init.marker");
        let mut huge = b"vulkan".to_vec();
        huge.extend(std::iter::repeat_n(b'x', 1 << 20));
        let cases: [&[u8]; 5] = [b"", b"\n", b"not-a-renderer\n", &[0xff, 0xfe, 0x00, 0x80], &huge];
        for bytes in cases {
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(&path, bytes).unwrap();
            let f = Files::new(Some(d.clone()));
            assert_eq!(f.take_failed(), None, "{} bytes", bytes.len());
            f.arm(WindowRenderer::Glow);
            assert!(f.armed());
            f.started(WindowRenderer::Glow);
            assert_eq!(marker_len(&f), Some(0));
        }
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(path.join("sub")).unwrap();
        let f = Files::new(Some(d.clone()));
        assert_eq!(f.take_failed(), None);
        f.arm(WindowRenderer::Glow);
        assert!(!f.armed() && !relaunch_after_failure(&f, Vec::new()));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The log's last start-up step waits on this: glow has nothing to wait for, wgpu a surface.
    /// (one test for both: the flag is the process's)
    #[test]
    fn only_a_wgpu_window_waits_for_a_frame_to_have_a_surface() {
        let files = std::sync::Arc::new(Files::new(None));
        let mut options = WgpuConfiguration::default();
        watch_device_loss(&mut options, files.clone(), WindowRenderer::Glow);
        assert!(frame_acquired(), "glow");
        watch_device_loss(&mut options, files, WindowRenderer::Wgpu(Backends::empty()));
        assert!(!frame_acquired(), "no surface yet");
        let hook = options.on_frame_acquired.expect("the hook is installed");
        hook();
        assert!(frame_acquired());
    }

    /// A probe that hangs leaves the first line; one that fails says how long it took. Glow is not probed.
    #[test]
    fn each_renderer_probe_is_logged_before_and_after() {
        crate::first_frame::captured::install();
        // (a backend with no adapter anywhere: the probe fails without a driver)
        let none = WindowRenderer::Wgpu(Backends::empty());
        let order = [none, WindowRenderer::Glow];
        let probing = Probing { forced: None, limit: Duration::from_secs(60), probe: Arc::new(|b| probe(b, false)), give_up: &|| false };
        let chosen = pick_probed(&Files::new(None), &order, &mut Vec::new(), &mut Vec::new(), probing);
        assert!(matches!(chosen, Some((WindowRenderer::Glow, None))));
        let lines = crate::first_frame::captured::lines_with(&format!("probing the {} renderer", none.name()));
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].ends_with(": started"), "{lines:?}");
        assert!(lines[1].contains(": failed in "), "{lines:?}");
        assert!(crate::first_frame::captured::lines_with("probing the glow").is_empty());
    }

    /// #1624: a renderer skipped by the probe (here DX12 → Vulkan, as when Vulkan is forced) is no pop-up; a died start or a
    /// failed forced renderer still is.
    #[test]
    fn probe_fallback_is_silent() {
        let (dx, vk) = (WindowRenderer::Wgpu(Backends::DX12), WindowRenderer::Wgpu(Backends::VULKAN));
        let problems = vec!["The dx12 renderer failed (Validation Error).".to_string()];
        assert_eq!(user_notice(None, None, &problems, vk), None);
        assert_eq!(user_notice(None, None, &[], vk), None);
        let forced = user_notice(None, Some(dx), &problems, vk).unwrap();
        assert!(forced.starts_with("The dx12 renderer failed") && forced.contains("now draws its window with vulkan"), "{forced}");
        let died = user_notice(Some(dx), None, &problems, vk).unwrap();
        assert!(died.contains("last time") && !died.contains("Validation Error"), "{died}");
    }

    /// #1194: a skipped frame, or a burst of them, is harmless; failed frames that never stop
    /// (shorter after the GPU reported a lost device) trip once.
    #[test]
    fn only_an_unbroken_run_of_failed_frames_means_the_device_is_lost() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let ms = |m: u64| t0 + Duration::from_millis(m);
        let mut w = LossWatch::default();
        // many failures, each followed by a good frame: never
        for i in 0..2000 {
            assert!(!w.dropped(ms(i * 16), true));
            w.acquired();
        }
        // a fast burst after a device loss: not yet (too short); keeps failing: trips, once
        let mut w = LossWatch::default();
        assert!((0..100).all(|i| !w.dropped(ms(i), true)));
        assert!(w.dropped(ms(2100), true));
        assert!(!w.dropped(ms(2200), true));
        // without a reported loss it takes far longer
        let mut w = LossWatch::default();
        assert!((0..1000).all(|i| !w.dropped(ms(i * 16), false)));
        assert!(w.dropped(ms(20_100), false));
        // hidden / resized windows do not count
        assert!(!counts_as_failure(&wgpu::CurrentSurfaceTexture::Occluded));
        assert!(!counts_as_failure(&wgpu::CurrentSurfaceTexture::Outdated));
        assert!(!counts_as_failure(&wgpu::CurrentSurfaceTexture::Timeout));
        assert!(counts_as_failure(&wgpu::CurrentSurfaceTexture::Validation));
        assert!(counts_as_failure(&wgpu::CurrentSurfaceTexture::Lost));
        assert!(is_device_lost_status(&wgpu::CurrentSurfaceTexture::Lost, false));
        assert!(!is_device_lost_status(&wgpu::CurrentSurfaceTexture::Validation, false));
        assert!(is_device_lost_status(&wgpu::CurrentSurfaceTexture::Validation, true));
    }

    /// #1194: the renderer that lost its device is kept on disk, stops being the remembered one and
    /// goes last in every later order (not when forced); an unreadable file is ignored.
    #[test]
    fn a_lost_renderer_is_tried_last_from_then_on() {
        let (vk, dx, gl) = (WindowRenderer::Wgpu(Backends::VULKAN), WindowRenderer::Wgpu(Backends::DX12), WindowRenderer::Wgpu(Backends::GL));
        let d = dir("lost");
        let f = Files::new(Some(d.clone()));
        assert_eq!(f.lost_renderer(), None);
        f.started(vk);
        f.record_lost(vk);
        assert_eq!(f.lost_renderer(), Some(vk));
        assert_eq!(Files::read(f.remembered()), None);
        assert_eq!(f.lost_renderer(), Some(vk), "kept across starts");
        let order = vec![vk, dx, gl, WindowRenderer::Glow];
        assert_eq!(demote_lost(order.clone(), None, Some(vk)), vec![dx, gl, WindowRenderer::Glow, vk]);
        assert_eq!(demote_lost(order.clone(), Some(vk), Some(vk)), order);
        assert_eq!(demote_lost(order.clone(), None, None), order);
        std::fs::write(d.join("window-lost"), b"\xff\x00garbage").unwrap();
        assert_eq!(f.lost_renderer(), None);
        Files::new(None).record_lost(vk);
        assert!(lost_text(vk).contains("vulkan"));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// #1736: a lost device moves its renderer last for a week, or until the next version; then
    /// it, and the fallback remembered meanwhile, are forgotten and the platform order is back.
    /// The file is not trusted.
    #[test]
    fn a_lost_record_goes_stale() {
        let (vk, dx) = (WindowRenderer::Wgpu(Backends::VULKAN), WindowRenderer::Wgpu(Backends::DX12));
        let now = 1_800_000_000;
        assert_eq!(lost_record("vulkan\n1.2\n1800000000\n", "1.2", now), LostRecord::Current(vk));
        assert_eq!(lost_record("vulkan\n1.2\n1800000000", "1.2", now + LOST_FOR_SECS - 1), LostRecord::Current(vk));
        assert_eq!(lost_record("vulkan\n1.2\n1800000000", "1.2", now + LOST_FOR_SECS), LostRecord::Stale(vk));
        assert_eq!(lost_record("vulkan\n1.2\n1800000000", "1.3", now), LostRecord::Stale(vk), "a new version");
        assert_eq!(lost_record("vulkan\n", "1.2", now), LostRecord::Stale(vk), "written before #1736");
        assert_eq!(lost_record("vulkan\n1.2\n99999999999999999999999", "1.2", now), LostRecord::Stale(vk));
        assert_eq!(lost_record("vulkan\n1.2\n9223372036854775807", "1.2", i64::MIN), LostRecord::Current(vk), "no overflow");
        for junk in ["", "\n", "nonsense\n1.2\n1", "auto"] {
            assert_eq!(lost_record(junk, "1.2", now), LostRecord::Unreadable, "{junk:?}");
        }

        let d = dir("stale");
        let f = Files::new(Some(d.clone()));
        f.record_lost(vk);
        assert_eq!(f.lost_renderer(), Some(vk), "written now, with this version");
        // the old one-line record and the DX12 remembered while it was current
        std::fs::write(d.join("window-lost"), "vulkan\n").unwrap();
        std::fs::write(d.join("window-renderer-2"), "dx12\n").unwrap();
        assert_eq!(f.lost_renderer(), None);
        assert!(!d.join("window-lost").exists() && !d.join("window-renderer-2").exists());
        // while a record is current, the fallback that starts is not remembered
        f.record_lost(vk);
        f.started(dx);
        assert_eq!(Files::read(f.remembered()), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// #1736: the Settings choice goes first and is never moved last by a lost device; the
    /// environment and a start that died in it still win.
    #[test]
    fn the_settings_choice_goes_first() {
        let (vk, dx, gl) = (WindowRenderer::Wgpu(Backends::VULKAN), WindowRenderer::Wgpu(Backends::DX12), WindowRenderer::Wgpu(Backends::GL));
        let order = vec![vk, dx, gl, WindowRenderer::Glow];
        assert_eq!(prefer(order.clone(), None, Some(dx), None), vec![dx, vk, gl, WindowRenderer::Glow]);
        assert_eq!(prefer(order.clone(), None, None, None), order);
        assert_eq!(prefer(order.clone(), Some(vk), Some(dx), None), order, "the environment wins");
        assert_eq!(prefer(order.clone(), None, Some(dx), Some(dx)), order, "the last start died in it");
        assert_eq!(prefer(vec![vk, gl], None, Some(dx), None), vec![vk, gl], "not compiled in");
        let demoted = demote_lost(order.clone(), Some(vk), Some(vk));
        assert_eq!(prefer(demoted, None, Some(vk), None), order, "chosen, so not moved last");
    }

    /// The window keeps eframe's low-latency surface: one frame queued (two Metal drawables), not
    /// the high-throughput `WgpuConfiguration::default()`, which held input a frame longer. The
    /// probed (Windows) and forced-backend configurations are built on the same options.
    #[test]
    fn window_surface_keeps_one_frame_in_flight() {
        let surface = base_options().surface;
        assert_eq!(surface, eframe::NativeOptions::default().wgpu_options.surface);
        assert_eq!(surface, eframe::egui_wgpu::SurfaceConfig::LOW_LATENCY);
        assert_eq!(surface.desired_maximum_frame_latency, Some(1));
        assert_eq!(surface.present_mode, wgpu::PresentMode::AutoVsync);
        assert_ne!(surface, WgpuConfiguration::default().surface, "egui-wgpu's own default is the high-throughput one");
        // what `main` hands eframe (on Windows `choose` probes the adapters first; not here)
        if !cfg!(windows) {
            assert_eq!(choose(&Files::new(None), false, None).wgpu_options.surface, surface);
        }
    }

    /// The crash report: a pipeline that fails validation must come back as an error, never as
    /// wgpu's default panic. Needs an adapter; skipped where there is none (CI without a GPU).
    #[test]
    fn pipeline_errors_are_captured_not_panics() {
        let instance = lcc_engine::gpu::new_instance(wgpu::InstanceDescriptor {
            backends: backend::window_backends(),
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else {
            lcc_testkit::skip!(Gpu, "no GPU adapter");
            return;
        };
        let Ok((device, _queue)) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())) else {
            lcc_testkit::skip!(Gpu, "no GPU device");
            return;
        };
        install_error_handler(&device);
        // a shader that does not validate, then a pipeline using it (like a failed FXC compile)
        let r = check_pipeline(&device, |d| {
            let m = d.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("broken"),
                source: wgpu::ShaderSource::Wgsl("@vertex fn vs_main() -> @builtin(position) vec4<f32> { return undefined_thing; }".into()),
            });
            let _ = d.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("egui_pipeline"),
                layout: None,
                vertex: wgpu::VertexState { module: &m, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: None,
                multiview_mask: None,
                cache: None,
            });
        });
        assert!(r.is_err(), "{r:?}");
        // egui's own pipeline builds cleanly here
        check_pipeline(&device, |d| {
            drop(eframe::egui_wgpu::Renderer::new(d, wgpu::TextureFormat::Bgra8Unorm, eframe::egui_wgpu::RendererOptions::default()));
        })
        .unwrap();
        // outside a scope: logged by our handler, not a panic
        let _ = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: None, source: wgpu::ShaderSource::Wgsl("not wgsl".into()) });
    }

    /// The probed device keeps the adapter's own `max_texture_dimension_2d`, so a window
    /// ballooned past 8192 px can still configure its surface. Needs an adapter; skipped
    /// where there is none (CI without a GPU).
    #[test]
    fn probed_device_uses_adapter_max_texture_size() {
        let Ok(setup) = probe(backend::window_backends(), false) else {
            lcc_testkit::skip!(Gpu, "no GPU adapter");
            return;
        };
        assert_eq!(
            setup.device.limits().max_texture_dimension_2d,
            setup.adapter.limits().max_texture_dimension_2d,
            "the probed device must use the adapter's own max_texture_dimension_2d, not a fixed 8192 cap",
        );
    }

    /// The workaround is opt-in and changes presentation only for Windows DX12.
    #[test]
    fn composition_only_changes_windows_dx12_presentation() {
        let legacy: lcc_ui_egui::state::AppSettings = serde_json::from_str(r#"{"vrrFlickerWorkaround":true}"#).unwrap();
        assert!(!legacy.compose_window, "existing settings keep the workaround off until opted in");
        assert!(!lcc_ui_egui::state::AppSettings::default().compose_window);
        let enabled: lcc_ui_egui::state::AppSettings = serde_json::from_str(r#"{"composeWindow":true}"#).unwrap();
        let saved = serde_json::to_value(&enabled).unwrap();
        assert_eq!(saved["composeWindow"], true);
        for backend in [Backends::DX12, Backends::VULKAN, Backends::GL] {
            let wanted = cfg!(target_os = "windows") && backend == Backends::DX12;
            assert_eq!(composes_window(true, WindowRenderer::Wgpu(backend)), wanted);
            assert_eq!(presentation_options(backend, true).dx12.presentation_system == wgpu::Dx12SwapchainKind::DxgiFromVisual, wanted);
            assert!(!composes_window(false, WindowRenderer::Wgpu(backend)));
        }
        assert!(!composes_window(true, WindowRenderer::Glow));
    }

    /// The probe builds egui's pipeline on a live device before the window opens; a driver crash
    /// there must leave the window-init marker on disk so the next launch tries another renderer.
    #[cfg(windows)]
    #[test]
    fn the_window_marker_is_written_while_the_renderer_is_probed() {
        // glow is taken without a probe, so a forced glow arms nothing here
        let forced = backend::forced_window_renderer(lcc_brand::env("GPU_BACKEND").as_deref(), std::env::var("WGPU_BACKEND").ok().as_deref());
        if forced == Some(WindowRenderer::Glow) {
            return;
        }
        let d = dir("probe-marker");
        let f = Files::new(Some(d.clone()));
        choose(&f, false, None);
        assert!(f.armed(), "the window-init marker must be written while the renderer is probed");
        let _ = std::fs::remove_dir_all(&d);
    }
}
