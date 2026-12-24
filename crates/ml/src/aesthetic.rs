//! AI aesthetic score (issue #488): how good a photo looks, 1..10, from its CLIP image embedding.
//!
//! The score is a linear head on the photo's unit-length embedding — `1 + 9 · sigmoid(w · e + b)` — so once a photo
//! is indexed for semantic search its score costs one dot product, and no second model is downloaded.
//!
//! Two kinds of head:
//! - **Prompts** ([`Head::from_prompts`]): zero-shot, the way CLIP compares a photo with captions. Each pair of
//!   opposite captions ([`PROMPTS`], "a photo of a beautiful photo" / "a photo of an ugly photo", …) is embedded by the text tower; the
//!   head is the mean good caption minus the mean bad caption, times CLIP's logit scale ([`LOGIT_SCALE`]), so
//!   `sigmoid(w · e)` is the two-way softmax CLIP would give the pair. Needs nothing but the model. The idea of
//!   scoring with antonym prompts is from CLIP-IQA (Wang, Chan & Loy, AAAI 2023), read as a reference; no code or
//!   weights from it are used.
//! - **Fitted** ([`fit`]): fitted to the user's own taste — their star ratings and rejects — by ridge regression in
//!   logit space, pulled towards the prompts head so a few dozen ratings already help and a few thousand dominate.
//!   The regularisation is chosen on photos held out of the fit, and the fit is measured on them (rank correlation
//!   with the ratings, mean error), next to the prompts head's own correlation, so the user can see whether it helped.
//!   Plain Rust (Cholesky in `f64`): no training framework, no photos kept, only the numbers.
//!
//! Hostile inputs (a head file, odd embeddings) are errors or `None`, never a panic.

use serde::{Deserialize, Serialize};

/// The head file's format version.
pub const HEAD_VERSION: u32 = 1;
/// The largest head file read (bytes).
pub const MAX_HEAD_BYTES: u64 = 1024 * 1024;
/// The largest embedding a head may take (the embedding models' own limit).
pub use crate::manifest::MAX_EMBED_DIM;
/// CLIP's learned logit scale (`exp(4.6052) = 100`), used to turn caption similarities into the prompts head.
pub const LOGIT_SCALE: f32 = 100.0;
/// The lowest and highest score.
pub const MIN_SCORE: f32 = 1.0;
pub const MAX_SCORE: f32 = 10.0;
/// The fewest rated photos [`fit`] takes (it holds one in five out to measure itself).
pub const MIN_FIT_PHOTOS: usize = 20;
/// The most rated photos [`fit`] reads (a deterministic sample beyond: the fit costs `n · dim²`).
pub const MAX_FIT_PHOTOS: usize = 20_000;

/// Opposite caption pairs for the prompts head: (good, bad). Several pairs, so no one wording decides.
///
/// Each caption is written in the form the text tower embeds it in: it starts with
/// [`crate::tags::PHOTO_PROMPT_PREFIX`], which the CLIP encoder leaves alone (its search-query wrapper would otherwise
/// write "a photo of " in front of "a beautiful photo", and the head would be built from captions other than the ones
/// written here). A test pins that no caption is rewritten on its way to the encoder.
pub const PROMPTS: &[(&str, &str)] = &[
    ("a photo of a beautiful photo", "a photo of an ugly photo"),
    ("a photo of a stunning, well composed photograph", "a photo of a dull, badly composed photograph"),
    ("a photo of a professional photo with great lighting", "a photo of an amateur snapshot with poor lighting"),
    ("a photo of an award-winning photograph", "a photo of a forgettable, boring photograph"),
    ("a photo of a sharp, well exposed, striking image", "a photo of a blurry, badly exposed, messy image"),
];

/// Where a head came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Origin {
    /// Zero-shot from caption pairs ([`Head::from_prompts`]).
    Prompts,
    /// Fitted to the user's ratings ([`fit`]).
    Fitted,
}

impl Origin {
    pub fn as_str(self) -> &'static str {
        match self {
            Origin::Prompts => "prompts",
            Origin::Fitted => "fitted",
        }
    }
}

/// How a fit went, measured on rated photos held out of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct FitReport {
    /// Rated photos the head was fitted on.
    pub photos: usize,
    /// Rated photos held out to measure it.
    pub holdout_photos: usize,
    /// Spearman rank correlation of the fitted head's scores with the held-out ratings (-1..1, 1 is perfect).
    pub holdout_spearman: f32,
    /// The same for the head it started from (the prompts head), so the gain is visible.
    pub prior_spearman: f32,
    /// Mean absolute error of the fitted scores on the held-out photos, in score points (1..10 scale).
    pub holdout_mae: f32,
    /// The ridge strength chosen.
    pub l2: f32,
}

/// A linear aesthetic head for one embedding model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Head {
    pub version: u32,
    /// The embedding model, by its cache tag (`<id>@<sha256-prefix>`): a head only fits the exact weights it was made with.
    pub embedder: String,
    pub embed_dim: u32,
    pub origin: Origin,
    pub weights: Vec<f32>,
    pub bias: f32,
    /// What it was made from (shown in the status).
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub report: Option<FitReport>,
}

fn sigmoid(z: f32) -> f32 {
    1.0 / (1.0 + (-z).exp())
}

fn logit_to_score(z: f32) -> f32 {
    (MIN_SCORE + (MAX_SCORE - MIN_SCORE) * sigmoid(z)).clamp(MIN_SCORE, MAX_SCORE)
}

/// A rating target on the 1..10 scale as a logit (squeezed off the ends so 1 and 10 stay finite).
fn score_to_logit(t: f32) -> f32 {
    let y = ((t - MIN_SCORE) / (MAX_SCORE - MIN_SCORE)).clamp(0.03, 0.97);
    (y / (1.0 - y)).ln()
}

fn unit(v: &[f32]) -> Option<Vec<f32>> {
    let n = v.iter().map(|x| f64::from(*x) * f64::from(*x)).sum::<f64>().sqrt();
    if !n.is_finite() || n <= 1e-12 || v.iter().any(|x| !x.is_finite()) {
        return None;
    }
    Some(v.iter().map(|x| (f64::from(*x) / n) as f32).collect())
}

impl Head {
    /// The zero-shot head from caption embeddings: `good[i]` and `bad[i]` are one pair's text embeddings (any length;
    /// each is made unit length).
    pub fn from_prompts(embedder: &str, good: &[Vec<f32>], bad: &[Vec<f32>]) -> Result<Head, String> {
        if good.is_empty() || good.len() != bad.len() {
            return Err(format!("prompt pairs don't match ({} good, {} bad)", good.len(), bad.len()));
        }
        let dim = good.first().map_or(0, Vec::len);
        if dim == 0 || dim > MAX_EMBED_DIM {
            return Err(format!("prompt embeddings are {dim}-dimensional"));
        }
        let mut w = vec![0.0f64; dim];
        for (g, b) in good.iter().zip(bad) {
            if g.len() != dim || b.len() != dim {
                return Err("prompt embeddings differ in length".into());
            }
            let g = unit(g).ok_or("a prompt embedding is zero or not a number")?;
            let b = unit(b).ok_or("a prompt embedding is zero or not a number")?;
            for ((wi, gi), bi) in w.iter_mut().zip(&g).zip(&b) {
                *wi += f64::from(*gi) - f64::from(*bi);
            }
        }
        let pairs = good.len() as f64;
        let weights: Vec<f32> = w.iter().map(|x| (x / pairs * f64::from(LOGIT_SCALE)) as f32).collect();
        let head = Head {
            version: HEAD_VERSION,
            embedder: embedder.to_string(),
            embed_dim: dim as u32,
            origin: Origin::Prompts,
            weights,
            bias: 0.0,
            source: format!("{} caption pairs (zero-shot)", good.len()),
            report: None,
        };
        head.validate()?;
        Ok(head)
    }

    /// Read a head file (size-capped by the caller via [`MAX_HEAD_BYTES`]).
    pub fn from_json(bytes: &[u8]) -> Result<Head, String> {
        if bytes.len() as u64 > MAX_HEAD_BYTES {
            return Err(format!("aesthetic head file is {} bytes (at most {MAX_HEAD_BYTES})", bytes.len()));
        }
        let head: Head = serde_json::from_slice(bytes).map_err(|e| format!("aesthetic head file is not valid: {e}"))?;
        head.validate()?;
        Ok(head)
    }

    pub fn to_json(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec_pretty(self).map_err(|e| e.to_string())
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.version != HEAD_VERSION {
            return Err(format!("aesthetic head version {} is not supported (this build reads {HEAD_VERSION})", self.version));
        }
        let dim = self.embed_dim as usize;
        if dim == 0 || dim > MAX_EMBED_DIM {
            return Err(format!("aesthetic head is {dim}-dimensional"));
        }
        if self.weights.len() != dim {
            return Err(format!("aesthetic head has {} weights for {dim} dimensions", self.weights.len()));
        }
        if self.weights.iter().any(|w| !w.is_finite()) || !self.bias.is_finite() {
            return Err("aesthetic head has a weight that is not a number".into());
        }
        if self.embedder.is_empty() {
            return Err("aesthetic head names no embedding model".into());
        }
        Ok(())
    }

    /// The raw logit for a unit-length embedding; `None` when it doesn't fit the head or isn't finite.
    pub fn logit(&self, e: &[f32]) -> Option<f32> {
        if e.len() != self.weights.len() {
            return None;
        }
        let z: f64 = self.weights.iter().zip(e).map(|(w, x)| f64::from(*w) * f64::from(*x)).sum::<f64>() + f64::from(self.bias);
        let z = z as f32;
        z.is_finite().then_some(z)
    }

    /// The score 1..10 of a unit-length embedding (as the embedding store keeps them).
    pub fn score(&self, e: &[f32]) -> Option<f32> {
        self.logit(e).map(logit_to_score)
    }
}

/// One rated photo for [`fit`]: its embedding and its rating on the 1..10 scale.
#[derive(Debug, Clone, PartialEq)]
pub struct Example {
    /// Stable id (the photo id): decides which photos are held out.
    pub group: u64,
    pub embedding: Vec<f32>,
    pub target: f32,
}

/// The 1..10 target of a photo's rating: stars 1..5 → 2..10, a reject → 1; `None` when it says nothing.
pub fn rating_target(stars: u8, rejected: bool) -> Option<f32> {
    if rejected {
        return Some(MIN_SCORE);
    }
    match stars {
        1..=5 => Some(f32::from(stars) * 2.0),
        _ => None,
    }
}

/// splitmix64 finaliser: which examples are held out, independent of their order.
fn mix(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn held_out(group: u64) -> bool {
    mix(group ^ 0x0488).is_multiple_of(5)
}

/// Average ranks (ties share the mean rank).
fn ranks(v: &[f32]) -> Vec<f64> {
    let mut idx: Vec<usize> = (0..v.len()).collect();
    idx.sort_by(|&a, &b| v.get(a).copied().unwrap_or(0.0).total_cmp(&v.get(b).copied().unwrap_or(0.0)));
    let mut out = vec![0.0; v.len()];
    let mut i = 0;
    while i < idx.len() {
        let vi = idx.get(i).and_then(|&k| v.get(k)).copied().unwrap_or(0.0);
        let mut j = i + 1;
        while j < idx.len() && idx.get(j).and_then(|&k| v.get(k)).copied().unwrap_or(0.0) == vi {
            j += 1;
        }
        let mean = (i + j - 1) as f64 / 2.0;
        for k in i..j {
            if let Some(slot) = idx.get(k).and_then(|&o| out.get_mut(o)) {
                *slot = mean;
            }
        }
        i = j;
    }
    out
}

/// Spearman rank correlation of `a` and `b` (0 when either is constant or they are too short).
pub fn spearman(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.len() < 2 {
        return 0.0;
    }
    let (ra, rb) = (ranks(a), ranks(b));
    let n = ra.len() as f64;
    let (ma, mb) = (ra.iter().sum::<f64>() / n, rb.iter().sum::<f64>() / n);
    let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
    for (x, y) in ra.iter().zip(&rb) {
        cov += (x - ma) * (y - mb);
        va += (x - ma) * (x - ma);
        vb += (y - mb) * (y - mb);
    }
    if va <= 0.0 || vb <= 0.0 {
        return 0.0;
    }
    (cov / (va.sqrt() * vb.sqrt())) as f32
}

/// The centred Gram matrix and moments of a set of rows, so several ridge strengths can be solved from one pass.
struct Moments {
    dim: usize,
    n: usize,
    mean_x: Vec<f64>,
    mean_y: f64,
    /// `Xcᵀ Xc` (row-major `dim × dim`).
    xtx: Vec<f64>,
    /// `Xcᵀ y`.
    xty: Vec<f64>,
}

fn moments(rows: &[(&[f32], f32)], dim: usize, cancelled: &dyn Fn() -> bool) -> Option<Moments> {
    let n = rows.len();
    if n == 0 {
        return None;
    }
    let mut mean_x = vec![0.0f64; dim];
    let mut mean_y = 0.0;
    for (x, y) in rows {
        for (m, v) in mean_x.iter_mut().zip(x.iter()) {
            *m += f64::from(*v);
        }
        mean_y += f64::from(*y);
    }
    let nf = n as f64;
    mean_x.iter_mut().for_each(|m| *m /= nf);
    mean_y /= nf;
    let mut xtx = vec![0.0f64; dim * dim];
    let mut xty = vec![0.0f64; dim];
    let mut xc = vec![0.0f64; dim];
    for (k, (x, y)) in rows.iter().enumerate() {
        if k % 256 == 0 && cancelled() {
            return None;
        }
        for ((c, v), m) in xc.iter_mut().zip(x.iter()).zip(&mean_x) {
            *c = f64::from(*v) - m;
        }
        let yc = f64::from(*y) - mean_y;
        for (i, ci) in xc.iter().enumerate() {
            if let Some(t) = xty.get_mut(i) {
                *t += ci * yc;
            }
            // the upper triangle only; mirrored below
            let Some(row) = xtx.get_mut(i * dim + i..(i + 1) * dim) else { continue };
            for (r, cj) in row.iter_mut().zip(xc.get(i..).unwrap_or(&[])) {
                *r += ci * cj;
            }
        }
    }
    for i in 0..dim {
        for j in 0..i {
            if let Some(v) = xtx.get(j * dim + i).copied()
                && let Some(slot) = xtx.get_mut(i * dim + j)
            {
                *slot = v;
            }
        }
    }
    Some(Moments { dim, n, mean_x, mean_y, xtx, xty })
}

/// Solve `A x = b` for symmetric positive-definite `A` (row-major `n × n`) by Cholesky; `None` when it isn't.
fn cholesky_solve(a: &[f64], b: &[f64], n: usize) -> Option<Vec<f64>> {
    let mut l = vec![0.0f64; n * n];
    for i in 0..n {
        for j in 0..=i {
            let mut s = *a.get(i * n + j)?;
            for k in 0..j {
                s -= l.get(i * n + k)? * l.get(j * n + k)?;
            }
            if i == j {
                if !s.is_finite() || s <= 0.0 {
                    return None;
                }
                *l.get_mut(i * n + i)? = s.sqrt();
            } else {
                let d = *l.get(j * n + j)?;
                *l.get_mut(i * n + j)? = s / d;
            }
        }
    }
    let mut y = vec![0.0f64; n];
    for i in 0..n {
        let mut s = *b.get(i)?;
        for k in 0..i {
            s -= l.get(i * n + k)? * y.get(k)?;
        }
        *y.get_mut(i)? = s / l.get(i * n + i)?;
    }
    let mut x = vec![0.0f64; n];
    for i in (0..n).rev() {
        let mut s = *y.get(i)?;
        for k in i + 1..n {
            s -= l.get(k * n + i)? * x.get(k)?;
        }
        *x.get_mut(i)? = s / l.get(i * n + i)?;
    }
    x.iter().all(|v| v.is_finite()).then_some(x)
}

/// Ridge towards `prior`: minimise `Σ (w·xc − yc)² + λ·n·‖w − w0‖²`; the bias puts the mean right.
fn ridge(m: &Moments, prior: &[f64], l2: f64) -> Option<(Vec<f64>, f64)> {
    let d = m.dim;
    let lam = l2 * m.n as f64;
    let mut a = m.xtx.clone();
    let mut b = m.xty.clone();
    for i in 0..d {
        *a.get_mut(i * d + i)? += lam;
        *b.get_mut(i)? += lam * prior.get(i)?;
    }
    let w = cholesky_solve(&a, &b, d)?;
    let bias = m.mean_y - w.iter().zip(&m.mean_x).map(|(wi, mi)| wi * mi).sum::<f64>();
    Some((w, bias))
}

/// Ridge strengths tried (per photo; unit-length embeddings).
const L2_GRID: &[f64] = &[1e-4, 3e-4, 1e-3, 3e-3, 1e-2, 3e-2, 1e-1];

/// Fit a head to rated photos, starting from (and pulled towards) `prior` — the prompts head of the same model.
/// `cancelled` is polled while the Gram matrix is built. Embeddings are made unit length; odd ones are skipped.
pub fn fit(examples: &[Example], prior: &Head, source: &str, cancelled: &dyn Fn() -> bool) -> Result<Head, String> {
    prior.validate()?;
    let dim = prior.embed_dim as usize;
    let mut clean: Vec<(u64, Vec<f32>, f32)> = examples
        .iter()
        .filter(|e| e.embedding.len() == dim && e.target.is_finite())
        .filter_map(|e| unit(&e.embedding).map(|u| (e.group, u, e.target.clamp(MIN_SCORE, MAX_SCORE))))
        .collect();
    if clean.len() > MAX_FIT_PHOTOS {
        clean.sort_by_key(|(g, _, _)| mix(*g));
        clean.truncate(MAX_FIT_PHOTOS);
    }
    if clean.len() < MIN_FIT_PHOTOS {
        return Err(format!("{} rated photos are indexed; fitting needs at least {MIN_FIT_PHOTOS}", clean.len()));
    }
    let first = clean.first().map_or(0.0, |c| c.2);
    if clean.iter().all(|c| (c.2 - first).abs() < 1e-6) {
        return Err("every rated photo has the same rating; fitting needs photos rated differently".into());
    }
    let (hold, train): (Vec<_>, Vec<_>) = clean.iter().partition(|(g, _, _)| held_out(*g));
    let (hold, train) = if hold.len() < 4 || train.len() < 8 {
        // a tiny or unlucky split: hold out every fifth by position instead
        let (h, t): (Vec<_>, Vec<_>) = clean.iter().enumerate().partition(|(i, _)| i % 5 == 0);
        (h.into_iter().map(|(_, e)| e).collect::<Vec<_>>(), t.into_iter().map(|(_, e)| e).collect::<Vec<_>>())
    } else {
        (hold, train)
    };
    let prior_w: Vec<f64> = prior.weights.iter().map(|w| f64::from(*w)).collect();
    let rows = |set: &[&(u64, Vec<f32>, f32)]| -> Vec<(Vec<f32>, f32)> { set.iter().map(|(_, e, t)| (e.clone(), score_to_logit(*t))).collect() };
    let train_rows = rows(&train);
    let train_refs: Vec<(&[f32], f32)> = train_rows.iter().map(|(e, y)| (e.as_slice(), *y)).collect();
    let m = moments(&train_refs, dim, cancelled).ok_or("the fit was cancelled")?;

    let hold_targets: Vec<f32> = hold.iter().map(|(_, _, t)| *t).collect();
    let score_with = |w: &[f64], b: f64, e: &[f32]| -> f32 {
        let z = w.iter().zip(e).map(|(wi, x)| wi * f64::from(*x)).sum::<f64>() + b;
        logit_to_score(z as f32)
    };
    let prior_scores: Vec<f32> = hold.iter().map(|(_, e, _)| prior.score(e).unwrap_or(5.5)).collect();
    let prior_spearman = spearman(&prior_scores, &hold_targets);

    let mut best: Option<(f64, f64, f32, f32)> = None; // (l2, mse, spearman, mae)
    for &l2 in L2_GRID {
        if cancelled() {
            return Err("the fit was cancelled".into());
        }
        let Some((w, b)) = ridge(&m, &prior_w, l2) else { continue };
        let scores: Vec<f32> = hold.iter().map(|(_, e, _)| score_with(&w, b, e)).collect();
        let mse = scores.iter().zip(&hold_targets).map(|(s, t)| f64::from((s - t) * (s - t))).sum::<f64>() / scores.len().max(1) as f64;
        let mae = scores.iter().zip(&hold_targets).map(|(s, t)| (s - t).abs()).sum::<f32>() / scores.len().max(1) as f32;
        if best.is_none_or(|(_, bm, _, _)| mse < bm) {
            best = Some((l2, mse, spearman(&scores, &hold_targets), mae));
        }
    }
    let (l2, _, holdout_spearman, holdout_mae) = best.ok_or("the fit did not converge on these photos")?;

    // the chosen strength, refitted on every rated photo
    let all_rows = rows(&clean.iter().collect::<Vec<_>>());
    let all_refs: Vec<(&[f32], f32)> = all_rows.iter().map(|(e, y)| (e.as_slice(), *y)).collect();
    let m_all = moments(&all_refs, dim, cancelled).ok_or("the fit was cancelled")?;
    let (w, b) = ridge(&m_all, &prior_w, l2).ok_or("the fit did not converge on these photos")?;
    let head = Head {
        version: HEAD_VERSION,
        embedder: prior.embedder.clone(),
        embed_dim: prior.embed_dim,
        origin: Origin::Fitted,
        weights: w.iter().map(|x| *x as f32).collect(),
        bias: b as f32,
        source: source.to_string(),
        report: Some(FitReport { photos: train.len(), holdout_photos: hold.len(), holdout_spearman, prior_spearman, holdout_mae, l2: l2 as f32 }),
    };
    head.validate()?;
    Ok(head)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toy(dim: usize, seed: u64) -> Vec<f32> {
        (0..dim).map(|i| ((mix(seed.wrapping_mul(131).wrapping_add(i as u64)) % 2001) as f32 / 1000.0) - 1.0).collect()
    }

    fn prompts_head(dim: usize) -> Head {
        let good: Vec<Vec<f32>> = (0..3).map(|k| toy(dim, 10 + k)).collect();
        let bad: Vec<Vec<f32>> = (0..3).map(|k| toy(dim, 20 + k)).collect();
        Head::from_prompts("toy@0", &good, &bad).unwrap()
    }

    #[test]
    fn prompts_head_prefers_the_good_captions() {
        let good = vec![vec![1.0, 0.0, 0.0], vec![0.9, 0.1, 0.0]];
        let bad = vec![vec![0.0, 1.0, 0.0], vec![0.1, 0.9, 0.0]];
        let h = Head::from_prompts("toy@0", &good, &bad).unwrap();
        let near_good = h.score(&[1.0, 0.0, 0.0]).unwrap();
        let near_bad = h.score(&[0.0, 1.0, 0.0]).unwrap();
        let neutral = h.score(&[0.0, 0.0, 1.0]).unwrap();
        assert!(near_good > neutral && neutral > near_bad, "{near_good} {neutral} {near_bad}");
        assert!((neutral - 5.5).abs() < 1e-4, "orthogonal to both is the middle: {neutral}");
        assert!((MIN_SCORE..=MAX_SCORE).contains(&near_good) && (MIN_SCORE..=MAX_SCORE).contains(&near_bad));
    }

    #[test]
    fn head_round_trips_through_json() {
        let h = prompts_head(16);
        let back = Head::from_json(&h.to_json().unwrap()).unwrap();
        assert_eq!(back, h);
    }

    #[test]
    fn rating_targets() {
        assert_eq!(rating_target(0, false), None);
        assert_eq!(rating_target(3, false), Some(6.0));
        assert_eq!(rating_target(5, false), Some(10.0));
        assert_eq!(rating_target(4, true), Some(1.0));
        assert_eq!(rating_target(9, false), None);
    }

    #[test]
    fn spearman_basics() {
        assert!((spearman(&[1.0, 2.0, 3.0, 4.0], &[10.0, 20.0, 30.0, 40.0]) - 1.0).abs() < 1e-6);
        assert!((spearman(&[1.0, 2.0, 3.0, 4.0], &[4.0, 3.0, 2.0, 1.0]) + 1.0).abs() < 1e-6);
        assert_eq!(spearman(&[1.0, 1.0, 1.0], &[1.0, 2.0, 3.0]), 0.0);
        assert_eq!(spearman(&[1.0], &[1.0]), 0.0);
        assert_eq!(spearman(&[1.0, 2.0], &[1.0]), 0.0);
    }

    #[test]
    fn cholesky_solves_a_small_system() {
        let a = [4.0, 2.0, 2.0, 3.0];
        let x = cholesky_solve(&a, &[2.0, 1.0], 2).unwrap();
        assert!((4.0 * x[0] + 2.0 * x[1] - 2.0).abs() < 1e-9 && (2.0 * x[0] + 3.0 * x[1] - 1.0).abs() < 1e-9);
        assert!(cholesky_solve(&[0.0, 0.0, 0.0, 0.0], &[1.0, 1.0], 2).is_none(), "singular is None");
        assert!(cholesky_solve(&[1.0], &[1.0, 2.0], 2).is_none(), "short input is None");
    }

    /// Ratings that follow a hidden direction the prompts head doesn't know: the fit must find it.
    #[test]
    fn fitting_learns_the_users_taste() {
        let dim = 24;
        let prior = prompts_head(dim);
        let taste = toy(dim, 999);
        let examples: Vec<Example> = (0..400u64)
            .map(|g| {
                let e = unit(&toy(dim, 5000 + g)).unwrap();
                let z: f32 = e.iter().zip(&taste).map(|(a, b)| a * b).sum();
                let stars = (3.0 + z * 2.5).round().clamp(1.0, 5.0) as u8;
                Example { group: g, embedding: e, target: rating_target(stars, false).unwrap() }
            })
            .collect();
        let head = fit(&examples, &prior, "toy ratings", &|| false).unwrap();
        let r = head.report.clone().unwrap();
        assert_eq!(head.origin, Origin::Fitted);
        assert_eq!(r.photos + r.holdout_photos, 400);
        assert!(r.holdout_spearman > 0.6, "fitted head ranks held-out photos like the ratings: {r:?}");
        assert!(r.holdout_spearman > r.prior_spearman + 0.3, "and better than the prompts head: {r:?}");
        let s = examples.iter().filter_map(|e| head.score(&e.embedding)).collect::<Vec<_>>();
        assert!(s.iter().all(|v| (MIN_SCORE..=MAX_SCORE).contains(v)));
    }

    #[test]
    fn fitting_refuses_what_it_cant_learn_from() {
        let dim = 8;
        let prior = prompts_head(dim);
        let few: Vec<Example> = (0..5).map(|g| Example { group: g, embedding: toy(dim, g), target: 6.0 }).collect();
        assert!(fit(&few, &prior, "", &|| false).is_err());
        let same: Vec<Example> = (0..50).map(|g| Example { group: g, embedding: toy(dim, g), target: 6.0 }).collect();
        assert!(fit(&same, &prior, "", &|| false).unwrap_err().contains("same rating"));
        let varied: Vec<Example> = (0..50).map(|g| Example { group: g, embedding: toy(dim, g), target: (g % 5 + 1) as f32 * 2.0 }).collect();
        assert!(fit(&varied, &prior, "", &|| true).unwrap_err().contains("cancelled"));
    }

    /// `json` padded with trailing whitespace (which JSON ignores) to exactly `len` bytes.
    fn padded_to(json: &[u8], len: usize) -> Vec<u8> {
        let mut v = json.to_vec();
        assert!(v.len() <= len);
        v.resize(len, b' ');
        v
    }

    /// The size cap is on the bytes read: a valid head padded to exactly the cap loads, one byte more is refused for
    /// its size (not for failing to parse, which all-blank padding would also do).
    #[test]
    fn the_head_file_size_cap_is_inclusive() {
        let json = prompts_head(8).to_json().unwrap();
        let cap = MAX_HEAD_BYTES as usize;
        assert!(Head::from_json(&padded_to(&json, cap)).is_ok());
        let over = Head::from_json(&padded_to(&json, cap + 1)).unwrap_err();
        assert!(over.contains("at most"), "{over}");
    }

    #[test]
    fn the_embedding_dimension_cap_is_inclusive() {
        let mut h = Head {
            version: HEAD_VERSION,
            embedder: "x".into(),
            embed_dim: MAX_EMBED_DIM as u32,
            origin: Origin::Prompts,
            weights: vec![0.0; MAX_EMBED_DIM],
            bias: 0.0,
            source: String::new(),
            report: None,
        };
        assert!(h.validate().is_ok());
        // the largest head still fits the file size cap
        assert!(h.to_json().unwrap().len() as u64 <= MAX_HEAD_BYTES);
        h.embed_dim += 1;
        h.weights.push(0.0);
        assert!(h.validate().is_err());
    }

    /// The captions the head is built from reach the encoder as written (see [`PROMPTS`]).
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn the_prompt_captions_are_not_rewritten_on_their_way_to_the_encoder() {
        for (good, bad) in PROMPTS {
            for caption in [good, bad] {
                assert_eq!(crate::clip::prompt_variants(caption), vec![(*caption).to_string()], "{caption}");
            }
        }
    }

    #[test]
    fn hostile_heads_and_inputs_are_errors() {
        let h = prompts_head(8);
        assert_eq!(h.score(&[0.0; 3]), None, "wrong length");
        assert_eq!(h.score(&[f32::NAN; 8]), None, "not a number");
        for bad in [
            &b"not json"[..],
            br#"{"version":1,"embedder":"x","embedDim":2,"origin":"prompts","weights":[1.0],"bias":0}"#,
            br#"{"version":9,"embedder":"x","embedDim":1,"origin":"prompts","weights":[1.0],"bias":0}"#,
            br#"{"version":1,"embedder":"","embedDim":1,"origin":"prompts","weights":[1.0],"bias":0}"#,
            br#"{"version":1,"embedder":"x","embedDim":0,"origin":"prompts","weights":[],"bias":0}"#,
            br#"{"version":1,"embedder":"x","embedDim":99999,"origin":"prompts","weights":[],"bias":0}"#,
            br#"{"version":1,"embedder":"x","embedDim":1,"origin":"other","weights":[1.0],"bias":0}"#,
        ] {
            assert!(Head::from_json(bad).is_err(), "{}", String::from_utf8_lossy(bad));
        }
        assert!(Head::from_prompts("x", &[], &[]).is_err());
        assert!(Head::from_prompts("x", &[vec![1.0]], &[]).is_err());
        assert!(Head::from_prompts("x", &[vec![0.0, 0.0]], &[vec![1.0, 0.0]]).is_err());
        assert!(Head::from_prompts("x", &[vec![1.0, 0.0]], &[vec![1.0]]).is_err());
        assert!(Head::from_prompts("x", &[vec![f32::INFINITY]], &[vec![1.0]]).is_err());
        let odd: Vec<Example> =
            (0..40).map(|g| Example { group: g, embedding: if g % 2 == 0 { vec![f32::NAN; 8] } else { vec![1.0; 3] }, target: 5.0 }).collect();
        assert!(fit(&odd, &h, "", &|| false).is_err(), "odd embeddings are skipped, leaving too few");
    }
}
