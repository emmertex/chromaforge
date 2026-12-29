// Geometry (`lcc_pipeline::geometry::Frame::sample`): orientation, and the single resample (bilinear, or from process V15 the
// clamped Catmull-Rom of `sample_kind`) through the crop/straighten/flip affine or the full lens + perspective warp.
// Bindings: src (rgb), dst (rgb), coverage (the warp's framing bits), field (the flat-field EV grid).

fn src_px(w: u32, h: u32, x: i32, y: i32) -> vec3<f32> {
    let cx = u32(clamp(x, 0, i32(w) - 1));
    let cy = u32(clamp(y, 0, i32(h) - 1));
    let j = 3u * (cy * w + cx);
    return vec3<f32>(src[j], src[j + 1u], src[j + 2u]);
}

// `Rgb32f::sample_bilinear` (pixel centres at +0.5, clamped edges).
fn bilinear(w: u32, h: u32, x: f32, y: f32) -> vec3<f32> {
    let fx = x - 0.5;
    let fy = y - 0.5;
    let x0 = floor(fx);
    let y0 = floor(fy);
    let tx = fx - x0;
    let ty = fy - y0;
    let ix = i32(x0);
    let iy = i32(y0);
    let a = src_px(w, h, ix, iy);
    let b = src_px(w, h, ix + 1, iy);
    let c = src_px(w, h, ix, iy + 1);
    let d = src_px(w, h, ix + 1, iy + 1);
    let top = a + (b - a) * tx;
    let bot = c + (d - c) * tx;
    return top + (bot - top) * ty;
}

// `lcc_raster::sample::catmull_rom_taps`: the four Catmull-Rom weights at phase t (taps one before to two after the pixel
// the sample is past).
fn catmull_rom_taps(t: f32) -> vec4<f32> {
    let t2 = t * t;
    let t3 = t2 * t;
    return vec4<f32>((-t3 + 2.0 * t2 - t) * 0.5, (3.0 * t3 - 5.0 * t2 + 2.0) * 0.5, (-3.0 * t3 + 4.0 * t2 + t) * 0.5, (t3 - t2) * 0.5);
}

// `Rgb32f::sample_catmull_rom_clamped` (process V15): the Catmull-Rom sample, held to the range of the 2 x 2 pixels that
// bracket it, channel by channel. Pixel centres at +0.5, clamped edges.
fn catmull_rom_clamped(w: u32, h: u32, x: f32, y: f32) -> vec3<f32> {
    let fx = x - 0.5;
    let fy = y - 0.5;
    let x0 = floor(fx);
    let y0 = floor(fy);
    let wx = catmull_rom_taps(fx - x0);
    let wy = catmull_rom_taps(fy - y0);
    let ix = i32(x0);
    let iy = i32(y0);
    var acc = vec3<f32>(0.0);
    var lo = vec3<f32>(3.4e38);
    var hi = vec3<f32>(-3.4e38);
    for (var j = 0; j < 4; j = j + 1) {
        var line = vec3<f32>(0.0);
        for (var i = 0; i < 4; i = i + 1) {
            let p = src_px(w, h, ix - 1 + i, iy - 1 + j);
            line = line + p * wx[i];
            if (i == 1 || i == 2) && (j == 1 || j == 2) {
                lo = min(lo, p);
                hi = max(hi, p);
            }
        }
        acc = acc + line * wy[j];
    }
    return clamp(acc, lo, hi);
}

// The sample of a frame's filter (`lcc_pipeline::geometry::WarpFilter`): 0 bilinear (processes up to V14), 1 clamped
// Catmull-Rom (V15).
fn sample_kind(w: u32, h: u32, x: f32, y: f32, kind: u32) -> vec3<f32> {
    if (kind == 1u) {
        return catmull_rom_clamped(w, h, x, y);
    }
    return bilinear(w, h, x, y);
}

fn put(i: u32, v: vec3<f32>) {
    dst[3u * i] = v.x;
    dst[3u * i + 1u] = v.y;
    dst[3u * i + 2u] = v.z;
}

// Orientation: dst (ow × oh) pixel (x, y) = src pixel (P[4]·x + P[5]·y + P[6], P[7]·x + P[8]·y + P[9])
// (integers). P: sw, sh, ow, oh, map[6].
@compute @workgroup_size(16, 16)
fn orient(@builtin(global_invocation_id) g: vec3<u32>) {
    let sw = pu(0u);
    let ow = pu(2u);
    let oh = pu(3u);
    if (g.x >= ow || g.y >= oh) {
        return;
    }
    let x = i32(g.x);
    let y = i32(g.y);
    let m = array<i32, 6>(bitcast<i32>(pu(4u)), bitcast<i32>(pu(5u)), bitcast<i32>(pu(6u)), bitcast<i32>(pu(7u)), bitcast<i32>(pu(8u)), bitcast<i32>(pu(9u)));
    let sx = u32(m[0] * x + m[1] * y + m[2]);
    let sy = u32(m[3] * x + m[4] * y + m[5]);
    let j = 3u * (sy * sw + sx);
    put(g.y * ow + g.x, vec3<f32>(src[j], src[j + 1u], src[j + 2u]));
}

// Bilinear resample through an affine (output px → base px). P: bw, bh, w, h, affine[6].
@compute @workgroup_size(16, 16)
fn sample_affine(@builtin(global_invocation_id) g: vec3<u32>) {
    let w = pu(2u);
    let h = pu(3u);
    if (g.x >= w || g.y >= h) {
        return;
    }
    let px = f32(g.x) + 0.5;
    let py = f32(g.y) + 0.5;
    let x = pf(4u) * px + pf(6u) * py + pf(8u);
    let y = pf(5u) * px + pf(7u) * py + pf(9u);
    put(g.y * w + g.x, sample_kind(pu(0u), pu(1u), x, y, pu(10u)));
}

// --- the lens / perspective warp (`lcc_pipeline::optics::Warp`), in oriented-source px.
// P layout: `layout::WARP` on the host, written into the prelude by `constants()` as `WP_<FIELD>` (offset) and
// `WP_<FIELD>_LEN` (words), `WP_N` the block's length. The host fills the block by the same table (`warp_params`), so
// nothing here types a word index. The first ten words (BASE_W, BASE_H, W, H, AFFINE) are also `sample_affine`'s.
// (The `field` binding: nodes × nodes EV values, row-major, from the frame's top-left corner to its bottom-right.)

// `FieldGain::ev_at`: the flat field's EV at normalised frame position `t`, bilinear between nodes, clamped.
fn field_ev(t: vec2<f32>) -> f32 {
    let nodes = pu(WP_FIELD_NODES);
    let n = f32(nodes - 1u);
    let x = clamp(t.x * n, 0.0, n);
    let y = clamp(t.y * n, 0.0, n);
    let x0 = min(u32(floor(x)), nodes - 2u);
    let y0 = min(u32(floor(y)), nodes - 2u);
    let fx = x - f32(x0);
    let fy = y - f32(y0);
    let i = y0 * nodes + x0;
    let top = field[i] + (field[i + 1u] - field[i]) * fx;
    let bottom = field[i + nodes] + (field[i + nodes + 1u] - field[i + nodes]) * fx;
    return top + (bottom - top) * fy;
}

fn centre() -> vec2<f32> {
    return vec2<f32>(pf(WP_FRAME_W) / 2.0, pf(WP_FRAME_H) / 2.0);
}

fn to_corrected(p: vec2<f32>) -> vec2<f32> {
    if (pu(WP_PERSP) == 0u) {
        return p;
    }
    let c = centre();
    let l = max(pf(WP_FRAME_W), pf(WP_FRAME_H)) / 2.0;
    let q = (p - c) / l;
    var wq = pf(WP_PERSP_INV + 6u) * q.x + pf(WP_PERSP_INV + 7u) * q.y + pf(WP_PERSP_INV + 8u);
    if (abs(wq) < 1e-30) {
        wq = 1e-30;
    }
    let x = (pf(WP_PERSP_INV) * q.x + pf(WP_PERSP_INV + 1u) * q.y + pf(WP_PERSP_INV + 2u)) / wq;
    let y = (pf(WP_PERSP_INV + 3u) * q.x + pf(WP_PERSP_INV + 4u) * q.y + pf(WP_PERSP_INV + 5u)) / wq;
    return c + vec2<f32>(x, y) * l;
}

fn embedded_warp(p: vec2<f32>, ch: u32) -> vec2<f32> {
    let w = pf(WP_FRAME_W);
    let h = pf(WP_FRAME_H);
    let cc = vec2<f32>(pf(WP_EMB_CX) * w, pf(WP_EMB_CY) * h);
    let m = max(pf(WP_EMB_R) * max(w, h), 1e-9);
    let o = WP_PLANES + WP_PLANE_STRIDE * min(ch, 2u);
    let d = (p - cc) / m;
    let r2 = d.x * d.x + d.y * d.y;
    let f = pf(o) + r2 * (pf(o + 1u) + r2 * (pf(o + 2u) + r2 * pf(o + 3u)));
    let kt0 = pf(o + 4u);
    let kt1 = pf(o + 5u);
    let sx = d.x * f + kt0 * 2.0 * d.x * d.y + kt1 * (r2 + 2.0 * d.x * d.x);
    let sy = d.y * f + kt1 * 2.0 * d.x * d.y + kt0 * (r2 + 2.0 * d.y * d.y);
    return cc + m * vec2<f32>(sx, sy);
}

fn corrected_to_source(p: vec2<f32>, ch: u32) -> vec2<f32> {
    let c = centre();
    let hd = max(sqrt(pf(WP_FRAME_W) * pf(WP_FRAME_W) + pf(WP_FRAME_H) * pf(WP_FRAME_H)) / 2.0, 1e-9);
    var q = p;
    let k1 = pf(WP_K1);
    if (k1 != 0.0) {
        let d = q - c;
        let r2 = (d.x * d.x + d.y * d.y) / (hd * hd);
        q = c + d * (1.0 + k1 * r2);
    }
    let ld = pf(WP_LENS_DIST);
    if (ld != 0.0 && pu(WP_EMBEDDED) != 0u) {
        let s = embedded_warp(q, ch);
        q = q + (s - q) * ld;
    }
    let k = pf(WP_CA + ch);
    if (k != 0.0) {
        q = c + (q - c) * (1.0 + k);
    }
    return q;
}

fn warp_gain(s: vec2<f32>) -> f32 {
    var g = 1.0;
    let stops = pf(WP_VIG_STOPS);
    let w = pf(WP_FRAME_W);
    let h = pf(WP_FRAME_H);
    if (stops != 0.0) {
        let hd = max(sqrt(w * w + h * h) / 2.0, 1e-9);
        let r = min(length(s - centre()) / hd, 1.5);
        g *= exp2(stops * pow(r, pf(WP_VIG_POWER)));
    }
    let lv = pf(WP_LENS_VIG);
    if (lv != 0.0 && pu(WP_VIGNETTE) != 0u) {
        let cc = vec2<f32>(pf(WP_VIG_CX) * w, pf(WP_VIG_CY) * h);
        let m = max(pf(WP_VIG_R) * max(w, h), 1e-9);
        let d = s - cc;
        let r2 = (d.x * d.x + d.y * d.y) / (m * m);
        var vg = 1.0;
        var rp = r2;
        for (var k = 0u; k < WP_VIG_K_LEN; k++) {
            vg += pf(WP_VIG_K + k) * rp;
            rp *= r2;
        }
        g *= 1.0 + (vg - 1.0) * lv;
    }
    if (pu(WP_FIELD) != 0u) {
        g *= exp2(pf(WP_FIELD_AMOUNT) * field_ev(vec2<f32>(s.x / w, s.y / h)));
    }
    return g;
}

@compute @workgroup_size(16, 16)
fn sample_warp(@builtin(global_invocation_id) g: vec3<u32>) {
    let w = pu(WP_W);
    let h = pu(WP_H);
    if (g.x >= w || g.y >= h) {
        return;
    }
    let bw = pu(WP_BASE_W);
    let bh = pu(WP_BASE_H);
    let px = f32(g.x) + 0.5;
    let py = f32(g.y) + 0.5;
    // (the affine's words are column-major: x's and y's terms alternate)
    let t = vec2<f32>(
        pf(WP_AFFINE) * px + pf(WP_AFFINE + 2u) * py + pf(WP_AFFINE + 4u),
        pf(WP_AFFINE + 1u) * px + pf(WP_AFFINE + 3u) * py + pf(WP_AFFINE + 5u),
    );
    let c = to_corrected(t);
    let s = corrected_to_source(c, 1u);
    let sx = pf(WP_SX);
    let sy = pf(WP_SY);
    // CPU reference coverage avoids an f32 rounding discontinuity at the edge.
    let word = g.y * ((w + 31u) / 32u) + g.x / 32u;
    if ((coverage[word] & (1u << (g.x % 32u))) == 0u) {
        put(g.y * w + g.x, vec3<f32>(BLANK_R, BLANK_G, BLANK_B));
        return;
    }
    var v = sample_kind(bw, bh, s.x * sx, s.y * sy, pu(WP_KIND));
    if (pu(WP_PER_CHANNEL) != 0u) {
        let qr = corrected_to_source(c, 0u);
        v.x = sample_kind(bw, bh, qr.x * sx, qr.y * sy, pu(WP_KIND)).x;
        let qb = corrected_to_source(c, 2u);
        v.z = sample_kind(bw, bh, qb.x * sx, qb.y * sy, pu(WP_KIND)).z;
    }
    if (pu(WP_GAIN) != 0u) {
        v = v * warp_gain(s);
    }
    put(g.y * w + g.x, v);
}
