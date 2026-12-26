//! HDR display output (LR-VIEW-HDR-DISPLAY): whether the window shows the range above SDR white,
//! and how. The decisions are pure and unit-tested here; the window falls back to SDR whenever a
//! condition is missing, so an HDR edit is never shown wrong.
//!
//! HDR needs a platform path (macOS EDR, Windows HDR / scRGB, Wayland colour management), a
//! window surface in a format and colour space that carry values above 1.0 (`Rgba16Float` in
//! extended linear sRGB: scRGB on Windows, EDR on macOS) and a display with headroom above SDR
//! white right now. The window's renderer is the vendored egui-wgpu (`vendor/egui-wgpu`), which
//! configures that surface when `WgpuConfiguration::hdr_output` asks and the surface offers it,
//! re-queries the display's HDR facts (`wgpu::DisplayHdrInfo`) on every surface configure, and
//! scales egui's drawing to SDR white ([`Levels::scale`]): the UI chrome stays at SDR white, only
//! the loupe's HDR texture ([`WindowHdr::upload`]) goes above it, up to the display's headroom.

use eframe::egui_wgpu::RenderState;
use eframe::wgpu;
use eframe::wgpu::{DisplayHdrInfo, SurfaceColorSpace as ColorSpace, TextureFormat};

/// Windowing platform, as far as HDR output is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    MacOs,
    Windows,
    Wayland,
    X11,
    Web,
    Other,
}

impl Platform {
    /// The platform this build runs on (`wayland` from the session environment on Linux / BSD).
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_arch = "wasm32") {
            Self::Web
        } else if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            Self::Wayland
        } else if std::env::var_os("DISPLAY").is_some() {
            Self::X11
        } else {
            Self::Other
        }
    }

    /// Whether the platform has an HDR compositing path wgpu can reach at all.
    fn has_hdr_path(self) -> bool {
        matches!(self, Self::MacOs | Self::Windows | Self::Wayland)
    }
}

/// How HDR values reach the display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HdrEncoding {
    /// Linear float, SDR white at 1.0 and the headroom above it (macOS EDR, Windows scRGB,
    /// Wayland extended linear).
    ExtendedLinear,
    /// 10-bit BT.2100 PQ (Windows HDR10, Wayland PQ).
    Pq10,
}

/// The display output decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayOutput {
    Sdr { reason: &'static str },
    Hdr { format: TextureFormat, encoding: HdrEncoding },
}

impl DisplayOutput {
    pub fn is_hdr(self) -> bool {
        matches!(self, Self::Hdr { .. })
    }
}

/// The encoding a surface format carries on `platform`, if it is an HDR one.
fn encoding_of(format: TextureFormat, platform: Platform) -> Option<HdrEncoding> {
    match format {
        TextureFormat::Rgba16Float => Some(HdrEncoding::ExtendedLinear),
        // macOS takes HDR through EDR floats only
        TextureFormat::Rgb10a2Unorm if platform != Platform::MacOs => Some(HdrEncoding::Pq10),
        _ => None,
    }
}

/// The best HDR surface format among those a surface offers (`available`), for `platform`:
/// float first (keeps SDR white at 1.0 and needs no PQ encode), then 10-bit PQ. `None` = SDR only.
/// (For configuring the surface once eframe lets the app pick its format.)
#[cfg_attr(not(test), allow(dead_code))]
pub fn preferred_hdr_format(available: &[TextureFormat], platform: Platform) -> Option<TextureFormat> {
    if !platform.has_hdr_path() {
        return None;
    }
    [TextureFormat::Rgba16Float, TextureFormat::Rgb10a2Unorm].into_iter().find(|f| available.contains(f) && encoding_of(*f, platform).is_some())
}

/// The decision for the window: `target` is the format the renderer configured (`None`: the glow
/// renderer or no wgpu state), `display_headroom` the display's current peak over SDR white as the
/// OS reports it (`None`: unknown, `Some(1.0)`: an SDR display or HDR switched off in the OS),
/// `disabled` the user's opt-out (`<PREFIX>_HDR_DISPLAY=0`).
pub fn choose(target: Option<TextureFormat>, platform: Platform, display_headroom: Option<f32>, disabled: bool) -> DisplayOutput {
    if disabled {
        return DisplayOutput::Sdr { reason: "HDR display is switched off" };
    }
    if !platform.has_hdr_path() {
        return DisplayOutput::Sdr { reason: "this windowing system has no HDR output" };
    }
    let Some(format) = target else {
        return DisplayOutput::Sdr { reason: "the window renderer is not wgpu" };
    };
    let Some(encoding) = encoding_of(format, platform) else {
        return DisplayOutput::Sdr { reason: "the window surface is 8-bit" };
    };
    match display_headroom {
        Some(h) if h.is_finite() && h > 1.0 => DisplayOutput::Hdr { format, encoding },
        Some(_) => DisplayOutput::Sdr { reason: "the display is in SDR mode" },
        None => DisplayOutput::Sdr { reason: "the display's HDR headroom is unknown" },
    }
}

/// The user's opt-out: `<PREFIX>_HDR_DISPLAY=0` (or `off`, `false`, `no`).
pub fn disabled() -> bool {
    SWITCHED_OFF.load(std::sync::atomic::Ordering::Relaxed)
        || lcc_brand::env("HDR_DISPLAY").is_some_and(|v| matches!(v.trim(), "0" | "off" | "false" | "no"))
}

/// Settings → Performance → HDR display turned off (read from the saved settings before the
/// window opens: [`switch_off`]).
static SWITCHED_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The saved settings ask for an SDR window: HDR display stays off for this launch.
pub fn switch_off() {
    SWITCHED_OFF.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether to ask the window renderer for an extended-range surface at all.
pub fn wanted() -> bool {
    !disabled() && Platform::current().has_hdr_path()
}

/// The headroom the Wayland compositor reports for its best output (`wayland_hdr`) and that
/// output's reference white (cd/m²), read once at start-up ([`read_compositor_headroom`]). `None`:
/// not Wayland, no colour management, or every output is SDR right now.
static COMPOSITOR_LEVELS: std::sync::OnceLock<Option<(f32, f32)>> = std::sync::OnceLock::new();

/// HDR metadata for the window's swapchain (`lcc_hdrmeta`), kept in step with the levels.
static METADATA: std::sync::Mutex<Option<lcc_hdrmeta::HdrMetadata>> = std::sync::Mutex::new(None);

/// Ask the Wayland compositor once for its outputs' headroom (before the window opens; also
/// decides native Wayland over XWayland). Elsewhere, or with HDR switched off: `None`.
pub fn read_compositor_headroom() -> Option<f32> {
    read_compositor_levels().map(|(headroom, _)| headroom)
}

/// The SDR white (cd/m²) of the output [`read_compositor_headroom`] reports: what the compositor
/// shows SDR content at. An extended-linear surface's 1.0 is 80 cd/m² there as in scRGB (KWin
/// checked: drawn at 1.0, the window was as dark as 80 cd/m² beside a 180 cd/m² desktop), so the
/// window is drawn at `white / 80` like on Windows.
pub fn read_compositor_white() -> Option<f32> {
    read_compositor_levels().map(|(_, white)| white)
}

fn read_compositor_levels() -> Option<(f32, f32)> {
    *COMPOSITOR_LEVELS.get_or_init(|| {
        if disabled() || std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return None;
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            match crate::wayland_hdr::read() {
                Ok(outputs) => {
                    log::info!("display: Wayland outputs {outputs:?}");
                    let best = crate::wayland_hdr::best_output(&outputs)?;
                    Some((crate::wayland_hdr::headroom_of(&best)?, best.reference as f32))
                }
                Err(e) => {
                    log::info!("display: no Wayland output luminances ({e})");
                    None
                }
            }
        }
        #[cfg(not(all(unix, not(target_os = "macos"))))]
        {
            None
        }
    })
}

/// The window renderer's HDR settings: an extended-range surface where offered and, on
/// Linux / BSD, a Vulkan device that can carry HDR metadata, set on every new swapchain.
pub fn configure(options: &mut eframe::egui_wgpu::WgpuConfiguration) {
    options.hdr_output = wanted();
    let present = PresentChoice::from_env();
    let wayland = cfg!(all(unix, not(target_os = "macos"))) && std::env::var_os("WAYLAND_DISPLAY").is_some();
    options.choose_present_mode = Some(std::sync::Arc::new(move |adapter, color_space, offered| {
        let mode = present_mode_for(present, wayland, adapter.vendor, color_space, offered);
        log::debug!("window surface: present mode {mode:?} ({present:?}, wayland {wayland}, vendor {:#x})", adapter.vendor);
        mode
    }));
    if !options.hdr_output || !cfg!(all(unix, not(target_os = "macos"))) {
        return;
    }
    options.open_device = Some(std::sync::Arc::new(lcc_hdrmeta::open_device));
    options.on_surface_configured = Some(std::sync::Arc::new(|device, surface| {
        let meta = *METADATA.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(m) = meta {
            match lcc_hdrmeta::set_metadata(device, surface, &m) {
                Ok(true) => log::debug!("display: HDR metadata {m:?}"),
                Ok(false) => {}
                Err(e) => log::warn!("display: HDR metadata: {e}"),
            }
        }
    }));
    set_metadata_for(levels(Platform::current(), None, env_f32("HDR_HEADROOM").or(read_compositor_headroom()), paper_white()));
}

/// PCI vendor id of NVIDIA (`wgpu::AdapterInfo::vendor`).
const NVIDIA: u32 = 0x10DE;

/// `<PREFIX>_PRESENT`: how the window surface presents (issue #633).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentChoice {
    /// Mailbox only where FIFO is known to miss vblank (HDR on Wayland + NVIDIA), else FIFO.
    Auto,
    Fifo,
    Mailbox,
}

impl PresentChoice {
    fn parse(v: Option<&str>) -> PresentChoice {
        match v.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("fifo" | "vsync") => PresentChoice::Fifo,
            Some("mailbox") => PresentChoice::Mailbox,
            _ => PresentChoice::Auto,
        }
    }

    fn from_env() -> PresentChoice {
        PresentChoice::parse(lcc_brand::env("PRESENT").as_deref())
    }
}

/// The window surface's present mode, `None` for the configured default (FIFO).
///
/// With HDR output on Wayland, NVIDIA drops to idle clocks between sparse frames and the
/// heavier float frames then miss vblank under FIFO (95 instead of 144 fps on a 144 Hz
/// display, issue #633). Mailbox lets a late frame replace the queued one instead of waiting a
/// whole refresh. Only there, only when the surface offers it; everything else keeps FIFO. When
/// idle the app draws nothing, so Mailbox costs no power then.
pub fn present_mode_for(
    choice: PresentChoice,
    wayland: bool,
    vendor: u32,
    color_space: ColorSpace,
    offered: &[wgpu::PresentMode],
) -> Option<wgpu::PresentMode> {
    let mailbox = offered.contains(&wgpu::PresentMode::Mailbox).then_some(wgpu::PresentMode::Mailbox);
    match choice {
        PresentChoice::Fifo => None,
        PresentChoice::Mailbox => mailbox,
        PresentChoice::Auto => {
            let hdr = matches!(color_space, ColorSpace::ExtendedSrgbLinear | ColorSpace::Bt2100Pq);
            if hdr && wayland && vendor == NVIDIA { mailbox } else { None }
        }
    }
}

/// Keep the swapchain metadata in step with `l` (taken at the next surface configure).
fn set_metadata_for(l: Levels) {
    let m = l.headroom.and_then(|h| lcc_hdrmeta::metadata_for(h, l.scale));
    *METADATA.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = m;
}

/// A positive finite number from `<PREFIX>_<name>`.
fn env_f32(name: &str) -> Option<f32> {
    lcc_brand::env(name).and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite() && *v > 0.0)
}

/// scRGB's 1.0, in cd/m² (IEC 61966-2-2): what Windows (and Wayland's scRGB) shows for 1.0.
pub const SCRGB_UNIT_NITS: f32 = 80.0;

/// What the window draws with, from the display's HDR facts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Levels {
    /// The display's peak over SDR white right now (`None`: unknown).
    pub headroom: Option<f32>,
    /// SDR white in the surface's units (the "paper white" egui's drawing is scaled to): 1.0 on
    /// macOS EDR and whenever the display is SDR, `sdr_white_nits / 80` on Windows scRGB.
    pub scale: f32,
}

/// SDR white (cd/m²) for [`levels`] where the display itself doesn't say: the user's
/// `<PREFIX>_HDR_PAPER_WHITE`, else the Wayland compositor's reference white.
fn paper_white() -> Option<f32> {
    env_f32("HDR_PAPER_WHITE").or_else(read_compositor_white)
}

/// [`Levels`] for `platform` from the display's `info` (`None`: not queried), with the user's
/// overrides `<PREFIX>_HDR_HEADROOM` (× SDR white) and `<PREFIX>_HDR_PAPER_WHITE` (cd/m²) for
/// platforms that don't report them (on Wayland, the compositor's reference white stands in for
/// the latter: [`paper_white`]).
pub fn levels(platform: Platform, info: Option<&DisplayHdrInfo>, headroom_override: Option<f32>, paper_white_override: Option<f32>) -> Levels {
    let positive = |v: &f32| v.is_finite() && *v > 0.0;
    let headroom = headroom_override.or_else(|| info.and_then(DisplayHdrInfo::tone_map_headroom)).filter(positive);
    let sdr = headroom.is_none_or(|h| h <= 1.0);
    // macOS EDR: 1.0 is SDR white by definition; an SDR display shows 1.0 as its white
    let scale = if platform == Platform::MacOs || sdr {
        1.0
    } else {
        let windows_white = (platform == Platform::Windows).then(|| info.and_then(|i| i.luminance).and_then(|l| l.sdr_white_nits)).flatten();
        paper_white_override.or(windows_white).filter(positive).map_or(1.0, |nits| (nits / SCRGB_UNIT_NITS).clamp(0.25, 16.0))
    };
    Levels { headroom, scale }
}

/// SDR white in cd/m² on a BT.2100 PQ surface, where values are absolute: `paper_white` (the
/// user's `<PREFIX>_HDR_PAPER_WHITE`, else the compositor's reference white), else the 203 cd/m²
/// reference white of BT.2408.
pub fn pq_paper_white(paper_white: Option<f32>) -> f32 {
    paper_white.filter(|v| v.is_finite() && *v > 0.0).map_or(203.0, |v| v.clamp(20.0, 1000.0))
}

/// Whether the window surface is a float BT.2100 PQ one (GNOME's Mutter: no extended-linear).
fn is_pq(state: &RenderState) -> bool {
    state.target_format == TextureFormat::Rgba16Float && state.target_color_space == ColorSpace::Bt2100Pq
}

/// Whether the window surface is float and above SDR white (extended linear or PQ).
fn is_extended(state: &RenderState) -> bool {
    state.target_format == TextureFormat::Rgba16Float && matches!(state.target_color_space, ColorSpace::ExtendedSrgbLinear | ColorSpace::Bt2100Pq)
}

use lcc_engine::hdr_texture::encode_rgba16f;

/// The decision for this start, logged once with the window surface's format, colour space,
/// what the surface offered and the display's HDR facts.
pub fn report(state: Option<&RenderState>) -> DisplayOutput {
    let Some(state) = state else {
        let out = choose(None, Platform::current(), None, disabled());
        log::info!("display: {out:?}");
        return out;
    };
    let offered: Vec<String> = state.surface_formats.iter().map(|f| format!("{:?} {:?}", f.format, f.color_spaces)).collect();
    log::info!("display: surface offers [{}]", offered.join(", "));
    let info = state.display_hdr_info.read().clone();
    log::info!("display: HDR facts {info:?}");
    let l = levels(Platform::current(), info.as_ref(), env_f32("HDR_HEADROOM").or_else(read_compositor_headroom), paper_white());
    let target = (is_extended(state) || state.target_format != TextureFormat::Rgba16Float).then_some(state.target_format);
    let out = choose(target, Platform::current(), l.headroom, disabled());
    let sdr_at_start = Platform::current() == Platform::Windows && !disabled() && !eframe::egui_wgpu::hdr_surface_wanted(info.as_ref(), true);
    match out {
        DisplayOutput::Sdr { .. } if sdr_at_start => log::info!(
            "display: SDR (the display was not in HDR mode at start-up, headroom {:?}; turning Windows HDR on takes effect at the next start; surface {:?} {:?})",
            info.as_ref().and_then(DisplayHdrInfo::tone_map_headroom),
            state.target_format,
            state.target_color_space
        ),
        DisplayOutput::Sdr { reason } => log::info!("display: SDR ({reason}; surface {:?} {:?})", state.target_format, state.target_color_space),
        DisplayOutput::Hdr { format, .. } if is_pq(state) => {
            log::info!("display: HDR PQ float, BT.2100 ({format:?}), headroom {:?}, SDR white {} cd/m²", l.headroom, pq_paper_white(paper_white()))
        }
        DisplayOutput::Hdr { format, encoding } => {
            log::info!("display: HDR {encoding:?} ({format:?}), headroom {:?}, SDR white ×{}", l.headroom, l.scale)
        }
    }
    out
}

/// What reads the monitor's colour range.
pub type GamutFn = Box<dyn FnMut() -> Option<lcc_pipeline::DisplaySpace>>;

/// The loupe's HDR output in the desktop window ([`lcc_ui_egui::HdrOutput`]): the display's
/// headroom (re-read every frame, as the window moves or the OS switches HDR / brightness),
/// egui's paper-white scale, and the float textures of the views that show HDR edits (one per view).
pub struct WindowHdr {
    state: RenderState,
    extended: bool,
    /// The float surface is BT.2100 PQ (GNOME's Mutter) rather than extended linear.
    pq: bool,
    headroom_override: Option<f32>,
    paper_white_override: Option<f32>,
    levels: Option<Levels>,
    upload_headroom: Option<f32>,
    /// The monitor's colour range while it is in HDR mode ([`lcc_ui_egui::HdrOutput::gamut`]; Windows only).
    gamut: Option<GamutFn>,
    textures: std::collections::HashMap<u8, (wgpu::Texture, egui::TextureId, [usize; 2])>,
    /// The adapter's memory once read (`lcc_gpumem`; the inner `None`: unknown).
    gpu_memory: Option<Option<u64>>,
}

impl WindowHdr {
    /// `None` unless the window surface is extended-range float (otherwise the loupe stays SDR).
    pub fn new(state: &RenderState) -> Option<WindowHdr> {
        let w = Self::any(state);
        w.extended.then_some(w)
    }

    /// Also for an 8-bit surface (the probe shows what an SDR window makes of the ramp).
    pub fn any(state: &RenderState) -> WindowHdr {
        WindowHdr {
            state: state.clone(),
            extended: is_extended(state),
            pq: is_pq(state),
            headroom_override: env_f32("HDR_HEADROOM").or_else(read_compositor_headroom),
            paper_white_override: paper_white(),
            levels: None,
            upload_headroom: None,
            gamut: None,
            textures: std::collections::HashMap::new(),
            gpu_memory: None,
        }
    }

    /// Answer [`lcc_ui_egui::HdrOutput::gamut`] with `gamut`.
    #[cfg(windows)]
    pub fn with_gamut(mut self, gamut: GamutFn) -> Self {
        self.gamut = Some(gamut);
        self
    }

    /// The levels last applied ([`lcc_ui_egui::HdrOutput::headroom`]).
    pub fn levels(&self) -> Option<Levels> {
        self.levels
    }

    /// Upload with this headroom instead of the display's (the probe's ramp: unclipped).
    pub fn set_upload_headroom(&mut self, headroom: f32) {
        self.upload_headroom = Some(headroom);
    }
}

impl lcc_ui_egui::HdrOutput for WindowHdr {
    fn extended(&self) -> bool {
        self.extended
    }
    fn headroom(&mut self) -> Option<f32> {
        let info = self.state.display_hdr_info.read().clone();
        let mut l = levels(Platform::current(), info.as_ref(), self.headroom_override, self.paper_white_override);
        if self.pq {
            // PQ is absolute: the scale is SDR white in cd/m²
            l.scale = pq_paper_white(self.paper_white_override);
        }
        if self.levels != Some(l) {
            log::info!("display: headroom {:?}, SDR white {}{}", l.headroom, l.scale, if self.pq { " cd/m² (PQ)" } else { "×" });
            {
                let mut r = self.state.renderer.write();
                r.set_pq_output(self.pq);
                r.set_output_scale(l.scale);
            }
            // metadata_for takes paper white in 80 cd/m² units; PQ's scale is already cd/m²
            set_metadata_for(if self.pq { Levels { scale: l.scale / lcc_hdrmeta::LINEAR_UNIT_NITS, ..l } } else { l });
            self.levels = Some(l);
        }
        let out = choose(self.extended.then_some(self.state.target_format), Platform::current(), l.headroom, disabled());
        if out.is_hdr() { l.headroom } else { None }
    }

    fn gamut(&mut self) -> Option<lcc_pipeline::DisplaySpace> {
        self.gamut.as_mut().and_then(|read| read())
    }

    fn upload(&mut self, slot: u8, width: usize, height: usize, rgb: &[f32]) -> Result<egui::TextureId, String> {
        let texels = encode_rgba16f(rgb, width, height, self.encode_headroom())?;
        self.write(slot, width, height, &texels)
    }

    fn texel_headroom(&self) -> Option<f32> {
        Some(self.encode_headroom())
    }

    fn upload_texels(&mut self, slot: u8, width: usize, height: usize, texels: &[u16], headroom: f32) -> Option<Result<egui::TextureId, String>> {
        let n = width.checked_mul(height).and_then(|n| n.checked_mul(4));
        (headroom.to_bits() == self.encode_headroom().to_bits() && n == Some(texels.len())).then(|| self.write(slot, width, height, texels))
    }

    fn release(&mut self, slot: u8) {
        if let Some((_, id, _)) = self.textures.remove(&slot) {
            self.state.renderer.write().free_texture(&id);
        }
    }

    fn gpu_memory(&mut self) -> Option<u64> {
        *self.gpu_memory.get_or_insert_with(|| {
            let bytes = lcc_gpumem::adapter_memory(&self.state.adapter);
            log::info!("display: GPU memory {}", bytes.map_or("unknown".into(), |b| format!("{} MB", b >> 20)));
            bytes
        })
    }
}

impl WindowHdr {
    /// The headroom textures are encoded for: the probe's, else the display's.
    fn encode_headroom(&self) -> f32 {
        self.upload_headroom.or_else(|| self.levels.and_then(|l| l.headroom)).unwrap_or(1.0)
    }

    /// `texels` (`Rgba16Float`, `width × height`) as slot `slot`'s texture.
    fn write(&mut self, slot: u8, width: usize, height: usize, texels: &[u16]) -> Result<egui::TextureId, String> {
        let (device, queue) = (&self.state.device, &self.state.queue);
        let size = [width, height];
        let (w, h) = (u32::try_from(width).map_err(|e| e.to_string())?, u32::try_from(height).map_err(|e| e.to_string())?);
        if self.textures.get(&slot).is_none_or(|(_, _, s)| *s != size) {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("loupe HDR"),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: TextureFormat::Rgba16Float,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            let mut r = self.state.renderer.write();
            let id = match self.textures.remove(&slot) {
                Some((_, id, _)) => {
                    r.update_egui_texture_from_wgpu_texture_with_sampler_options(device, &view, photo_sampler(), id);
                    id
                }
                None => r.register_native_texture_with_sampler_options(device, &view, photo_sampler()),
            };
            self.textures.insert(slot, (tex, id, size));
        }
        let Some((tex, id, _)) = self.textures.get(&slot) else { return Err("no HDR texture".into()) };
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            bytemuck::cast_slice(texels),
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w.saturating_mul(8)), rows_per_image: Some(h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        Ok(*id)
    }
}

impl Drop for WindowHdr {
    fn drop(&mut self) {
        let mut r = self.state.renderer.write();
        for (_, (_, id, _)) in self.textures.drain() {
            r.free_texture(&id);
        }
    }
}

/// How a photo's texture on the GPU is sampled, as `lcc_ui_egui::render::PHOTO_TEXTURE` samples the others: smoothly
/// when drawn smaller than its pixels, each pixel a square past 100 % (#1479).
pub(crate) fn photo_sampler() -> wgpu::SamplerDescriptor<'static> {
    wgpu::SamplerDescriptor {
        label: Some("photo"),
        mag_filter: wgpu::FilterMode::Nearest,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use TextureFormat as F;
    use lcc_engine::hdr_texture::encode_pixel;

    #[test]
    fn windows_uses_the_scrgb_surface_only_when_the_display_is_in_hdr_mode() {
        use eframe::egui_wgpu::hdr_surface_wanted as wanted;
        use eframe::wgpu::{DisplayCoarseRange, DisplayLuminance};
        let sdr = DisplayHdrInfo {
            coarse: Some(DisplayCoarseRange { high_dynamic_range: Some(false), ..Default::default() }),
            luminance: Some(DisplayLuminance { max_nits: Some(270.0), sdr_white_nits: Some(80.0), ..Default::default() }),
            ..Default::default()
        };
        let hdr = DisplayHdrInfo {
            coarse: Some(DisplayCoarseRange { high_dynamic_range: Some(true), ..Default::default() }),
            luminance: Some(DisplayLuminance { max_nits: Some(1000.0), sdr_white_nits: Some(200.0), ..Default::default() }),
            ..Default::default()
        };
        assert!(!wanted(Some(&sdr), true), "an SDR Windows display gets the SDR surface");
        assert!(wanted(Some(&hdr), true), "Windows HDR on gets scRGB");
        assert!(!wanted(Some(&DisplayHdrInfo::default()), true), "unknown facts: SDR on Windows");
        assert!(!wanted(None, true), "no facts: SDR on Windows");
        // macOS EDR / Wayland: unchanged, the surface's offer decides.
        assert!(wanted(None, false) && wanted(Some(&sdr), false));
    }

    /// Mailbox only for HDR on Wayland + NVIDIA when offered; FIFO everywhere else (#633).
    #[test]
    fn present_mode_is_mailbox_only_for_hdr_wayland_nvidia() {
        use wgpu::PresentMode::{Fifo, Mailbox};
        let both = [Fifo, Mailbox];
        let fifo_only = [Fifo];
        let hdr = ColorSpace::ExtendedSrgbLinear;
        let a = PresentChoice::Auto;
        assert_eq!(present_mode_for(a, true, NVIDIA, hdr, &both), Some(Mailbox));
        assert_eq!(present_mode_for(a, true, NVIDIA, ColorSpace::Bt2100Pq, &both), Some(Mailbox));
        assert_eq!(present_mode_for(a, true, NVIDIA, hdr, &fifo_only), None, "not offered");
        assert_eq!(present_mode_for(a, false, NVIDIA, hdr, &both), None, "X11");
        assert_eq!(present_mode_for(a, true, 0x1002, hdr, &both), None, "AMD");
        assert_eq!(present_mode_for(a, true, NVIDIA, ColorSpace::Auto, &both), None, "SDR");
        assert_eq!(present_mode_for(PresentChoice::Fifo, true, NVIDIA, hdr, &both), None);
        assert_eq!(present_mode_for(PresentChoice::Mailbox, false, 0, ColorSpace::Auto, &both), Some(Mailbox));
        assert_eq!(present_mode_for(PresentChoice::Mailbox, false, 0, ColorSpace::Auto, &fifo_only), None);
    }

    #[test]
    fn present_choice_parses_the_override() {
        assert_eq!(PresentChoice::parse(Some(" FIFO ")), PresentChoice::Fifo);
        assert_eq!(PresentChoice::parse(Some("mailbox")), PresentChoice::Mailbox);
        assert_eq!(PresentChoice::parse(Some("nonsense")), PresentChoice::Auto);
        assert_eq!(PresentChoice::parse(None), PresentChoice::Auto);
    }

    #[test]
    fn eight_bit_surfaces_are_sdr() {
        for p in [Platform::MacOs, Platform::Windows, Platform::Wayland] {
            for f in [F::Bgra8Unorm, F::Bgra8UnormSrgb, F::Rgba8Unorm] {
                assert!(!choose(Some(f), p, Some(4.0), false).is_hdr(), "{p:?} {f:?}");
            }
        }
    }

    #[test]
    fn hdr_needs_platform_format_and_headroom() {
        let hdr = DisplayOutput::Hdr { format: F::Rgba16Float, encoding: HdrEncoding::ExtendedLinear };
        assert_eq!(choose(Some(F::Rgba16Float), Platform::MacOs, Some(2.0), false), hdr);
        assert_eq!(
            choose(Some(F::Rgb10a2Unorm), Platform::Windows, Some(4.0), false),
            DisplayOutput::Hdr { format: F::Rgb10a2Unorm, encoding: HdrEncoding::Pq10 }
        );
        // any missing condition falls back to SDR
        assert!(!choose(Some(F::Rgba16Float), Platform::X11, Some(4.0), false).is_hdr());
        assert!(!choose(Some(F::Rgba16Float), Platform::Web, Some(4.0), false).is_hdr());
        assert!(!choose(Some(F::Rgba16Float), Platform::MacOs, Some(1.0), false).is_hdr());
        assert!(!choose(Some(F::Rgba16Float), Platform::MacOs, None, false).is_hdr());
        assert!(!choose(Some(F::Rgba16Float), Platform::MacOs, Some(f32::NAN), false).is_hdr());
        assert!(!choose(Some(F::Rgba16Float), Platform::MacOs, Some(2.0), true).is_hdr());
        assert!(!choose(None, Platform::Windows, Some(4.0), false).is_hdr());
        // macOS has no PQ swap chain path
        assert!(!choose(Some(F::Rgb10a2Unorm), Platform::MacOs, Some(4.0), false).is_hdr());
    }

    #[test]
    fn preferred_format_picks_float_then_pq() {
        let all = [F::Bgra8Unorm, F::Rgb10a2Unorm, F::Rgba16Float];
        assert_eq!(preferred_hdr_format(&all, Platform::Windows), Some(F::Rgba16Float));
        assert_eq!(preferred_hdr_format(&[F::Bgra8Unorm, F::Rgb10a2Unorm], Platform::Wayland), Some(F::Rgb10a2Unorm));
        assert_eq!(preferred_hdr_format(&[F::Bgra8Unorm, F::Rgb10a2Unorm], Platform::MacOs), None);
        assert_eq!(preferred_hdr_format(&all, Platform::X11), None);
        assert_eq!(preferred_hdr_format(&[], Platform::MacOs), None);
    }

    use eframe::egui_wgpu::hdr_surface_format;

    #[test]
    fn pq_paper_white_defaults_to_203_nits_and_clamps_nonsense() {
        assert_eq!(pq_paper_white(None), 203.0);
        assert_eq!(pq_paper_white(Some(300.0)), 300.0);
        assert_eq!(pq_paper_white(Some(f32::NAN)), 203.0);
        assert_eq!(pq_paper_white(Some(-5.0)), 203.0);
        assert_eq!(pq_paper_white(Some(1e9)), 1000.0);
    }

    #[test]
    fn float_surface_picks_extended_linear_then_pq() {
        let lin = [offer(F::Rgba16Float, Cs::SRGB | Cs::EXTENDED_SRGB_LINEAR | Cs::BT2100_PQ)];
        assert_eq!(hdr_surface_format(&lin), Some((F::Rgba16Float, ColorSpace::ExtendedSrgbLinear)));
        let pq = [offer(F::Rgba16Float, Cs::SRGB | Cs::DISPLAY_P3 | Cs::BT2100_PQ)];
        assert_eq!(hdr_surface_format(&pq), Some((F::Rgba16Float, ColorSpace::Bt2100Pq)));
        let none = [offer(F::Bgra8Unorm, Cs::SRGB | Cs::BT2100_PQ), offer(F::Rgba16Float, Cs::SRGB)];
        assert_eq!(hdr_surface_format(&none), None);
    }
    use eframe::wgpu::{DisplayCoarseRange, DisplayHeadroom, DisplayLuminance, SurfaceColorSpaces as Cs, SurfaceFormatCapabilities};

    fn offer(format: F, color_spaces: Cs) -> SurfaceFormatCapabilities {
        SurfaceFormatCapabilities { format, color_spaces }
    }

    #[test]
    fn the_surface_is_extended_float_only_where_it_is_offered() {
        // a typical SDR surface: 8-bit sRGB, and float only in sRGB (no extended range)
        let sdr = [offer(F::Bgra8Unorm, Cs::SRGB), offer(F::Bgra8UnormSrgb, Cs::SRGB), offer(F::Rgba16Float, Cs::SRGB)];
        assert_eq!(hdr_surface_format(&sdr), None);
        assert_eq!(hdr_surface_format(&[]), None);
        // macOS EDR / Windows scRGB: Rgba16Float in extended linear sRGB
        let hdr = [offer(F::Bgra8Unorm, Cs::SRGB), offer(F::Rgba16Float, Cs::SRGB | Cs::EXTENDED_SRGB_LINEAR), offer(F::Rgb10a2Unorm, Cs::BT2100_PQ)];
        assert_eq!(hdr_surface_format(&hdr), Some((F::Rgba16Float, ColorSpace::ExtendedSrgbLinear)));
        // PQ alone is not taken (the UI would need a PQ encode)
        assert_eq!(hdr_surface_format(&[offer(F::Rgb10a2Unorm, Cs::BT2100_PQ)]), None);
    }

    fn windows(max: f32, white: f32, hdr: bool) -> DisplayHdrInfo {
        DisplayHdrInfo {
            luminance: Some(DisplayLuminance { max_nits: Some(max), sdr_white_nits: Some(white), ..Default::default() }),
            coarse: Some(DisplayCoarseRange { high_dynamic_range: Some(hdr), gamut: None }),
            ..Default::default()
        }
    }

    #[test]
    fn paper_white_keeps_the_ui_at_sdr_white() {
        // Windows HDR: scRGB 1.0 is 80 nits, the user's SDR white 240 → the UI is drawn at 3.0
        let l = levels(Platform::Windows, Some(&windows(1000.0, 240.0, true)), None, None);
        assert!((l.scale - 3.0).abs() < 1e-6);
        assert!((l.headroom.unwrap_or(0.0) - 1000.0 / 240.0).abs() < 1e-4);
        // macOS EDR: 1.0 is SDR white, whatever else is known
        let edr = DisplayHdrInfo { headroom: Some(DisplayHeadroom { current: Some(2.5), ..Default::default() }), ..Default::default() };
        assert_eq!(levels(Platform::MacOs, Some(&edr), None, Some(300.0)), Levels { headroom: Some(2.5), scale: 1.0 });
        // the user's overrides where nothing is reported (Wayland)
        assert_eq!(levels(Platform::Wayland, None, Some(4.0), Some(160.0)), Levels { headroom: Some(4.0), scale: 2.0 });
        assert_eq!(levels(Platform::Wayland, None, None, None), Levels { headroom: None, scale: 1.0 });
        // nonsense never reaches the shader
        let bad = levels(Platform::Windows, Some(&windows(f32::NAN, f32::INFINITY, true)), Some(-1.0), Some(f32::NAN));
        assert!(bad.scale.is_finite() && bad.scale > 0.0);
    }

    #[test]
    fn an_sdr_display_is_drawn_exactly_as_before() {
        // Windows with HDR off still reports nits: no headroom, no scaling, the loupe stays 8-bit
        let l = levels(Platform::Windows, Some(&windows(400.0, 200.0, false)), None, None);
        assert_eq!(l, Levels { headroom: Some(1.0), scale: 1.0 });
        assert!(!choose(Some(F::Rgba16Float), Platform::Windows, l.headroom, false).is_hdr());
        // and SDR values come back as egui's own sRGB encoding (within f16 precision)
        for v in [0.0f32, 0.002, 0.18, 0.5, 1.0] {
            let [r, g, b, a] = encode_pixel([v; 3], 1.0);
            let srgb = if v <= 0.003_130_8 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
            assert!((r - srgb).abs() < 1e-6 && r == g && g == b && a == 1.0, "{v}");
        }
    }
}
