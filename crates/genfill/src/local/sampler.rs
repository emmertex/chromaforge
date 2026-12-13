//! The arithmetic around FLUX.2 [klein]'s transformer, written from the Diffusers `Flux2KleinPipeline` and
//! `FlowMatchEulerDiscreteScheduler` (Apache-2.0; read as a reference): the step schedule, the 4-axis positions the
//! transformer reads, the 2 × 2 patches latents are packed in, the noise, and which tokens of a masked fill are kept.

/// Latent channels of the VAE (32), and of a packed token (32 × 2 × 2).
pub const VAE_CHANNELS: usize = 32;
pub const TOKEN_CHANNELS: usize = VAE_CHANNELS * 4;
/// Pixels per token side (8 × the VAE, × 2 for the patch).
pub const TOKEN_PX: usize = 16;
/// The time position of the first reference image (`scale + scale × i`, scale 10).
pub const REFERENCE_T: i64 = 10;

/// `mu` of the shifted schedule for `image_seq_len` tokens and `steps` steps (Diffusers' `compute_empirical_mu`).
pub fn empirical_mu(image_seq_len: usize, steps: usize) -> f64 {
    let (a1, b1) = (8.738_095_24e-05, 1.898_333_33);
    let (a2, b2) = (0.000_169_27, 0.456_666_66);
    let n = image_seq_len as f64;
    if image_seq_len > 4300 {
        return a2 * n + b2;
    }
    let m200 = a2 * n + b2;
    let m10 = a1 * n + b1;
    let a = (m200 - m10) / 190.0;
    let b = m200 - 200.0 * a;
    a * steps as f64 + b
}

/// The noise levels from 1 down to 0, `steps + 1` of them: `linspace(1, 1/steps, steps)` shifted exponentially by
/// [`empirical_mu`], then 0.
pub fn sigmas(steps: usize, image_seq_len: usize) -> Vec<f32> {
    let steps = steps.max(1);
    let mu = empirical_mu(image_seq_len, steps).exp();
    let mut out: Vec<f32> = (0..steps)
        .map(|i| {
            let t = if steps == 1 { 1.0 } else { 1.0 - (1.0 - 1.0 / steps as f64) * i as f64 / (steps - 1) as f64 };
            (mu / (mu + (1.0 / t - 1.0))) as f32
        })
        .collect();
    out.push(0.0);
    out
}

/// Positions `(t, h, w, 0)` of an `h × w` grid of image tokens, row-major.
pub fn image_ids(h: usize, w: usize, t: i64) -> Vec<i64> {
    let mut out = Vec::with_capacity(h * w * 4);
    for y in 0..h {
        for x in 0..w {
            out.extend_from_slice(&[t, y as i64, x as i64, 0]);
        }
    }
    out
}

/// Positions `(0, 0, 0, l)` of `len` text tokens.
pub fn text_ids(len: usize) -> Vec<i64> {
    (0..len).flat_map(|l| [0, 0, 0, l as i64]).collect()
}

/// `[c, h, w]` → `[c × 4, h / 2, w / 2]`: channel `c·4 + dy·2 + dx` holds pixel `(2y + dy, 2x + dx)` of channel `c`.
pub fn patchify(lat: &[f32], c: usize, h: usize, w: usize) -> Option<Vec<f32>> {
    if lat.len() != c.checked_mul(h)?.checked_mul(w)? || !h.is_multiple_of(2) || !w.is_multiple_of(2) {
        return None;
    }
    let (h2, w2) = (h / 2, w / 2);
    let mut out = vec![0.0; lat.len()];
    for ch in 0..c {
        for dy in 0..2 {
            for dx in 0..2 {
                let o = ch * 4 + dy * 2 + dx;
                for y in 0..h2 {
                    for x in 0..w2 {
                        let v = *lat.get(ch * h * w + (2 * y + dy) * w + 2 * x + dx)?;
                        *out.get_mut(o * h2 * w2 + y * w2 + x)? = v;
                    }
                }
            }
        }
    }
    Some(out)
}

/// The inverse of [`patchify`]: `[c × 4, h, w]` → `[c, 2h, 2w]`.
pub fn unpatchify(lat: &[f32], c4: usize, h: usize, w: usize) -> Option<Vec<f32>> {
    if lat.len() != c4.checked_mul(h)?.checked_mul(w)? || !c4.is_multiple_of(4) {
        return None;
    }
    let (c, h2, w2) = (c4 / 4, h * 2, w * 2);
    let mut out = vec![0.0; lat.len()];
    for ch in 0..c {
        for dy in 0..2 {
            for dx in 0..2 {
                let o = ch * 4 + dy * 2 + dx;
                for y in 0..h {
                    for x in 0..w {
                        let v = *lat.get(o * h * w + y * w + x)?;
                        *out.get_mut(ch * h2 * w2 + (2 * y + dy) * w2 + 2 * x + dx)? = v;
                    }
                }
            }
        }
    }
    Some(out)
}

/// `[c, h, w]` → `[h × w, c]` (one row per token).
pub fn pack(lat: &[f32], c: usize, n: usize) -> Option<Vec<f32>> {
    if lat.len() != c.checked_mul(n)? {
        return None;
    }
    let mut out = vec![0.0; lat.len()];
    for ch in 0..c {
        for i in 0..n {
            *out.get_mut(i * c + ch)? = *lat.get(ch * n + i)?;
        }
    }
    Some(out)
}

/// `[n, c]` → `[c, n]`, the inverse of [`pack`].
pub fn unpack(tokens: &[f32], c: usize, n: usize) -> Option<Vec<f32>> {
    if tokens.len() != c.checked_mul(n)? {
        return None;
    }
    let mut out = vec![0.0; tokens.len()];
    for i in 0..n {
        for ch in 0..c {
            *out.get_mut(ch * n + i)? = *tokens.get(i * c + ch)?;
        }
    }
    Some(out)
}

/// Standard normal noise from `seed` (SplitMix64, Box–Muller): the same seed gives the same noise everywhere.
pub fn noise(seed: u64, n: usize) -> Vec<f32> {
    let mut s = seed;
    let mut next = move || {
        s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = s;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };
    let mut out = Vec::with_capacity(n + 1);
    while out.len() < n {
        // (0, 1]: never ln(0)
        let u1 = ((next() >> 11) as f64 + 1.0) / (1u64 << 53) as f64;
        let u2 = (next() >> 11) as f64 / (1u64 << 53) as f64;
        let r = (-2.0 * u1.ln()).sqrt();
        let a = std::f64::consts::TAU * u2;
        out.push((r * a.cos()) as f32);
        out.push((r * a.sin()) as f32);
    }
    out.truncate(n);
    out
}

/// Which tokens of a `tw × th` grid keep the photo (`true`) rather than being generated: a token is kept when no masked
/// pixel (`mask >= 128`, `w × h`) lies in it or the ring of tokens around it, so the generated area has a token of
/// room around the selection for the blend.
pub fn kept_tokens(mask: &[u8], w: usize, h: usize, tw: usize, th: usize) -> Vec<bool> {
    let mut hit = vec![false; tw * th];
    if tw == 0 || th == 0 {
        return hit;
    }
    for y in 0..h {
        for x in 0..w {
            if mask.get(y * w + x).is_some_and(|&m| m >= 128) {
                let (tx, ty) = ((x * tw / w.max(1)).min(tw - 1), (y * th / h.max(1)).min(th - 1));
                if let Some(c) = hit.get_mut(ty * tw + tx) {
                    *c = true;
                }
            }
        }
    }
    let mut keep = vec![true; tw * th];
    for ty in 0..th {
        for tx in 0..tw {
            if hit.get(ty * tw + tx) != Some(&true) {
                continue;
            }
            for yy in ty.saturating_sub(1)..(ty + 2).min(th) {
                for xx in tx.saturating_sub(1)..(tx + 2).min(tw) {
                    if let Some(k) = keep.get_mut(yy * tw + xx) {
                        *k = false;
                    }
                }
            }
        }
    }
    keep
}

/// One Euler step of the flow from `sigma` to `next` with velocity `v`, then the kept tokens put back on the photo's
/// own path at `next` (`(1 − σ)·x₀ + σ·ε`), so the result keeps the photo outside the selection and the model fills the
/// rest to fit it.
pub fn step(x: &mut [f32], v: &[f32], sigma: f32, next: f32, keep: &[bool], x0: &[f32], eps: &[f32], c: usize) {
    let dt = next - sigma;
    for (xi, vi) in x.iter_mut().zip(v) {
        *xi += dt * vi;
    }
    for (t, k) in keep.iter().enumerate() {
        if !k {
            continue;
        }
        let (a, b) = (t * c, (t + 1) * c);
        if let (Some(xs), Some(x0s), Some(es)) = (x.get_mut(a..b), x0.get(a..b), eps.get(a..b)) {
            for ((xi, o), e) in xs.iter_mut().zip(x0s).zip(es) {
                *xi = (1.0 - next) * o + next * e;
            }
        }
    }
}
