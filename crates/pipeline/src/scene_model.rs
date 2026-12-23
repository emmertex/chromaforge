//! An optional scene segmentation model for the automatic Sky, Landscape (water, vegetation) and
//! People selections ([`crate::auto_mask`]).
//!
//! The engine installs one ([`set_scene_model`]) only when the user chose it and its weights
//! are in place (EoMT-S, COCO panoptic); otherwise nothing changes: the photo analysis of
//! `auto_mask.rs` stands. This layer only calls the model: given the whole uncropped, oriented
//! photo as 8-bit sRGB (without the crop's flips: the grids are stored unflipped and sampled through the render's
//! own, [`crate::auto_mask::analysis_frame`]), it returns `0..1` grids over the same frame. Results are cached for the
//! last [`CACHE_LEN`] photos, by [`crate::auto_mask::photo_key`] (the photo's identity, else its pixels, and its
//! framing; white balance and the flips left out, so a WB drag or a flip never re-runs the model).
//!
//! Sources: own design (the same hook as the Subject model's).

use std::sync::{Arc, Condvar, Mutex, PoisonError, RwLock};

use lcc_develop::DevelopSettings;
use lcc_raster::{Plane, Rgb32f};

use crate::SourceInfo;
use crate::auto_mask::AutoMasks;

/// What a scene model selects, each a `0..1` grid of any size over the whole uncropped frame.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneSelection {
    pub sky: Plane,
    pub water: Plane,
    pub vegetation: Plane,
    /// Every person in the photo.
    pub person: Plane,
    /// The rest of Landscape ([`crate::auto_mask::LANDSCAPE_TERRAIN`] names): mountains,
    /// architecture, natural and artificial ground.
    pub terrain: Vec<(&'static str, Plane)>,
}

/// The model: `(rgb, w, h)` → its selection, or `None` when it can't (the analysis is used then).
pub type SceneModel = dyn Fn(&[u8], usize, usize) -> Option<SceneSelection> + Send + Sync;

static MODEL: RwLock<Option<Arc<SceneModel>>> = RwLock::new(None);
static CACHE: Mutex<Vec<(u64, Arc<SceneSelection>)>> = Mutex::new(Vec::new());
/// The photos (keys) the model runs for now: a second render of the same photo waits and takes the cached result;
/// other photos run beside it, one on each graphics card (the engine keeps one model per card). One lock for every
/// photo made an export's photos queue for the model, so the editing card never ran it.
static RUNNING: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static DONE: Condvar = Condvar::new();
const CACHE_LEN: usize = 8;

/// Long edge of the image the scene model is given (EoMT-S works at 640 px).
pub const MODEL_EDGE: usize = 640;

/// Holds a photo in [`RUNNING`] while the model runs for it.
struct Run(u64);

impl Run {
    /// Wait while the model runs for `key` elsewhere, then hold it.
    fn claim(key: u64) -> Run {
        let mut running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
        while running.contains(&key) {
            running = DONE.wait(running).unwrap_or_else(PoisonError::into_inner);
        }
        running.push(key);
        Run(key)
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        RUNNING.lock().unwrap_or_else(PoisonError::into_inner).retain(|k| *k != self.0);
        DONE.notify_all();
    }
}

/// Install (or with `None` remove) the scene model; cached selections are dropped.
pub fn set_scene_model(m: Option<Arc<SceneModel>>) {
    set_scene_model_identified(m, crate::auto_mask::MODEL_IDENTITY_UNKNOWN);
}

/// [`set_scene_model`] for a model whose stable `identity` the installer took
/// ([`crate::auto_mask::set_subject_model_identified`]).
pub fn set_scene_model_identified(m: Option<Arc<SceneModel>>, identity: u64) {
    crate::auto_mask::install_model(crate::auto_mask::ModelSlot::Scene, &MODEL, m, identity, || {
        CACHE.lock().unwrap_or_else(PoisonError::into_inner).clear();
    });
}

/// Whether a scene model is installed.
pub fn has_scene_model() -> bool {
    crate::auto_mask::has_model(crate::auto_mask::ModelSlot::Scene)
}

fn usable(p: &Plane) -> bool {
    p.width > 0 && p.height > 0 && p.data.len() == p.width.saturating_mul(p.height) && p.data.iter().all(|v| v.is_finite())
}

/// The installed model's selection of `src` under `s` (cached), if there is a model and it ran.
pub(crate) fn selection(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings) -> Option<Arc<SceneSelection>> {
    let stamp = crate::auto_mask::model_generation();
    let model = MODEL.read().unwrap_or_else(PoisonError::into_inner).clone()?;
    let key = crate::auto_mask::photo_key(src, info, s, "scene", ());
    let cached = || CACHE.lock().unwrap_or_else(PoisonError::into_inner).iter().find(|(k, _)| *k == key).map(|(_, p)| p.clone());
    if let Some(p) = cached() {
        return Some(p);
    }
    let _running = Run::claim(key);
    if let Some(p) = cached() {
        return Some(p);
    }
    let (img, w, h) = crate::auto_mask::model_sample(src, info, s, MODEL_EDGE);
    let rgb = crate::auto_mask::model_input(&img);
    let sel = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| model(&rgb, w, h))).ok().flatten()?;
    if ![&sel.sky, &sel.water, &sel.vegetation, &sel.person].into_iter().chain(sel.terrain.iter().map(|(_, p)| p)).all(usable) {
        return None;
    }
    let sel = Arc::new(sel);
    // a result of a model that was replaced while it ran is the old model's: it is used for this render, never kept
    crate::auto_mask::keep(&mut CACHE.lock().unwrap_or_else(PoisonError::into_inner), CACHE_LEN, stamp, key, sel.clone());
    Some(sel)
}

/// The analysis `a` with the scene model's selections in place of its own.
pub(crate) fn apply(a: &mut AutoMasks, sel: &SceneSelection) {
    a.sky = sel.sky.clone();
    a.water = sel.water.clone();
    a.vegetation = sel.vegetation.clone();
    a.person = Some(sel.person.clone());
    // only the classes a Landscape mask can reach ([`crate::auto_mask::AutoMasks::for_shape`] takes the first of a name)
    a.terrain.clear();
    for (name, grid) in &sel.terrain {
        if crate::auto_mask::LANDSCAPE_TERRAIN.contains(name) && !a.terrain.iter().any(|(k, _)| k == name) {
            a.terrain.push((name, grid.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcc_develop::MaskShape;

    fn plane(w: usize, h: usize, v: f32) -> Plane {
        Plane { width: w, height: h, data: vec![v; w * h] }
    }

    /// An install or removal empties the scene model's own selections too (with the analyses', [`crate::auto_mask`]).
    #[test]
    fn installing_a_scene_model_empties_its_selections() {
        let _caches = crate::depth_model::GLOBAL_CACHES.lock().unwrap_or_else(PoisonError::into_inner);
        let plane = || Plane { width: 1, height: 1, data: vec![0.5] };
        for present in [true, false] {
            let sel = SceneSelection { sky: plane(), water: plane(), vegetation: plane(), person: plane(), terrain: Vec::new() };
            CACHE.lock().unwrap_or_else(PoisonError::into_inner).push((1, Arc::new(sel)));
            set_scene_model_identified(present.then(|| Arc::new(|_: &[u8], _: usize, _: usize| None) as Arc<SceneModel>), 7);
            assert!(CACHE.lock().unwrap_or_else(PoisonError::into_inner).is_empty(), "present {present}: the selections are forgotten");
        }
    }

    #[test]
    fn the_model_replaces_sky_landscape_and_people_and_keeps_subject() {
        let mut a = crate::auto_mask::analyze(&Rgb32f::new(16, 12));
        let subject = a.subject.clone();
        let sel = SceneSelection {
            sky: plane(4, 3, 0.9),
            water: plane(4, 3, 0.2),
            vegetation: plane(4, 3, 0.3),
            person: plane(4, 3, 0.7),
            terrain: vec![("mountains", plane(4, 3, 0.6))],
        };
        apply(&mut a, &sel);
        assert_eq!(a.for_shape(&MaskShape::Sky), Some(&sel.sky));
        assert_eq!(a.for_shape(&MaskShape::Landscape { class: "Water".into() }), Some(&sel.water));
        assert_eq!(a.for_shape(&MaskShape::Landscape { class: "vegetation".into() }), Some(&sel.vegetation));
        assert_eq!(a.for_shape(&MaskShape::People { person: 0, parts: vec![], who: None, seg: None }), Some(&sel.person));
        assert_eq!(a.for_shape(&MaskShape::Subject), Some(&subject));
        // the other Landscape classes by their loose names; none the model didn't compute
        assert_eq!(a.for_shape(&MaskShape::Landscape { class: "Mountains".into() }), sel.terrain.first().map(|(_, p)| p));
        assert_eq!(a.for_shape(&MaskShape::Landscape { class: "rock".into() }), sel.terrain.first().map(|(_, p)| p));
        assert_eq!(a.for_shape(&MaskShape::Landscape { class: "road".into() }), None);
    }

    /// What a Landscape mask can reach is what is stored (I-A08): a terrain name no class maps to is left out, and of a
    /// name given twice the first stays (it is the one `for_shape` finds).
    #[test]
    fn only_reachable_terrain_is_stored_and_the_first_of_a_name_stays() {
        let mut a = crate::auto_mask::analyze(&Rgb32f::new(16, 12));
        let sel = SceneSelection {
            sky: plane(4, 3, 0.9),
            water: plane(4, 3, 0.2),
            vegetation: plane(4, 3, 0.3),
            person: plane(4, 3, 0.7),
            terrain: vec![
                ("mountains", plane(4, 3, 0.6)),
                ("sidewalk", plane(4, 3, 0.1)),
                ("mountains", plane(4, 3, 0.8)),
                ("natural ground", plane(4, 3, 0.4)),
            ],
        };
        apply(&mut a, &sel);
        let names: Vec<&str> = a.terrain.iter().map(|(k, _)| *k).collect();
        assert_eq!(names, ["mountains", "natural ground"]);
        assert_eq!(a.for_shape(&MaskShape::Landscape { class: "Mountains".into() }), Some(&plane(4, 3, 0.6)), "the first of the name");
        assert_eq!(a.for_shape(&MaskShape::Landscape { class: "soil".into() }), Some(&plane(4, 3, 0.4)));
        // (apply twice: the second selection replaces the first's terrain, it does not add to it)
        apply(&mut a, &SceneSelection { terrain: vec![], ..sel });
        assert!(a.terrain.is_empty());
    }

    #[test]
    fn installing_a_model_moves_the_keys_of_masks_on_automatic_selections_only() {
        use lcc_develop::{Mask, MaskComponent};
        let mask = |shape| {
            vec![Mask {
                id: 1,
                components: vec![MaskComponent { anchor: None, name: None, op: Default::default(), invert: false, shape }],
                ..Default::default()
            }]
        };
        let sky = mask(MaskShape::Sky);
        let radial = mask(MaskShape::Radial { center: lcc_geom::Point::new(0.5, 0.5), rx: 0.2, ry: 0.2, angle: 0.0, feather: 50.0, invert: false });
        let (k_sky, k_radial) = (crate::masks::alpha_key(&sky, 0.0, 64, 48, None), crate::masks::alpha_key(&radial, 0.0, 64, 48, None));
        // (installs and removes the process-wide model: not while another test's is installed)
        let _caches = crate::depth_model::GLOBAL_CACHES.lock().unwrap_or_else(PoisonError::into_inner);
        let before = crate::auto_mask::model_generation();
        set_scene_model(Some(Arc::new(|_: &[u8], _: usize, _: usize| None)));
        set_scene_model(None);
        assert!(crate::auto_mask::model_generation() > before);
        assert_ne!(crate::masks::alpha_key(&sky, 0.0, 64, 48, None), k_sky, "a Sky mask re-renders");
        assert_eq!(crate::masks::alpha_key(&radial, 0.0, 64, 48, None), k_radial, "a radial mask keeps its cache");
    }

    #[test]
    fn malformed_selections_are_not_used() {
        assert!(!usable(&Plane { width: 4, height: 3, data: vec![0.0; 5] }));
        assert!(!usable(&plane(0, 0, 0.0)));
        assert!(!usable(&plane(2, 2, f32::NAN)));
        assert!(usable(&plane(2, 2, 0.5)));
    }

    // --- the model hook: `selection()` -------------------------------------------------------

    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Source size and the model input it makes (the long edge goes to [`MODEL_EDGE`]): no other
    /// test's photo has this shape, so a model installed here is only counted for this test's.
    const SRC: (usize, usize) = (48, 18);
    const INPUT: (usize, usize) = (MODEL_EDGE, MODEL_EDGE * 18 / 48);

    /// A photo that brightens from left to right; `seed` makes another photo of it.
    fn photo(seed: f32) -> Rgb32f {
        Rgb32f::from_fn(SRC.0, SRC.1, |x, _| [0.1 + 0.8 * x as f32 / SRC.0 as f32 + 0.001 * seed, 0.3, 0.3])
    }

    /// Installs a counting model for the scope of a test and takes it out again, also when the test fails.
    /// `make` builds the selection from the model's input grid (the model sees only photos of this shape).
    struct Installed {
        model: Arc<SceneModel>,
        runs: Arc<AtomicUsize>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl Installed {
        fn new(make: impl Fn(Plane) -> Option<SceneSelection> + Send + Sync + 'static) -> Installed {
            let lock = crate::depth_model::GLOBAL_CACHES.lock().unwrap_or_else(PoisonError::into_inner);
            let runs = Arc::new(AtomicUsize::new(0));
            let counted = runs.clone();
            let model: Arc<SceneModel> = Arc::new(move |rgb: &[u8], w: usize, h: usize| {
                if (w, h) != INPUT {
                    return None;
                }
                counted.fetch_add(1, Ordering::SeqCst);
                // the red channel as a grid: it follows the photo's own left-to-right brightening
                let sky = Plane { width: w, height: h, data: (0..w * h).map(|i| f32::from(rgb[i * 3]) / 255.0).collect() };
                make(sky)
            });
            set_scene_model(Some(model.clone()));
            Installed { model, runs, _lock: lock }
        }

        /// Forget what was cached (installing the same model again).
        fn forget(&self) {
            set_scene_model(Some(self.model.clone()));
        }

        fn runs(&self) -> usize {
            self.runs.load(Ordering::SeqCst)
        }
    }

    impl Drop for Installed {
        fn drop(&mut self) {
            set_scene_model(None);
        }
    }

    fn valid(sky: Plane) -> SceneSelection {
        SceneSelection {
            sky,
            water: plane(2, 2, 0.1),
            vegetation: plane(2, 2, 0.2),
            person: plane(2, 2, 0.3),
            terrain: vec![("mountains", plane(2, 2, 0.4))],
        }
    }

    fn flipped(h: bool, v: bool) -> DevelopSettings {
        let mut s = DevelopSettings::default();
        s.crop.flip_h = h;
        s.crop.flip_v = v;
        s
    }

    #[test]
    fn the_model_runs_once_per_photo_and_a_second_call_takes_the_cached_selection() {
        let m = Installed::new(|sky| Some(valid(sky)));
        let (src, info, s) = (photo(1.0), SourceInfo::default(), DevelopSettings::default());
        let a = selection(&src, &info, &s).expect("the model's selection");
        let b = selection(&src, &info, &s).unwrap();
        assert_eq!(m.runs(), 1, "the second call ran the model again");
        assert!(Arc::ptr_eq(&a, &b));
        // another photo: its own run
        assert!(selection(&photo(2.0), &info, &s).is_some());
        assert_eq!(m.runs(), 2);
        // installing a model (or taking it out) drops what was cached
        set_scene_model(Some(Arc::new(|_: &[u8], _: usize, _: usize| None)));
        assert!(selection(&src, &info, &s).is_none(), "the replaced model says it can't");
    }

    #[test]
    fn the_cache_keeps_the_last_eight_photos_and_drops_the_oldest() {
        let m = Installed::new(|sky| Some(valid(sky)));
        let (info, s) = (SourceInfo::default(), DevelopSettings::default());
        for seed in 0..=CACHE_LEN {
            assert!(selection(&photo(10.0 + seed as f32), &info, &s).is_some());
        }
        assert_eq!(m.runs(), CACHE_LEN + 1);
        // the newest is still there, the first is not
        assert!(selection(&photo(10.0 + CACHE_LEN as f32), &info, &s).is_some());
        assert_eq!(m.runs(), CACHE_LEN + 1, "the newest photo was dropped");
        assert!(selection(&photo(10.0), &info, &s).is_some());
        assert_eq!(m.runs(), CACHE_LEN + 2, "the oldest photo was kept past the cache's length");
    }

    /// A selection the model gets wrong in any one of its five groups of grids (a sky, water,
    /// vegetation, person, or one of the terrain classes: wrong data length, no cells, NaN) is not
    /// used: the photo's own analysis stands.
    #[test]
    fn a_selection_with_any_malformed_grid_is_not_used() {
        let corrupt: [(&str, fn(&mut SceneSelection)); 5] = [
            ("sky", |s| s.sky.data.truncate(7)),
            ("water", |s| s.water = plane(0, 0, 0.0)),
            ("vegetation", |s| s.vegetation.data[0] = f32::NAN),
            ("person", |s| s.person.data.push(0.5)),
            ("terrain", |s| s.terrain.push(("rock", plane(2, 2, f32::INFINITY)))),
        ];
        for (i, (which, bad)) in corrupt.into_iter().enumerate() {
            let _m = Installed::new(move |sky| {
                let mut sel = valid(sky);
                bad(&mut sel);
                Some(sel)
            });
            let got = selection(&photo(20.0 + i as f32), &SourceInfo::default(), &DevelopSettings::default());
            assert!(got.is_none(), "a malformed {which} grid was used");
        }
        // the same model with sound grids (and no terrain classes at all) is used
        let _m = Installed::new(|sky| Some(SceneSelection { terrain: vec![], ..valid(sky) }));
        assert!(selection(&photo(30.0), &SourceInfo::default(), &DevelopSettings::default()).is_some());
    }

    /// A model that fails (says it can't, or panics) gives nothing, and is asked again next time:
    /// a failure is not remembered as the photo's selection.
    #[test]
    fn a_failing_model_gives_nothing_and_is_asked_again() {
        for panics in [false, true] {
            let m = Installed::new(move |_| if panics { panic!("the model failed") } else { None });
            let (src, info, s) = (photo(40.0), SourceInfo::default(), DevelopSettings::default());
            assert!(selection(&src, &info, &s).is_none());
            assert!(selection(&src, &info, &s).is_none());
            assert_eq!(m.runs(), 2, "panics {panics}: the failure was cached");
        }
        // and no model: nothing, without a run
        assert!(selection(&photo(41.0), &SourceInfo::default(), &DevelopSettings::default()).is_none());
    }

    /// Two renders of one photo at once: the second waits for the first's run and takes its result.
    #[test]
    fn two_renders_of_one_photo_run_the_model_once() {
        let m = Installed::new(|sky| {
            std::thread::sleep(std::time::Duration::from_millis(150));
            Some(valid(sky))
        });
        let (src, info, s) = (photo(50.0), SourceInfo::default(), DevelopSettings::default());
        let (a, b) = std::thread::scope(|t| {
            let a = t.spawn(|| selection(&src, &info, &s));
            let b = t.spawn(|| selection(&src, &info, &s));
            (a.join().unwrap(), b.join().unwrap())
        });
        assert_eq!(m.runs(), 1, "the model ran for both");
        assert!(Arc::ptr_eq(&a.unwrap(), &b.unwrap()));
    }

    /// Two photos' selections are found at once (a model on each graphics card): the model here gives an answer only
    /// once both photos are in it, which one lock for every photo never allowed.
    #[test]
    fn two_photos_run_the_model_at_the_same_time() {
        let inside = Arc::new((Mutex::new(0usize), Condvar::new()));
        let both = inside.clone();
        let m = Installed::new(move |sky| {
            let (n, cv) = &*both;
            let mut n = n.lock().unwrap();
            *n += 1;
            cv.notify_all();
            let (n, waited) = cv.wait_timeout_while(n, std::time::Duration::from_secs(10), |n| *n < 2).unwrap();
            (!waited.timed_out() && *n >= 2).then(|| valid(sky))
        });
        let (info, s) = (SourceInfo::default(), DevelopSettings::default());
        let (a, b) = (photo(60.0), photo(61.0));
        let (a, b) = std::thread::scope(|t| {
            let a = t.spawn(|| selection(&a, &info, &s));
            let b = t.spawn(|| selection(&b, &info, &s));
            (a.join().unwrap(), b.join().unwrap())
        });
        assert!(a.is_some() && b.is_some(), "the second photo waited for the first one's run");
        assert_eq!(m.runs(), 2);
    }

    /// The model is given the photo as it is, not as the crop's flips show it, and its grids are
    /// stored in that frame (the render's own flips are applied once, when a grid is sampled): with
    /// Flip H on, the Sky grid shown is the mirror of the unflipped one, whichever of the two the
    /// model ran for (review: the model was fed the flipped photo, so the mask was mirrored).
    #[test]
    fn a_flipped_photo_gets_the_mirror_of_the_sky() {
        let m = Installed::new(|sky| Some(valid(sky)));
        let (src, info) = (photo(60.0), SourceInfo::default());
        // (the model runs afresh for each: `forget` empties the caches, so what is checked is what
        // the model was given, not what an earlier run left)
        let shown = |s: &DevelopSettings| {
            m.forget();
            let a = crate::auto_mask::for_source(&src, &info, s);
            let frame = crate::geometry::Frame::new(SRC.0, SRC.1, s, true);
            crate::auto_mask::sample(&a.sky, &frame, SRC.0, SRC.1)
        };
        let plain = shown(&DevelopSettings::default());
        assert!(
            plain.get(SRC.0 - 3, 4) > plain.get(2, 4) + 0.1,
            "the model's sky brightens to the right: {} {}",
            plain.get(2, 4),
            plain.get(SRC.0 - 3, 4)
        );
        let mirrored = shown(&flipped(true, false));
        let upside_down = shown(&flipped(false, true));
        let both = shown(&flipped(true, true));
        assert_eq!(m.runs(), 4);
        for (x, y) in [(2, 4), (10, 9), (SRC.0 - 3, 4), (SRC.0 - 1, 17)] {
            let want = |fx: usize, fy: usize| plain.get(fx, fy);
            let cases = [
                ("Flip H", mirrored.get(x, y), want(SRC.0 - 1 - x, y)),
                ("Flip V", upside_down.get(x, y), want(x, SRC.1 - 1 - y)),
                ("Flip H and V", both.get(x, y), want(SRC.0 - 1 - x, SRC.1 - 1 - y)),
            ];
            for (what, got, mirror) in cases {
                assert!((got - mirror).abs() < 1e-4, "({x}, {y}) {what}: {got}, the unflipped one mirrored {mirror}");
            }
        }
    }

    /// Flipping the photo is not another photo: the model's selection (and the analysis) is kept.
    #[test]
    fn toggling_a_flip_does_not_run_the_model_again() {
        let m = Installed::new(|sky| Some(valid(sky)));
        let (src, info) = (photo(70.0), SourceInfo::default());
        let first = crate::auto_mask::for_source(&src, &info, &DevelopSettings::default());
        assert_eq!(m.runs(), 1);
        for s in [flipped(true, false), flipped(false, true), flipped(true, true)] {
            assert!(selection(&src, &info, &s).is_some());
            assert!(Arc::ptr_eq(&first, &crate::auto_mask::for_source(&src, &info, &s)), "a flip analysed the photo again");
        }
        assert_eq!(m.runs(), 1, "a flip ran the model again");
    }

    /// A model replaced while it runs: its result is used for the render it was started for, but not kept as the new
    /// model's answer for the photo (it would be shown for as long as the cache holds it).
    #[test]
    fn a_result_of_a_model_replaced_while_it_ran_is_not_kept() {
        let m = Installed::new(|sky| Some(valid(sky)));
        let (src, info, s) = (photo(80.0), SourceInfo::default(), DevelopSettings::default());
        // the first run installs another model (a settings change in the middle of the run)
        let replaced = Arc::new(AtomicUsize::new(0));
        let counted = replaced.clone();
        let newer: Arc<SceneModel> = Arc::new(move |rgb: &[u8], w: usize, h: usize| {
            if (w, h) != INPUT {
                return None;
            }
            counted.fetch_add(1, Ordering::SeqCst);
            Some(valid(Plane { width: w, height: h, data: vec![f32::from(rgb[0]); w * h] }))
        });
        let swapper = newer.clone();
        set_scene_model(Some(Arc::new(move |rgb: &[u8], w: usize, h: usize| {
            if (w, h) != INPUT {
                return None;
            }
            set_scene_model(Some(swapper.clone()));
            Some(valid(Plane { width: w, height: h, data: vec![f32::from(rgb[0]); w * h] }))
        })));
        assert!(selection(&src, &info, &s).is_some(), "the run still answers its own render");
        assert_eq!(replaced.load(Ordering::SeqCst), 0);
        // the new model is asked, not handed the old one's answer
        assert!(selection(&src, &info, &s).is_some());
        assert_eq!(replaced.load(Ordering::SeqCst), 1, "the old model's result was kept for the new one");
        assert_eq!(m.runs(), 0);
    }
}
