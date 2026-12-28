use std::borrow::Cow;
use std::sync::{Arc, OnceLock, PoisonError, RwLock};

pub use lcc_faces::net::Accelerator;
use lcc_faces::net::program::{Arg, Binary as DevBinary, INPUT, Op, Program, Step as DevStep, Unary as DevUnary};
use lcc_faces::net::{ConvJob, deviation, effective_tolerance};

use crate::ops::{Act, BinOp, Post, Unary, Window};
use crate::{Kind, Model, Result, bad, dims4, numel};

const BENCH_BATCH: usize = 8;

#[derive(Default)]
pub(crate) struct Device {
    accelerator: RwLock<Option<Arc<dyn Accelerator>>>,
    plan: OnceLock<Option<Plan>>,
}

struct PlanConv {
    layer: usize,
    cin: usize,
    h: usize,
    w: usize,
    cout: usize,
    groups: usize,
    kh: usize,
    kw: usize,
    sh: usize,
    sw: usize,
    pt: usize,
    pl: usize,
    oh: usize,
    ow: usize,
    weights: Vec<f32>,
    bias: Vec<f32>,
}

impl PlanConv {
    /// A convolution over the window `g`, with `cout` outputs of `oh` x `ow` and `groups` channel groups.
    fn over(layer: usize, g: &Window, groups: usize, (cout, oh, ow): (usize, usize, usize), weights: Vec<f32>, bias: Vec<f32>) -> PlanConv {
        PlanConv { layer, cin: g.c, h: g.h, w: g.w, cout, groups, kh: g.kh, kw: g.kw, sh: g.sh, sw: g.sw, pt: g.pt, pl: g.pl, oh, ow, weights, bias }
    }

    fn job(&self) -> ConvJob<'_> {
        ConvJob {
            layer: self.layer,
            cin: self.cin,
            h: self.h,
            w: self.w,
            cout: self.cout,
            groups: self.groups,
            kh: self.kh,
            kw: self.kw,
            sh: self.sh,
            sw: self.sw,
            pt: self.pt,
            pl: self.pl,
            oh: self.oh,
            ow: self.ow,
            weights: &self.weights,
            bias: Some(&self.bias),
            input: &[],
        }
    }
}

enum PlanOp {
    Conv(PlanConv),
    Other(Op<'static>),
}

enum PlanArg {
    Value(usize),
    Const { id: usize, data: Vec<f32> },
}

struct PlanStep {
    op: PlanOp,
    args: Vec<PlanArg>,
    out: usize,
    free: Vec<usize>,
}

struct Plan {
    lens: Vec<usize>,
    steps: Vec<PlanStep>,
    outputs: Vec<(usize, usize)>,
    tail: usize,
}

impl Plan {
    fn program(&self) -> Program<'_> {
        let steps = self
            .steps
            .iter()
            .map(|s| DevStep {
                op: match &s.op {
                    PlanOp::Conv(c) => Op::Conv(c.job()),
                    PlanOp::Other(op) => op.clone(),
                },
                args: s
                    .args
                    .iter()
                    .map(|a| match a {
                        PlanArg::Value(v) => Arg::Value(*v),
                        PlanArg::Const { id, data } => Arg::Const { id: *id, data: Cow::Borrowed(data.as_slice()) },
                    })
                    .collect(),
                out: s.out,
                free: s.free.clone(),
            })
            .collect();
        let outputs = self.outputs.iter().map(|(t, v)| (format!("tensor {t}"), *v, Vec::new())).collect();
        Program { lens: self.lens.clone(), steps, outputs }
    }
}

fn planar_strides([n, c, h, w]: [usize; 4]) -> [usize; 4] {
    let s = [c * h * w, h * w, w, 1];
    [n, c, h, w].iter().zip(s).map(|(d, s)| if *d == 1 { 0 } else { s }).collect::<Vec<_>>().try_into().unwrap_or([0; 4])
}

fn planar([n, h, w, c]: [usize; 4]) -> [usize; 4] {
    [n, c, h, w]
}

fn to_planar(data: &[f32], [n, h, w, c]: [usize; 4]) -> Option<Vec<f32>> {
    let mut out = Vec::with_capacity(data.len());
    for b in 0..n {
        for ch in 0..c {
            for y in 0..h {
                for x in 0..w {
                    out.push(*data.get(((b * h + y) * w + x) * c + ch)?);
                }
            }
        }
    }
    Some(out)
}

struct Lower<'m> {
    m: &'m Model,
    lens: Vec<usize>,
    steps: Vec<PlanStep>,
    value: Vec<Option<usize>>,
    convs: usize,
    base: usize,
}

static NEXT_ID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1 << 20);

/// Layer / constant ids reserved per model step (a step uses at most four: `id(0)` to `id(3)`).
const IDS_PER_STEP: usize = 8;
/// The largest channel-padding matrix (values) the device is given.
const MAX_PAD_WEIGHTS: usize = 1 << 22;

impl Lower<'_> {
    fn dims(&self, t: usize) -> Result<[usize; 4]> {
        dims4(&self.m.tensors.get(t).ok_or_else(|| bad("tensor index"))?.shape)
    }

    fn new_value(&mut self, len: usize) -> usize {
        self.lens.push(len);
        self.lens.len() - 1
    }

    fn push(&mut self, op: PlanOp, args: Vec<PlanArg>, len: usize) -> usize {
        let out = self.new_value(len);
        self.steps.push(PlanStep { op, args, out, free: Vec::new() });
        out
    }

    fn operand(&self, t: usize, id: usize) -> Result<Option<PlanArg>> {
        if let Some(v) = self.value.get(t).copied().flatten() {
            return Ok(Some(PlanArg::Value(v)));
        }
        match self.m.consts.get(t).and_then(|c| c.as_deref()) {
            Some(data) => Ok(to_planar(data, self.dims(t)?).map(|data| PlanArg::Const { id, data })),
            None => Ok(None),
        }
    }

    fn post(&mut self, x: usize, post: &Post, channels: usize, plane: usize, id: usize) -> Option<usize> {
        let len = *self.lens.get(x)?;
        let mut x = x;
        match post.act {
            Act::None => {}
            Act::Relu => x = self.push(PlanOp::Other(Op::Unary(DevUnary::Relu)), vec![PlanArg::Value(x)], len),
            Act::Relu6 | Act::ReluN1To1 => return None,
        }
        if let Some(alpha) = &post.alpha {
            if alpha.len() != channels {
                return None;
            }
            x = self.push(
                PlanOp::Other(Op::ChannelPrelu { channels, plane }),
                vec![PlanArg::Value(x), PlanArg::Const { id, data: alpha.clone() }],
                len,
            );
        }
        Some(x)
    }

    fn step(&mut self, si: usize) -> Result<bool> {
        let s = self.m.steps.get(si).ok_or_else(|| bad("step index"))?;
        let base = self.base;
        let id = |k: usize| base + si * IDS_PER_STEP + k;
        // a step that declines gives back what it pushed: a conv left behind would run on the device for nothing
        let mark = (self.steps.len(), self.lens.len(), self.convs);
        let out_dims = self.dims(s.out)?;
        let [on, oh, ow, oc] = out_dims;
        let out_len = numel(&out_dims)?;
        let x_t = *s.ins.first().ok_or_else(|| bad("operator without input"))?;
        let x = self.value.get(x_t).copied().flatten();
        let made = match &s.kind {
            Kind::Conv(_) | Kind::Depthwise(_) | Kind::MaxPool(_) | Kind::Unary(_) | Kind::Pad(_) if x.is_none() || on != 1 => None,
            Kind::Conv(k) => {
                let g = &k.g;
                if g.dh != 1 || g.dw != 1 || k.w.n != oc || k.bias.len() != oc {
                    return Ok(false);
                }
                let mut weights = Vec::with_capacity(oc * g.c * g.kh * g.kw);
                for co in 0..oc {
                    for ci in 0..g.c {
                        for ky in 0..g.kh {
                            for kx in 0..g.kw {
                                weights.push(k.w.at((ky * g.kw + kx) * g.c + ci, co));
                            }
                        }
                    }
                }
                let conv = PlanConv::over(id(0), g, 1, (oc, oh, ow), weights, k.bias.clone());
                self.convs += 1;
                let y = self.push(PlanOp::Conv(conv), x.map(PlanArg::Value).into_iter().collect(), out_len);
                self.post(y, &k.post, oc, oh * ow, id(1))
            }
            Kind::Depthwise(k) => {
                let g = &k.g;
                if g.dh != 1 || g.dw != 1 || g.c * k.mult != oc || k.bias.len() != oc || k.w.len() != g.kh * g.kw * oc {
                    return Ok(false);
                }
                let mut weights = Vec::with_capacity(k.w.len());
                for co in 0..oc {
                    for t in 0..g.kh * g.kw {
                        // (the guard above makes this index exist; a miss declines the layer rather than zero-filling a weight)
                        let Some(w) = k.w.get(t * oc + co) else { return Ok(false) };
                        weights.push(*w);
                    }
                }
                let conv = PlanConv::over(id(0), g, g.c, (oc, oh, ow), weights, k.bias.clone());
                self.convs += 1;
                let y = self.push(PlanOp::Conv(conv), x.map(PlanArg::Value).into_iter().collect(), out_len);
                self.post(y, &k.post, oc, oh * ow, id(1))
            }
            Kind::Pad(p) => {
                let [n, h, w, c] = p.d;
                if n != 1 || p.before[0] != 0 || p.out != out_dims || p.before[3] + c > oc {
                    return Ok(false);
                }
                let same = oc == c;
                // channel padding is a matrix of the output's channels by the input's: past this the CPU does it
                if !same && oc.saturating_mul(c) > MAX_PAD_WEIGHTS {
                    return Ok(false);
                }
                let groups = if same { c } else { 1 };
                let weights = if same {
                    vec![1.0; c]
                } else {
                    (0..oc).flat_map(|co| (0..c).map(move |ci| if co == ci + p.before[3] { 1.0 } else { 0.0 })).collect()
                };
                let conv = PlanConv {
                    layer: id(0),
                    cin: c,
                    h,
                    w,
                    cout: oc,
                    groups,
                    kh: 1,
                    kw: 1,
                    sh: 1,
                    sw: 1,
                    pt: p.before[1],
                    pl: p.before[2],
                    oh,
                    ow,
                    weights,
                    bias: vec![0.0; oc],
                };
                Some(self.push(PlanOp::Conv(conv), x.map(PlanArg::Value).into_iter().collect(), out_len))
            }
            Kind::MaxPool(k) => {
                let g = &k.g;
                if g.pt != 0 || g.pl != 0 || g.dh != 1 || g.dw != 1 {
                    return Ok(false);
                }
                let op = Op::MaxPool { c: g.c, h: g.h, w: g.w, kh: g.kh, kw: g.kw, sh: g.sh, sw: g.sw, oh, ow };
                let y = self.push(PlanOp::Other(op), x.map(PlanArg::Value).into_iter().collect(), out_len);
                self.post(y, &k.post, oc, oh * ow, id(1))
            }
            Kind::Unary(u) => {
                let Some(x) = x else { return Ok(false) };
                match u {
                    Unary::Act(Act::None) => Some(x),
                    Unary::Act(Act::Relu) => Some(self.push(PlanOp::Other(Op::Unary(DevUnary::Relu)), vec![PlanArg::Value(x)], out_len)),
                    Unary::Logistic => Some(self.push(PlanOp::Other(Op::Unary(DevUnary::Sigmoid)), vec![PlanArg::Value(x)], out_len)),
                    Unary::Act(_) => None,
                }
            }
            Kind::Binary(k) => {
                let y_t = *s.ins.get(1).ok_or_else(|| bad("missing operand"))?;
                if on != 1 || k.out != out_dims {
                    return Ok(false);
                }
                match k.op {
                    BinOp::Prelu => {
                        let (Some(x), Some(alpha)) = (x, self.m.consts.get(y_t).and_then(|c| c.as_deref())) else { return Ok(false) };
                        let alpha: Vec<f32> = match (k.b, alpha) {
                            ([1, 1, 1, c], a) if c == oc && a.len() == oc => a.to_vec(),
                            (_, [one]) => vec![*one; oc],
                            _ => return Ok(false),
                        };
                        let y = self.push(
                            PlanOp::Other(Op::ChannelPrelu { channels: oc, plane: oh * ow }),
                            vec![PlanArg::Value(x), PlanArg::Const { id: id(0), data: alpha }],
                            out_len,
                        );
                        self.post(y, &k.post, oc, oh * ow, id(1))
                    }
                    BinOp::Add | BinOp::Mul => {
                        let (Some(a), Some(b)) = (self.operand(x_t, id(2))?, self.operand(y_t, id(3))?) else { return Ok(false) };
                        if matches!((&a, &b), (PlanArg::Const { .. }, PlanArg::Const { .. })) {
                            return Ok(false);
                        }
                        let op = if k.op == BinOp::Add { DevBinary::Add } else { DevBinary::Mul };
                        let dev = Op::Binary { op, dims: planar(out_dims), a: planar_strides(planar(k.a)), b: planar_strides(planar(k.b)) };
                        let y = self.push(PlanOp::Other(dev), vec![a, b], out_len);
                        self.post(y, &k.post, oc, oh * ow, id(1))
                    }
                }
            }
            Kind::Copy if x.is_some() && self.dims(x_t)? == out_dims => x,
            _ => None,
        };
        let Some(made) = made else {
            self.steps.truncate(mark.0);
            self.lens.truncate(mark.1);
            self.convs = mark.2;
            return Ok(false);
        };
        if let Some(slot) = self.value.get_mut(s.out) {
            *slot = Some(made);
        }
        Ok(true)
    }

    fn back_to_nhwc(&mut self, t: usize, v: usize) -> Result<usize> {
        let [n, h, w, c] = self.dims(t)?;
        if c == 1 || h * w == 1 {
            return Ok(v);
        }
        let op = Op::Transpose { dims: [n, h, w, c], strides: [c * h * w, w, 1, h * w] };
        Ok(self.push(PlanOp::Other(op), vec![PlanArg::Value(v)], numel(&[n, h, w, c])?))
    }
}

impl Model {
    fn plan(&self) -> Option<&Plan> {
        self.device
            .plan
            .get_or_init(|| match self.lower() {
                Ok(p) => p,
                Err(e) => {
                    log::debug!("tflite: no device form ({e})");
                    None
                }
            })
            .as_ref()
    }

    fn lower(&self) -> Result<Option<Plan>> {
        let [input] = self.inputs.as_slice() else { return Ok(None) };
        let span = self.steps.len().saturating_add(1).saturating_mul(IDS_PER_STEP);
        let base = NEXT_ID.fetch_add(span, std::sync::atomic::Ordering::Relaxed);
        let mut l = Lower { m: self, lens: Vec::new(), steps: Vec::new(), value: vec![None; self.tensors.len()], convs: 0, base };
        let [n, h, w, c] = l.dims(*input)?;
        if n != 1 {
            return Ok(None);
        }
        let len = numel(&[n, h, w, c])?;
        let raw = l.new_value(len);
        if raw != INPUT {
            return Err(bad("the device input is not value 0"));
        }
        let first = if c == 1 || h * w == 1 {
            raw
        } else {
            l.push(PlanOp::Other(Op::Transpose { dims: [1, c, h, w], strides: [len, 1, w * c, c] }), vec![PlanArg::Value(raw)], len)
        };
        if let Some(slot) = l.value.get_mut(*input) {
            *slot = Some(first);
        }
        let mut tail = self.steps.len();
        for si in 0..self.steps.len() {
            if !l.step(si)? {
                tail = si;
                break;
            }
        }
        if l.convs == 0 {
            return Ok(None);
        }
        let mut wanted: Vec<usize> = self.steps.iter().skip(tail).flat_map(|s| s.ins.iter().copied()).collect();
        wanted.extend(self.outputs.iter().copied());
        wanted.sort_unstable();
        wanted.dedup();
        let mut outputs = Vec::new();
        for t in wanted {
            if t == *input {
                continue;
            }
            let Some(v) = l.value.get(t).copied().flatten() else { continue };
            let back = l.back_to_nhwc(t, v)?;
            outputs.push((t, back));
        }
        let mut last: Vec<Option<usize>> = vec![None; l.lens.len()];
        for (at, step) in l.steps.iter().enumerate() {
            if let Some(x) = last.get_mut(step.out) {
                *x = Some(at);
            }
            for a in &step.args {
                if let PlanArg::Value(v) = a
                    && let Some(x) = last.get_mut(*v)
                {
                    *x = Some(at);
                }
            }
        }
        for (v, at) in last.iter().enumerate() {
            if outputs.iter().any(|(_, o)| *o == v) {
                continue;
            }
            if let Some(step) = at.and_then(|at| l.steps.get_mut(at)) {
                step.free.push(v);
            }
        }
        Ok(Some(Plan { lens: l.lens, steps: l.steps, outputs, tail }))
    }

    pub fn accelerator(&self) -> Option<Arc<dyn Accelerator>> {
        self.device.accelerator.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn detach(&self) {
        *self.device.accelerator.write().unwrap_or_else(PoisonError::into_inner) = None;
    }

    pub fn can_accelerate(&self) -> bool {
        self.plan().is_some()
    }

    #[doc(hidden)]
    pub fn device_steps(&self) -> (usize, usize) {
        (self.plan().map_or(0, |p| p.tail), self.steps.len())
    }

    /// Use `accelerator` for this model's convolutions, but only after it gave the CPU's outputs on `probe` (within
    /// `tolerance` of the CPU's, relative to each output's largest magnitude; half precision is held to no tighter
    /// than 1e-2) and, with `require_faster`, ran faster than the CPU. The checks run on `accelerator` itself:
    /// it is published to the model (and so to every thread that runs it) only once it has passed them.
    pub fn accelerate(
        &self,
        accelerator: Arc<dyn Accelerator>,
        probe: &[f32],
        tolerance: f32,
        require_faster: bool,
    ) -> std::result::Result<(), String> {
        self.detach();
        let Some(plan) = self.plan() else { return Err("the model has no form the GPU runs".into()) };
        let prog_fp = plan.program().fingerprint();
        let cached = accelerator.cached_plan(prog_fp);
        if require_faster && cached == Some(false) {
            return Err("the GPU was previously measured slower than the CPU for this model".into());
        }
        let cpu = self.run_cpu(&[probe]).map_err(|e| e.to_string())?;
        let eff_tol = effective_tolerance(accelerator.precision(), tolerance);
        let verdict = (|| {
            let dev = self.run_with(&accelerator, &[probe]).map_err(|e| e.to_string())?.and_then(|mut v| v.pop());
            let Some(dev) = dev else { return Err("the GPU did not take the model".to_string()) };
            agree(&cpu, &dev, eff_tol)?;
            if require_faster && cached != Some(true) {
                let batch = vec![probe; BENCH_BATCH];
                let started = web_time::Instant::now();
                let ran = self.run_with(&accelerator, &batch).map_err(|e| e.to_string())?;
                let dev_time = started.elapsed();
                if ran.is_none() {
                    return Err("the GPU did not take the model".into());
                }
                let started = web_time::Instant::now();
                for x in &batch {
                    self.run_cpu(&[x]).map_err(|e| e.to_string())?;
                }
                let cpu_time = started.elapsed();
                let dev_ms = dev_time.as_secs_f64() * 1000.0;
                let cpu_ms = cpu_time.as_secs_f64() * 1000.0;
                accelerator.record_plan(prog_fp, dev_time < cpu_time, dev_ms, cpu_ms);
                if dev_time >= cpu_time {
                    return Err(format!(
                        "the GPU is not faster for this model ({dev_ms:.0} ms against {cpu_ms:.0} ms on the CPU for {BENCH_BATCH} runs)"
                    ));
                }
                log::info!("tflite: {BENCH_BATCH} runs take {dev_ms:.1} ms on the GPU, {cpu_ms:.1} ms on the CPU");
            }
            Ok(())
        })();
        if verdict.is_ok() {
            *self.device.accelerator.write().unwrap_or_else(PoisonError::into_inner) = Some(accelerator);
        }
        verdict
    }

    pub(crate) fn run_on_device(&self, inputs: &[&[f32]]) -> Result<Option<Vec<Vec<Vec<f32>>>>> {
        let Some(acc) = self.accelerator() else { return Ok(None) };
        self.run_with(&acc, inputs)
    }

    /// `inputs` on `acc`, with the CPU finishing what the device does not run; `Ok(None)` when the device did not
    /// take them. A device that fails or gives unusable values is dropped if it is the model's published one.
    fn run_with(&self, acc: &Arc<dyn Accelerator>, inputs: &[&[f32]]) -> Result<Option<Vec<Vec<Vec<f32>>>>> {
        let Some(plan) = self.plan() else { return Ok(None) };
        let [input] = self.inputs.as_slice() else { return Ok(None) };
        let want = self.tensors.get(*input).map(|t| numel(&t.shape)).transpose()?.unwrap_or(0);
        if inputs.iter().any(|x| x.len() != want) {
            return Err(bad(&format!("the model takes {want} input values")));
        }
        let program = plan.program();
        let ran = match acc.run_program(&program, inputs) {
            Ok(Some(r)) if r.len() == inputs.len() => r,
            Ok(Some(r)) => {
                log::warn!("tflite: the GPU gave {} results for {} inputs; the model runs on the CPU", r.len(), inputs.len());
                self.drop_published(acc);
                return Ok(None);
            }
            Ok(None) => return Ok(None),
            Err(e) => {
                log::warn!("tflite: the GPU failed ({e}); the model runs on the CPU from now on");
                self.drop_published(acc);
                return Ok(None);
            }
        };
        let mut all = Vec::with_capacity(inputs.len());
        for (x, outs) in inputs.iter().zip(ran) {
            let sized = outs.len() == plan.outputs.len() && outs.iter().zip(&plan.outputs).all(|(o, (_, v))| plan.lens.get(*v) == Some(&o.len()));
            if !sized || outs.iter().flatten().any(|v| !v.is_finite()) {
                log::warn!("tflite: the GPU gave unusable values; the model runs on the CPU from now on");
                self.drop_published(acc);
                return Ok(None);
            }
            let preset = plan.outputs.iter().map(|(t, _)| *t).zip(outs).collect();
            let vals = self.execute_from(&[x], plan.tail, preset, false, None)?;
            all.push(self.collect_outputs(vals)?);
        }
        Ok(Some(all))
    }

    /// Stop using `acc` if it is the published accelerator (one still being verified is not published).
    fn drop_published(&self, acc: &Arc<dyn Accelerator>) {
        let mut slot = self.device.accelerator.write().unwrap_or_else(PoisonError::into_inner);
        if slot.as_ref().is_some_and(|published| Arc::ptr_eq(published, acc)) {
            *slot = None;
        }
    }
}

/// Whether the device's outputs match the CPU's: the same number and sizes, every value finite and within `tolerance`
/// of the CPU's relative to that output's largest magnitude (the gate `lcc_faces::net` holds a net to).
fn agree(cpu: &[Vec<f32>], fast: &[Vec<f32>], tolerance: f32) -> std::result::Result<(), String> {
    if cpu.len() != fast.len() {
        return Err("the GPU gave a different number of outputs".into());
    }
    for (i, (a, b)) in cpu.iter().zip(fast).enumerate() {
        if a.len() != b.len() {
            return Err(format!("the GPU gave output {i} of another size"));
        }
        let d = deviation(a, b);
        if !d.within(tolerance) {
            return Err(format!("the GPU's output {i} differs from the CPU's by {:.4} of its range", d.relative()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn planar_layout_reorders_channels_first() {
        let x = [0.0, 1.0, 2.0, 3.0, 4.0, 5.0];
        assert_eq!(to_planar(&x, [1, 1, 2, 3]), Some(vec![0.0, 3.0, 1.0, 4.0, 2.0, 5.0]));
        assert_eq!(to_planar(&x[..4], [1, 1, 2, 3]), None);
        assert_eq!(planar_strides([1, 3, 1, 2]), [0, 2, 0, 1]);
    }

    /// A CPU stand-in for the GPU: runs each lowered step with plain loops, and can be made to fail, give NaN, give
    /// outputs of the wrong size or a result that is off by a factor, run slowly, or report a cached benchmark verdict.
    #[derive(Default)]
    struct Reference {
        fail: bool,
        nan: bool,
        short: bool,
        fp16: bool,
        /// Outputs are multiplied by this (0 stands for 1): a relative error of `scale - 1`.
        scale: f32,
        delay_ms: u64,
        /// Called at the start of every `run_program`.
        on_run: Option<Box<dyn Fn() + Send + Sync>>,
        runs: std::sync::atomic::AtomicUsize,
        verdict: std::sync::Mutex<Option<bool>>,
        recorded: std::sync::Mutex<Vec<bool>>,
    }

    impl Reference {
        fn runs(&self) -> usize {
            self.runs.load(std::sync::atomic::Ordering::Relaxed)
        }
    }

    fn run_step(op: &Op, args: &[&[f32]], len: usize) -> Vec<f32> {
        let x = args[0];
        match op {
            Op::Conv(j) => {
                let (m, cg) = (j.cout / j.groups, j.cin / j.groups);
                let mut out = vec![0.0; j.cout * j.oh * j.ow];
                for co in 0..j.cout {
                    let g = co / m;
                    for oy in 0..j.oh {
                        for ox in 0..j.ow {
                            let mut acc = j.bias.map_or(0.0, |b| b[co]);
                            for ci in 0..cg {
                                for ky in 0..j.kh {
                                    for kx in 0..j.kw {
                                        let iy = (oy * j.sh + ky) as isize - j.pt as isize;
                                        let ix = (ox * j.sw + kx) as isize - j.pl as isize;
                                        if iy < 0 || ix < 0 || iy >= j.h as isize || ix >= j.w as isize {
                                            continue;
                                        }
                                        let v = x[((g * cg + ci) * j.h + iy as usize) * j.w + ix as usize];
                                        acc += v * j.weights[((co * cg + ci) * j.kh + ky) * j.kw + kx];
                                    }
                                }
                            }
                            out[(co * j.oh + oy) * j.ow + ox] = acc;
                        }
                    }
                }
                out
            }
            Op::Unary(DevUnary::Relu) => x.iter().map(|v| v.max(0.0)).collect(),
            Op::Unary(DevUnary::Sigmoid) => x.iter().map(|v| 1.0 / (1.0 + (-v).exp())).collect(),
            Op::ChannelPrelu { channels, plane } => {
                (0..len).map(|i| if x[i] < 0.0 { x[i] * args[1][(i / plane) % channels] } else { x[i] }).collect()
            }
            Op::Transpose { dims, strides } | Op::Binary { dims, a: strides, .. } => (0..len)
                .map(|i| {
                    let (mut rest, mut at, mut bt) = (i, 0, 0);
                    for d in (0..4).rev() {
                        at += (rest % dims[d]) * strides[d];
                        if let Op::Binary { b, .. } = op {
                            bt += (rest % dims[d]) * b[d];
                        }
                        rest /= dims[d];
                    }
                    match op {
                        Op::Binary { op: DevBinary::Add, .. } => x[at] + args[1][bt],
                        Op::Binary { op: DevBinary::Mul, .. } => x[at] * args[1][bt],
                        Op::Binary { .. } => x[at] - args[1][bt],
                        _ => x[at],
                    }
                })
                .collect(),
            Op::MaxPool { h, w, kh, kw, sh, sw, oh, ow, .. } => (0..len)
                .map(|i| {
                    let (ox, oy, ch) = (i % ow, (i / ow) % oh, i / (ow * oh));
                    let mut m = f32::MIN;
                    for ky in 0..*kh {
                        for kx in 0..*kw {
                            let (y, xx) = (oy * sh + ky, ox * sw + kx);
                            if y < *h && xx < *w {
                                m = m.max(x[(ch * h + y) * w + xx]);
                            }
                        }
                    }
                    m
                })
                .collect(),
            other => panic!("the lowering made an unexpected step {other:?}"),
        }
    }

    impl Accelerator for Reference {
        fn device(&self) -> String {
            "reference".into()
        }
        fn conv(&self, _: &ConvJob) -> std::result::Result<Option<Vec<f32>>, String> {
            Ok(None)
        }
        fn precision(&self) -> &'static str {
            if self.fp16 { "fp16" } else { "fp32" }
        }
        fn cached_plan(&self, _: u64) -> Option<bool> {
            *self.verdict.lock().unwrap()
        }
        fn record_plan(&self, _: u64, faster: bool, _: f64, _: f64) {
            *self.verdict.lock().unwrap() = Some(faster);
            self.recorded.lock().unwrap().push(faster);
        }
        fn run_program(&self, p: &Program, inputs: &[&[f32]]) -> std::result::Result<Option<Vec<Vec<Vec<f32>>>>, String> {
            self.runs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if let Some(f) = &self.on_run {
                f();
            }
            if self.delay_ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(self.delay_ms));
            }
            if self.fail {
                return Err("the device was lost".into());
            }
            let scale = if self.scale == 0.0 { 1.0 } else { self.scale };
            Ok(Some(
                inputs
                    .iter()
                    .map(|x| {
                        let mut vals: Vec<Option<Vec<f32>>> = vec![None; p.lens.len()];
                        vals[INPUT] = Some(x.to_vec());
                        for s in &p.steps {
                            let args: Vec<Vec<f32>> = s
                                .args
                                .iter()
                                .map(|a| match a {
                                    Arg::Value(v) => vals[*v].clone().expect("read before made"),
                                    Arg::Const { data, .. } => data.to_vec(),
                                })
                                .collect();
                            let refs: Vec<&[f32]> = args.iter().map(Vec::as_slice).collect();
                            let y = run_step(&s.op, &refs, p.lens[s.out]);
                            assert_eq!(y.len(), p.lens[s.out]);
                            vals[s.out] = Some(y);
                        }
                        p.outputs
                            .iter()
                            .map(|(_, v, _)| {
                                let mut out = if self.nan { vec![f32::NAN; p.lens[*v]] } else { vals[*v].clone().unwrap() };
                                out.iter_mut().for_each(|o| *o *= scale);
                                if self.short {
                                    out.pop();
                                }
                                out
                            })
                            .collect()
                    })
                    .collect(),
            ))
        }
    }

    #[test]
    fn the_lowered_model_gives_the_interpreters_outputs() {
        let m = Model::from_bytes(&crate::tests::tiny_model(crate::CONV_2D)).unwrap();
        assert!(m.can_accelerate());
        assert_eq!(m.device_steps(), (1, 2));
        m.accelerate(Arc::new(Reference::default()), &crate::tests::tiny_input(), 1e-5, false).unwrap();
        assert!(m.accelerator().is_some());
        let want = crate::tests::tiny_expected();
        let x = crate::tests::tiny_input();
        let y: Vec<f32> = x.iter().map(|v| -v).collect();
        for out in [m.run(&[&x]).unwrap()].into_iter().chain(m.run_batch(&[&x, &x]).unwrap()) {
            for (a, b) in out[0].iter().zip(&want) {
                assert!((a - b).abs() < 1e-5, "{a} vs {b}");
            }
        }
        let batch = m.run_batch(&[&x, &y]).unwrap();
        assert!(agree(&batch[1], &m.run_cpu(&[&y]).unwrap(), 1e-5).is_ok());
        assert!(m.run_batch(&[&x[..3]]).is_err());
        assert!(m.accelerator().is_some());
    }

    #[test]
    fn a_failing_or_wrong_device_falls_back_to_the_cpu() {
        let m = Model::from_bytes(&crate::tests::tiny_model(crate::CONV_2D)).unwrap();
        let x = crate::tests::tiny_input();
        let want = m.run_cpu(&[&x]).unwrap();
        assert!(m.accelerate(Arc::new(Reference { nan: true, ..Default::default() }), &x, 1e-3, false).is_err());
        assert!(m.accelerator().is_none());
        assert!(m.accelerate(Arc::new(Reference { fail: true, ..Default::default() }), &x, 1e-3, false).is_err());
        assert!(m.accelerator().is_none());
        m.accelerate(Arc::new(Reference::default()), &x, 1e-3, false).unwrap();
        *m.device.accelerator.write().unwrap() = Some(Arc::new(Reference { fail: true, ..Default::default() }));
        assert_eq!(m.run(&[&x]).unwrap(), want);
        assert!(m.accelerator().is_none());
        assert_eq!(m.run_batch(&[&x, &x]).unwrap(), vec![want.clone(), want]);
    }

    #[test]
    fn agreement_is_relative_and_rejects_garbage() {
        assert!(agree(&[vec![10.0, -10.0]], &[vec![10.01, -9.99]], 0.01).is_ok());
        assert!(agree(&[vec![10.0, -10.0]], &[vec![11.0, -10.0]], 0.01).is_err());
        assert!(agree(&[vec![1.0]], &[vec![f32::NAN]], 0.01).is_err());
        assert!(agree(&[vec![1.0, 2.0]], &[vec![f32::NAN, 2.0]], 1e6).is_err(), "a NaN is not a difference of zero");
        assert!(agree(&[vec![1.0]], &[vec![f32::INFINITY]], 1e6).is_err());
        assert!(agree(&[vec![1.0]], &[vec![1.0, 2.0]], 0.01).is_err());
        assert!(agree(&[vec![1.0]], &[], 0.01).is_err());
    }

    #[test]
    fn agreement_at_the_tolerance_boundary_holds_and_one_step_past_it_does_not() {
        // a worst difference of 0.5 against a largest CPU magnitude of 2.0 is 0.25 of the range
        let (cpu, dev) = (vec![vec![2.0, -1.0]], vec![vec![2.5, -1.0]]);
        assert!(agree(&cpu, &dev, 0.25).is_ok(), "at the tolerance");
        assert!(agree(&cpu, &dev, 0.2501).is_ok(), "just above");
        assert!(agree(&cpu, &dev, 0.2499).is_err(), "just below");
        // an all-zero CPU output is judged against the 1e-6 scale floor, not against zero
        assert!(agree(&[vec![0.0]], &[vec![1e-7]], 0.5).is_ok());
        assert!(agree(&[vec![0.0]], &[vec![1e-5]], 0.5).is_err());
    }

    fn tiny() -> Model {
        Model::from_bytes(&crate::tests::tiny_model(crate::CONV_2D)).unwrap()
    }

    #[test]
    fn a_device_is_not_published_to_other_threads_until_it_has_passed() {
        let m = Arc::new(tiny());
        let x = crate::tests::tiny_input();
        let seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let observer = |m: &Arc<Model>, seen: &Arc<std::sync::atomic::AtomicBool>| -> Option<Box<dyn Fn() + Send + Sync>> {
            let (weak, seen) = (Arc::downgrade(m), seen.clone());
            Some(Box::new(move || {
                if weak.upgrade().is_some_and(|m| m.accelerator().is_some()) {
                    seen.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }))
        };
        // a device that is wrong: it runs during the check, and no other thread may have seen it as the model's device
        let wrong = Arc::new(Reference { nan: true, on_run: observer(&m, &seen), ..Default::default() });
        assert!(m.accelerate(wrong.clone(), &x, 1e-3, false).is_err());
        assert!(wrong.runs() >= 1, "the check did not run the device");
        assert!(!seen.load(std::sync::atomic::Ordering::Relaxed), "an unverified device was the model's device while it was checked");
        assert!(m.accelerator().is_none());
        // a device that is right is published, and only once the check is over
        let right = Arc::new(Reference { on_run: observer(&m, &seen), ..Default::default() });
        m.accelerate(right.clone(), &x, 1e-3, false).unwrap();
        assert!(right.runs() >= 1);
        assert!(!seen.load(std::sync::atomic::Ordering::Relaxed), "an unverified device was the model's device while it was checked");
        assert!(m.accelerator().is_some());
    }

    #[test]
    fn a_cached_slower_verdict_is_not_measured_again_and_a_faster_one_skips_the_measurement() {
        let m = tiny();
        let x = crate::tests::tiny_input();
        let slower = Arc::new(Reference { verdict: Some(false).into(), ..Default::default() });
        let why = m.accelerate(slower.clone(), &x, 1e-3, true).unwrap_err();
        assert!(why.contains("slower"), "{why}");
        assert_eq!(slower.runs(), 0, "the device was run although it was known to be slower");
        assert!(m.accelerator().is_none());
        // the verdict is about speed: without `require_faster` it does not matter
        m.accelerate(slower.clone(), &x, 1e-3, false).unwrap();
        assert_eq!(slower.runs(), 1);
        let faster = Arc::new(Reference { verdict: Some(true).into(), ..Default::default() });
        m.accelerate(faster.clone(), &x, 1e-3, true).unwrap();
        assert_eq!(faster.runs(), 1, "only the check against the CPU runs; the benchmark is skipped");
        assert!(faster.recorded.lock().unwrap().is_empty());
    }

    #[test]
    fn a_device_that_is_slower_than_the_cpu_is_recorded_and_not_used() {
        let m = tiny();
        let x = crate::tests::tiny_input();
        let slow = Arc::new(Reference { delay_ms: 30, ..Default::default() });
        let why = m.accelerate(slow.clone(), &x, 1e-3, true).unwrap_err();
        assert!(why.contains("not faster"), "{why}");
        assert_eq!(*slow.recorded.lock().unwrap(), vec![false]);
        assert_eq!(slow.runs(), 2, "one run to check, one batch to time");
        assert!(m.accelerator().is_none());
        // told again, the cached verdict answers without another measurement
        assert!(m.accelerate(slow.clone(), &x, 1e-3, true).is_err());
        assert_eq!(slow.runs(), 2);
    }

    #[test]
    fn half_precision_is_held_to_no_tighter_than_one_percent_and_a_looser_tolerance_stays() {
        let m = tiny();
        let x = crate::tests::tiny_input();
        // (half precision, outputs off by a factor, tolerance asked, accepted)
        for (fp16, scale, tolerance, accepted) in
            [(false, 1.0, 1e-4, true), (false, 1.005, 1e-4, false), (true, 1.005, 1e-4, true), (true, 1.02, 1e-4, false), (true, 1.02, 5e-2, true)]
        {
            let acc = Arc::new(Reference { fp16, scale, ..Default::default() });
            let got = m.accelerate(acc, &x, tolerance, false);
            assert_eq!(got.is_ok(), accepted, "fp16 {fp16}, off by {scale}, tolerance {tolerance}: {got:?}");
            assert_eq!(m.accelerator().is_some(), accepted);
        }
    }

    #[test]
    fn outputs_of_the_wrong_size_are_refused_and_a_published_device_that_gives_them_is_dropped() {
        let m = tiny();
        let x = crate::tests::tiny_input();
        let want = m.run_cpu(&[&x]).unwrap();
        assert!(m.accelerate(Arc::new(Reference { short: true, ..Default::default() }), &x, 1e-1, false).is_err());
        assert!(m.accelerator().is_none());
        *m.device.accelerator.write().unwrap() = Some(Arc::new(Reference { short: true, ..Default::default() }));
        assert_eq!(m.run(&[&x]).unwrap(), want);
        assert!(m.accelerator().is_none());
    }

    #[test]
    fn a_model_without_a_convolution_is_not_accelerated_and_still_runs_on_the_cpu() {
        // activations only: a plan exists in principle, but there is nothing for a GPU to win, so no device form is made
        let m = Model::from_bytes(&crate::tests::activations_only_model()).unwrap();
        assert_eq!(m.steps.len(), 2, "the model is two activations");
        assert!(!m.can_accelerate());
        assert_eq!(m.device_steps(), (0, 2));
        let x: Vec<f32> = (0..32).map(|i| i as f32 * 0.1 - 1.0).collect();
        let why = m.accelerate(Arc::new(Reference::default()), &x, 1e-3, false).unwrap_err();
        assert!(why.contains("no form the GPU runs"), "{why}");
        assert!(m.accelerator().is_none());
        let out = m.run(&[&x]).unwrap();
        for (got, v) in out[0].iter().zip(&x) {
            let want = 1.0 / (1.0 + (-v.max(0.0)).exp());
            assert!((got - want).abs() < 1e-5, "{got} vs {want}");
        }
    }

    #[test]
    fn a_layer_the_device_cannot_run_leaves_nothing_behind_on_it() {
        // a convolution with a ReLU6 on it has no device form: the plan must not keep the convolution it began to lower
        let mut m = tiny();
        let mut changed = 0;
        for s in &mut m.steps {
            if let Kind::Conv(k) = &mut s.kind {
                k.post.act = Act::Relu6;
                changed += 1;
            }
        }
        assert_eq!(changed, 1);
        assert!(!m.can_accelerate(), "an orphaned convolution made a plan");
        let x = crate::tests::tiny_input();
        assert!(m.accelerate(Arc::new(Reference::default()), &x, 1e-3, false).is_err());
        assert!(m.accelerator().is_none());
    }

    // One model per kind of layer the lowering takes: each is run on the stand-in device and must give the CPU's
    // outputs, with every layer lowered (a layer left to the CPU would agree with it for the wrong reason).
    mod parity {
        use super::*;
        use crate::fixtures::{Data, FLOAT32, Operator, Tensor, V, model};

        const ADD: i32 = 0;
        const CONV_2D: i32 = 3;
        const DEPTHWISE: i32 = 4;
        const LOGISTIC: i32 = 14;
        const MAX_POOL: i32 = 17;
        const MUL: i32 = 18;
        const RELU: i32 = 19;
        const RESHAPE: i32 = 22;
        const PAD: i32 = 34;
        const PRELU: i32 = 54;

        /// Signed values with no pattern a transposed index would preserve.
        fn values(n: usize, step: f32) -> Vec<f32> {
            (0..n).map(|i| (i as f32 * step + 0.3).sin() * 2.0).collect()
        }

        fn floats(shape: &[i32], step: f32) -> Tensor {
            Tensor::floats(shape, &values(shape.iter().product::<i32>() as usize, step))
        }

        /// Tensor 0 is the `[1, 4, 5, 3]` input; `rest` follow it.
        fn tensors(rest: Vec<Tensor>) -> Vec<Tensor> {
            std::iter::once(Tensor::live(&[1, 4, 5, 3])).chain(rest).collect()
        }

        fn conv_options(stride_w: i32, stride_h: i32, activation: u8) -> Vec<Option<V>> {
            vec![Some(V::U8(0)), Some(V::I32(stride_w)), Some(V::I32(stride_h)), Some(V::U8(activation))]
        }

        fn depthwise_options() -> Vec<Option<V>> {
            vec![Some(V::U8(0)), Some(V::I32(1)), Some(V::I32(1)), None, Some(V::U8(0))]
        }

        /// A 1x1 convolution that mixes the three channels: it makes the model one the device takes.
        fn mix(out: i32, weights: i32) -> Operator {
            Operator::with(CONV_2D, &[0, weights], out, conv_options(1, 1, 0))
        }

        fn lowered_matches(what: &str, bytes: Vec<u8>) {
            let m = Model::from_bytes(&bytes).unwrap_or_else(|e| panic!("{what}: {e}"));
            let n = m.steps.len();
            assert_eq!(m.device_steps(), (n, n), "{what}: every layer is lowered");
            let x = values(60, 0.71);
            let device = Arc::new(Reference::default());
            m.accelerate(device.clone(), &x, 1e-5, false).unwrap_or_else(|e| panic!("{what}: {e}"));
            let checked = device.runs();
            let got = m.run(&[&x]).unwrap();
            assert!(device.runs() > checked && m.accelerator().is_some(), "{what}: the device ran it");
            agree(&m.run_cpu(&[&x]).unwrap(), &got, 1e-5).unwrap_or_else(|e| panic!("{what}: {e}"));
        }

        #[test]
        fn convolution_and_its_fused_activations() {
            let weights = || floats(&[2, 3, 2, 3], 0.37);
            for activation in [0, 1] {
                let t = tensors(vec![weights(), floats(&[2], 1.9), Tensor::live(&[1, 4, 3, 2])]);
                let ops = vec![Operator::with(CONV_2D, &[0, 1, 2], 3, conv_options(2, 1, activation))];
                lowered_matches("conv", model(t, &[0], &[3], ops, &[]));
            }
            // a PRELU fused into the convolution
            let t = tensors(vec![weights(), Tensor::live(&[1, 4, 3, 2]), Tensor::floats(&[1, 1, 2], &[0.5, -0.25]), Tensor::live(&[1, 4, 3, 2])]);
            let ops = vec![Operator::with(CONV_2D, &[0, 1], 2, conv_options(2, 1, 0)), Operator::new(PRELU, &[2, 3], 4)];
            let bytes = model(t, &[0], &[4], ops, &[]);
            assert_eq!(Model::from_bytes(&bytes).unwrap().steps.len(), 1, "the PRELU is fused");
            lowered_matches("conv with PRELU", bytes);
        }

        #[test]
        fn depthwise_with_one_and_two_outputs_per_channel() {
            for mult in [1, 2] {
                // an asymmetric kernel, so height and width, and channel and tap, can't stand for each other
                let t = tensors(vec![floats(&[1, 2, 3, 3 * mult], 0.53), floats(&[3 * mult], 1.1), Tensor::live(&[1, 4, 5, 3 * mult])]);
                let ops = vec![Operator::with(DEPTHWISE, &[0, 1, 2], 3, depthwise_options())];
                lowered_matches(&format!("depthwise x{mult}"), model(t, &[0], &[3], ops, &[]));
            }
        }

        #[test]
        fn padding_on_each_side_of_each_axis() {
            // [before, after] per axis: top differs from left, and channels are padded too
            for (pads, out) in [
                ([0, 0, 2, 0, 1, 3, 0, 0], [1, 6, 9, 3]),
                ([0, 0, 0, 1, 3, 0, 0, 0], [1, 5, 8, 3]),
                ([0, 0, 0, 0, 0, 0, 1, 2], [1, 4, 5, 6]),
                ([0, 0, 1, 0, 2, 1, 2, 0], [1, 5, 8, 5]),
            ] {
                let t = tensors(vec![floats(&[3, 1, 1, 3], 0.9), Tensor::live(&[1, 4, 5, 3]), Tensor::ints(&[4, 2], &pads), Tensor::live(&out)]);
                let ops = vec![mix(2, 1), Operator::new(PAD, &[2, 3], 4)];
                lowered_matches(&format!("pad {pads:?}"), model(t, &[0], &[4], ops, &[]));
            }
        }

        #[test]
        fn max_pooling_with_a_rectangular_filter_and_stride() {
            for activation in [0, 1] {
                // VALID, stride 2 across and 1 down, a filter 3 wide and 2 high
                let options = vec![Some(V::U8(1)), Some(V::I32(2)), Some(V::I32(1)), Some(V::I32(3)), Some(V::I32(2)), Some(V::U8(activation))];
                let t = tensors(vec![floats(&[3, 1, 1, 3], 0.9), Tensor::live(&[1, 4, 5, 3]), Tensor::live(&[1, 3, 2, 3])]);
                let ops = vec![mix(2, 1), Operator::with(MAX_POOL, &[2], 3, options)];
                lowered_matches("max pool", model(t, &[0], &[3], ops, &[]));
            }
        }

        #[test]
        fn logistic_and_relu_on_their_own() {
            // the convolution's output is read twice, so the RELU stays a layer of its own
            let t = tensors(vec![
                floats(&[3, 1, 1, 3], 0.9),
                Tensor::live(&[1, 4, 5, 3]),
                Tensor::live(&[1, 4, 5, 3]),
                Tensor::live(&[1, 4, 5, 3]),
                Tensor::live(&[1, 4, 5, 3]),
            ]);
            let ops = vec![mix(2, 1), Operator::new(RELU, &[2], 3), Operator::new(ADD, &[3, 2], 4), Operator::new(LOGISTIC, &[4], 5)];
            let bytes = model(t, &[0], &[5], ops, &[]);
            assert_eq!(Model::from_bytes(&bytes).unwrap().steps.len(), 4);
            lowered_matches("relu and logistic", bytes);
        }

        #[test]
        fn addition_and_multiplication_with_broadcasting() {
            for code in [ADD, MUL] {
                // two computed operands
                let t = tensors(vec![
                    floats(&[3, 1, 1, 3], 0.9),
                    Tensor::live(&[1, 4, 5, 3]),
                    floats(&[3, 1, 1, 3], 2.3),
                    Tensor::live(&[1, 4, 5, 3]),
                    Tensor::live(&[1, 4, 5, 3]),
                ]);
                let ops = vec![mix(2, 1), mix(4, 3), Operator::new(code, &[2, 4], 5)];
                lowered_matches(&format!("{code}: two values"), model(t, &[0], &[5], ops, &[]));
                // a constant along one axis, on either side
                for shape in [[1, 1, 1, 3], [1, 4, 1, 1], [1, 1, 5, 1]] {
                    for constant_first in [false, true] {
                        let t =
                            tensors(vec![floats(&[3, 1, 1, 3], 0.9), Tensor::live(&[1, 4, 5, 3]), floats(&shape, 1.7), Tensor::live(&[1, 4, 5, 3])]);
                        let ins = if constant_first { [3, 2] } else { [2, 3] };
                        let ops = vec![mix(2, 1), Operator::new(code, &ins, 4)];
                        lowered_matches(&format!("{code}: {shape:?}"), model(t, &[0], &[4], ops, &[]));
                    }
                }
            }
        }

        #[test]
        fn prelu_of_its_own_with_one_slope_or_one_per_channel() {
            // after a padding, which takes no fused activation
            for alpha in [vec![0.5, -0.25, 2.0], vec![-0.75]] {
                let t = tensors(vec![
                    floats(&[3, 1, 1, 3], 0.9),
                    Tensor::live(&[1, 4, 5, 3]),
                    Tensor::ints(&[4, 2], &[0, 0, 1, 0, 0, 0, 0, 0]),
                    Tensor::live(&[1, 5, 5, 3]),
                    Tensor::floats(&[alpha.len() as i32], &alpha),
                    Tensor::live(&[1, 5, 5, 3]),
                ]);
                let ops = vec![mix(2, 1), Operator::new(PAD, &[2, 3], 4), Operator::new(PRELU, &[4, 5], 6)];
                let bytes = model(t, &[0], &[6], ops, &[]);
                assert_eq!(Model::from_bytes(&bytes).unwrap().steps.len(), 3);
                lowered_matches(&format!("prelu {alpha:?}"), bytes);
            }
        }

        #[test]
        fn a_reshape_of_the_same_layout_and_the_layers_left_to_the_cpu() {
            let t = tensors(vec![floats(&[3, 1, 1, 3], 0.9), Tensor::live(&[1, 4, 5, 3]), Tensor::new(&[4, 5, 3], FLOAT32, Data::Live)]);
            let ops = vec![mix(2, 1), Operator::new(RESHAPE, &[2], 3)];
            lowered_matches("reshape", model(t, &[0], &[3], ops, &[]));
            // RELU6 has no device form: the CPU finishes from the values the device hands over
            let t = tensors(vec![floats(&[3, 1, 1, 3], 0.9), Tensor::live(&[1, 4, 5, 3]), Tensor::live(&[1, 4, 5, 3]), Tensor::live(&[1, 4, 5, 3])]);
            let ops = vec![mix(2, 1), Operator::new(LOGISTIC, &[2], 3), Operator::new(21, &[3], 4)];
            let m = Model::from_bytes(&model(t, &[0], &[4, 2], ops, &[])).unwrap();
            assert_eq!(m.device_steps(), (2, 3));
            let x = values(60, 0.71);
            m.accelerate(Arc::new(Reference::default()), &x, 1e-5, false).unwrap();
            agree(&m.run_cpu(&[&x]).unwrap(), &m.run(&[&x]).unwrap(), 1e-5).unwrap();
        }
    }

    #[test]
    fn a_channel_padding_with_a_huge_matrix_stays_on_the_cpu() {
        use crate::fixtures::{Operator, Tensor, V, model};
        // a convolution into 1024 channels, then padding to `out` channels: a 1024 × out matrix on the device
        let lowered = |out: i32| {
            let c = 1024;
            let t = vec![
                Tensor::live(&[1, 1, 1, 1]),
                Tensor::floats(&[c, 1, 1, 1], &vec![1.0; c as usize]),
                Tensor::live(&[1, 1, 1, c]),
                Tensor::ints(&[4, 2], &[0, 0, 0, 0, 0, 0, 0, out - c]),
                Tensor::live(&[1, 1, 1, out]),
            ];
            let conv = Operator::with(3, &[0, 1], 2, vec![Some(V::U8(0)), Some(V::I32(1)), Some(V::I32(1))]);
            let m = Model::from_bytes(&model(t, &[0], &[4], vec![conv, Operator::new(34, &[2, 3], 4)], &[])).unwrap();
            m.device_steps()
        };
        assert_eq!(lowered(4096), (2, 2), "1024 x 4096 is at the bound");
        assert_eq!(lowered(4097), (1, 2), "one channel more is left to the CPU");
    }
}
