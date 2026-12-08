// BiRefNet (the Subject AI mask) on the GPU: every tensor is channels-last (`[pixels, channels]` row-major f32). One
// tiled matrix product serves linear layers, convolutions (built on the fly from the input, "implicit im2col") and
// modulated deformable convolutions, with the bias / batch norm, activation and residual add fused into its end; the
// rest are the Swin Transformer's window kernels, layer norm, bilinear resize and small gathers. Own design;
// `birefnet.rs` is the host side and `lcc_segment::birefnet` (candle, CPU) the reference it is tested against.

struct Params {
    m: u32,      // gemm: rows (output pixels); others: rows / elements
    n: u32,      // gemm: output channels
    k: u32,      // gemm: reduction length
    mode: u32,   // gemm: 0 dense, 1 convolution, 2 deformable convolution
    act: u32,    // 0 none, 1 ReLU, 2 GELU, 3 sigmoid
    add: u32,    // 1: add into the output instead of writing it
    ldo: u32,    // output row stride (channels of the output buffer)
    coff: u32,   // output channel offset (writing into a slice of a concatenation)
    h: u32,      // input height
    w: u32,      // input width
    c: u32,      // input channels
    ho: u32,     // output height (window kernels: padded height)
    wo: u32,     // output width (window kernels: padded width)
    kh: u32,
    kw: u32,
    stride: u32,
    pad: u32,
    nx: u32,     // workgroups along x of a 2-D dispatch (row-wise kernels)
    i0: u32,     // kernel-specific: window side, patch grid rows, gate channels
    i1: u32,     // kernel-specific: shift, patch grid columns
    f0: f32,     // layer norm epsilon / attention scale
    heads: u32,
    hd: u32,
    _p: u32,
}

@group(0) @binding(0) var<uniform> p: Params;
@group(0) @binding(1) var<storage, read> ba: array<f32>;
@group(0) @binding(2) var<storage, read> bb: array<f32>;
@group(0) @binding(3) var<storage, read> bc: array<f32>;
@group(0) @binding(4) var<storage, read> bd: array<f32>;
@group(0) @binding(5) var<storage, read_write> o: array<f32>;

// Abramowitz & Stegun 7.1.26 (|error| < 1.5e-7)
fn erf(x: f32) -> f32 {
    let s = sign(x);
    let ax = abs(x);
    let t = 1.0 / (1.0 + 0.3275911 * ax);
    let y = 1.0 - (((((1.061405429 * t - 1.453152027) * t) + 1.421413741) * t - 0.284496736) * t + 0.254829592) * t * exp(-ax * ax);
    return s * y;
}

fn sigmoid(x: f32) -> f32 {
    return 1.0 / (1.0 + exp(-x));
}

fn activate(v: f32) -> f32 {
    switch p.act {
        case 1u: { return max(v, 0.0); }
        case 2u: { return 0.5 * v * (1.0 + erf(v * 0.70710678118654752)); }
        case 3u: { return sigmoid(v); }
        default: { return v; }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Matrix product: o[m, coff + n] (+)= act(scale[n] * sum_k A[m, k] * B[k, n] + shift[n]).
// A: dense `ba[m * k + kk]`; a convolution of `ba` (`[h, w, c]`, kk = tap * c + channel); or a modulated deformable
// convolution (stride 1) whose per-pixel offsets and modulation logits are `bd` (`[m, 3 * taps]`: dy, dx per tap, then
// one logit per tap; modulation = 2 * sigmoid). B: `bb` (`[k, n]`; `i1` = 1: `[n, k]`). Epilogue: `bc` = scale `[n]`
// then shift `[n]`. Output rows start at row `i0` of `o`.

const TM: u32 = 64u;
const TN: u32 = 64u;
const TK: u32 = 16u;

var<workgroup> sa: array<f32, 1024>; // [TK][TM]
var<workgroup> sb: array<f32, 1024>; // [TK][TN]

fn bilinear_at(ch: u32, py: f32, px: f32) -> f32 {
    let y0 = floor(py);
    let x0 = floor(px);
    let ly = py - y0;
    let lx = px - x0;
    var v = 0.0;
    let hf = f32(p.h);
    let wf = f32(p.w);
    for (var q = 0u; q < 4u; q = q + 1u) {
        let dy = f32(q / 2u);
        let dx = f32(q % 2u);
        let yy = y0 + dy;
        let xx = x0 + dx;
        let cw = select(1.0 - ly, ly, q / 2u == 1u) * select(1.0 - lx, lx, q % 2u == 1u);
        if (yy >= 0.0 && yy < hf && xx >= 0.0 && xx < wf && cw != 0.0) {
            v = v + cw * ba[(u32(yy) * p.w + u32(xx)) * p.c + ch];
        }
    }
    return v;
}

fn load_a(m: u32, kk: u32) -> f32 {
    if (m >= p.m || kk >= p.k) {
        return 0.0;
    }
    if (p.mode == 0u) {
        return ba[m * p.k + kk];
    }
    let oy = m / p.wo;
    let ox = m % p.wo;
    let ch = kk % p.c;
    let t = kk / p.c;
    let ky = t / p.kw;
    let kx = t % p.kw;
    if (p.mode == 1u) {
        let iy = i32(oy * p.stride + ky) - i32(p.pad);
        let ix = i32(ox * p.stride + kx) - i32(p.pad);
        if (iy < 0 || ix < 0 || iy >= i32(p.h) || ix >= i32(p.w)) {
            return 0.0;
        }
        return ba[(u32(iy) * p.w + u32(ix)) * p.c + ch];
    }
    let taps = p.kh * p.kw;
    let base = m * 3u * taps;
    let py = f32(oy) - f32(p.pad) + f32(ky) + bd[base + 2u * t];
    let px = f32(ox) - f32(p.pad) + f32(kx) + bd[base + 2u * t + 1u];
    let modulation = 2.0 * sigmoid(bd[base + 2u * taps + t]);
    return modulation * bilinear_at(ch, py, px);
}

@compute @workgroup_size(256)
fn gemm(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
    let m0 = wg.y * TM;
    let n0 = wg.x * TN;
    let tx = li % 16u;
    let ty = li / 16u;
    var acc: array<f32, 16>;
    for (var i = 0u; i < 16u; i = i + 1u) {
        acc[i] = 0.0;
    }
    let tiles = (p.k + TK - 1u) / TK;
    for (var t = 0u; t < tiles; t = t + 1u) {
        let k0 = t * TK;
        for (var r = 0u; r < 4u; r = r + 1u) {
            let idx = li + r * 256u;
            // A: neighbouring threads read neighbouring k (contiguous channels)
            let ak = idx % TK;
            let am = idx / TK;
            sa[ak * TM + am] = load_a(m0 + am, k0 + ak);
            // B: neighbouring threads read neighbouring n
            let bn = idx % TN;
            let bk = idx / TN;
            var bv = 0.0;
            if (k0 + bk < p.k && n0 + bn < p.n) {
                if (p.i1 == 1u) {
                    bv = bb[(n0 + bn) * p.k + k0 + bk];
                } else {
                    bv = bb[(k0 + bk) * p.n + n0 + bn];
                }
            }
            sb[bk * TN + bn] = bv;
        }
        workgroupBarrier();
        for (var kk = 0u; kk < TK; kk = kk + 1u) {
            var av: array<f32, 4>;
            var bv: array<f32, 4>;
            for (var i = 0u; i < 4u; i = i + 1u) {
                av[i] = sa[kk * TM + ty + 16u * i];
                bv[i] = sb[kk * TN + tx + 16u * i];
            }
            for (var i = 0u; i < 4u; i = i + 1u) {
                for (var j = 0u; j < 4u; j = j + 1u) {
                    acc[i * 4u + j] = acc[i * 4u + j] + av[i] * bv[j];
                }
            }
        }
        workgroupBarrier();
    }
    for (var i = 0u; i < 4u; i = i + 1u) {
        let m = m0 + ty + 16u * i;
        if (m >= p.m) {
            continue;
        }
        for (var j = 0u; j < 4u; j = j + 1u) {
            let n = n0 + tx + 16u * j;
            if (n >= p.n) {
                continue;
            }
            var v = activate(acc[i * 4u + j] * bc[n] + bc[p.n + n]);
            let idx = (m + p.i0) * p.ldo + p.coff + n;
            if (p.add == 1u) {
                v = v + o[idx];
            }
            o[idx] = v;
        }
    }
}

// The same product with 128 × 128 tiles and 8 × 8 outputs per thread, for the large layers (four times the work per
// value read; a deformable tap is sampled once per 128 output channels).
const BM: u32 = 128u;
const BN: u32 = 128u;
const BK: u32 = 8u;
var<workgroup> ga: array<f32, 1024>; // [BK][BM]
var<workgroup> gb: array<f32, 1024>; // [BK][BN]

@compute @workgroup_size(256)
fn gemm_big(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
    let m0 = wg.y * BM;
    let n0 = wg.x * BN;
    let tx = li % 16u;
    let ty = li / 16u;
    var acc: array<f32, 64>;
    for (var i = 0u; i < 64u; i = i + 1u) {
        acc[i] = 0.0;
    }
    let tiles = (p.k + BK - 1u) / BK;
    for (var t = 0u; t < tiles; t = t + 1u) {
        let k0 = t * BK;
        for (var r = 0u; r < 4u; r = r + 1u) {
            let idx = li + r * 256u;
            let ak = idx % BK;
            let am = idx / BK;
            ga[ak * BM + am] = load_a(m0 + am, k0 + ak);
            let bn = idx % BN;
            let bk = idx / BN;
            var bv = 0.0;
            if (k0 + bk < p.k && n0 + bn < p.n) {
                if (p.i1 == 1u) {
                    bv = bb[(n0 + bn) * p.k + k0 + bk];
                } else {
                    bv = bb[(k0 + bk) * p.n + n0 + bn];
                }
            }
            gb[bk * BN + bn] = bv;
        }
        workgroupBarrier();
        for (var kk = 0u; kk < BK; kk = kk + 1u) {
            var av: array<f32, 8>;
            var bv: array<f32, 8>;
            for (var i = 0u; i < 8u; i = i + 1u) {
                av[i] = ga[kk * BM + ty + 16u * i];
                bv[i] = gb[kk * BN + tx + 16u * i];
            }
            for (var i = 0u; i < 8u; i = i + 1u) {
                for (var j = 0u; j < 8u; j = j + 1u) {
                    acc[i * 8u + j] = fma(av[i], bv[j], acc[i * 8u + j]);
                }
            }
        }
        workgroupBarrier();
    }
    for (var i = 0u; i < 8u; i = i + 1u) {
        let m = m0 + ty + 16u * i;
        if (m >= p.m) {
            continue;
        }
        for (var j = 0u; j < 8u; j = j + 1u) {
            let n = n0 + tx + 16u * j;
            if (n >= p.n) {
                continue;
            }
            var v = activate(acc[i * 8u + j] * bc[n] + bc[p.n + n]);
            let idx = (m + p.i0) * p.ldo + p.coff + n;
            if (p.add == 1u) {
                v = v + o[idx];
            }
            o[idx] = v;
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Layer norm over the channels of each row: o[row * ldo + coff + ch] = (x - mean) / sqrt(var + eps) * g + b.
// `ba` = x (`[m, c]`), `bb` = g, `bc` = b. One workgroup per row.

var<workgroup> red: array<f32, 64>;

fn row_id(wg: vec3<u32>) -> u32 {
    return wg.y * p.nx + wg.x;
}

@compute @workgroup_size(64)
fn layernorm(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
    let row = row_id(wg);
    if (row >= p.m) {
        return;
    }
    let base = row * p.c;
    var s = 0.0;
    for (var i = li; i < p.c; i = i + 64u) {
        s = s + ba[base + i];
    }
    red[li] = s;
    workgroupBarrier();
    for (var st = 32u; st > 0u; st = st / 2u) {
        if (li < st) {
            red[li] = red[li] + red[li + st];
        }
        workgroupBarrier();
    }
    let mean = red[0] / f32(p.c);
    workgroupBarrier();
    var v = 0.0;
    for (var i = li; i < p.c; i = i + 64u) {
        let d = ba[base + i] - mean;
        v = v + d * d;
    }
    red[li] = v;
    workgroupBarrier();
    for (var st = 32u; st > 0u; st = st / 2u) {
        if (li < st) {
            red[li] = red[li] + red[li + st];
        }
        workgroupBarrier();
    }
    let inv = 1.0 / sqrt(red[0] / f32(p.c) + p.f0);
    for (var i = li; i < p.c; i = i + 64u) {
        o[row * p.ldo + p.coff + i] = (ba[base + i] - mean) * inv * bb[i] + bc[i];
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Element-wise kernels: one thread per output element, 256 per workgroup, 2-D dispatch.

fn elem_id(wg: vec3<u32>, li: u32) -> u32 {
    return (wg.y * p.nx + wg.x) * 256u + li;
}

// Shifted windows of `ba` (`[h, w, c]`): the map zero-padded to `ho × wo` (multiples of the window `i0`), rolled by
// `-i1` on both axes, cut into windows: o = `[windows * i0², c]`.
@compute @workgroup_size(256)
fn win_gather(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
    let e = elem_id(wg, li);
    if (e >= p.m) {
        return;
    }
    let ws = p.i0;
    let n = ws * ws;
    let ch = e % p.c;
    let row = e / p.c;
    let win = row / n;
    let t = row % n;
    let nwx = p.wo / ws;
    let py = (win / nwx) * ws + t / ws;
    let px = (win % nwx) * ws + t % ws;
    let sy = (py + p.i1) % p.ho;
    let sx = (px + p.i1) % p.wo;
    var v = 0.0;
    if (sy < p.h && sx < p.w) {
        v = ba[(sy * p.w + sx) * p.c + ch];
    }
    o[e] = v;
}

// [`win_gather`] reversed and added: o (`[h, w, c]`) += the window rows of `ba`.
@compute @workgroup_size(256)
fn win_scatter_add(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
    let e = elem_id(wg, li);
    if (e >= p.m) {
        return;
    }
    let ws = p.i0;
    let ch = e % p.c;
    let pix = e / p.c;
    let y = pix / p.w;
    let x = pix % p.w;
    let py = (y + p.ho - p.i1 % p.ho) % p.ho;
    let px = (x + p.wo - p.i1 % p.wo) % p.wo;
    let nwx = p.wo / ws;
    let win = (py / ws) * nwx + px / ws;
    let t = (py % ws) * ws + px % ws;
    o[e] = o[e] + ba[(win * ws * ws + t) * p.c + ch];
}

// Window attention: `ba` = qkv rows (`[windows * N, 3c]`: q, k, v, each head `hd` wide), `bb` = relative position bias
// `[heads, N, N]`; o = `[windows * N, c]`. One workgroup per (window, head); thread i is query i. Shifted blocks
// (`i1` > 0) mask pairs from different regions of the rolled map with −100, as the reference does.
const MAXN: u32 = 64u;
const MAXHD: u32 = 32u;
var<workgroup> sk: array<f32, 2048>; // [MAXN][MAXHD]
var<workgroup> sv: array<f32, 2048>;

fn region(i: u32, n: u32) -> u32 {
    let ws = p.i0;
    if (i + ws < n) {
        return 0u;
    }
    if (i + p.i1 < n) {
        return 1u;
    }
    return 2u;
}

@compute @workgroup_size(64)
fn win_attn(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
    let g = row_id(wg);
    let ws = p.i0;
    let n = ws * ws;
    let win = g / p.heads;
    let head = g % p.heads;
    if (win >= p.m) {
        return;
    }
    let c3 = 3u * p.c;
    if (li < n) {
        let r = (win * n + li) * c3 + head * p.hd;
        for (var d = 0u; d < p.hd; d = d + 1u) {
            sk[li * MAXHD + d] = ba[r + p.c + d];
            sv[li * MAXHD + d] = ba[r + 2u * p.c + d];
        }
    }
    workgroupBarrier();
    if (li >= n) {
        return;
    }
    let nwx = p.wo / ws;
    let wy = win / nwx;
    let wx = win % nwx;
    let qi_y = wy * ws + li / ws;
    let qi_x = wx * ws + li % ws;
    let qid = region(qi_y, p.ho) * 3u + region(qi_x, p.wo);
    var q: array<f32, 32>;
    let qr = (win * n + li) * c3 + head * p.hd;
    for (var d = 0u; d < p.hd; d = d + 1u) {
        q[d] = ba[qr + d] * p.f0;
    }
    var sc: array<f32, 64>;
    var mx = -3.0e38;
    for (var j = 0u; j < n; j = j + 1u) {
        var s = 0.0;
        for (var d = 0u; d < p.hd; d = d + 1u) {
            s = s + q[d] * sk[j * MAXHD + d];
        }
        s = s + bb[(head * n + li) * n + j];
        if (p.i1 > 0u) {
            let jy = wy * ws + j / ws;
            let jx = wx * ws + j % ws;
            if (region(jy, p.ho) * 3u + region(jx, p.wo) != qid) {
                s = s - 100.0;
            }
        }
        sc[j] = s;
        mx = max(mx, s);
    }
    var total = 0.0;
    for (var j = 0u; j < n; j = j + 1u) {
        let e = exp(sc[j] - mx);
        sc[j] = e;
        total = total + e;
    }
    let inv = 1.0 / total;
    let orow = (win * n + li) * p.c + head * p.hd;
    for (var d = 0u; d < p.hd; d = d + 1u) {
        var acc = 0.0;
        for (var j = 0u; j < n; j = j + 1u) {
            acc = acc + sc[j] * sv[j * MAXHD + d];
        }
        o[orow + d] = acc * inv;
    }
}

// Swin patch merging's gather: `ba` (`[h, w, c]`, zero-padded to even sides) → o = `[ho * wo, 4c]`, the four
// neighbours in the order (0,0), (1,0), (0,1), (1,1) (row, column offsets).
@compute @workgroup_size(256)
fn merge_gather(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
    let e = elem_id(wg, li);
    if (e >= p.m) {
        return;
    }
    let c4 = 4u * p.c;
    let ch4 = e % c4;
    let r = e / c4;
    let q = ch4 / p.c;
    let ch = ch4 % p.c;
    let dy = q % 2u;
    let dx = q / 2u;
    let y = 2u * (r / p.wo) + dy;
    let x = 2u * (r % p.wo) + dx;
    var v = 0.0;
    if (y < p.h && x < p.w) {
        v = ba[(y * p.w + x) * p.c + ch];
    }
    o[e] = v;
}

// Bilinear resize with aligned corners (`F.interpolate(..., align_corners=True)`): `ba` (`[h, w, c]`) → o
// (`[ho, wo]` pixels at row stride `ldo`, channels from `coff`), written or (`add`) added. Equal sizes copy.
@compute @workgroup_size(256)
fn resize(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
    let e = elem_id(wg, li);
    if (e >= p.m) {
        return;
    }
    let ch = e % p.c;
    let pix = e / p.c;
    let y = pix / p.wo;
    let x = pix % p.wo;
    var fy = 0.0;
    if (p.ho > 1u) {
        fy = f32(y) * f32(p.h - 1u) / f32(p.ho - 1u);
    }
    var fx = 0.0;
    if (p.wo > 1u) {
        fx = f32(x) * f32(p.w - 1u) / f32(p.wo - 1u);
    }
    let y0 = min(u32(floor(fy)), p.h - 1u);
    let x0 = min(u32(floor(fx)), p.w - 1u);
    let y1 = min(y0 + 1u, p.h - 1u);
    let x1 = min(x0 + 1u, p.w - 1u);
    let ly = fy - f32(y0);
    let lx = fx - f32(x0);
    let a00 = ba[(y0 * p.w + x0) * p.c + ch];
    let a01 = ba[(y0 * p.w + x1) * p.c + ch];
    let a10 = ba[(y1 * p.w + x0) * p.c + ch];
    let a11 = ba[(y1 * p.w + x1) * p.c + ch];
    var v = (a00 * (1.0 - lx) + a01 * lx) * (1.0 - ly) + (a10 * (1.0 - lx) + a11 * lx) * ly;
    let idx = pix * p.ldo + p.coff + ch;
    if (p.add == 1u) {
        v = v + o[idx];
    }
    o[idx] = v;
}

// The input cut into a `i0 × i1` grid of patches stacked as channels (`'b c (hg h) (wg w) -> b (c hg wg) h w'`):
// `ba` (`[h, w, c]`) → o = `[ho * wo, c * i0 * i1]`.
@compute @workgroup_size(256)
fn patches(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
    let e = elem_id(wg, li);
    if (e >= p.m) {
        return;
    }
    let cc = p.c * p.i0 * p.i1;
    let oc = e % cc;
    let pix = e / cc;
    let y = pix / p.wo;
    let x = pix % p.wo;
    let ch = oc / (p.i0 * p.i1);
    let g = oc % (p.i0 * p.i1);
    let sy = (g / p.i1) * p.ho + y;
    let sx = (g % p.i1) * p.wo + x;
    o[e] = ba[(sy * p.w + sx) * p.c + ch];
}

// Mean over the pixels of each channel: `ba` (`[m, c]`) → o = `[c]`. One workgroup per channel.
var<workgroup> red256: array<f32, 256>;

@compute @workgroup_size(256)
fn mean_pool(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
    let ch = row_id(wg);
    if (ch >= p.c) {
        return;
    }
    var s = 0.0;
    for (var i = li; i < p.m; i = i + 256u) {
        s = s + ba[i * p.c + ch];
    }
    red256[li] = s;
    workgroupBarrier();
    for (var st = 128u; st > 0u; st = st / 2u) {
        if (li < st) {
            red256[li] = red256[li] + red256[li + st];
        }
        workgroupBarrier();
    }
    if (li == 0u) {
        o[ch] = red256[0] / f32(p.m);
    }
}

// The decoder's gate: o[m, coff + n] *= ba[m, n % i0] (`ba` already passed through a sigmoid).
@compute @workgroup_size(256)
fn gate_mul(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
    let e = elem_id(wg, li);
    if (e >= p.m * p.n) {
        return;
    }
    let n = e % p.n;
    let m = e / p.n;
    let idx = m * p.ldo + p.coff + n;
    o[idx] = o[idx] * ba[m * p.i0 + n % p.i0];
}

// ---------------------------------------------------------------------------------------------------------------------
// The scene model (EoMT, a plain ViT): full multi-head attention, the upscaler's transposed convolution and depthwise
// convolution.

// Attention over all `m` tokens: `ba` = qkv rows (`[m, 3c]`), o = `[m, c]`; q scaled by `f0`. One workgroup per
// (block of 64 queries, head); keys and values pass through workgroup memory 32 at a time (online softmax).
const KT: u32 = 32u;
const HD: u32 = 64u;
var<workgroup> tk: array<f32, 2048>; // [KT][HD]
var<workgroup> tv: array<f32, 2048>;

@compute @workgroup_size(64)
fn attn(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
    let g = row_id(wg);
    let blocks = (p.m + 63u) / 64u;
    let head = g / blocks;
    if (head >= p.heads) {
        return;
    }
    let qi = (g % blocks) * 64u + li;
    let c3 = 3u * p.c;
    let live = qi < p.m;
    var q: array<f32, 64>;
    var acc: array<f32, 64>;
    for (var d = 0u; d < p.hd; d = d + 1u) {
        acc[d] = 0.0;
        q[d] = 0.0;
        if (live) {
            q[d] = ba[qi * c3 + head * p.hd + d] * p.f0;
        }
    }
    var mx = -3.0e38;
    var total = 0.0;
    let tiles = (p.m + KT - 1u) / KT;
    for (var t = 0u; t < tiles; t = t + 1u) {
        for (var e = li; e < KT * p.hd; e = e + 64u) {
            let j = t * KT + e / p.hd;
            let d = e % p.hd;
            var kv = 0.0;
            var vv = 0.0;
            if (j < p.m) {
                kv = ba[j * c3 + p.c + head * p.hd + d];
                vv = ba[j * c3 + 2u * p.c + head * p.hd + d];
            }
            tk[(e / p.hd) * HD + d] = kv;
            tv[(e / p.hd) * HD + d] = vv;
        }
        workgroupBarrier();
        if (live) {
            for (var jj = 0u; jj < KT; jj = jj + 1u) {
                if (t * KT + jj >= p.m) {
                    break;
                }
                var s = 0.0;
                for (var d = 0u; d < p.hd; d = d + 1u) {
                    s = s + q[d] * tk[jj * HD + d];
                }
                if (s > mx) {
                    let r = exp(mx - s);
                    total = total * r;
                    for (var d = 0u; d < p.hd; d = d + 1u) {
                        acc[d] = acc[d] * r;
                    }
                    mx = s;
                }
                let e = exp(s - mx);
                total = total + e;
                for (var d = 0u; d < p.hd; d = d + 1u) {
                    acc[d] = acc[d] + e * tv[jj * HD + d];
                }
            }
        }
        workgroupBarrier();
    }
    if (live) {
        let inv = 1.0 / total;
        for (var d = 0u; d < p.hd; d = d + 1u) {
            o[qi * p.c + head * p.hd + d] = acc[d] * inv;
        }
    }
}

// A 2×2 stride-2 transposed convolution's patches into place, with its bias and GELU: `ba` = the per-pixel products
// (`[h * w, c * 4]`, channel-major then (dy, dx)), `bb` = bias `[c]`; o = `[2h, 2w, c]`.
@compute @workgroup_size(256)
fn convt_scatter(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
    let e = elem_id(wg, li);
    if (e >= p.m) {
        return;
    }
    let ch = e % p.c;
    let pix = e / p.c;
    let ow = 2u * p.w;
    let oy = pix / ow;
    let ox = pix % ow;
    let v = ba[((oy / 2u) * p.w + ox / 2u) * p.c * 4u + ch * 4u + (oy % 2u) * 2u + ox % 2u] + bb[ch];
    o[e] = 0.5 * v * (1.0 + erf(v * 0.70710678118654752));
}

// Depthwise 3×3 convolution, zero padding 1, no bias: `ba` (`[h, w, c]`), `bb` = weights `[c, 9]`; o = `[h, w, c]`.
@compute @workgroup_size(256)
fn dwconv3(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
    let e = elem_id(wg, li);
    if (e >= p.m) {
        return;
    }
    let ch = e % p.c;
    let pix = e / p.c;
    let y = i32(pix / p.w);
    let x = i32(pix % p.w);
    var v = 0.0;
    for (var ky = 0; ky < 3; ky = ky + 1) {
        for (var kx = 0; kx < 3; kx = kx + 1) {
            let yy = y + ky - 1;
            let xx = x + kx - 1;
            if (yy >= 0 && xx >= 0 && yy < i32(p.h) && xx < i32(p.w)) {
                v = v + ba[(u32(yy) * p.w + u32(xx)) * p.c + ch] * bb[ch * 9u + u32(ky * 3 + kx)];
            }
        }
    }
    o[e] = v;
}
