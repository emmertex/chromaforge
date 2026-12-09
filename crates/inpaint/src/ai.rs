//! Content-Aware fill by a local neural network: MI-GAN (MIT, shipped as the default) or LaMa (Apache-2.0, an optional
//! download), run by the small pure-Rust ONNX runner in [`crate::nn`].
//!
//! Both networks work at 512 × 512. A fill takes a square window of the photo around the hole (at least 512
//! photo pixels on a side, so the texture it sees is the photo's own; larger when the hole needs more room, shrunk
//! to 512 then), runs the network on it, and brings the result back to the photo's resolution; only the pixels of the
//! hole are replaced, so a 24 MP photo is filled at full resolution without the network ever seeing more than 512².
//!
//! The pipeline asks for [`active`]: the model the user chose in Settings, when it is installed, and else MI-GAN.
//! The engine tells this module where the model files are ([`set_model_file`]) and which one is chosen ([`set_choice`]).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use crate::nn::{Model, Value};

/// The side of the square the networks work on.
pub const SIZE: usize = 512;

/// Which network.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// MI-GAN (Picsart AI Research, MIT code and weights): small and fast, the default.
    MiGan,
    /// LaMa (Samsung AI Center, Apache-2.0): large, slower, may fill big areas better.
    Lama,
}

impl Kind {
    pub fn key(self) -> &'static str {
        match self {
            Kind::MiGan => "migan",
            Kind::Lama => "lama",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "migan" => Some(Kind::MiGan),
            "lama" => Some(Kind::Lama),
            _ => None,
        }
    }
}

/// A network, loaded.
#[derive(Debug)]
pub struct Runner {
    pub kind: Kind,
    model: Model,
}

impl Runner {
    pub fn load(kind: Kind, path: &Path) -> Result<Self, crate::nn::Error> {
        let model = Model::load(path)?;
        let want = ["image", "mask"];
        if model.inputs().len() != 2 || !want.iter().all(|w| model.inputs().iter().any(|n| n == w)) {
            return Err(crate::nn::Error("this is not an inpainting model (it has no image and mask inputs)".into()));
        }
        Ok(Self { kind, model })
    }

    /// Fill the `hole` of a 512 × 512 picture. `rgb` and the result are display-referred (0 to 1), interleaved.
    pub fn run(&self, rgb: &[[f32; 3]], hole: &[bool], stop: &(dyn Fn() -> bool + Sync)) -> Result<Vec<[f32; 3]>, crate::nn::Error> {
        let n = SIZE * SIZE;
        if rgb.len() != n || hole.len() != n {
            return Err(crate::nn::Error("the network takes 512 × 512".into()));
        }
        let plane = |c: usize, scale: f32| -> Vec<f32> { rgb.iter().map(|p| p[c] * scale).collect() };
        let shape = vec![1, 3, SIZE, SIZE];
        let (image, mask) = match self.kind {
            // uint8 image, uint8 mask where 255 is the known part
            Kind::MiGan => {
                let mut img = plane(0, 255.0);
                img.extend(plane(1, 255.0));
                img.extend(plane(2, 255.0));
                for v in &mut img {
                    *v = v.round().clamp(0.0, 255.0);
                }
                (img, hole.iter().map(|&h| if h { 0.0 } else { 255.0 }).collect::<Vec<f32>>())
            }
            // float image 0..1, float mask where 1 is the hole
            Kind::Lama => {
                let mut img = plane(0, 1.0);
                img.extend(plane(1, 1.0));
                img.extend(plane(2, 1.0));
                (img, hole.iter().map(|&h| if h { 1.0 } else { 0.0 }).collect::<Vec<f32>>())
            }
        };
        let feeds = vec![("image", Value::f(shape, image)?), ("mask", Value::f(vec![1, 1, SIZE, SIZE], mask)?)];
        let _one_at_a_time = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
        let out = self.model.run(feeds, stop)?;
        let first = out.into_iter().next().ok_or_else(|| crate::nn::Error("the network made no picture".into()))?;
        if first.shape != [1, 3, SIZE, SIZE] {
            return Err(crate::nn::Error(format!("the network made a picture of shape {:?}", first.shape)));
        }
        let v = first.into_f()?;
        let scale = match self.kind {
            Kind::MiGan | Kind::Lama => 1.0 / 255.0,
        };
        Ok((0..n).map(|i| [v[i] * scale, v[n + i] * scale, v[2 * n + i] * scale].map(|c| c.clamp(0.0, 1.0))).collect())
    }
}

/// Only one network runs at a time: each already uses every core.
static RUNNING: Mutex<()> = Mutex::new(());

// ---------- which model is used ----------

/// Which model Content-Aware uses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Choice {
    /// MI-GAN (the default).
    #[default]
    MiGan,
    /// LaMa when it is installed, else MI-GAN.
    Lama,
}

#[derive(Default)]
struct State {
    choice: Choice,
    migan: Option<(PathBuf, u64)>,
    lama: Option<(PathBuf, u64)>,
    loaded: Vec<(Kind, PathBuf, Arc<Runner>)>,
}

static STATE: Mutex<State> = Mutex::new(State { choice: Choice::MiGan, migan: None, lama: None, loaded: Vec::new() });

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Tell the fill where a model's file is and how many bytes it has (`None`: no such model). The file need not be there
/// yet: it is looked for, and its size checked, each time a fill asks (a download in progress is never read).
pub fn set_model_file(kind: Kind, file: Option<(PathBuf, u64)>) {
    let mut s = state();
    let slot = if kind == Kind::MiGan { &mut s.migan } else { &mut s.lama };
    if *slot != file {
        *slot = file;
        FAILED.lock().unwrap_or_else(PoisonError::into_inner).retain(|k| *k != kind);
    }
    let (migan, lama) = (s.migan.clone(), s.lama.clone());
    s.loaded.retain(|(k, p, _)| {
        let now = if *k == Kind::MiGan { &migan } else { &lama };
        now.as_ref().map(|(n, _)| n) == Some(p)
    });
}

pub fn set_choice(choice: Choice) {
    state().choice = choice;
}

pub fn choice() -> Choice {
    state().choice
}

fn file_for(s: &State, kind: Kind) -> Option<PathBuf> {
    let (path, size) = if kind == Kind::MiGan { s.migan.as_ref() } else { s.lama.as_ref() }?;
    std::fs::metadata(path).ok().filter(|m| m.is_file() && m.len() == *size).map(|_| path.clone())
}

/// The model Content-Aware runs now: the chosen one when its file is there, else MI-GAN when that is, else `None`
/// (the caller then fills smoothly). A file that cannot be loaded is reported once and skipped.
pub fn active_kind() -> Option<Kind> {
    let s = state();
    let order = match s.choice {
        Choice::Lama => [Kind::Lama, Kind::MiGan],
        Choice::MiGan => [Kind::MiGan, Kind::Lama],
    };
    // MI-GAN chosen but missing: LaMa still beats a smooth fill when it is installed
    order.into_iter().find(|&k| file_for(&s, k).is_some() && !failed(k))
}

static FAILED: Mutex<Vec<Kind>> = Mutex::new(Vec::new());

fn failed(kind: Kind) -> bool {
    FAILED.lock().unwrap_or_else(PoisonError::into_inner).contains(&kind)
}

/// The loaded runner for the model in use, loading it on first use.
pub fn active() -> Option<Arc<Runner>> {
    let kind = active_kind()?;
    let path = file_for(&state(), kind)?;
    if let Some((_, _, r)) = state().loaded.iter().find(|(k, p, _)| *k == kind && *p == path) {
        return Some(r.clone());
    }
    match Runner::load(kind, &path) {
        Ok(r) => {
            let r = Arc::new(r);
            state().loaded.push((kind, path, r.clone()));
            Some(r)
        }
        Err(e) => {
            log::warn!("the {} model could not be loaded ({e}); Content-Aware fills smoothly instead", kind.key());
            FAILED.lock().unwrap_or_else(PoisonError::into_inner).push(kind);
            None
        }
    }
}

/// Forget a failed load (a new file was installed).
pub fn clear_failures() {
    FAILED.lock().unwrap_or_else(PoisonError::into_inner).clear();
}

/// What a cached fill depends on besides pixels: which model made it.
pub fn active_id() -> u64 {
    match active_kind() {
        None => 0,
        Some(Kind::MiGan) => 1,
        Some(Kind::Lama) => 2,
    }
}

// ---------- fitting a hole into the 512 × 512 window ----------

/// The square of the photo the network sees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub x0: usize,
    pub y0: usize,
    pub side: usize,
}

/// The window for a hole whose bounding box is `[x0, x1) × [y0, y1)` in a `w × h` photo: `SIZE` photo pixels square when
/// the hole is small (the network works on the photo's own pixels), `3 ×` the hole's longer side when it is
/// bigger (shrunk to `SIZE`), never larger than the photo; centred on the hole, moved to stay inside the photo. A hole
/// takes at most a third of the window's side: MI-GAN returns black for the middle of a hole that fills more than half
/// of what it sees (ONNX Runtime gives the same), and LaMa also does better with more surroundings.
pub fn choose_window(w: usize, h: usize, hole: (usize, usize, usize, usize)) -> Option<Window> {
    let (hx0, hy0, hx1, hy1) = hole;
    if hx1 <= hx0 || hy1 <= hy0 || hx1 > w || hy1 > h {
        return None;
    }
    let extent = (hx1 - hx0).max(hy1 - hy0);
    let want = SIZE.max(extent.saturating_mul(3));
    let side = want.min(w).min(h);
    if side < 8 || side < extent.min(side) {
        return None;
    }
    let (cx, cy) = ((hx0 + hx1) / 2, (hy0 + hy1) / 2);
    let x0 = cx.saturating_sub(side / 2).min(w - side);
    let y0 = cy.saturating_sub(side / 2).min(h - side);
    // a hole that does not fit the window (the photo is narrower than the hole): the caller fills smoothly
    if hx0 < x0 || hy0 < y0 || hx1 > x0 + side || hy1 > y0 + side {
        return None;
    }
    Some(Window { x0, y0, side })
}

/// Per output coordinate, the source taps `(index, weight)` that resample `from` samples to `to`: bilinear when
/// enlarging, area average when shrinking.
fn taps(from: usize, to: usize) -> Vec<Vec<(usize, f32)>> {
    let scale = from as f32 / to as f32;
    (0..to)
        .map(|o| {
            if scale <= 1.0 {
                let f = ((o as f32 + 0.5) * scale - 0.5).clamp(0.0, (from - 1) as f32);
                let i0 = f.floor() as usize;
                let i1 = (i0 + 1).min(from - 1);
                let t = f - i0 as f32;
                vec![(i0, 1.0 - t), (i1, t)]
            } else {
                let (a, b) = (o as f32 * scale, (o as f32 + 1.0) * scale);
                let (i0, i1) = (a.floor() as usize, (b.ceil() as usize).min(from));
                (i0..i1)
                    .map(|i| {
                        let w = (b.min(i as f32 + 1.0) - a.max(i as f32)).max(0.0);
                        (i, w / scale)
                    })
                    .collect()
            }
        })
        .collect()
}

/// `src` (`sw × sh`, the part at `[x0, x0 + cw) × [y0, y0 + ch)`) resampled to `dw × dh`.
fn resample<const N: usize>(src: &[[f32; N]], sw: usize, (x0, y0, cw, ch): (usize, usize, usize, usize), dw: usize, dh: usize) -> Vec<[f32; N]> {
    let (tx, ty) = (taps(cw, dw), taps(ch, dh));
    // horizontal pass: rows of the crop → dw columns
    let mut mid = vec![[0.0f32; N]; dw * ch];
    for y in 0..ch {
        let row = &src[(y0 + y) * sw + x0..(y0 + y) * sw + x0 + cw];
        for (x, t) in tx.iter().enumerate() {
            let mut acc = [0.0f32; N];
            for &(i, w) in t {
                for c in 0..N {
                    acc[c] += row[i][c] * w;
                }
            }
            mid[y * dw + x] = acc;
        }
    }
    let mut out = vec![[0.0f32; N]; dw * dh];
    for (y, t) in ty.iter().enumerate() {
        for x in 0..dw {
            let mut acc = [0.0f32; N];
            for &(i, w) in t {
                let p = mid[i * dw + x];
                for c in 0..N {
                    acc[c] += p[c] * w;
                }
            }
            out[y * dw + x] = acc;
        }
    }
    out
}

fn encode(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}

fn decode(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

/// Fill the `hole` pixels of a `bw × bh` box at (`bx`, `by`) of the `w × h` photo `img` (scene-linear, may exceed 1).
/// Returns the box with the hole's pixels replaced by what the network made; `None` when the hole cannot be fitted to a
/// window (the caller fills smoothly) or the network failed or was stopped.
pub fn fill_box(
    runner: &Runner,
    img: &[[f32; 3]],
    (w, h): (usize, usize),
    (bx, by, bw, bh): (usize, usize, usize, usize),
    hole: &[bool],
    stop: &(dyn Fn() -> bool + Sync),
) -> Option<Vec<[f32; 3]>> {
    if img.len() != w.checked_mul(h)? || hole.len() != bw.checked_mul(bh)? || bx.checked_add(bw)? > w || by.checked_add(bh)? > h {
        return None;
    }
    // the hole's bounding box, in photo pixels
    let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0usize, 0usize);
    for (i, _) in hole.iter().enumerate().filter(|(_, h)| **h) {
        let (x, y) = (bx + i % bw, by + i / bw);
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x + 1);
        y1 = y1.max(y + 1);
    }
    let win = choose_window(w, h, (x0, y0, x1, y1))?;
    let side = win.side;
    // brightness above 1 (clipped-looking highlights in linear light) is scaled into range and restored after
    let mut peak = 1.0f32;
    for y in 0..side {
        for p in &img[(win.y0 + y) * w + win.x0..(win.y0 + y) * w + win.x0 + side] {
            for c in p {
                if c.is_finite() {
                    peak = peak.max(*c);
                }
            }
        }
    }
    let peak = peak.min(64.0);
    let crop = (win.x0, win.y0, side, side);
    let small = resample(img, w, crop, SIZE, SIZE);
    let enc: Vec<[f32; 3]> = small.iter().map(|p| p.map(|c| encode(if c.is_finite() { c / peak } else { 0.0 }))).collect();
    // the hole in window pixels, then at network size (any coverage counts), grown by a few pixels
    let mut wh = vec![[0.0f32; 1]; side * side];
    for (i, _) in hole.iter().enumerate().filter(|(_, h)| **h) {
        let (x, y) = (bx + i % bw, by + i / bw);
        if let Some(v) = wh.get_mut((y - win.y0) * side + (x - win.x0)) {
            *v = [1.0];
        }
    }
    let m512 = resample(&wh, side, (0, 0, side, side), SIZE, SIZE);
    let hole512: Vec<bool> = m512.iter().map(|m| m[0] > 0.0).collect();
    let grow = 3usize;
    let hole512 = crate::mask::dilate(SIZE, SIZE, &hole512, grow);
    let out = runner.run(&enc, &hole512, stop).ok()?;
    let lin: Vec<[f32; 3]> = out.iter().map(|p| p.map(|c| decode(c) * peak)).collect();
    // back to the window's resolution; only the hole's pixels are taken
    let back = resample(&lin, SIZE, (0, 0, SIZE, SIZE), side, side);
    let mut result: Vec<[f32; 3]> = (0..bw * bh).map(|i| img[(by + i / bw) * w + bx + i % bw]).collect();
    for (i, r) in result.iter_mut().enumerate() {
        if hole[i] {
            let (x, y) = (bx + i % bw, by + i / bw);
            *r = *back.get((y - win.y0) * side + (x - win.x0))?;
        }
    }
    Some(result)
}

/// A hash of everything a network fill of this hole depends on besides the box's own pixels: which model runs and
/// the window it sees (sampled every fourth pixel). `0` when no model is installed (the fill is then a smooth one).
pub fn context_key(img: &[[f32; 3]], (w, h): (usize, usize), (bx, by, bw, bh): (usize, usize, usize, usize), hole: &[bool]) -> u128 {
    use std::hash::{Hash, Hasher};
    let id = active_id();
    if id == 0 || img.len() != w.saturating_mul(h) || hole.len() != bw.saturating_mul(bh) {
        return u128::from(id);
    }
    let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0usize, 0usize);
    for (i, _) in hole.iter().enumerate().filter(|(_, v)| **v) {
        let (x, y) = (bx + i % bw.max(1), by + i / bw.max(1));
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x + 1);
        y1 = y1.max(y + 1);
    }
    let Some(win) = choose_window(w, h, (x0, y0, x1, y1)) else { return u128::from(id) << 1 | 1 };
    let half = |salt: u64| {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        salt.hash(&mut hasher);
        (id, win.x0, win.y0, win.side).hash(&mut hasher);
        for y in (win.y0..win.y0 + win.side).step_by(4) {
            for x in (win.x0..win.x0 + win.side).step_by(4) {
                if let Some(p) = img.get(y * w + x) {
                    p.map(f32::to_bits).hash(&mut hasher);
                }
            }
        }
        hasher.finish()
    };
    (u128::from(half(0x517c_c1b7_2722_0a95)) << 64 | u128::from(half(0x6c62_272e_07bb_0142))) | 1
}

static WANTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A Content-Aware fill was asked for while no model is installed: the engine, which owns downloads, picks this up
/// ([`take_wanted`]) and fetches MI-GAN.
pub fn note_wanted() {
    WANTED.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether a fill wanted a model since the last call (and forget it).
pub fn take_wanted() -> bool {
    WANTED.swap(false, std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_holes_get_a_native_window_and_big_ones_a_larger_one() {
        assert_eq!(choose_window(6000, 4000, (3000, 2000, 3040, 2030)), Some(Window { x0: 2764, y0: 1759, side: 512 }));
        let big = choose_window(6000, 4000, (1000, 1000, 2000, 1500)).unwrap_or(Window { x0: 0, y0: 0, side: 0 });
        assert_eq!(big.side, 3000);
        assert!(big.x0 <= 1000 && big.x0 + big.side >= 2000);
        // a 300 px hole sees 900 px, so it takes a third of the window
        assert_eq!(choose_window(6000, 4000, (3400, 1200, 3700, 1500)).map(|w| w.side), Some(900));
        // a hole bigger than a third of the photo is limited by the photo's short side
        assert_eq!(choose_window(6000, 4000, (1000, 1000, 2400, 1500)).map(|w| w.side), Some(4000));
        // at an edge the window stays inside the photo
        assert_eq!(choose_window(6000, 4000, (0, 0, 10, 10)), Some(Window { x0: 0, y0: 0, side: 512 }));
        // a photo smaller than the window: the window is the photo's short side
        assert_eq!(choose_window(300, 200, (100, 80, 120, 100)).map(|w| w.side), Some(200));
        // nothing to fill, or a hole outside the photo
        assert_eq!(choose_window(100, 100, (5, 5, 5, 9)), None);
        assert_eq!(choose_window(100, 100, (5, 5, 500, 9)), None);
    }

    /// The picture the real-model tests fill: a gradient with a ripple, a hole in the middle.
    fn test_picture() -> (Vec<[f32; 3]>, Vec<bool>) {
        let mut rgb = vec![[0.0f32; 3]; SIZE * SIZE];
        let mut hole = vec![false; SIZE * SIZE];
        for y in 0..SIZE {
            for x in 0..SIZE {
                let (r, g, b) = (x as f32 * 255.0 / SIZE as f32, y as f32 * 255.0 / SIZE as f32, 128.0 + 60.0 * (x as f32 / 9.0).sin());
                rgb[y * SIZE + x] = [r, g, b].map(|c| c.clamp(0.0, 255.0).floor() / 255.0);
                hole[y * SIZE + x] = (200..300).contains(&y) && (150..330).contains(&x);
            }
        }
        (rgb, hole)
    }

    /// Runs a real network when its file is named by `var` (the test skips otherwise) and checks it against the pixels
    /// ONNX Runtime gives for the same picture (`want`: x, y, rgb 0 to 255), within `tol`, and that the known part is kept.
    fn check_real_model(kind: Kind, var: &str, want: &[(usize, usize, [f32; 3])], tol: f32) {
        let Some(path) = std::env::var_os(var) else {
            lcc_testkit::skip!(Model, "{var} does not name a model file");
            return;
        };
        let runner = Runner::load(kind, Path::new(&path)).expect("the model loads");
        let (rgb, hole) = test_picture();
        let out = runner.run(&rgb, &hole, &|| false).expect("the model runs");
        for &(x, y, rgb) in want {
            let p = out[y * SIZE + x].map(|c| c * 255.0);
            for c in 0..3 {
                assert!((p[c] - rgb[c]).abs() <= tol, "({x}, {y}) channel {c}: {} against {}", p[c], rgb[c]);
            }
        }
        // the hole is filled with something the network made, in range
        assert!(out.iter().flatten().all(|v| (0.0..=1.0).contains(v)));
    }

    #[test]
    fn migan_matches_onnx_runtime() {
        check_real_model(
            Kind::MiGan,
            "LCC_TEST_MIGAN_ONNX",
            &[
                (10, 10, [4.0, 4.0, 181.0]),
                (240, 250, [111.0, 141.0, 185.0]),
                (200, 220, [85.0, 95.0, 127.0]),
                (300, 280, [147.0, 145.0, 183.0]),
                (400, 400, [199.0, 199.0, 154.0]),
            ],
            1.5,
        );
    }

    #[test]
    fn lama_matches_onnx_runtime() {
        check_real_model(
            Kind::Lama,
            "LCC_TEST_LAMA_ONNX",
            &[(10, 10, [4.0, 4.0, 181.0]), (240, 250, [119.0, 122.5, 191.3]), (300, 280, [146.3, 139.8, 181.0]), (400, 400, [199.0, 199.0, 154.0])],
            2.0,
        );
    }

    #[test]
    fn resampling_keeps_flat_colour_and_the_mean() {
        let src = vec![[0.25f32, 0.5, 0.75]; 40 * 30];
        for (dw, dh) in [(512, 512), (10, 7), (40, 30), (41, 31)] {
            let out = resample(&src, 40, (0, 0, 40, 30), dw, dh);
            assert_eq!(out.len(), dw * dh);
            assert!(out.iter().all(|p| (p[0] - 0.25).abs() < 1e-5 && (p[2] - 0.75).abs() < 1e-5), "{dw}x{dh}");
        }
        // a halving averages pairs
        let ramp: Vec<[f32; 1]> = (0..8).map(|i| [i as f32]).collect();
        let half = resample(&ramp, 8, (0, 0, 8, 1), 4, 1);
        assert_eq!(half, vec![[0.5], [2.5], [4.5], [6.5]]);
    }

    #[test]
    fn transfer_functions_round_trip() {
        for v in [0.0f32, 0.002, 0.04, 0.2, 0.5, 0.9, 1.0] {
            assert!((decode(encode(v)) - v).abs() < 1e-5, "{v}");
        }
    }

    #[test]
    fn no_model_means_no_active_runner() {
        set_model_file(Kind::MiGan, None);
        set_model_file(Kind::Lama, Some((PathBuf::from("does-not-exist.onnx"), 5)));
        assert!(active().is_none());
        assert_eq!(active_id(), 0);
        set_model_file(Kind::Lama, None);
    }
}
