//! BiRefNet (the Subject and Background AI masks) on the graphics cards through wgpu, so finding the subject runs on
//! the GPU on every OS (Vulkan, DX12, Metal) with the same code and nothing to install. The network is the one
//! `lcc_segment::birefnet` runs on candle (the reference, and the CPU fallback): a Swin Transformer v1 backbone on the
//! image and on a half-size copy, a squeeze block and a four-stage decoder with deformable ASPP and gradient gates.
//!
//! Every tensor is channels-last (`[pixels, channels]`). One tiled matrix product (`wgsl/birefnet.wgsl`, `gemm`)
//! does the linear layers, the convolutions (built from the input on the fly) and the modulated deformable
//! convolutions, with bias, batch norm (folded into a per-channel scale and shift when the weights are uploaded),
//! activation and residual add fused into its end. Window attention, layer norm, resize and the small gathers are
//! kernels of their own. A whole photo is one submission; intermediate buffers are reused as soon as they are dead.
//!
//! Each card ([`Card`]) gets a device of its own, made on first use and given up on alone after a device error or loss
//! (the other card and the CPU carry on). It respects the same switches as GPU rendering and the crash sentinel around
//! device creation. Every failure is an `Err`, never a panic.
//!
//! Its memory counts in the card's render budget (`budget.rs`): the weights for as long as a model is loaded, each
//! photo's run while it runs, so renders and AI runs on one card wait for each other's room instead of running the card
//! out of memory together.
//!
//! Sources: own design, after the BiRefNet paper (Zheng et al., arXiv 2401.03407), the Swin Transformer paper (Liu et
//! al., ICCV 2021) and Deformable ConvNets v2 (Zhu et al., CVPR 2019), mirroring the candle implementation in
//! `lcc-segment` (whose MIT-licensed source is the reference implementation, github.com/ZhengPeng7/BiRefNet).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use bytemuck::{Pod, Zeroable};

pub use crate::ai::{CARDS, Card};

/// Longest wait for one photo before the device is given up on.
const TIMEOUT: Duration = Duration::from_secs(60);
/// Batch-norm epsilon (PyTorch's default).
const BN_EPS: f32 = 1e-5;
/// Layer-norm epsilon (PyTorch's default).
const LN_EPS: f32 = 1e-5;
/// Most weights the model may keep on one card.
const MAX_RESIDENT: u64 = 1 << 30;
/// The window attention kernel holds a window of at most this many tokens, heads at most `MAX_HD` wide.
const MAX_N: usize = 64;
const MAX_HD: usize = 32;

/// Every matrix product on the large-tile kernel (tests: the small test networks never reach its sizes).
static BIG_TILES_ALWAYS: AtomicBool = AtomicBool::new(false);

/// Run every matrix product on the large-tile kernel, whatever its size (tests).
#[doc(hidden)]
pub fn big_tiles_always(on: bool) {
    BIG_TILES_ALWAYS.store(on, Ordering::Relaxed);
}

fn big_tiles(m: usize, n: usize) -> bool {
    BIG_TILES_ALWAYS.load(Ordering::Relaxed) || (n >= 96 && m >= 8192)
}

/// The weights of a BiRefNet checkpoint, by the reference's tensor names.
pub trait Checkpoint {
    /// The shape of a tensor, `None` when the checkpoint has none of that name.
    fn shape(&self, name: &str) -> Option<Vec<usize>>;
    /// A tensor's values (row-major f32).
    fn read(&self, name: &str) -> Result<Vec<f32>, String>;
}

struct Pipes {
    gemm: wgpu::ComputePipeline,
    gemm_big: wgpu::ComputePipeline,
    layernorm: wgpu::ComputePipeline,
    win_gather: wgpu::ComputePipeline,
    win_scatter_add: wgpu::ComputePipeline,
    win_attn: wgpu::ComputePipeline,
    merge_gather: wgpu::ComputePipeline,
    resize: wgpu::ComputePipeline,
    patches: wgpu::ComputePipeline,
    mean_pool: wgpu::ComputePipeline,
    gate_mul: wgpu::ComputePipeline,
    attn: wgpu::ComputePipeline,
    convt_scatter: wgpu::ComputePipeline,
    dwconv3: wgpu::ComputePipeline,
}

struct Dev {
    device: wgpu::Device,
    queue: wgpu::Queue,
    info: wgpu::AdapterInfo,
    limits: wgpu::Limits,
    layout: wgpu::BindGroupLayout,
    pipes: Pipes,
    /// Bound where a kernel reads no buffer.
    dummy: wgpu::Buffer,
    card: Card,
    /// The most device memory one photo's run has held on this card (its tensors and its read-back), in bytes.
    peak_run: AtomicU64,
    /// The card's memory budget, shared with its renders.
    budget: &'static crate::budget::Budget,
}

static DEVS: [OnceLock<Result<Arc<Dev>, String>>; 2] = [const { OnceLock::new() }, const { OnceLock::new() }];
static BROKEN: [AtomicBool; 2] = [const { AtomicBool::new(false) }, const { AtomicBool::new(false) }];
static BROKEN_WHY: [Mutex<Option<String>>; 2] = [const { Mutex::new(None) }, const { Mutex::new(None) }];

fn mark_broken(card: Card, why: &str) {
    let i = card.index();
    if let Some(w) = BROKEN_WHY.get(i) {
        let mut w = w.lock().unwrap_or_else(PoisonError::into_inner);
        if w.is_none() {
            *w = Some(why.to_string());
        }
    }
    if let Some(b) = BROKEN.get(i) {
        b.store(true, Ordering::Relaxed);
    }
}

/// Why the subject model stopped using `card` (a device error), if it did.
pub fn broken_reason_on(card: Card) -> Option<String> {
    let i = card.index();
    BROKEN
        .get(i)
        .is_some_and(|b| b.load(Ordering::Relaxed))
        .then(|| BROKEN_WHY.get(i).and_then(|w| w.lock().unwrap_or_else(PoisonError::into_inner).clone()).unwrap_or_else(|| "device error".into()))
}

fn dev_on(card: Card) -> Result<Arc<Dev>, String> {
    if let Some(why) = broken_reason_on(card) {
        return Err(format!("stopped after a GPU failure: {why}"));
    }
    if let Some(why) = crate::switched_off() {
        return Err(why);
    }
    let slot = DEVS.get(card.index()).ok_or(crate::ai::NO_SECOND_CARD)?;
    let _work = match slot.get() {
        Some(_) => None,
        None => Some(crate::exit::enter().ok_or("the app is closing")?),
    };
    slot.get_or_init(|| create_device(card).map(Arc::new)).as_ref().map(Arc::clone).map_err(|e| e.clone())
}

/// The adapter the subject model runs on for `card` ("NVIDIA GeForce RTX 4070 SUPER (Vulkan)"), or why it can't.
/// Creates the device on first use.
pub fn adapter_on(card: Card) -> Result<String, String> {
    dev_on(card).map(|d| format!("{} ({:?})", d.info.name, d.info.backend))
}

fn create_device(card: Card) -> Result<Dev, String> {
    let Some(backends) = crate::backend::compute_backends() else { return Err(format!("disabled by {}=off", lcc_brand::env_var("GPU_BACKEND"))) };
    crate::init::create(backends, move || make_device(backends, card))
}

fn entry(binding: u32, ty: wgpu::BufferBindingType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer { ty, has_dynamic_offset: false, min_binding_size: None },
        count: None,
    }
}

fn make_device(backends: wgpu::Backends, card: Card) -> Result<Dev, String> {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = backends;
    desc.backend_options = crate::backend::backend_options();
    desc.flags = crate::backend::instance_flags_from_env(desc.flags);
    let instance = crate::new_instance(desc);
    let adapter = crate::ai_adapter_on(&instance, backends, card == Card::Second)?;
    let vram = lcc_gpumem::adapter_memory(&adapter);
    let info = adapter.get_info();
    if info.device_type == wgpu::DeviceType::Cpu {
        return Err(format!("software adapter ({}) skipped: the CPU is faster", info.name));
    }
    let limits = adapter.limits();
    if limits.max_storage_buffers_per_shader_stage < 5
        || limits.max_compute_invocations_per_workgroup < 256
        || limits.max_compute_workgroup_size_x < 256
        || limits.max_compute_workgroup_storage_size < 16 * 1024
        || limits.max_storage_buffer_binding_size < 512 << 20
    {
        return Err(format!("{} is too limited for the subject model's kernels", info.name));
    }
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some(match card {
            Card::Second => "lcc-subject-second",
            Card::Editing => "lcc-subject",
        }),
        required_limits: limits.clone(),
        ..Default::default()
    }))
    .map_err(|e| format!("{}: device creation failed ({e})", info.name))?;
    let which = card.id();
    device.on_uncaptured_error(Arc::new(move |e| {
        log::error!("gpu (subject, {which} card): {e}");
        mark_broken(card, &format!("device error: {e}"));
    }));
    device.set_device_lost_callback(move |reason, msg| {
        log::error!("gpu (subject, {which} card): device lost ({reason:?}): {msg}");
        mark_broken(card, &format!("device lost ({reason:?}): {msg}"));
    });
    use wgpu::BufferBindingType::{Storage, Uniform};
    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("subject"),
        entries: &[
            entry(0, Uniform),
            entry(1, Storage { read_only: true }),
            entry(2, Storage { read_only: true }),
            entry(3, Storage { read_only: true }),
            entry(4, Storage { read_only: true }),
            entry(5, Storage { read_only: false }),
        ],
    });
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("subject"),
        source: wgpu::ShaderSource::Wgsl(include_str!("wgsl/birefnet.wgsl").into()),
    });
    let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
    let pipe = |entry: &str| {
        device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some(entry),
            layout: Some(&pl),
            module: &module,
            entry_point: Some(entry),
            // every kernel writes its workgroup memory before reading it
            compilation_options: wgpu::PipelineCompilationOptions { zero_initialize_workgroup_memory: false, ..Default::default() },
            cache: None,
        })
    };
    let pipes = Pipes {
        gemm: pipe("gemm"),
        gemm_big: pipe("gemm_big"),
        layernorm: pipe("layernorm"),
        win_gather: pipe("win_gather"),
        win_scatter_add: pipe("win_scatter_add"),
        win_attn: pipe("win_attn"),
        merge_gather: pipe("merge_gather"),
        resize: pipe("resize"),
        patches: pipe("patches"),
        mean_pool: pipe("mean_pool"),
        gate_mul: pipe("gate_mul"),
        attn: pipe("attn"),
        convt_scatter: pipe("convt_scatter"),
        dwconv3: pipe("dwconv3"),
    };
    let dummy = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("subject dummy"),
        size: 16,
        usage: wgpu::BufferUsages::STORAGE,
        mapped_at_creation: false,
    });
    log::info!("gpu (subject, {which} card): {} ({:?})", info.name, info.backend);
    let budget = crate::budget::of(card == Card::Second, limits.max_storage_buffer_binding_size.min(limits.max_buffer_size), vram);
    Ok(Dev { device, queue, info, limits, layout, pipes, dummy, card, peak_run: AtomicU64::new(0), budget })
}

// ---------------------------------------------------------------------------------------------------------------------
// Weights

/// A matrix product's right-hand side and epilogue: `[k, n]` weights, `[2n]` scale and shift; for a convolution, its
/// kernel and input channels.
struct W {
    w: wgpu::Buffer,
    ep: wgpu::Buffer,
    k: usize,
    n: usize,
    kh: usize,
    kw: usize,
    c: usize,
    pad: usize,
    stride: usize,
}

struct Ln {
    g: wgpu::Buffer,
    b: wgpu::Buffer,
    c: usize,
    eps: f32,
}

struct Blk {
    n1: Ln,
    qkv: W,
    /// Relative position bias `[heads, N, N]`.
    bias: wgpu::Buffer,
    proj: W,
    n2: Ln,
    fc1: W,
    fc2: W,
    heads: usize,
    shift: usize,
}

struct Stage {
    blocks: Vec<Blk>,
    down: Option<(Ln, W)>,
    norm: Ln,
}

struct Swin {
    patch: W,
    patch_norm: Ln,
    stages: Vec<Stage>,
    window: usize,
}

/// A modulated deformable convolution: offsets and modulation logits from one convolution (`3 · taps` channels), then
/// the sampled convolution (batch norm folded in).
struct Deform {
    om: W,
    reg: W,
}

struct Aspp {
    branches: Vec<Deform>,
    pool: W,
    conv1: W,
}

struct DecBlk {
    cin: W,
    att: Option<Aspp>,
    cout: W,
}

struct Simple {
    c1: W,
    cout: W,
}

struct Gate {
    conv: W,
    attn: W,
}

struct Decoder {
    ipt: Vec<Simple>,
    blocks: Vec<DecBlk>,
    laterals: Vec<W>,
    gates: Option<Vec<Gate>>,
    out: W,
}

struct Net {
    bb: Swin,
    multi_scale: bool,
    squeeze: Vec<DecBlk>,
    dec: Decoder,
}

fn err(m: impl Into<String>) -> String {
    format!("BiRefNet on the GPU: {}", m.into())
}

/// A tensor's values, which must number `len`.
fn read_len(ck: &dyn Checkpoint, name: &str, len: usize) -> Result<Vec<f32>, String> {
    let v = ck.read(name)?;
    if v.len() != len {
        return Err(err(format!("tensor `{name}` has {} values, not {len}", v.len())));
    }
    Ok(v)
}

/// `(scale, shift)` of the batch norm at `prefix` in eval mode, or `None` where the network has no norm layer at all (the
/// checkpoint holds no tensors under this name). Some of its tensors without the running statistics is another kind of norm
/// layer, which this network cannot run: an error, not a layer that is silently skipped (the CPU loader's rule, same words).
fn batch_norm(ck: &dyn Checkpoint, prefix: &str) -> Result<Option<(Vec<f32>, Vec<f32>)>, String> {
    let has = |n: &str| ck.shape(&format!("{prefix}.{n}")).is_some();
    if !has("running_mean") {
        if has("weight") || has("bias") || has("running_var") {
            return Err(err(format!("`{prefix}` is not a batch-norm layer (no running statistics)")));
        }
        return Ok(None);
    }
    let shape = ck.shape(&format!("{prefix}.weight")).ok_or_else(|| err(format!("missing tensor `{prefix}.weight`")))?;
    let n = *shape.first().ok_or_else(|| err("batch norm"))?;
    let w = read_len(ck, &format!("{prefix}.weight"), n)?;
    let b = read_len(ck, &format!("{prefix}.bias"), n)?;
    let mean = read_len(ck, &format!("{prefix}.running_mean"), n)?;
    let var = read_len(ck, &format!("{prefix}.running_var"), n)?;
    let scale: Vec<f32> = w.iter().zip(&var).map(|(w, v)| w / (v + BN_EPS).sqrt()).collect();
    let shift: Vec<f32> = b.iter().zip(&mean).zip(&scale).map(|((b, m), s)| b - m * s).collect();
    Ok(Some((scale, shift)))
}

struct Loader<'a> {
    ck: &'a dyn Checkpoint,
    dev: &'a Dev,
    bytes: u64,
}

impl Loader<'_> {
    fn has(&self, name: &str) -> bool {
        self.ck.shape(name).is_some()
    }

    fn shape(&self, name: &str) -> Result<Vec<usize>, String> {
        self.ck.shape(name).ok_or_else(|| err(format!("missing tensor `{name}`")))
    }

    fn read(&self, name: &str, len: usize) -> Result<Vec<f32>, String> {
        read_len(self.ck, name, len)
    }

    fn up(&mut self, label: &str, data: &[f32]) -> Result<wgpu::Buffer, String> {
        self.bytes = self.bytes.saturating_add(data.len() as u64 * 4);
        if self.bytes > MAX_RESIDENT {
            return Err(err("the weights are larger than the GPU budget"));
        }
        if data.len() as u64 * 4 > self.dev.limits.max_storage_buffer_binding_size.min(self.dev.limits.max_buffer_size) {
            return Err(err(format!("`{label}` is larger than a storage buffer may be")));
        }
        Ok(crate::upload::buffer_init(&self.dev.device, &self.dev.queue, Some(label), bytemuck::cast_slice(data), wgpu::BufferUsages::STORAGE))
    }

    fn ln(&mut self, prefix: &str) -> Result<Ln, String> {
        let s = self.shape(&format!("{prefix}.weight"))?;
        let c = *s.first().ok_or_else(|| err("layer norm"))?;
        let g = self.read(&format!("{prefix}.weight"), c)?;
        let b = self.read(&format!("{prefix}.bias"), c)?;
        Ok(Ln { g: self.up(prefix, &g)?, b: self.up(prefix, &b)?, c, eps: LN_EPS })
    }

    /// `(scale, shift)` of the batch norm at `prefix` in eval mode, or `None` when the checkpoint has none.
    fn bn(&self, prefix: &str) -> Result<Option<(Vec<f32>, Vec<f32>)>, String> {
        batch_norm(self.ck, prefix)
    }

    /// The epilogue `[scale…, shift…]` of a layer with optional bias followed by an optional batch norm.
    fn epilogue(n: usize, bias: Option<Vec<f32>>, bn: Option<(Vec<f32>, Vec<f32>)>) -> Vec<f32> {
        let bias = bias.unwrap_or_else(|| vec![0.0; n]);
        let (scale, shift) = match bn {
            Some((s, t)) => {
                let shift = bias.iter().zip(&s).zip(&t).map(|((b, s), t)| b * s + t).collect::<Vec<f32>>();
                (s, shift)
            }
            None => (vec![1.0; n], bias),
        };
        let mut ep = scale;
        ep.extend(shift);
        ep
    }

    /// A linear layer (`[out, in]` weight), uploaded as `[in, out]`.
    fn linear(&mut self, prefix: &str, bias: bool) -> Result<W, String> {
        let s = self.shape(&format!("{prefix}.weight"))?;
        let [n, k] = s[..] else { return Err(err(format!("`{prefix}` is not a linear layer"))) };
        let w = self.read(&format!("{prefix}.weight"), n * k)?;
        let mut t = vec![0f32; n * k];
        for j in 0..n {
            for i in 0..k {
                if let (Some(d), Some(v)) = (t.get_mut(i * n + j), w.get(j * k + i)) {
                    *d = *v;
                }
            }
        }
        let b = if bias { Some(self.read(&format!("{prefix}.bias"), n)?) } else { None };
        let ep = Self::epilogue(n, b, None);
        Ok(W { w: self.up(prefix, &t)?, ep: self.up(prefix, &ep)?, k, n, kh: 1, kw: 1, c: k, pad: 0, stride: 1 })
    }

    /// The `[O, C, kh, kw]` weight at `name` as `[(ky·kw + kx)·C + c, O]`.
    fn conv_weight(&self, name: &str) -> Result<(Vec<f32>, [usize; 4]), String> {
        let s = self.shape(name)?;
        let [o, c, kh, kw] = s[..] else { return Err(err(format!("`{name}` is not a convolution"))) };
        let w = self.read(name, o * c * kh * kw)?;
        let k = c * kh * kw;
        let mut t = vec![0f32; k * o];
        for oo in 0..o {
            for cc in 0..c {
                for ky in 0..kh {
                    for kx in 0..kw {
                        let src = ((oo * c + cc) * kh + ky) * kw + kx;
                        let dst = ((ky * kw + kx) * c + cc) * o + oo;
                        if let (Some(d), Some(v)) = (t.get_mut(dst), w.get(src)) {
                            *d = *v;
                        }
                    }
                }
            }
        }
        Ok((t, [o, c, kh, kw]))
    }

    /// A convolution (bias when the checkpoint has one), with the batch norm at `bn` folded in.
    fn conv(&mut self, prefix: &str, pad: usize, stride: usize, bn: Option<&str>) -> Result<W, String> {
        let (t, [o, c, kh, kw]) = self.conv_weight(&format!("{prefix}.weight"))?;
        let bias = if self.has(&format!("{prefix}.bias")) { Some(self.read(&format!("{prefix}.bias"), o)?) } else { None };
        let bn = match bn {
            Some(p) => self.bn(p)?,
            None => None,
        };
        let ep = Self::epilogue(o, bias, bn);
        Ok(W { w: self.up(prefix, &t)?, ep: self.up(prefix, &ep)?, k: c * kh * kw, n: o, kh, kw, c, pad, stride })
    }

    /// `_ASPPModuleDeformable` at `prefix`: its deformable convolution with the branch's batch norm folded in.
    fn deform(&mut self, prefix: &str) -> Result<Deform, String> {
        let a = format!("{prefix}.atrous_conv");
        let (reg, [o, c, kh, kw]) = self.conv_weight(&format!("{a}.regular_conv.weight"))?;
        let pad = kh / 2;
        let taps = kh * kw;
        let (off, [oo, oc, okh, okw]) = self.conv_weight(&format!("{a}.offset_conv.weight"))?;
        let (modu, [mo, mc, mkh, mkw]) = self.conv_weight(&format!("{a}.modulator_conv.weight"))?;
        if oo != 2 * taps || mo != taps || oc != c || mc != c || (okh, okw) != (kh, kw) || (mkh, mkw) != (kh, kw) || kh != kw {
            return Err(err(format!("`{a}`: unexpected offset / modulator shapes")));
        }
        // stack the two convolutions' outputs: 2·taps offsets, then taps modulation logits
        let k = c * kh * kw;
        let n3 = 3 * taps;
        let mut om = vec![0f32; k * n3];
        for row in 0..k {
            for j in 0..n3 {
                let v = if j < 2 * taps { off.get(row * 2 * taps + j) } else { modu.get(row * taps + j - 2 * taps) };
                if let (Some(d), Some(v)) = (om.get_mut(row * n3 + j), v) {
                    *d = *v;
                }
            }
        }
        let read_bias =
            |l: &Self, name: String, n: usize| -> Result<Vec<f32>, String> { if l.has(&name) { l.read(&name, n) } else { Ok(vec![0.0; n]) } };
        let mut om_bias = read_bias(self, format!("{a}.offset_conv.bias"), 2 * taps)?;
        om_bias.extend(read_bias(self, format!("{a}.modulator_conv.bias"), taps)?);
        let om_ep = Self::epilogue(n3, Some(om_bias), None);
        let reg_bias = if self.has(&format!("{a}.regular_conv.bias")) { Some(self.read(&format!("{a}.regular_conv.bias"), o)?) } else { None };
        let reg_ep = Self::epilogue(o, reg_bias, self.bn(&format!("{prefix}.bn"))?);
        Ok(Deform {
            om: W { w: self.up(&a, &om)?, ep: self.up(&a, &om_ep)?, k, n: n3, kh, kw, c, pad, stride: 1 },
            reg: W { w: self.up(&a, &reg)?, ep: self.up(&a, &reg_ep)?, k, n: o, kh, kw, c, pad, stride: 1 },
        })
    }

    fn aspp(&mut self, p: &str) -> Result<Aspp, String> {
        let mut branches = vec![self.deform(&format!("{p}.aspp1"))?];
        while self.has(&format!("{p}.aspp_deforms.{}.atrous_conv.regular_conv.weight", branches.len() - 1)) {
            let i = branches.len() - 1;
            branches.push(self.deform(&format!("{p}.aspp_deforms.{i}"))?);
        }
        Ok(Aspp {
            branches,
            pool: self.conv(&format!("{p}.global_avg_pool.1"), 0, 1, Some(&format!("{p}.global_avg_pool.2")))?,
            conv1: self.conv(&format!("{p}.conv1"), 0, 1, Some(&format!("{p}.bn1")))?,
        })
    }

    fn dec_block(&mut self, p: &str) -> Result<DecBlk, String> {
        if self.has(&format!("{p}.conv_resi.weight")) {
            return Err(err("residual decoder blocks are not supported"));
        }
        let att = if self.has(&format!("{p}.dec_att.conv1.weight")) {
            if !self.has(&format!("{p}.dec_att.aspp1.atrous_conv.offset_conv.weight")) {
                return Err(err("only the deformable ASPP decoder is supported"));
            }
            Some(self.aspp(&format!("{p}.dec_att"))?)
        } else {
            None
        };
        Ok(DecBlk {
            cin: self.conv(&format!("{p}.conv_in"), 1, 1, Some(&format!("{p}.bn_in")))?,
            att,
            cout: self.conv(&format!("{p}.conv_out"), 1, 1, Some(&format!("{p}.bn_out")))?,
        })
    }

    fn swin(&mut self) -> Result<Swin, String> {
        let embed = *self.shape("bb.patch_embed.proj.weight")?.first().ok_or_else(|| err("patch embedding"))?;
        let mut stages = Vec::new();
        let mut window = 0;
        for i in 0..4 {
            let lp = format!("bb.layers.{i}");
            let t = self.shape(&format!("{lp}.blocks.0.attn.relative_position_bias_table"))?;
            let [rows, heads] = t[..] else { return Err(err("relative position table")) };
            let side = (rows as f64).sqrt().round() as usize;
            if side * side != rows || side.is_multiple_of(2) {
                return Err(err("relative position table is not (2w−1)²"));
            }
            window = side.div_ceil(2);
            let n = window * window;
            let c = embed << i;
            if n > MAX_N || heads == 0 || !c.is_multiple_of(heads) || c / heads > MAX_HD {
                return Err(err(format!("windows of {n} tokens or heads {} wide are too large for the attention kernel", c / heads.max(1))));
            }
            let mut blocks = Vec::new();
            let mut d = 0;
            while self.has(&format!("{lp}.blocks.{d}.norm1.weight")) {
                let bp = format!("{lp}.blocks.{d}");
                let table = self.read(&format!("{bp}.attn.relative_position_bias_table"), rows * heads)?;
                // relative position index (the paper): (dy + w − 1)·(2w − 1) + (dx + w − 1), as `[heads, N, N]`
                let mut bias = vec![0f32; heads * n * n];
                for a in 0..n {
                    for b in 0..n {
                        let (ya, xa, yb, xb) = (a / window, a % window, b / window, b % window);
                        let idx = (ya + window - 1 - yb) * (2 * window - 1) + (xa + window - 1 - xb);
                        for h in 0..heads {
                            if let (Some(dst), Some(v)) = (bias.get_mut((h * n + a) * n + b), table.get(idx * heads + h)) {
                                *dst = *v;
                            }
                        }
                    }
                }
                blocks.push(Blk {
                    n1: self.ln(&format!("{bp}.norm1"))?,
                    qkv: self.linear(&format!("{bp}.attn.qkv"), true)?,
                    bias: self.up("relative position bias", &bias)?,
                    proj: self.linear(&format!("{bp}.attn.proj"), true)?,
                    n2: self.ln(&format!("{bp}.norm2"))?,
                    fc1: self.linear(&format!("{bp}.mlp.fc1"), true)?,
                    fc2: self.linear(&format!("{bp}.mlp.fc2"), true)?,
                    heads,
                    shift: if d % 2 == 0 { 0 } else { window / 2 },
                });
                d += 1;
            }
            if blocks.is_empty() {
                return Err(err("a Swin stage without blocks"));
            }
            let down = if self.has(&format!("{lp}.downsample.reduction.weight")) {
                Some((self.ln(&format!("{lp}.downsample.norm"))?, self.linear(&format!("{lp}.downsample.reduction"), false)?))
            } else {
                None
            };
            stages.push(Stage { blocks, down, norm: self.ln(&format!("bb.norm{i}"))? });
        }
        if self.has("bb.layers.4.blocks.0.norm1.weight") {
            return Err(err("not a four-stage Swin backbone"));
        }
        Ok(Swin { patch: self.conv("bb.patch_embed.proj", 0, 4, None)?, patch_norm: self.ln("bb.patch_embed.norm")?, stages, window })
    }

    fn net(&mut self) -> Result<Net, String> {
        let bb = self.swin()?;
        let embed = bb.patch.n;
        let lat_in = *self.shape("decoder.lateral_block2.conv.weight")?.get(1).ok_or_else(|| err("lateral block"))?;
        let multi_scale = match lat_in {
            v if v == 2 * embed => true,
            v if v == embed => false,
            _ => return Err(err("unsupported multi-scale input")),
        };
        let mut squeeze = Vec::new();
        while self.has(&format!("squeeze_module.{}.conv_in.weight", squeeze.len())) {
            let i = squeeze.len();
            squeeze.push(self.dec_block(&format!("squeeze_module.{i}"))?);
        }
        if !self.has("decoder.ipt_blk5.conv1.weight") {
            return Err(err("decoders without the image-patch input are not supported"));
        }
        let simple = |l: &mut Self, i: usize| -> Result<Simple, String> {
            Ok(Simple {
                c1: l.conv(&format!("decoder.ipt_blk{i}.conv1"), 1, 1, None)?,
                cout: l.conv(&format!("decoder.ipt_blk{i}.conv_out"), 1, 1, None)?,
            })
        };
        let ipt = (1..=5).map(|i| simple(self, i)).collect::<Result<Vec<_>, _>>()?;
        let blocks = (1..=4).map(|i| self.dec_block(&format!("decoder.decoder_block{i}"))).collect::<Result<Vec<_>, _>>()?;
        let laterals = (2..=4).map(|i| self.conv(&format!("decoder.lateral_block{i}.conv"), 0, 1, None)).collect::<Result<Vec<_>, _>>()?;
        let gates = if self.has("decoder.gdt_convs_4.0.weight") {
            let gate = |l: &mut Self, lv: usize| -> Result<Gate, String> {
                Ok(Gate {
                    conv: l.conv(&format!("decoder.gdt_convs_{lv}.0"), 1, 1, Some(&format!("decoder.gdt_convs_{lv}.1")))?,
                    attn: l.conv(&format!("decoder.gdt_convs_attn_{lv}.0"), 0, 1, None)?,
                })
            };
            Some(vec![gate(self, 4)?, gate(self, 3)?, gate(self, 2)?])
        } else {
            None
        };
        let out = self.conv("decoder.conv_out1.0", 0, 1, None)?;
        Ok(Net { bb, multi_scale, squeeze, dec: Decoder { ipt, blocks, laterals, gates, out } })
    }
}

/// BiRefNet with its weights on one graphics card.
pub struct Subject {
    dev: Arc<Dev>,
    net: Net,
    /// Device memory its weights hold, in bytes.
    weights: u64,
    /// The weights' room in the card's budget, for as long as the model is loaded.
    _held: crate::budget::Reservation,
}

/// Upload a checkpoint to `card`, or say why the model can't run there.
pub fn load(card: Card, ck: &dyn Checkpoint) -> Result<Subject, String> {
    let dev = dev_on(card)?;
    let Some(_work) = crate::exit::enter() else { return Err("the app is closing".into()) };
    let scope = dev.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let mut loader = Loader { ck, dev: &dev, bytes: 0 };
    let net = loader.net();
    let weights = loader.bytes;
    if let Some(e) = pollster::block_on(scope.pop()) {
        return Err(format!("the GPU ran out of memory for the subject model: {e}"));
    }
    let net = net?;
    let _held = dev.budget.reserve(weights);
    Ok(Subject { dev, net, weights, _held })
}

// ---------------------------------------------------------------------------------------------------------------------
// Running

#[repr(C)]
#[derive(Clone, Copy, Default, Pod, Zeroable)]
struct Params {
    m: u32,
    n: u32,
    k: u32,
    mode: u32,
    act: u32,
    add: u32,
    ldo: u32,
    coff: u32,
    h: u32,
    w: u32,
    c: u32,
    ho: u32,
    wo: u32,
    kh: u32,
    kw: u32,
    stride: u32,
    pad: u32,
    nx: u32,
    i0: u32,
    i1: u32,
    f0: f32,
    heads: u32,
    hd: u32,
    _p: u32,
}

#[derive(Clone, Copy, PartialEq)]
enum Act {
    None = 0,
    Relu = 1,
    Gelu = 2,
    Sigmoid = 3,
}

type Free = Rc<RefCell<Vec<(u64, wgpu::Buffer)>>>;

/// A pooled buffer: back in the pool when the last tensor using it is dropped.
struct PoolBuf {
    buf: wgpu::Buffer,
    size: u64,
    free: Free,
}

impl Drop for PoolBuf {
    fn drop(&mut self) {
        self.free.borrow_mut().push((self.size, self.buf.clone()));
    }
}

/// A channels-last tensor `[h, w, c]` on the device.
#[derive(Clone)]
struct T {
    b: Rc<PoolBuf>,
    h: usize,
    w: usize,
    c: usize,
}

impl T {
    fn px(&self) -> usize {
        self.h * self.w
    }
}

/// Where a kernel writes: a new tensor, or channels `coff..` of an existing one (written or added).
#[derive(Clone, Copy)]
enum Dst<'a> {
    New,
    Into(&'a T, usize, bool),
}

fn u(v: usize) -> Result<u32, String> {
    u32::try_from(v).map_err(|_| err("a tensor too large for the GPU"))
}

struct Run<'a> {
    d: &'a Dev,
    enc: wgpu::CommandEncoder,
    free: Free,
    max_bytes: u64,
    /// Device memory this run's tensors hold (pooled buffers are counted once), in bytes.
    held: u64,
    /// `<PREFIX>_PROFILE` set: each [`Run::mark`] runs the work so far and prints how long it took.
    profile: Option<std::time::Instant>,
}

impl Run<'_> {
    /// With profiling on, finish the work recorded so far and print its time as `what`.
    fn mark(&mut self, what: &str) {
        let Some(t) = self.profile else { return };
        let enc = std::mem::replace(&mut self.enc, self.d.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("ai mask") }));
        let index = self.d.queue.submit([enc.finish()]);
        let _ = self.d.device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: Some(TIMEOUT) });
        eprintln!("gpu ai mask {what}: {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
        self.profile = Some(std::time::Instant::now());
    }

    fn alloc(&mut self, h: usize, w: usize, c: usize) -> Result<T, String> {
        let bytes = (h.checked_mul(w).and_then(|v| v.checked_mul(c)).ok_or_else(|| err("a tensor too large"))? as u64).saturating_mul(4).max(16);
        if bytes > self.max_bytes {
            return Err(err(format!("a {h}×{w}×{c} tensor is larger than a storage buffer may be")));
        }
        let reuse = {
            let mut free = self.free.borrow_mut();
            let best = free
                .iter()
                .enumerate()
                .filter(|(_, (s, _))| *s >= bytes && *s <= bytes.saturating_mul(2).saturating_add(1 << 20))
                .min_by_key(|(_, (s, _))| *s)
                .map(|(i, _)| i);
            best.map(|i| free.swap_remove(i))
        };
        let (size, buf) = match reuse {
            Some(x) => x,
            None => {
                let buf = self.d.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("subject tensor"),
                    size: bytes,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                self.held = self.held.saturating_add(bytes);
                (bytes, buf)
            }
        };
        Ok(T { b: Rc::new(PoolBuf { buf, size, free: self.free.clone() }), h, w, c })
    }

    /// A tensor holding `data`. Always a new buffer: the queue writes it before any of the recorded work runs, so a
    /// pooled buffer that earlier work still uses would be overwritten by that work.
    fn upload(&mut self, data: &[f32], h: usize, w: usize, c: usize) -> Result<T, String> {
        let n = h.checked_mul(w).and_then(|v| v.checked_mul(c)).ok_or_else(|| err("a tensor too large"))?;
        if data.len() != n {
            return Err(err("upload of the wrong size"));
        }
        let bytes = (n as u64 * 4).max(16);
        if bytes > self.max_bytes {
            return Err(err("an upload larger than a storage buffer may be"));
        }
        self.held = self.held.saturating_add(bytes);
        let buf = crate::upload::buffer_init(
            &self.d.device,
            &self.d.queue,
            Some("ai mask input"),
            bytemuck::cast_slice(data),
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
        );
        Ok(T { b: Rc::new(PoolBuf { size: buf.size(), buf, free: self.free.clone() }), h, w, c })
    }

    fn dispatch(&mut self, pipe: &wgpu::ComputePipeline, p: Params, ins: [Option<&wgpu::Buffer>; 4], out: &wgpu::Buffer, groups: (u32, u32)) {
        let uni =
            crate::upload::buffer_init(&self.d.device, &self.d.queue, Some("subject params"), bytemuck::bytes_of(&p), wgpu::BufferUsages::UNIFORM);
        let dummy: &wgpu::Buffer = &self.d.dummy;
        let [b1, b2, b3, b4] = ins.map(|b| b.unwrap_or(dummy));
        let bind = self.d.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.d.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uni.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: b1.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: b2.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: b3.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: b4.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: out.as_entire_binding() },
            ],
        });
        let mut pass = self.enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: None, timestamp_writes: None });
        pass.set_pipeline(pipe);
        pass.set_bind_group(0, &bind, &[]);
        pass.dispatch_workgroups(groups.0, groups.1, 1);
    }

    /// A 2-D grid of `n` workgroups (row-wise kernels index them as `y · nx + x`).
    fn grid(&self, n: usize) -> Result<(u32, u32, u32), String> {
        let max = (self.d.limits.max_compute_workgroups_per_dimension as usize).clamp(1, 32768);
        let nx = n.clamp(1, max);
        let ny = n.div_ceil(nx).max(1);
        if ny > max {
            return Err(err("a dispatch too large"));
        }
        Ok((u(nx)?, u(nx)?, u(ny)?))
    }

    fn elementwise(
        &mut self,
        pipe: &wgpu::ComputePipeline,
        mut p: Params,
        elems: usize,
        ins: [Option<&wgpu::Buffer>; 4],
        out: &wgpu::Buffer,
    ) -> Result<(), String> {
        let (nx, gx, gy) = self.grid(elems.div_ceil(256))?;
        p.nx = nx;
        self.dispatch(pipe, p, ins, out, (gx, gy));
        Ok(())
    }

    fn out_of(&mut self, dst: Dst<'_>, h: usize, w: usize, n: usize) -> Result<(T, usize, bool), String> {
        Ok(match dst {
            Dst::New => (self.alloc(h, w, n)?, 0, false),
            Dst::Into(t, coff, add) => {
                if (t.h, t.w) != (h, w) || coff + n > t.c {
                    return Err(err("an output slice that does not fit"));
                }
                (t.clone(), coff, add)
            }
        })
    }

    /// The matrix product of `x` with `wt`: dense when `wt` is 1×1 over every channel, else a convolution; deformable
    /// when `om` (offsets and modulation logits per output pixel) is given.
    fn gemm(&mut self, x: &T, wt: &W, act: Act, om: Option<&T>, dst: Dst<'_>) -> Result<T, String> {
        if x.c != wt.c {
            return Err(err(format!("a layer expects {} channels, got {}", wt.c, x.c)));
        }
        let s = wt.stride.max(1);
        if x.h + 2 * wt.pad < wt.kh || x.w + 2 * wt.pad < wt.kw {
            return Err(err("input smaller than a kernel"));
        }
        let (ho, wo) = ((x.h + 2 * wt.pad - wt.kh) / s + 1, (x.w + 2 * wt.pad - wt.kw) / s + 1);
        let mode = match om {
            Some(o) => {
                if s != 1 || (ho, wo) != (x.h, x.w) || (o.h, o.w, o.c) != (x.h, x.w, 3 * wt.kh * wt.kw) {
                    return Err(err("deformable convolution: offset shape"));
                }
                2
            }
            None if wt.kh == 1 && wt.kw == 1 && s == 1 && wt.pad == 0 => 0,
            None => 1,
        };
        let (out, coff, add) = self.out_of(dst, ho, wo, wt.n)?;
        let m = ho * wo;
        let big = big_tiles(m, wt.n);
        let tile = if big { 128 } else { 64 };
        let (gx, gy) = (wt.n.div_ceil(tile), m.div_ceil(tile));
        if gy > self.d.limits.max_compute_workgroups_per_dimension as usize || gx > self.d.limits.max_compute_workgroups_per_dimension as usize {
            return Err(err("a matrix product too large for one dispatch"));
        }
        let p = Params {
            m: u(m)?,
            n: u(wt.n)?,
            k: u(wt.k)?,
            mode,
            act: act as u32,
            add: u32::from(add),
            ldo: u(out.c)?,
            coff: u(coff)?,
            h: u(x.h)?,
            w: u(x.w)?,
            c: u(x.c)?,
            ho: u(ho)?,
            wo: u(wo)?,
            kh: u(wt.kh)?,
            kw: u(wt.kw)?,
            stride: u(s)?,
            pad: u(wt.pad)?,
            ..Default::default()
        };
        let pipe = if big { &self.d.pipes.gemm_big } else { &self.d.pipes.gemm };
        self.dispatch(pipe, p, [Some(&x.b.buf), Some(&wt.w), Some(&wt.ep), om.map(|o| &o.b.buf)], &out.b.buf, (u(gx)?, u(gy)?));
        Ok(out)
    }

    fn deform(&mut self, x: &T, d: &Deform, dst: Dst<'_>) -> Result<T, String> {
        let om = self.gemm(x, &d.om, Act::None, None, Dst::New)?;
        self.gemm(x, &d.reg, Act::Relu, Some(&om), dst)
    }

    fn ln(&mut self, x: &T, l: &Ln, dst: Dst<'_>) -> Result<T, String> {
        if x.c != l.c {
            return Err(err("layer norm width"));
        }
        let (out, coff, _) = self.out_of(dst, x.h, x.w, x.c)?;
        let (nx, gx, gy) = self.grid(x.px())?;
        let p = Params { m: u(x.px())?, c: u(x.c)?, ldo: u(out.c)?, coff: u(coff)?, f0: l.eps, nx, ..Default::default() };
        let pipe = &self.d.pipes.layernorm;
        self.dispatch(pipe, p, [Some(&x.b.buf), Some(&l.g), Some(&l.b), None], &out.b.buf, (gx, gy));
        Ok(out)
    }

    /// Bilinear resize (aligned corners) of `x` to `h × w`, into `dst`.
    fn resize(&mut self, x: &T, h: usize, w: usize, dst: Dst<'_>) -> Result<T, String> {
        let (out, coff, add) = self.out_of(dst, h, w, x.c)?;
        let p = Params {
            m: u(h * w * x.c)?,
            h: u(x.h)?,
            w: u(x.w)?,
            c: u(x.c)?,
            ho: u(h)?,
            wo: u(w)?,
            ldo: u(out.c)?,
            coff: u(coff)?,
            add: u32::from(add),
            ..Default::default()
        };
        let pipe = &self.d.pipes.resize;
        self.elementwise(pipe, p, h * w * x.c, [Some(&x.b.buf), None, None, None], &out.b.buf)?;
        Ok(out)
    }

    fn block(&mut self, x: &T, b: &Blk, window: usize) -> Result<(), String> {
        let (h, w, c) = (x.h, x.w, x.c);
        let (hp, wp) = (h.div_ceil(window) * window, w.div_ceil(window) * window);
        let n = window * window;
        let windows = (hp / window) * (wp / window);
        let y = self.ln(x, &b.n1, Dst::New)?;
        let win = self.alloc(windows * n, 1, c)?;
        let geo = Params { h: u(h)?, w: u(w)?, c: u(c)?, ho: u(hp)?, wo: u(wp)?, i0: u(window)?, i1: u(b.shift)?, ..Default::default() };
        let pipe = &self.d.pipes.win_gather;
        self.elementwise(pipe, Params { m: u(windows * n * c)?, ..geo }, windows * n * c, [Some(&y.b.buf), None, None, None], &win.b.buf)?;
        drop(y);
        let qkv = self.gemm(&win, &b.qkv, Act::None, None, Dst::New)?;
        drop(win);
        let att = self.alloc(windows * n, 1, c)?;
        let (nx, gx, gy) = self.grid(windows * b.heads)?;
        let p = Params { m: u(windows)?, heads: u(b.heads)?, hd: u(c / b.heads)?, f0: ((c / b.heads) as f32).powf(-0.5), nx, ..geo };
        let pipe = &self.d.pipes.win_attn;
        self.dispatch(pipe, p, [Some(&qkv.b.buf), Some(&b.bias), None, None], &att.b.buf, (gx, gy));
        drop(qkv);
        let pr = self.gemm(&att, &b.proj, Act::None, None, Dst::New)?;
        drop(att);
        let pipe = &self.d.pipes.win_scatter_add;
        self.elementwise(pipe, Params { m: u(h * w * c)?, ..geo }, h * w * c, [Some(&pr.b.buf), None, None, None], &x.b.buf)?;
        drop(pr);
        let y = self.ln(x, &b.n2, Dst::New)?;
        let mid = self.gemm(&y, &b.fc1, Act::Gelu, None, Dst::New)?;
        drop(y);
        self.gemm(&mid, &b.fc2, Act::None, None, Dst::Into(x, 0, true))?;
        Ok(())
    }

    /// The backbone's four stage outputs of `x` (`[S, S, 3]`).
    fn swin(&mut self, s: &Swin, x: &T) -> Result<Vec<T>, String> {
        if !x.h.is_multiple_of(4) || !x.w.is_multiple_of(4) {
            return Err(err("input side must be a multiple of 4"));
        }
        let e = self.gemm(x, &s.patch, Act::None, None, Dst::New)?;
        let mut x = self.ln(&e, &s.patch_norm, Dst::New)?;
        drop(e);
        let mut outs = Vec::with_capacity(s.stages.len());
        for st in &s.stages {
            for b in &st.blocks {
                self.block(&x, b, s.window)?;
            }
            outs.push(self.ln(&x, &st.norm, Dst::New)?);
            if let Some((norm, red)) = &st.down {
                let (h2, w2) = (x.h.div_ceil(2), x.w.div_ceil(2));
                let g = self.alloc(h2, w2, 4 * x.c)?;
                let p = Params { m: u(h2 * w2 * 4 * x.c)?, h: u(x.h)?, w: u(x.w)?, c: u(x.c)?, ho: u(h2)?, wo: u(w2)?, ..Default::default() };
                let pipe = &self.d.pipes.merge_gather;
                self.elementwise(pipe, p, h2 * w2 * 4 * x.c, [Some(&x.b.buf), None, None, None], &g.b.buf)?;
                let gn = self.ln(&g, norm, Dst::New)?;
                drop(g);
                x = self.gemm(&gn, red, Act::None, None, Dst::New)?;
            }
        }
        Ok(outs)
    }

    fn dec_block(&mut self, x: &T, b: &DecBlk) -> Result<T, String> {
        let mut y = self.gemm(x, &b.cin, Act::Relu, None, Dst::New)?;
        if let Some(a) = &b.att {
            let per = a.branches.first().map_or(0, |d| d.reg.n);
            let parts = self.alloc(y.h, y.w, per * a.branches.len() + a.pool.n)?;
            for (i, d) in a.branches.iter().enumerate() {
                self.deform(&y, d, Dst::Into(&parts, i * per, false))?;
            }
            let pooled = self.alloc(1, 1, y.c)?;
            let (nx, gx, gy) = self.grid(y.c)?;
            let p = Params { m: u(y.px())?, c: u(y.c)?, nx, ..Default::default() };
            let pipe = &self.d.pipes.mean_pool;
            self.dispatch(pipe, p, [Some(&y.b.buf), None, None, None], &pooled.b.buf, (gx, gy));
            let pc = self.gemm(&pooled, &a.pool, Act::Relu, None, Dst::New)?;
            self.resize(&pc, y.h, y.w, Dst::Into(&parts, per * a.branches.len(), false))?;
            y = self.gemm(&parts, &a.conv1, Act::Relu, None, Dst::New)?;
        }
        self.gemm(&y, &b.cout, Act::None, None, Dst::New)
    }

    /// `cat(p, SimpleConvs(patches(x)))` at `p`'s size.
    fn with_patches(&mut self, x: &T, p: &T, blk: &Simple) -> Result<T, String> {
        let (rh, rw) = (p.h, p.w);
        let (gh, gw) = (x.h / rh.max(1), x.w / rw.max(1));
        if gh == 0 || gw == 0 || !x.h.is_multiple_of(gh) || !x.w.is_multiple_of(gw) {
            return Err(err("input side must be a multiple of 32"));
        }
        let (ph, pw) = (x.h / gh, x.w / gw);
        let cc = x.c * gh * gw;
        let pt = self.alloc(ph, pw, cc)?;
        let par =
            Params { m: u(ph * pw * cc)?, h: u(x.h)?, w: u(x.w)?, c: u(x.c)?, ho: u(ph)?, wo: u(pw)?, i0: u(gh)?, i1: u(gw)?, ..Default::default() };
        let pipe = &self.d.pipes.patches;
        self.elementwise(pipe, par, ph * pw * cc, [Some(&x.b.buf), None, None, None], &pt.b.buf)?;
        let pt = if (ph, pw) != (rh, rw) { self.resize(&pt, rh, rw, Dst::New)? } else { pt };
        let out = self.alloc(rh, rw, p.c + blk.cout.n)?;
        self.resize(p, rh, rw, Dst::Into(&out, 0, false))?;
        let mid = self.gemm(&pt, &blk.c1, Act::None, None, Dst::New)?;
        drop(pt);
        self.gemm(&mid, &blk.cout, Act::None, None, Dst::Into(&out, p.c, false))?;
        Ok(out)
    }

    fn gate(&mut self, p: T, g: Option<&Gate>) -> Result<T, String> {
        let Some(g) = g else { return Ok(p) };
        let a = self.gemm(&p, &g.conv, Act::Relu, None, Dst::New)?;
        let a = self.gemm(&a, &g.attn, Act::Sigmoid, None, Dst::New)?;
        let par = Params { m: u(p.px())?, n: u(p.c)?, ldo: u(p.c)?, i0: u(a.c)?, ..Default::default() };
        let pipe = &self.d.pipes.gate_mul;
        self.elementwise(pipe, par, p.px() * p.c, [Some(&a.b.buf), None, None, None], &p.b.buf)?;
        Ok(p)
    }

    /// Sigmoid of the logits `[S, S, 1]` of `x` (normalized pixels `[S, S, 3]`).
    fn forward(&mut self, net: &Net, x: &T) -> Result<T, String> {
        self.mark("record + upload");
        let mut f = self.swin(&net.bb, x)?;
        self.mark("backbone");
        if net.multi_scale {
            let half = self.resize(x, x.h / 2, x.w / 2, Dst::New)?;
            let g = self.swin(&net.bb, &half)?;
            drop(half);
            for (a, b) in f.iter_mut().zip(&g) {
                let cat = self.alloc(a.h, a.w, a.c + b.c)?;
                self.resize(a, a.h, a.w, Dst::Into(&cat, 0, false))?;
                self.resize(b, a.h, a.w, Dst::Into(&cat, a.c, false))?;
                *a = cat;
            }
        }
        let [x1, x2, x3, x4] = <[T; 4]>::try_from(f).map_err(|_| err("backbone stages"))?;
        let (h4, w4) = (x4.h, x4.w);
        let mut c4 = self.alloc(h4, w4, x1.c + x2.c + x3.c + x4.c)?;
        let mut off = 0;
        for t in [&x1, &x2, &x3, &x4] {
            self.resize(t, h4, w4, Dst::Into(&c4, off, false))?;
            off += t.c;
        }
        drop(x4);
        self.mark("backbone (half size)");
        for s in &net.squeeze {
            c4 = self.dec_block(&c4, s)?;
        }
        self.mark("squeeze");
        let d = &net.dec;
        let (Some(ipt), Some(blk), Some(lat)) = (d.ipt.get(..5), d.blocks.get(..4), d.laterals.get(..3)) else { return Err(err("decoder")) };
        let gate = |i: usize| d.gates.as_ref().and_then(|g| g.get(i));
        let wp = self.with_patches(x, &c4, &ipt[4])?;
        drop(c4);
        let p4 = self.dec_block(&wp, &blk[3])?;
        let p4 = self.gate(p4, gate(0))?;
        self.mark("decoder 4");
        let p3 = self.resize(&p4, x3.h, x3.w, Dst::New)?;
        drop(p4);
        self.gemm(&x3, &lat[2], Act::None, None, Dst::Into(&p3, 0, true))?;
        drop(x3);
        let wp = self.with_patches(x, &p3, &ipt[3])?;
        let p3 = self.dec_block(&wp, &blk[2])?;
        let p3 = self.gate(p3, gate(1))?;
        self.mark("decoder 3");
        let p2 = self.resize(&p3, x2.h, x2.w, Dst::New)?;
        drop(p3);
        self.gemm(&x2, &lat[1], Act::None, None, Dst::Into(&p2, 0, true))?;
        drop(x2);
        let wp = self.with_patches(x, &p2, &ipt[2])?;
        let p2 = self.dec_block(&wp, &blk[1])?;
        let p2 = self.gate(p2, gate(2))?;
        self.mark("decoder 2");
        let p1 = self.resize(&p2, x1.h, x1.w, Dst::New)?;
        drop(p2);
        self.gemm(&x1, &lat[0], Act::None, None, Dst::Into(&p1, 0, true))?;
        drop(x1);
        let wp = self.with_patches(x, &p1, &ipt[1])?;
        let p1 = self.dec_block(&wp, &blk[0])?;
        self.mark("decoder 1");
        let full = self.resize(&p1, x.h, x.w, Dst::New)?;
        drop(p1);
        let wp = self.with_patches(x, &full, &ipt[0])?;
        drop(full);
        let out = self.gemm(&wp, &d.out, Act::Sigmoid, None, Dst::New);
        self.mark("full-size output");
        out
    }
}

/// Planar `[3, h, w]` values as channels-last `[h, w, 3]`.
fn to_nhwc(planar: &[f32], px: usize) -> Vec<f32> {
    let mut nhwc = vec![0f32; 3 * px];
    for (i, v) in nhwc.iter_mut().enumerate() {
        *v = planar.get((i % 3) * px + i / 3).copied().unwrap_or(0.0);
    }
    nhwc
}

/// Record a network's work with `build` (which returns the tensors to read back and how many values of each), submit
/// it as one piece of work, wait for it and read the outputs back. `need`: the device memory the run holds at its peak,
/// waited for in the card's budget like a render's (an export's run as batch work, the window's own at once beside
/// batch work), and held until the run is done.
fn execute(dev: &Arc<Dev>, need: u64, build: impl FnOnce(&mut Run<'_>) -> Result<Vec<(T, usize)>, String>) -> Result<Vec<Vec<f32>>, String> {
    if let Some(why) = broken_reason_on(dev.card) {
        return Err(format!("the GPU is not used any more: {why}"));
    }
    if let Some(why) = crate::switched_off() {
        return Err(why);
    }
    let Some(_room) = dev.budget.admit(need, false, crate::gate::is_batch(), crate::shutting_down) else {
        return Err("the app is closing".into());
    };
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| execute_inner(dev, build))).unwrap_or_else(|_| {
        mark_broken(dev.card, "an AI mask model on the GPU panicked");
        Err(Failure::Other("the GPU runner gave up".into()))
    });
    match r {
        Ok(outs) => {
            dev.budget.succeeded(need);
            Ok(outs)
        }
        // (the budget learns the card holds less than it thought, as after a render that ran out)
        Err(Failure::OutOfMemory(why)) => {
            dev.budget.out_of_memory();
            Err(why)
        }
        Err(Failure::Other(why)) => Err(why),
    }
}

/// Why a run failed: running out of device memory is told apart, for the card's budget.
enum Failure {
    OutOfMemory(String),
    Other(String),
}

impl From<String> for Failure {
    fn from(why: String) -> Failure {
        Failure::Other(why)
    }
}

impl From<&str> for Failure {
    fn from(why: &str) -> Failure {
        Failure::Other(why.into())
    }
}

fn execute_inner(dev: &Arc<Dev>, build: impl FnOnce(&mut Run<'_>) -> Result<Vec<(T, usize)>, String>) -> Result<Vec<Vec<f32>>, Failure> {
    let d = &**dev;
    let Some(_work) = crate::exit::enter() else { return Err("the app is closing".into()) };
    let scopes = [d.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory), d.device.push_error_scope(wgpu::ErrorFilter::Validation)];
    let enc = d.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("ai mask") });
    let profile = lcc_brand::env_os("PROFILE").is_some().then(std::time::Instant::now);
    let mut run = Run {
        d,
        enc,
        free: Rc::new(RefCell::new(Vec::new())),
        max_bytes: d.limits.max_storage_buffer_binding_size.min(d.limits.max_buffer_size),
        held: 0,
        profile,
    };
    let result = build(&mut run);
    let lens: Vec<usize> = result.as_ref().map(|o| o.iter().map(|(_, n)| *n).collect()).unwrap_or_default();
    let bytes = lens.iter().sum::<usize>() as u64 * 4;
    let staging = d.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("ai mask read-back"),
        size: bytes.max(4),
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let Run { mut enc, free, held, .. } = run;
    d.peak_run.fetch_max(held.saturating_add(bytes), Ordering::Relaxed);
    if let Ok(outs) = &result {
        let mut at = 0u64;
        for (t, n) in outs {
            let len = *n as u64 * 4;
            if len > t.b.size {
                return Err(err("an output larger than its buffer").into());
            }
            enc.copy_buffer_to_buffer(&t.b.buf, 0, &staging, at, len);
            at += len;
        }
    }
    let index = d.queue.submit([enc.finish()]);
    // the tensors go back to a pool that dies here; the submitted work keeps its buffers alive
    let ok = result.map(drop);
    drop(free);
    let slice = staging.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    if ok.is_ok() {
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
    }
    let waited = d.device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: Some(TIMEOUT) });
    let [oom, validation] = scopes;
    let (validation, oom) = (pollster::block_on(validation.pop()), pollster::block_on(oom.pop()));
    ok?;
    if let Some(e) = oom {
        return Err(Failure::OutOfMemory(format!("the GPU ran out of memory: {e}")));
    }
    if let Some(e) = validation {
        mark_broken(d.card, &format!("device error: {e}"));
        return Err(format!("the GPU reported an error: {e}").into());
    }
    if let Err(e) = waited {
        mark_broken(d.card, &format!("the GPU did not finish a photo: {e}"));
        return Err(format!("the GPU did not finish: {e}").into());
    }
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(format!("reading the result back failed: {e}").into()),
        Err(e) => return Err(format!("reading the result back failed: {e}").into()),
    }
    let data = {
        let mapped = slice.get_mapped_range().map_err(|e| format!("reading the result back failed: {e:?}"))?;
        mapped.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect::<Vec<f32>>()
    };
    staging.unmap();
    let mut outs = Vec::with_capacity(lens.len());
    let mut at = 0;
    for n in lens {
        outs.push(data.get(at..at + n).ok_or("the GPU returned a result of the wrong size")?.to_vec());
        at += n;
    }
    Ok(outs)
}

impl Subject {
    /// The adapter it runs on ("NVIDIA GeForce RTX 5070 (Vulkan)").
    pub fn device(&self) -> String {
        format!("{} ({:?})", self.dev.info.name, self.dev.info.backend)
    }

    /// The card it runs on.
    pub fn card(&self) -> Card {
        self.dev.card
    }

    /// Device memory it holds on its card, in bytes: its weights, and the most one photo's run has held there so far
    /// (the run's memory is freed when the photo is done; the card's other model shares that count).
    pub fn memory(&self) -> (u64, u64) {
        (self.weights, self.dev.peak_run.load(Ordering::Relaxed))
    }

    /// The matte (sigmoid of the logits, `side²` row-major) of `planar` — normalized pixels `[3, side, side]`, as
    /// `lcc_segment::birefnet::preprocess` makes them; `side` a multiple of 32, at least 64.
    pub fn run(&self, planar: &[f32], side: usize) -> Result<Vec<f32>, String> {
        let px = side.checked_mul(side).ok_or_else(|| err("input too large"))?;
        if side < 64 || !side.is_multiple_of(32) || planar.len() != px.checked_mul(3).ok_or_else(|| err("input too large"))? {
            return Err(err("input must be [3, S, S] with S a multiple of 32"));
        }
        let nhwc = to_nhwc(planar, px);
        let mut outs = execute(&self.dev, crate::budget::subject_run(side), |run| {
            let x = run.upload(&nhwc, side, side, 3)?;
            Ok(vec![(run.forward(&self.net, &x)?, px)])
        })?;
        outs.pop().ok_or_else(|| "no result".into())
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// The scene model: EoMT-S (a DINOv2-style ViT-S/16 at 640², 4 registers, 200 queries joining before the last 3 layers),
// mirroring `lcc_segment::scene` (the reference, and the CPU fallback).

/// Side of the scene model's square input.
pub const SCENE_INPUT: usize = 640;
const SCENE_PATCH: usize = 16;
const SCENE_GRID: usize = SCENE_INPUT / SCENE_PATCH;
/// Side of the scene model's mask logits.
pub const SCENE_MASK_SIDE: usize = SCENE_GRID * 4;
const SCENE_PREFIX: usize = 5;
const SCENE_QUERY_BLOCKS: usize = 3;
const SCENE_EPS: f32 = 1e-6;

struct VitBlk {
    n1: Ln,
    qkv: W,
    o: W,
    n2: Ln,
    fc1: W,
    fc2: W,
    heads: usize,
}

struct Up {
    w: W,
    bias: wgpu::Buffer,
    dw: wgpu::Buffer,
    norm: Ln,
}

/// EoMT-S with its weights on one graphics card.
pub struct Scene {
    dev: Arc<Dev>,
    patch: W,
    /// The prefix tokens (class, registers) and the position embeddings: the first rows of the sequence before the
    /// patches are added.
    start: Vec<f32>,
    query: Vec<f32>,
    queries: usize,
    hidden: usize,
    layers: Vec<VitBlk>,
    norm: Ln,
    class: W,
    mask_head: Vec<W>,
    up: Vec<Up>,
    /// Device memory its weights hold, in bytes.
    weights: u64,
    /// The weights' room in the card's budget, for as long as the model is loaded.
    _held: crate::budget::Reservation,
}

/// The scene model's raw outputs: mask logits `[queries, SCENE_MASK_SIDE²]` and class logits `[queries, classes]`.
pub struct SceneRaw {
    pub mask_logits: Vec<f32>,
    pub class_logits: Vec<f32>,
    pub queries: usize,
    pub classes: usize,
}

impl Loader<'_> {
    /// A linear layer whose outputs are scaled per channel (a layer scale folded in).
    fn scaled_linear(&mut self, prefix: &str, scale: &str) -> Result<W, String> {
        let mut w = self.linear(prefix, true)?;
        let n = w.n;
        let s = self.read(scale, n)?;
        let b = self.read(&format!("{prefix}.bias"), n)?;
        let mut ep = s.clone();
        ep.extend(b.iter().zip(&s).map(|(b, s)| b * s));
        w.ep = self.up(prefix, &ep)?;
        Ok(w)
    }

    /// q, k and v projections stacked into one `[hidden, 3·hidden]` layer.
    fn qkv(&mut self, prefix: &str, hidden: usize) -> Result<W, String> {
        let mut t = vec![0f32; hidden * 3 * hidden];
        let mut bias = Vec::with_capacity(3 * hidden);
        for (part, name) in ["q_proj", "k_proj", "v_proj"].iter().enumerate() {
            let w = self.read(&format!("{prefix}.{name}.weight"), hidden * hidden)?;
            for j in 0..hidden {
                for i in 0..hidden {
                    if let (Some(d), Some(v)) = (t.get_mut(i * 3 * hidden + part * hidden + j), w.get(j * hidden + i)) {
                        *d = *v;
                    }
                }
            }
            bias.extend(self.read(&format!("{prefix}.{name}.bias"), hidden)?);
        }
        let ep = Self::epilogue(3 * hidden, Some(bias), None);
        Ok(W { w: self.up(prefix, &t)?, ep: self.up(prefix, &ep)?, k: hidden, n: 3 * hidden, kh: 1, kw: 1, c: hidden, pad: 0, stride: 1 })
    }

    fn scene(&mut self) -> Result<(W, Vec<f32>, Vec<f32>, usize, usize, Vec<VitBlk>, Ln, W, Vec<W>, Vec<Up>), String> {
        let patch = self.conv("embeddings.patch_embeddings.projection", 0, SCENE_PATCH, None)?;
        let hidden = patch.n;
        if (patch.kh, patch.kw, patch.c) != (SCENE_PATCH, SCENE_PATCH, 3) {
            return Err(err("scene model: unexpected patch embedding"));
        }
        let grid = SCENE_GRID * SCENE_GRID;
        let mut start = self.read("embeddings.cls_token", hidden)?;
        start.extend(self.read("embeddings.register_tokens", (SCENE_PREFIX - 1) * hidden)?);
        start.extend(self.read("embeddings.position_embeddings.weight", grid * hidden)?);
        let qs = self.shape("query.weight")?;
        let [queries, qh] = qs[..] else { return Err(err("scene model: queries")) };
        if qh != hidden {
            return Err(err("scene model: query width"));
        }
        let query = self.read("query.weight", queries * hidden)?;
        let mut layers = Vec::new();
        while self.has(&format!("layers.{}.norm1.weight", layers.len())) {
            let p = format!("layers.{}", layers.len());
            let mut n1 = self.ln(&format!("{p}.norm1"))?;
            let mut n2 = self.ln(&format!("{p}.norm2"))?;
            n1.eps = SCENE_EPS;
            n2.eps = SCENE_EPS;
            layers.push(VitBlk {
                n1,
                qkv: self.qkv(&format!("{p}.attention"), hidden)?,
                o: self.scaled_linear(&format!("{p}.attention.out_proj"), &format!("{p}.layer_scale1.lambda1"))?,
                n2,
                fc1: self.linear(&format!("{p}.mlp.fc1"), true)?,
                fc2: self.scaled_linear(&format!("{p}.mlp.fc2"), &format!("{p}.layer_scale2.lambda1"))?,
                heads: 6,
            });
        }
        if layers.len() <= SCENE_QUERY_BLOCKS || !hidden.is_multiple_of(6) || hidden / 6 > 64 {
            return Err(err("scene model: unexpected layers"));
        }
        let mut norm = self.ln("layernorm")?;
        norm.eps = SCENE_EPS;
        let class = self.linear("class_predictor", true)?;
        let mask_head = (1..=3).map(|i| self.linear(&format!("mask_head.fc{i}"), true)).collect::<Result<Vec<_>, _>>()?;
        let mut up = Vec::new();
        for i in 0..2 {
            let p = format!("upscale_block.block.{i}");
            // ConvTranspose2d weight `[in, out, 2, 2]` is already the `[in, out·4]` right-hand side
            let w = self.read(&format!("{p}.conv1.weight"), hidden * hidden * 4)?;
            let ep = Self::epilogue(hidden * 4, None, None);
            let bias = self.read(&format!("{p}.conv1.bias"), hidden)?;
            let dw = self.read(&format!("{p}.conv2.weight"), hidden * 9)?;
            let mut norm = self.ln(&format!("{p}.layernorm2d"))?;
            norm.eps = SCENE_EPS;
            up.push(Up {
                w: W { w: self.up(&p, &w)?, ep: self.up(&p, &ep)?, k: hidden, n: hidden * 4, kh: 1, kw: 1, c: hidden, pad: 0, stride: 1 },
                bias: self.up(&p, &bias)?,
                dw: self.up(&p, &dw)?,
                norm,
            });
        }
        Ok((patch, start, query, queries, hidden, layers, norm, class, mask_head, up))
    }
}

/// Upload an EoMT-S checkpoint to `card`, or say why the model can't run there.
pub fn load_scene(card: Card, ck: &dyn Checkpoint) -> Result<Scene, String> {
    let dev = dev_on(card)?;
    let Some(_work) = crate::exit::enter() else { return Err("the app is closing".into()) };
    let scope = dev.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let mut loader = Loader { ck, dev: &dev, bytes: 0 };
    let built = loader.scene();
    let weights = loader.bytes;
    if let Some(e) = pollster::block_on(scope.pop()) {
        return Err(format!("the GPU ran out of memory for the scene model: {e}"));
    }
    let (patch, start, query, queries, hidden, layers, norm, class, mask_head, up) = built?;
    let _held = dev.budget.reserve(weights);
    Ok(Scene { dev, patch, start, query, queries, hidden, layers, norm, class, mask_head, up, weights, _held })
}

impl Run<'_> {
    /// `o[roff + m, coff..] (+)= act(a · B)` with `B` = `b` as `[k, n]` (or `[n, k]` when `bt`).
    #[allow(clippy::too_many_arguments)]
    fn mm(
        &mut self,
        a: &T,
        b: &wgpu::Buffer,
        ep: &wgpu::Buffer,
        n: usize,
        bt: bool,
        act: Act,
        out: &T,
        roff: usize,
        add: bool,
    ) -> Result<(), String> {
        let (m, k) = (a.px(), a.c);
        if roff + m > out.px() || n > out.c {
            return Err(err("a matrix product's output does not fit"));
        }
        let big = big_tiles(m, n);
        let tile = if big { 128 } else { 64 };
        let (gx, gy) = (n.div_ceil(tile), m.div_ceil(tile));
        if gy > self.d.limits.max_compute_workgroups_per_dimension as usize || gx > self.d.limits.max_compute_workgroups_per_dimension as usize {
            return Err(err("a matrix product too large for one dispatch"));
        }
        let p = Params {
            m: u(m)?,
            n: u(n)?,
            k: u(k)?,
            mode: 0,
            act: act as u32,
            add: u32::from(add),
            ldo: u(out.c)?,
            i0: u(roff)?,
            i1: u32::from(bt),
            ..Default::default()
        };
        let pipe = if big { &self.d.pipes.gemm_big } else { &self.d.pipes.gemm };
        self.dispatch(pipe, p, [Some(&a.b.buf), Some(b), Some(ep), None], &out.b.buf, (u(gx)?, u(gy)?));
        Ok(())
    }

    fn vit_block(&mut self, x: &T, b: &VitBlk) -> Result<(), String> {
        let c = x.c;
        let y = self.ln(x, &b.n1, Dst::New)?;
        let qkv = self.gemm(&y, &b.qkv, Act::None, None, Dst::New)?;
        drop(y);
        let att = self.alloc(x.h, x.w, c)?;
        let hd = c / b.heads;
        let blocks = x.px().div_ceil(64);
        let (nx, gx, gy) = self.grid(blocks * b.heads)?;
        let p = Params { m: u(x.px())?, c: u(c)?, heads: u(b.heads)?, hd: u(hd)?, f0: (hd as f32).powf(-0.5), nx, ..Default::default() };
        let pipe = &self.d.pipes.attn;
        self.dispatch(pipe, p, [Some(&qkv.b.buf), None, None, None], &att.b.buf, (gx, gy));
        drop(qkv);
        self.gemm(&att, &b.o, Act::None, None, Dst::Into(x, 0, true))?;
        drop(att);
        let y = self.ln(x, &b.n2, Dst::New)?;
        let mid = self.gemm(&y, &b.fc1, Act::Gelu, None, Dst::New)?;
        drop(y);
        self.gemm(&mid, &b.fc2, Act::None, None, Dst::Into(x, 0, true))?;
        Ok(())
    }

    fn copy_rows(&mut self, src: &T, from: usize, dst: &T, to: usize, rows: usize) -> Result<(), String> {
        if src.c != dst.c || from + rows > src.px() || to + rows > dst.px() {
            return Err(err("a row copy that does not fit"));
        }
        let row = src.c as u64 * 4;
        self.enc.copy_buffer_to_buffer(&src.b.buf, from as u64 * row, &dst.b.buf, to as u64 * row, rows as u64 * row);
        Ok(())
    }

    fn scene(&mut self, s: &Scene, x: &T) -> Result<(T, T), String> {
        let (c, grid, q) = (s.hidden, SCENE_GRID * SCENE_GRID, s.queries);
        let n0 = SCENE_PREFIX + grid;
        // uploaded before any work runs, into fresh buffers
        let seq0 = self.upload(&s.start, n0, 1, c)?;
        let mut q_init = s.query.clone();
        q_init.resize((q + n0) * c, 0.0);
        let seq1 = self.upload(&q_init, q + n0, 1, c)?;
        let patches = self.gemm(x, &s.patch, Act::None, None, Dst::New)?;
        // patches + position embeddings: add the convolution's output into rows PREFIX.. of the sequence
        let p = Params { m: u(grid * c)?, h: u(grid)?, w: 1, c: u(c)?, ho: u(grid)?, wo: 1, ldo: u(c)?, coff: 0, add: 1, ..Default::default() };
        let tail = self.alloc(grid, 1, c)?;
        self.copy_rows(&seq0, SCENE_PREFIX, &tail, 0, grid)?;
        let pipe = &self.d.pipes.resize;
        self.elementwise(pipe, p, grid * c, [Some(&patches.b.buf), None, None, None], &tail.b.buf)?;
        self.copy_rows(&tail, 0, &seq0, SCENE_PREFIX, grid)?;
        drop((patches, tail));
        let split = s.layers.len() - SCENE_QUERY_BLOCKS;
        let (first, last) = s.layers.split_at(split);
        for b in first {
            self.vit_block(&seq0, b)?;
        }
        self.copy_rows(&seq0, 0, &seq1, q, n0)?;
        drop(seq0);
        for b in last {
            self.vit_block(&seq1, b)?;
        }
        let x = self.ln(&seq1, &s.norm, Dst::New)?;
        drop(seq1);
        let qrows = self.alloc(q, 1, c)?;
        self.copy_rows(&x, 0, &qrows, 0, q)?;
        let class = self.gemm(&qrows, &s.class, Act::None, None, Dst::New)?;
        let mut pm = self.alloc(SCENE_GRID, SCENE_GRID, c)?;
        self.copy_rows(&x, q + SCENE_PREFIX, &T { b: pm.b.clone(), h: grid, w: 1, c }, 0, grid)?;
        drop(x);
        for u_ in &s.up {
            let y = self.gemm(&pm, &u_.w, Act::None, None, Dst::New)?;
            let (h2, w2) = (pm.h * 2, pm.w * 2);
            let up = self.alloc(h2, w2, c)?;
            let p = Params { m: u(h2 * w2 * c)?, h: u(pm.h)?, w: u(pm.w)?, c: u(c)?, ..Default::default() };
            let pipe = &self.d.pipes.convt_scatter;
            self.elementwise(pipe, p, h2 * w2 * c, [Some(&y.b.buf), Some(&u_.bias), None, None], &up.b.buf)?;
            drop(y);
            let dw = self.alloc(h2, w2, c)?;
            let p = Params { m: u(h2 * w2 * c)?, h: u(h2)?, w: u(w2)?, c: u(c)?, ..Default::default() };
            let pipe = &self.d.pipes.dwconv3;
            self.elementwise(pipe, p, h2 * w2 * c, [Some(&up.b.buf), Some(&u_.dw), None, None], &dw.b.buf)?;
            drop(up);
            pm = self.ln(&dw, &u_.norm, Dst::New)?;
        }
        let mut mq = qrows;
        for (i, l) in s.mask_head.iter().enumerate() {
            mq = self.gemm(&mq, l, if i < 2 { Act::Gelu } else { Act::None }, None, Dst::New)?;
        }
        let side = SCENE_MASK_SIDE;
        if (pm.h, pm.w) != (side, side) {
            return Err(err("scene model: upscaled grid"));
        }
        let masks = self.alloc(q, 1, side * side)?;
        let ones = Loader::epilogue(side * side, None, None);
        let ep = self.upload(&ones, 1, 1, ones.len())?;
        self.mm(&mq, &pm.b.buf, &ep.b.buf, side * side, true, Act::None, &masks, 0, false)?;
        Ok((masks, class))
    }
}

impl Scene {
    /// The adapter it runs on.
    pub fn device(&self) -> String {
        format!("{} ({:?})", self.dev.info.name, self.dev.info.backend)
    }

    /// Device memory it holds on its card, in bytes: its weights, and the most one photo's run has held there so far
    /// (see [`Subject::memory`]).
    pub fn memory(&self) -> (u64, u64) {
        (self.weights, self.dev.peak_run.load(Ordering::Relaxed))
    }

    /// The card it runs on.
    pub fn card(&self) -> Card {
        self.dev.card
    }

    /// The raw outputs for `planar`: normalized, padded pixels `[3, 640, 640]` (`lcc_segment::scene`'s preprocessing).
    pub fn run(&self, planar: &[f32]) -> Result<SceneRaw, String> {
        let px = SCENE_INPUT * SCENE_INPUT;
        if planar.len() != 3 * px {
            return Err(err("the scene model's input must be [3, 640, 640]"));
        }
        let nhwc = to_nhwc(planar, px);
        let (q, classes) = (self.queries, self.class.n);
        let mut outs = execute(&self.dev, crate::budget::SCENE_RUN, |run| {
            let x = run.upload(&nhwc, SCENE_INPUT, SCENE_INPUT, 3)?;
            let (masks, class) = run.scene(self, &x)?;
            Ok(vec![(class, q * classes), (masks, q * SCENE_MASK_SIDE * SCENE_MASK_SIDE)])
        })?;
        let mask_logits = outs.pop().ok_or("no result")?;
        let class_logits = outs.pop().ok_or("no result")?;
        Ok(SceneRaw { mask_logits, class_logits, queries: q, classes })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A checkpoint of named tensors of `n` values each (no device needed).
    struct Fake(HashMap<String, usize>);

    impl Fake {
        fn with(names: &[&str]) -> Fake {
            Fake(names.iter().map(|n| (format!("bn.{n}"), 3)).collect())
        }
    }

    impl Checkpoint for Fake {
        fn shape(&self, name: &str) -> Option<Vec<usize>> {
            self.0.get(name).map(|n| vec![*n])
        }
        fn read(&self, name: &str) -> Result<Vec<f32>, String> {
            self.0.get(name).map(|n| vec![1.0; *n]).ok_or_else(|| format!("no tensor {name}"))
        }
    }

    /// The same verdicts as the CPU loader's `a_norm_layer_is_either_absent_or_a_complete_batch_norm`
    /// (`lcc-segment`, same table): no tensors under the name is no norm layer; the four of a batch norm load; some
    /// tensors without the running mean (or without the other statistics) is refused with the same words, never skipped.
    #[test]
    fn a_norm_layer_is_either_absent_or_a_complete_batch_norm() {
        const ALL: [&str; 4] = ["weight", "bias", "running_mean", "running_var"];
        let without = |drop: &[&str]| ALL.iter().copied().filter(|n| !drop.contains(n)).collect::<Vec<_>>();
        // (tensors present, verdict: None = absent, Some(true) = loads, Some(false) = "not a batch-norm" error)
        let cases: Vec<(Vec<&str>, Option<bool>)> = vec![
            (vec![], None),
            (ALL.to_vec(), Some(true)),
            (without(&["running_mean"]), Some(false)),
            (without(&["running_mean", "running_var"]), Some(false)),
            (vec!["weight"], Some(false)),
            (vec!["bias"], Some(false)),
            (vec!["running_var"], Some(false)),
        ];
        for (present, verdict) in cases {
            let r = batch_norm(&Fake::with(&present), "bn");
            match verdict {
                None => assert!(matches!(r, Ok(None)), "{present:?}: {r:?}"),
                Some(true) => assert!(matches!(r, Ok(Some(_))), "{present:?}: {r:?}"),
                Some(false) => assert!(
                    r.as_ref().err().is_some_and(|e| e.contains("`bn` is not a batch-norm layer (no running statistics)")),
                    "{present:?}: {r:?}"
                ),
            }
        }
        // statistics without the scale cannot be folded either: an error, as on the CPU
        assert!(batch_norm(&Fake::with(&without(&["weight"])), "bn").is_err());
        // a tensor of the wrong length is an error, not a short fold
        let mut short = Fake::with(&ALL);
        short.0.insert("bn.running_var".into(), 2);
        assert!(batch_norm(&short, "bn").is_err());
    }

    #[test]
    fn the_subject_kernels_validate_without_a_gpu() {
        assert_eq!(crate::validate_wgsl("birefnet", include_str!("wgsl/birefnet.wgsl")), Ok(()));
    }
}
