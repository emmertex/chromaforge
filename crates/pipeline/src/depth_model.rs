//! An optional monocular depth model for Depth Range masks (`MaskShape::DepthRange`).
//!
//! The engine installs one ([`set_depth_model`]) when its weights are in place (Depth Anything
//! V2 Small); without it a Depth Range selects nothing. This layer only calls the model: given
//! the whole uncropped, oriented photo as 8-bit sRGB, it returns a `0..1` distance grid over the
//! same frame (0 = nearest, 1 = farthest). Results are cached per photo ([`crate::auto_mask::photo_key`]: the
//! photo's identity, else its pixels, and its framing; white balance and the flips left out, so a WB drag never
//! re-runs the model, nor does decoding the photo at another size), and the model runs only for
//! photos that have a Depth Range mask.
//!
//! Sources: own design (the same hook as the scene model's, [`crate::scene_model`]).

use std::sync::{Arc, Mutex, PoisonError, RwLock};

use lcc_develop::{DevelopSettings, MaskShape};
use lcc_raster::{Plane, Rgb32f};

use crate::SourceInfo;

/// The model: `(rgb, w, h)` → a `0..1` distance grid of any size, or `None` when it can't.
pub type DepthModel = dyn Fn(&[u8], usize, usize) -> Option<Plane> + Send + Sync;

static MODEL: RwLock<Option<Arc<DepthModel>>> = RwLock::new(None);
static CACHE: Mutex<Memory> = Mutex::new(Memory::new());

/// What the model has left, by photo: the grids it gave (a few, oldest out first) and, apart from them, when it last
/// gave nothing usable (or panicked). They are kept apart so a run of failed photos cannot push good grids out.
struct Memory {
    grids: Vec<(u64, Plane)>,
    failed: Vec<(u64, std::time::Instant)>,
}

impl Memory {
    const fn new() -> Self {
        Memory { grids: Vec::new(), failed: Vec::new() }
    }

    fn clear(&mut self) {
        self.grids.clear();
        self.failed.clear();
    }
}

/// How long a failed run stands in for the next ones: `lens_blur::resolve` asks on every `plan()`, so without it a
/// model that fails reran its inference (under the global [`BUSY`] lock) at every slider tick; not for good, since the
/// failure may be a busy device that is free a moment later. At exactly this long after, the model is asked again.
const FAILED_FOR: std::time::Duration = std::time::Duration::from_secs(30);
/// Held while the model runs: a second render of the same photo waits and takes the cached result.
static BUSY: Mutex<()> = Mutex::new(());
/// Grids kept, and failures remembered.
const CACHE_LEN: usize = 8;

/// Held by the tests that read or clear the process-wide caches ([`set_depth_model`] clears the depth memory and the
/// automatic-selection cache with it), so they do not clear each other's state mid-test.
#[cfg(test)]
pub(crate) static GLOBAL_CACHES: Mutex<()> = Mutex::new(());

/// Long edge of the image the depth model is given (it works at ≈ 518 px on the short side).
pub const MODEL_EDGE: usize = 1036;

/// Install (or with `None` remove) the depth model; cached depth maps are dropped.
pub fn set_depth_model(m: Option<Arc<DepthModel>>) {
    set_depth_model_identified(m, crate::auto_mask::MODEL_IDENTITY_UNKNOWN);
}

/// [`set_depth_model`] for a model whose stable `identity` the installer took
/// ([`crate::auto_mask::set_subject_model_identified`]).
pub fn set_depth_model_identified(m: Option<Arc<DepthModel>>, identity: u64) {
    crate::auto_mask::install_model(crate::auto_mask::ModelSlot::Depth, &MODEL, m, identity, || {
        // (the failures too: a model installed again is asked again at once)
        CACHE.lock().unwrap_or_else(PoisonError::into_inner).clear();
    });
}

/// Whether a depth model is installed.
pub fn has_depth_model() -> bool {
    crate::auto_mask::has_model(crate::auto_mask::ModelSlot::Depth)
}

/// Whether any visible mask of `s` has a Depth Range component (only those photos run the model).
pub fn wanted(s: &DevelopSettings) -> bool {
    s.masks.iter().any(|m| m.components.iter().any(|c| matches!(c.shape, MaskShape::DepthRange { .. })))
}

pub(crate) fn usable(p: &Plane) -> bool {
    p.width > 0 && p.height > 0 && p.data.len() == p.width.saturating_mul(p.height) && p.data.iter().all(|v| v.is_finite())
}

/// The installed model's depth grid of `src` under `s` (cached), if there is a model and it ran.
pub(crate) fn depth(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings) -> Option<Plane> {
    let stamp = crate::auto_mask::model_generation();
    let model = MODEL.read().unwrap_or_else(PoisonError::into_inner).clone()?;
    depth_with(stamp, &*model, src, info, s)
}

/// [`depth`] with `model` given (the installed one, read after `stamp`, [`crate::auto_mask::keep`]; a test's own, so the
/// installed one is left alone).
fn depth_with(stamp: u64, model: &DepthModel, src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings) -> Option<Plane> {
    depth_in(&CACHE, stamp, std::time::Instant::now(), &std::time::Instant::now, model, src, info, s)
}

/// [`depth_with`] against a given memory and clocks, so the expiry is testable without waiting and without the
/// process-wide memory: `now` is when the call was made (what a remembered failure's age is read against), and `clock`
/// is read when a failure happens, so the failure is stamped with the time it was made, after the lock wait and the run
/// that failed, not with the time the call started (a run of 20 s that fails would otherwise be remembered for 10).
/// What is kept follows [`crate::auto_mask::keep`]: nothing of a run that a model install overtook. The photo is keyed
/// and framed as the scene and Subject models' are ([`crate::auto_mask::photo_key`], [`crate::auto_mask::analysis_frame`]:
/// the whole unflipped, uncropped photo; the grid is over the same frame), so one photo decoded at another size does not
/// run the model again.
#[allow(clippy::too_many_arguments)]
fn depth_in(
    cache: &Mutex<Memory>,
    stamp: u64,
    now: std::time::Instant,
    clock: &dyn Fn() -> std::time::Instant,
    model: &DepthModel,
    src: &Rgb32f,
    info: &SourceInfo,
    s: &DevelopSettings,
) -> Option<Plane> {
    let key = crate::auto_mask::photo_key(src, info, s, "depth", ());
    // `Some(grid)`, `Some(None)` (it failed lately), `None` (not run, or the failure is old)
    let cached = || {
        let c = cache.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, p)) = c.grids.iter().find(|(k, _)| *k == key) {
            return Some(Some(p.clone()));
        }
        match c.failed.iter().find(|(k, _)| *k == key) {
            Some((_, at)) if now.saturating_duration_since(*at) < FAILED_FOR => Some(None),
            _ => None,
        }
    };
    if let Some(hit) = cached() {
        return hit;
    }
    let _busy = BUSY.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(hit) = cached() {
        return hit;
    }
    let (img, w, h) = crate::auto_mask::model_sample(src, info, s, MODEL_EDGE);
    let rgb = crate::auto_mask::model_input(&img);
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| model(&rgb, w, h))).ok().flatten().filter(usable);
    let mut c = cache.lock().unwrap_or_else(PoisonError::into_inner);
    c.grids.retain(|(k, _)| *k != key);
    c.failed.retain(|(k, _)| *k != key);
    let Some(mut p) = ran else {
        crate::auto_mask::keep(&mut c.failed, CACHE_LEN, stamp, key, clock());
        return None;
    };
    p.data.iter_mut().for_each(|v| *v = v.clamp(0.0, 1.0));
    crate::auto_mask::keep(&mut c.grids, CACHE_LEN, stamp, key, p.clone());
    Some(p)
}

/// The Depth Range coverage of distance `d` (0 = nearest, 1 = farthest): full inside
/// `lo..=hi`, fading to none over `feather` beyond each end.
pub fn range_alpha(d: f32, lo: f32, hi: f32, feather: f32) -> f32 {
    if !d.is_finite() {
        return 0.0;
    }
    let (lo, hi) = (lo.min(hi), lo.max(hi));
    let f = if feather.is_finite() { feather.clamp(1e-3, 1.0) } else { 1e-3 };
    let rise = ((d - (lo - f)) / f).clamp(0.0, 1.0);
    let fall = (((hi + f) - d) / f).clamp(0.0, 1.0);
    let s = |t: f32| lcc_raster::smoothstep(0.0, 1.0, t);
    s(rise) * s(fall)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An install or removal empties the depth model's grids and its remembered failures (with the analyses').
    #[test]
    fn installing_a_depth_model_empties_its_grids_and_failures() {
        let _caches = GLOBAL_CACHES.lock().unwrap_or_else(PoisonError::into_inner);
        for present in [true, false] {
            {
                let mut c = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
                c.grids.push((1, Plane { width: 1, height: 1, data: vec![0.5] }));
                c.failed.push((2, std::time::Instant::now()));
            }
            set_depth_model_identified(present.then(|| Arc::new(|_: &[u8], _: usize, _: usize| None) as Arc<DepthModel>), 7);
            let c = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
            assert!(c.grids.is_empty() && c.failed.is_empty(), "present {present}: grids and failures are forgotten");
        }
    }

    #[test]
    fn the_range_selects_its_band_and_feathers_out() {
        assert!(range_alpha(0.5, 0.3, 0.7, 0.1) > 0.99);
        assert!(range_alpha(0.1, 0.3, 0.7, 0.1) < 0.01);
        assert!(range_alpha(0.95, 0.3, 0.7, 0.1) < 0.01);
        let edge = range_alpha(0.25, 0.3, 0.7, 0.1);
        assert!(edge > 0.05 && edge < 0.95, "{edge}");
        // swapped bounds and hostile numbers never panic or leave 0..1
        for (d, lo, hi, f) in [(0.5, 0.7, 0.3, 0.1), (f32::NAN, 0.0, 1.0, 0.1), (0.5, 0.0, 1.0, f32::INFINITY), (0.5, 0.0, 1.0, -3.0)] {
            let a = range_alpha(d, lo, hi, f);
            assert!((0.0..=1.0).contains(&a), "{a}");
        }
    }

    fn photo(seed: u32) -> Rgb32f {
        Rgb32f::from_fn(64, 48, |x, y| [x as f32 / 64.0, y as f32 / 48.0, 0.01 + seed as f32 / 997.0])
    }

    /// A model that counts its calls and answers `grid` (None: it fails) or, for the photo-dependent test, panics.
    fn counting(grid: bool) -> (Arc<std::sync::atomic::AtomicUsize>, impl Fn(&[u8], usize, usize) -> Option<Plane>) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        (calls, move |_: &[u8], w: usize, h: usize| -> Option<Plane> {
            counted.fetch_add(1, Ordering::SeqCst);
            grid.then(|| Plane { width: w, height: h, data: vec![0.5; w * h] })
        })
    }

    /// [`depth_in`] at time `at`, a failure made at the same time (a model that takes no time).
    fn depth_at(
        memory: &Mutex<Memory>,
        at: std::time::Instant,
        model: &DepthModel,
        src: &Rgb32f,
        info: &SourceInfo,
        s: &DevelopSettings,
    ) -> Option<Plane> {
        depth_in(memory, crate::auto_mask::model_generation(), at, &|| at, model, src, info, s)
    }

    fn runs(calls: &std::sync::atomic::AtomicUsize) -> usize {
        calls.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// A model that fails is asked once, not at every render (`lens_blur::resolve` calls `depth` from every `plan()`), and
    /// asked again once the failure is 30 s old (the literal: not before 29.9 s, at it, nor never). The memory and the
    /// clock are the test's own, so it neither waits nor touches the process-wide memory the other tests use.
    #[test]
    fn a_failing_model_is_not_rerun_inside_the_failure_window_and_is_after_it() {
        // (not while a test's model install moves the generation under the memory's own entries)
        let _caches = GLOBAL_CACHES.lock().unwrap_or_else(PoisonError::into_inner);
        let memory = Mutex::new(Memory::new());
        let (calls, failing) = counting(false);
        let (info, s, src) = (SourceInfo::default(), DevelopSettings::default(), photo(1));
        let t0 = std::time::Instant::now();
        let ask = |at: std::time::Instant| depth_at(&memory, at, &failing, &src, &info, &s);
        for _ in 0..5 {
            assert!(ask(t0).is_none());
        }
        assert_eq!(runs(&calls), 1, "five renders of one photo ran the failing model once");
        let (just_under, window) = (std::time::Duration::from_millis(29_900), std::time::Duration::from_secs(30));
        assert!(ask(t0 + just_under).is_none());
        assert_eq!(runs(&calls), 1, "just inside the window: still remembered");
        assert!(ask(t0 + window).is_none());
        assert_eq!(runs(&calls), 2, "at the window's end it is asked again");
        // the new failure starts a new window (stamped with the time it was made)
        assert!(ask(t0 + window + just_under).is_none());
        assert_eq!(runs(&calls), 2);
        assert!(ask(t0 + window + window).is_none());
        assert_eq!(runs(&calls), 3);
        // another photo is its own question
        assert!(depth_at(&memory, t0, &failing, &photo(2), &info, &s).is_none());
        assert_eq!(runs(&calls), 4);
    }

    /// A model that works after failing is used (a failure is not a verdict for good), and its grid is kept.
    #[test]
    fn a_model_that_works_after_the_window_is_used_and_kept() {
        // (not while a test's model install moves the generation under the memory's own entries)
        let _caches = GLOBAL_CACHES.lock().unwrap_or_else(PoisonError::into_inner);
        let memory = Mutex::new(Memory::new());
        let (info, s, src) = (SourceInfo::default(), DevelopSettings::default(), photo(3));
        let t0 = std::time::Instant::now();
        let (fails, failing) = counting(false);
        assert!(depth_at(&memory, t0, &failing, &src, &info, &s).is_none());
        let (works, working) = counting(true);
        assert!(depth_at(&memory, t0, &working, &src, &info, &s).is_none(), "inside the window the working model is not asked either");
        assert_eq!(runs(&works), 0);
        let grid = depth_at(&memory, t0 + FAILED_FOR, &working, &src, &info, &s).expect("after the window it is asked, and answers");
        assert!(grid.data.iter().all(|v| *v == 0.5));
        assert_eq!(runs(&works), 1);
        // kept: asked again (long after), the failing model is not consulted and the grid comes back
        assert!(depth_at(&memory, t0 + FAILED_FOR * 10, &failing, &src, &info, &s).is_some());
        assert_eq!((runs(&fails), runs(&works)), (1, 1));
    }

    /// A run of photos the model fails on does not push good grids out of the memory (they are kept apart from the
    /// failures), and each list is bounded at `CACHE_LEN` with the OLDEST entry going first: three more grids than fit
    /// leave exactly the newest `CACHE_LEN`, and the same for the failures.
    #[test]
    fn failures_do_not_evict_grids_and_each_list_drops_its_oldest() {
        // (not while a test's model install moves the generation under the memory's own entries)
        let _caches = GLOBAL_CACHES.lock().unwrap_or_else(PoisonError::into_inner);
        let memory = Mutex::new(Memory::new());
        let (info, s) = (SourceInfo::default(), DevelopSettings::default());
        let t0 = std::time::Instant::now();
        let (works, working) = counting(true);
        let grids = CACHE_LEN as u32 + 3;
        for i in 0..grids {
            assert!(depth_at(&memory, t0, &working, &photo(10 + i), &info, &s).is_some());
        }
        assert_eq!(runs(&works), grids as usize);
        assert_eq!(memory.lock().unwrap().grids.len(), CACHE_LEN, "the grids are bounded, not one more nor one fewer");
        // a run of failures in between (a bound of its own)
        let (fails, failing) = counting(false);
        let failures = 3 * CACHE_LEN as u32;
        for i in 0..failures {
            assert!(depth_at(&memory, t0, &failing, &photo(100 + i), &info, &s).is_none());
        }
        assert_eq!(runs(&fails), failures as usize);
        assert_eq!(memory.lock().unwrap().failed.len(), CACHE_LEN);
        // the newest failures are remembered (not asked again) ...
        for i in failures - CACHE_LEN as u32..failures {
            assert!(depth_at(&memory, t0, &failing, &photo(100 + i), &info, &s).is_none());
        }
        assert_eq!(runs(&fails), failures as usize, "the newest failures were not asked again");
        // ... and every one of the newest CACHE_LEN grids is still there
        for i in grids - CACHE_LEN as u32..grids {
            assert!(depth_at(&memory, t0, &failing, &photo(10 + i), &info, &s).is_some(), "photo {i}'s grid survived");
        }
        assert_eq!(runs(&fails), failures as usize, "no surviving grid was asked for again");
        // the oldest three grids went (asking for them runs the model, which here fails), and the oldest failures too
        for i in 0..3 {
            assert!(depth_at(&memory, t0, &failing, &photo(10 + i), &info, &s).is_none(), "photo {i}'s grid is gone");
        }
        assert_eq!(runs(&fails), failures as usize + 3);
        for i in 0..CACHE_LEN as u32 {
            assert!(depth_at(&memory, t0, &failing, &photo(100 + i), &info, &s).is_none());
        }
        assert_eq!(runs(&fails), failures as usize + 3 + CACHE_LEN, "the oldest failures were forgotten");
        let held = memory.lock().unwrap();
        assert_eq!((held.grids.len(), held.failed.len()), (CACHE_LEN, CACHE_LEN));
    }

    /// A failure is stamped when it happens, not when the call began: a model that takes 20 s and then fails is
    /// remembered for the whole window after the 20 s, not for what is left of it. (A fake clock the model itself
    /// advances.)
    #[test]
    fn a_failure_is_remembered_from_the_time_it_happens() {
        use std::sync::atomic::{AtomicU64, Ordering};
        let _caches = GLOBAL_CACHES.lock().unwrap_or_else(PoisonError::into_inner);
        let stamp = crate::auto_mask::model_generation();
        let memory = Mutex::new(Memory::new());
        let (info, s, src) = (SourceInfo::default(), DevelopSettings::default(), photo(7));
        let t0 = std::time::Instant::now();
        let elapsed_ms = Arc::new(AtomicU64::new(0));
        let clock = {
            let elapsed_ms = elapsed_ms.clone();
            move || t0 + std::time::Duration::from_millis(elapsed_ms.load(Ordering::SeqCst))
        };
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let slow_failure = {
            let (elapsed_ms, calls) = (elapsed_ms.clone(), calls.clone());
            move |_: &[u8], _: usize, _: usize| -> Option<Plane> {
                calls.fetch_add(1, Ordering::SeqCst);
                elapsed_ms.fetch_add(20_000, Ordering::SeqCst);
                None
            }
        };
        // the call starts at t0; the model fails 20 s later
        assert!(depth_in(&memory, stamp, t0, &clock, &slow_failure, &src, &info, &s).is_none());
        assert_eq!(runs(&calls), 1);
        // the call ends at 20 s: 29.9 s later (49.9 s) the failure is still remembered, at 30 s later (50 s) it is not
        let ask = |ms: u64| depth_in(&memory, stamp, t0 + std::time::Duration::from_millis(ms), &clock, &slow_failure, &src, &info, &s);
        assert!(ask(20_000 + 29_900).is_none());
        assert_eq!(runs(&calls), 1, "29.9 s after the failure: still remembered");
        assert!(ask(20_000 + 30_000).is_none());
        assert_eq!(runs(&calls), 2, "30 s after the failure: asked again");
    }

    /// Installing (or removing) a model forgets the failures too: the process-wide memory is cleared by `set_depth_model`.
    /// (Only `set_depth_model(None)` is called, which leaves the installed model, none, as it was for the tests beside
    /// this; the photo is this test's own.)
    #[test]
    fn setting_the_model_forgets_the_failures() {
        let _caches = GLOBAL_CACHES.lock().unwrap_or_else(PoisonError::into_inner);
        let (info, s, src) = (SourceInfo::default(), DevelopSettings::default(), photo(500));
        let (calls, failing) = counting(false);
        assert!(depth_with(crate::auto_mask::model_generation(), &failing, &src, &info, &s).is_none());
        assert!(depth_with(crate::auto_mask::model_generation(), &failing, &src, &info, &s).is_none());
        assert_eq!(runs(&calls), 1);
        set_depth_model(None);
        assert!(depth_with(crate::auto_mask::model_generation(), &failing, &src, &info, &s).is_none());
        assert_eq!(runs(&calls), 2, "asked again at once");
    }

    #[test]
    fn malformed_depth_grids_are_not_used() {
        assert!(!usable(&Plane { width: 4, height: 3, data: vec![0.0; 5] }));
        assert!(!usable(&Plane { width: 2, height: 2, data: vec![f32::NAN; 4] }));
        assert!(usable(&Plane { width: 2, height: 2, data: vec![0.5; 4] }));
    }
    /// Removes the depth model a test installed, also when the test fails.
    struct Installed;

    impl Drop for Installed {
        fn drop(&mut self) {
            set_depth_model(None);
        }
    }

    /// A depth model replaced while it ran: its grid serves the render it was started for, but is not kept as the new
    /// model's answer (D69: only the scene model had this guard), and neither is its failure.
    #[test]
    fn a_result_of_a_model_replaced_while_it_ran_is_not_kept() {
        use std::sync::atomic::Ordering;
        let _caches = GLOBAL_CACHES.lock().unwrap_or_else(PoisonError::into_inner);
        let _installed = Installed;
        let (info, s) = (SourceInfo::default(), DevelopSettings::default());
        for old_fails in [false, true] {
            let src = photo(600 + u32::from(old_fails));
            let (newer_runs, newer) = counting(true);
            let newer: Arc<DepthModel> = Arc::new(newer);
            let swap = newer.clone();
            set_depth_model(Some(Arc::new(move |_: &[u8], w: usize, h: usize| {
                // a settings change in the middle of the run installs another model
                set_depth_model(Some(swap.clone()));
                (!old_fails).then(|| Plane { width: w, height: h, data: vec![0.9; w * h] })
            })));
            let first = depth(&src, &info, &s);
            assert_eq!(first.is_some(), !old_fails, "the run answers its own render (or fails it)");
            assert_eq!(newer_runs.load(Ordering::SeqCst), 0);
            let second = depth(&src, &info, &s).expect("the new model answers");
            assert_eq!(newer_runs.load(Ordering::SeqCst), 1, "old_fails {old_fails}: the replaced model's outcome was kept");
            assert!(second.data.iter().all(|v| *v == 0.5));
        }
    }

    /// One photo decoded at another size (the loupe's preview, a 1:1 window, an export) is one question: the model runs
    /// once, as the scene and Subject models do (D70), and the grid it gave comes back unchanged. Another photo (another
    /// identity) is its own.
    #[test]
    fn one_photo_decoded_at_two_sizes_runs_the_model_once() {
        let _caches = GLOBAL_CACHES.lock().unwrap_or_else(PoisonError::into_inner);
        let memory = Mutex::new(Memory::new());
        let (calls, working) = counting(true);
        let s = DevelopSettings::default();
        let t0 = std::time::Instant::now();
        let stamp = crate::auto_mask::model_generation();
        let info = |key| SourceInfo { identity: Some(crate::SourceIdentity { key, size: [640, 480] }), ..SourceInfo::default() };
        let at = |w, h, key| {
            let src = Rgb32f::from_fn(w, h, |x, y| [x as f32 / w as f32, y as f32 / h as f32, 0.2]);
            depth_in(&memory, stamp, t0, &|| t0, &working, &src, &info(key), &s)
        };
        let small = at(64, 48, 7).expect("grid");
        let large = at(256, 192, 7).expect("grid");
        assert_eq!(runs(&calls), 1, "the second decode size ran the model again");
        assert_eq!(small, large);
        assert!(at(64, 48, 8).is_some());
        assert_eq!(runs(&calls), 2, "another photo is its own run");
    }
}
