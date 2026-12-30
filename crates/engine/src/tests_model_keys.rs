//! A kept picture of a photo with an automatic-selection mask (Subject, Sky, Landscape, Depth Range) is made by an AI
//! model, so it is keyed by which model that is (`KeyTerms::models_identity`: a hash of the installed model's folder,
//! file lengths and modification times, taken once by the installer). A model replaced by another while one was
//! installed (the installed bits did not change) renders those photos again, in this launch and in the next, and a
//! launch that has the same model files reads the same keys and finds what the last one kept. The files are statted
//! once, when the installer installs: a model file replaced in place while the app runs is noticed at the next launch
//! (which installs from its new stat), not before, and until then what is made with the new file is kept under the
//! old file's name.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lcc_catalog::{Photo, PhotoId};
use lcc_develop::{Mask, MaskComponent, MaskOp, MaskShape};
use lcc_pipeline::auto_mask::{self, ModelSlot};
use lcc_preview::Hash128;

use crate::Session;
use crate::media::{self, KeyTerms, RenderJob};

/// Held by every test that installs or removes an AI model (they are process-wide), so two do not replace each other's
/// model mid-test.
static MODELS: Mutex<()> = Mutex::new(());

/// The process-wide AI models, taken for one test: none installed when it starts, and none when it ends (whatever it
/// does, a panic included). Installs go through the pipeline functions the engine's installers call
/// (`set_*_model_identified`), with a model that finds nothing (the photo analysis stands in).
pub(crate) struct Models(#[allow(dead_code)] MutexGuard<'static, ()>);

impl Models {
    pub(crate) fn take() -> Models {
        let guard = MODELS.lock().unwrap_or_else(PoisonError::into_inner);
        Models::remove_all();
        Models(guard)
    }

    /// `slot`'s model, installed as the model named `identity` (it replaces the one there).
    pub(crate) fn install(&self, slot: ModelSlot, identity: u64) {
        match slot {
            ModelSlot::Subject => auto_mask::set_subject_model_identified(Some(Arc::new(|_: &[u8], _: usize, _: usize| None)), identity),
            ModelSlot::Scene => lcc_pipeline::scene_model::set_scene_model_identified(Some(Arc::new(|_: &[u8], _: usize, _: usize| None)), identity),
            ModelSlot::Depth => lcc_pipeline::depth_model::set_depth_model_identified(Some(Arc::new(|_: &[u8], _: usize, _: usize| None)), identity),
        }
    }

    /// Every model installed, each as a model of its own.
    pub(crate) fn install_all(&self) {
        for (i, slot) in ModelSlot::ALL.into_iter().enumerate() {
            self.install(slot, 0x1000 + i as u64);
        }
    }

    fn remove_all() {
        auto_mask::set_subject_model_identified(None, 0);
        lcc_pipeline::scene_model::set_scene_model_identified(None, 0);
        lcc_pipeline::depth_model::set_depth_model_identified(None, 0);
    }
}

impl Drop for Models {
    fn drop(&mut self) {
        Models::remove_all();
    }
}

/// A scratch folder that is gone at the end of the test.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("lcc-model-keys-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The demo session of a launch with its disk cache in `cache` (the same folder in each launch of one test), the photo
/// whose masks use an automatic selection (a Subject mask), and another photo of other pixels with none.
fn launch(cache: &Path) -> (Session, PhotoId, PhotoId) {
    let mut s = Session::with_demo();
    s.media.attach_disk_cache(cache, 1 << 30);
    let ids: Vec<PhotoId> = s.catalog.photos().map(|p| p.id).collect();
    let a = ids[0];
    let content = |id: PhotoId| media::pixels_key(s.catalog.photo(id).unwrap());
    let b = *ids.iter().find(|id| content(**id) != content(a)).expect("the demo has photos of different pixels");
    let mut d = (*s.develop_of(a).unwrap()).clone();
    d.masks = vec![Mask {
        components: vec![MaskComponent { anchor: None, name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Subject }],
        ..Default::default()
    }];
    s.set_develop(a, d, "test").unwrap();
    (s, a, b)
}

fn photo(s: &Session, id: PhotoId) -> Photo {
    (**s.catalog.photo(id).unwrap()).clone()
}

/// The drawn size the loupe asks for here: small enough for a demo photo's view to serve it.
const CANVAS: (usize, usize) = (400, 300);

/// Every kind of kept picture of one photo, as the jobs and keys of the session see it now.
struct Kept {
    loupe: RenderJob,
    tile: RenderJob,
    thumb: RenderJob,
    full: Hash128,
    /// The in-memory job key (it follows the model generation, too).
    memory: u64,
}

impl Kept {
    fn of(s: &mut Session, id: PhotoId) -> Kept {
        let own = (*s.develop_of(id).unwrap()).clone();
        let p = photo(s, id);
        Kept {
            loupe: s.loupe_job(id, CANVAS.0, CANVAS.1, true).unwrap(),
            tile: s.variant_job(id, &own, 128).unwrap(),
            thumb: s.thumb_job(id, 256).unwrap(),
            full: Session::full_view_key(&p, s.view_terms(&p)),
            memory: s.render_job(id, CANVAS.0, CANVAS.1, false, true).unwrap().key,
        }
    }

    fn view(&self) -> Hash128 {
        self.loupe.view_cache.as_ref().unwrap().asked()
    }

    fn tile_key(&self) -> Hash128 {
        self.tile.cache.as_ref().unwrap().asked()
    }

    fn thumb_key(&self) -> Hash128 {
        self.thumb.cache.as_ref().unwrap().asked()
    }

    /// The four kept keys, by name (the in-memory key is apart: it moves with every install).
    fn keys(&self) -> [(&'static str, Hash128); 4] {
        [("loupe view", self.view()), ("variant tile", self.tile_key()), ("grid thumbnail", self.thumb_key()), ("1:1 preview", self.full)]
    }

    /// Whether a render with these keys would find its picture kept: the loupe's view served, the tile, the grid thumbnail
    /// and the 1:1 preview present.
    fn hits(&self, s: &Session) -> [(&'static str, bool); 4] {
        let held = |key: Hash128| s.media.rendered.contains(key);
        [
            ("loupe view", self.loupe.cached_view().is_some()),
            ("variant tile", held(self.tile_key())),
            ("grid thumbnail", held(self.thumb_key())),
            ("1:1 preview", held(self.full)),
        ]
    }

    /// Render what is missing and keep a 1:1 preview (what Build 1:1 Previews does).
    fn render_and_keep(self, s: &Session) {
        let key = self.full;
        for job in [self.loupe, self.tile, self.thumb] {
            let r = job.run();
            assert!(r.rendered.is_ok(), "{:?}", r.rendered.err());
        }
        s.media.rendered.put(key, Arc::new(lcc_raster::Rgba8::new(2, 2)));
    }
}

/// Wait for the cache's writer thread to have written every one of `keys` to the disk (a kept picture is written after a
/// moment), and say whether it did.
fn written(s: &Session, keys: &[Hash128]) -> bool {
    for _ in 0..200 {
        if keys.iter().all(|k| s.media.rendered.disk().is_some_and(|d| d.dims(*k).is_some())) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    false
}

/// A model replaced by another (the same models installed, so the installed bits do not move) changes every kept key of a
/// photo whose masks use an automatic selection: the loupe's view, the 1:1 preview, a tile and the grid thumbnail miss and
/// render again, under the key of the new model; the old model's pictures stay where they were and are found again when
/// that model comes back. A photo with no such mask has no key that moves.
#[test]
fn a_model_replaced_by_another_renders_the_ai_mask_photos_pictures_again() {
    let models = Models::take();
    let cache = Scratch::new("replace");
    let (mut s, a, b) = launch(&cache.0);
    let plain_of = |s: &mut Session| {
        let kept = Kept::of(s, b);
        (kept.keys().map(|(_, k)| k), kept.memory)
    };
    let plain_before = plain_of(&mut s);
    assert_eq!(s.view_terms(&photo(&s, b)), KeyTerms::default(), "the other photo uses no AI mask: no term at all");

    models.install(ModelSlot::Subject, 0xA);
    assert!(auto_mask::has_subject_model());
    let with_a = Kept::of(&mut s, a);
    assert_ne!(s.view_terms(&photo(&s, a)).models_identity, 0, "an AI mask photo has the model in its keys");
    let (keys_a, memory_a) = (with_a.keys().map(|(_, k)| k), with_a.memory);
    with_a.render_and_keep(&s);
    let again = Kept::of(&mut s, a);
    for (kind, hit) in again.hits(&s) {
        assert!(hit, "{kind}: made under the model, found under it");
    }

    // another model replaces it: nothing about the installed bits has moved
    models.install(ModelSlot::Subject, 0xB);
    assert!(auto_mask::has_subject_model());
    let with_b = Kept::of(&mut s, a);
    assert_ne!(with_b.memory, memory_a, "the in-memory key moves");
    for ((kind, key_b), key_a) in with_b.keys().into_iter().zip(keys_a) {
        assert_ne!(key_b, key_a, "{kind}: another model, another key");
    }
    for (kind, hit) in with_b.hits(&s) {
        assert!(!hit, "{kind}: what the old model made is not served");
    }
    let keys_b = with_b.keys().map(|(_, k)| k);
    with_b.render_and_keep(&s);
    let found = Kept::of(&mut s, a);
    for (kind, hit) in found.hits(&s) {
        assert!(hit, "{kind}: rendered again, and kept under the new model");
    }

    // the old model back: its pictures are still there
    models.install(ModelSlot::Subject, 0xA);
    let back = Kept::of(&mut s, a);
    assert_eq!(back.keys().map(|(_, k)| k), keys_a, "the same model is the same keys (a launch counts nothing in them)");
    for (kind, hit) in back.hits(&s) {
        assert!(hit, "{kind}: the old model's picture is found when it is back");
    }
    assert_ne!(keys_a, keys_b);

    // the photo with no AI mask never moved
    assert_eq!(plain_of(&mut s).0, plain_before.0, "a photo with no AI mask keeps its kept keys");
    assert_eq!(s.view_terms(&photo(&s, b)), KeyTerms::default());
}

/// Each of the three models is its own part of the name: replacing the scene model or the depth model moves the keys too,
/// and one model's identity is not another slot's.
#[test]
fn each_of_the_three_models_is_part_of_the_name() {
    let models = Models::take();
    let cache = Scratch::new("slots");
    let (mut s, a, _) = launch(&cache.0);
    let keys = |s: &mut Session| Kept::of(s, a).keys().map(|(_, k)| k);
    let none = keys(&mut s);
    let mut seen = vec![none];
    for slot in ModelSlot::ALL {
        models.install(slot, 0x77);
        let one = keys(&mut s);
        assert!(!seen.contains(&one), "{slot:?}: installed, and not the state of another slot");
        seen.push(one);
        models.install(slot, 0x78);
        let replaced = keys(&mut s);
        assert!(!seen.contains(&replaced), "{slot:?}: replaced by another model");
        seen.push(replaced);
    }
}

/// A model whose files are unchanged is the same in the next launch: what the last launch kept is found, and a model
/// file replaced at the same path (another size, or the same size written later) is not. The launch installs the model
/// as its installer does, from the file's own stat.
#[test]
fn a_restart_with_the_same_model_files_finds_what_was_kept_and_a_replaced_file_does_not() {
    let models = Models::take();
    let cache = Scratch::new("restart-cache");
    let model = Scratch::new("restart-model");
    let weights = model.0.join("model.safetensors");
    let t0 = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let write = |bytes: usize, at: std::time::SystemTime| {
        std::fs::write(&weights, vec![5u8; bytes]).unwrap();
        std::fs::File::options().write(true).open(&weights).unwrap().set_modified(at).unwrap();
    };
    // (what the installer does: one stat of the model's files at install time, recorded with the model)
    let install = |models: &Models| {
        let identity = crate::segment::identity::model_identity(&model.0, ["model.safetensors"]);
        models.install(ModelSlot::Subject, identity);
    };
    write(4096, t0);

    // the first launch renders under the model and keeps its pictures
    install(&models);
    let (mut first, a, _) = launch(&cache.0);
    let kept = Kept::of(&mut first, a);
    let keys = kept.keys().map(|(_, k)| k);
    kept.render_and_keep(&first);
    let disk_keys: Vec<Hash128> = keys[..3].to_vec();
    assert!(written(&first, &disk_keys), "the kept pictures reach the disk");
    drop(first);

    // the next launch: nothing counted, the model installed again from the same files
    auto_mask::set_subject_model_identified(None, 0);
    install(&models);
    let (mut next, a, _) = launch(&cache.0);
    let found = Kept::of(&mut next, a);
    assert_eq!(found.keys().map(|(_, k)| k), keys, "the same keys in the next launch");
    for (kind, hit) in found.hits(&next).into_iter().take(3) {
        assert!(hit, "{kind}: kept by the last launch, found by this one");
    }
    drop(next);

    // the model file is replaced in place (a longer file at the same time, then the same length written later)
    for (bytes, at) in [(4097, t0), (4096, t0 + std::time::Duration::from_secs(60))] {
        write(bytes, at);
        auto_mask::set_subject_model_identified(None, 0);
        install(&models);
        let (mut changed, a, _) = launch(&cache.0);
        let new = Kept::of(&mut changed, a);
        for ((kind, key), old) in new.keys().into_iter().zip(keys) {
            assert_ne!(key, old, "{kind}: a replaced model file is another model ({bytes} bytes)");
        }
        for (kind, hit) in new.hits(&changed).into_iter().take(3) {
            assert!(!hit, "{kind}: the pictures the old file's model made are not served ({bytes} bytes)");
        }
    }
}

/// A 1:1 preview made before the other models came, or before any, is found by a discard whichever models are installed
/// now: the states hold none and each model alone. A model that was replaced is not guessed (its identity is not kept).
#[test]
fn discarding_one_to_one_previews_finds_those_built_before_the_other_models_came() {
    let models = Models::take();
    let cache = Scratch::new("discard");
    let (s, a, b) = launch(&cache.0);
    models.install(ModelSlot::Subject, 0x11);
    models.install(ModelSlot::Scene, 0x22);
    let p = photo(&s, a);
    let now = s.view_terms(&p);
    assert_ne!(now.models_identity, 0);
    let img = || Arc::new(lcc_raster::Rgba8::new(2, 2));
    let under = |identity: u64| Session::full_view_key(&p, KeyTerms { models_identity: identity, ..now });
    let (none, subject_alone, scene_alone) =
        (under(0), under(media::models_identity_alone(ModelSlot::Subject)), under(media::models_identity_alone(ModelSlot::Scene)));
    assert!(none != subject_alone && subject_alone != scene_alone && scene_alone != under(now.models_identity), "four states, four keys");
    for key in [none, subject_alone, scene_alone, under(now.models_identity)] {
        s.media.rendered.put(key, img());
    }
    // (another photo's, which the discard of this one must leave)
    let other = Session::full_view_key(&photo(&s, b), s.view_terms(&photo(&s, b)));
    s.media.rendered.put(other, img());
    // one made under a subject model that was replaced since, which no state names
    let replaced = under(0x9999);
    s.media.rendered.put(replaced, img());
    let r = crate::cmd::previews::discard_full(&s, &[a], None);
    assert_eq!(r.removed, 4, "none, the subject model alone, the scene model alone, and the one now");
    for key in [none, subject_alone, scene_alone] {
        assert!(!s.media.rendered.contains(key));
    }
    assert!(s.media.rendered.contains(replaced), "the picture of a replaced model is left to the cache's own eviction");
    assert!(s.media.rendered.contains(other));
}

/// Models that no photo uses are no term: a photo with no automatic mask has the keys it had before models existed, with
/// every model installed. (The golden keys of `tests_cache_keys` pin the same for a term of 0.)
#[test]
fn a_photo_with_no_automatic_mask_has_no_model_term_whatever_is_installed() {
    let models = Models::take();
    let cache = Scratch::new("plain");
    let (mut s, _, b) = launch(&cache.0);
    let before = Kept::of(&mut s, b);
    let keys = before.keys().map(|(_, k)| k);
    models.install_all();
    let after = Kept::of(&mut s, b);
    assert_eq!(after.keys().map(|(_, k)| k), keys, "no mask, no model in its kept keys");
    assert_eq!(s.view_terms(&photo(&s, b)), KeyTerms::default());
    // (and a manual mask, such as a brush, is not an automatic selection either)
    let mut d = (*s.develop_of(b).unwrap()).clone();
    d.masks = vec![Mask {
        components: vec![MaskComponent {
            anchor: None,
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Linear { start: lcc_geom::Point::new(0.0, 0.0), end: lcc_geom::Point::new(0.0, 1.0) },
        }],
        ..Default::default()
    }];
    s.set_develop(b, d, "test").unwrap();
    assert_eq!(s.view_terms(&photo(&s, b)).models_identity, 0, "a gradient needs no model");
}

/// The engine's installers (the Subject, scene and depth models) record the identity of the files they install, and a
/// model installed from another folder or with another file is another one, with the installed state unchanged. (Only a
/// build with AI masks installs anything.)
#[cfg(feature = "sam")]
#[test]
fn the_installers_record_the_identity_of_the_files_they_install() {
    use crate::segment::depth::DepthMasks;
    use crate::segment::identity::model_identity;
    use crate::segment::scene::SceneMasks;
    use crate::segment::subject::Subject;

    let _models = Models::take();
    let activity = crate::activity::Activity::default();
    let folder = |tag: &str, weights: usize| {
        let dir = Scratch::new(tag);
        std::fs::write(dir.0.join("model.safetensors"), vec![3u8; weights]).unwrap();
        std::fs::write(dir.0.join("config.json"), b"{}").unwrap();
        dir
    };
    let (one, two) = (folder("installer-1", 64), folder("installer-2", 65));
    let names = |files: &'static [lcc_segment::fetch::FileSpec<'static>]| files.iter().map(|f| f.name).collect::<Vec<_>>();
    let (subject_files, scene_files, depth_files) =
        (names(lcc_segment::fetch::BIREFNET_FILES), names(lcc_segment::models::SCENE_FILES), names(lcc_segment::models::DEPTH_FILES));
    let mut subject = Subject::default();
    let (mut scene, mut depth) = (SceneMasks::default(), DepthMasks::default());
    let mut identities = Vec::new();
    for dir in [&one.0, &two.0] {
        subject.dir = Some(dir.clone());
        subject.sync(&activity);
        scene.sync(Some(dir.clone()), &activity);
        depth.sync(Some(dir.clone()), &activity);
        assert!(subject.active() && scene.active() && depth.active(), "all three installed");
        for (slot, files) in [(ModelSlot::Subject, &subject_files), (ModelSlot::Scene, &scene_files), (ModelSlot::Depth, &depth_files)] {
            let recorded = auto_mask::model_identity(slot);
            assert_eq!(recorded, model_identity(dir, files.iter().copied()), "{slot:?}: the identity of the files in {dir:?}");
            assert_ne!(recorded, auto_mask::MODEL_IDENTITY_UNKNOWN, "{slot:?}: the installer knew its model");
            identities.push((slot, recorded));
        }
    }
    for slot in ModelSlot::ALL {
        let of: Vec<u64> = identities.iter().filter(|(s, _)| *s == slot).map(|(_, id)| *id).collect();
        assert_ne!(of[0], of[1], "{slot:?}: another folder, another model, with the installed state as it was");
    }
    subject.dir = None;
    subject.sync(&activity);
    scene.sync(None, &activity);
    depth.sync(None, &activity);
    assert_eq!(media::models_identity(), 0, "removed: no model");
}

/// A photo with no AI mask and the global Lens Blur on reads a model too (its distance map): installing or replacing
/// one moves its keys, and a job built before the model came keeps its picture under the model it ran with.
#[test]
fn a_lens_blur_photo_is_keyed_by_the_models_installed() {
    let models = Models::take();
    let cache = Scratch::new("lens-blur");
    let (mut s, _, b) = launch(&cache.0);
    let mut d = (*s.develop_of(b).unwrap()).clone();
    d.lens_blur.enabled = true;
    d.lens_blur.amount = 50.0;
    s.set_develop(b, d.clone(), "test").unwrap();
    assert_eq!(s.view_terms(&photo(&s, b)).models_identity, 0, "no model installed");
    let early = Kept::of(&mut s, b);
    let early_memory = early.memory;
    models.install(ModelSlot::Depth, 0xA);
    let installed = Kept::of(&mut s, b);
    assert_ne!(s.view_terms(&photo(&s, b)).models_identity, 0, "the model is in its keys");
    assert_ne!(installed.memory, early_memory, "what is on screen is rendered again");
    for job in [early.loupe, early.tile, early.thumb] {
        assert!(job.run().rendered.is_ok());
    }
    for (kind, hit) in installed.hits(&s).into_iter().take(3) {
        assert!(hit, "{kind}: made with the model, found by a job built with it");
    }
    models.install(ModelSlot::Depth, 0xB);
    assert_ne!(Kept::of(&mut s, b).memory, installed.memory, "another model");
    // an amount of zero blurs nothing and reads no model
    d.lens_blur.amount = 0.0;
    s.set_develop(b, d, "test").unwrap();
    assert_eq!(s.view_terms(&photo(&s, b)), KeyTerms::default());
}

/// A job is built, waits, and runs: the picture it makes is kept under the models installed when it ran, not those it was
/// built with. A job built before a model was installed (the first renders of a launch: the models come after the session
/// starts) that runs after it would otherwise leave the new model's picture under the key of no model, which a later
/// request with no model (the model not installed yet in the next launch) is served.
#[test]
fn a_render_is_kept_under_the_models_installed_when_it_ran_not_when_it_was_built() {
    let models = Models::take();
    let cache = Scratch::new("late-install");
    let (mut s, a, _) = launch(&cache.0);
    // built with no model installed
    let early = Kept::of(&mut s, a);
    let early_keys = early.keys().map(|(_, k)| k);
    models.install(ModelSlot::Subject, 0xA);
    let installed = Kept::of(&mut s, a);
    let installed_keys = installed.keys().map(|(_, k)| k);
    for (early, installed) in early_keys.iter().zip(installed_keys).take(3) {
        assert_ne!(*early, installed, "the model is in the keys");
    }
    for job in [early.loupe, early.tile, early.thumb] {
        let r = job.run();
        assert!(r.rendered.is_ok(), "{:?}", r.rendered.err());
    }
    for (kind, hit) in installed.hits(&s).into_iter().take(3) {
        assert!(hit, "{kind}: made with the model, found by a job built with it");
    }
    for ((kind, key), asked) in installed.keys().into_iter().zip(early_keys).take(3) {
        assert!(!s.media.rendered.contains(asked) || key == asked, "{kind}: nothing is kept under the key of no model");
    }
    // the same the other way: a model removed while the job waited
    let (mut s, a, _) = launch(&cache.0);
    models.install(ModelSlot::Subject, 0xB);
    let waiting = Kept::of(&mut s, a);
    let waiting_keys = waiting.keys().map(|(_, k)| k);
    auto_mask::set_subject_model_identified(None, 0);
    let removed = Kept::of(&mut s, a);
    for job in [waiting.loupe, waiting.tile, waiting.thumb] {
        assert!(job.run().rendered.is_ok());
    }
    for (kind, hit) in removed.hits(&s).into_iter().take(3) {
        assert!(hit, "{kind}: made with no model, found by a job built with none");
    }
    for (kind, key) in waiting_keys.iter().zip(["loupe view", "variant tile", "grid thumbnail"]).map(|(k, n)| (n, *k)).take(3) {
        assert!(!s.media.rendered.contains(key), "{kind}: nothing is kept under the key of the model that was removed");
    }
}

/// A model that goes (removed, with no identity of its own) leaves no identity behind: what is kept with none installed
/// is under the key of none, in every slot.
#[test]
fn a_removed_model_leaves_no_identity() {
    let models = Models::take();
    assert_eq!(media::models_identity(), 0, "none installed");
    for slot in ModelSlot::ALL {
        models.install(slot, 0x31);
        assert_ne!(auto_mask::model_identity(slot), 0, "{slot:?}: installed");
        match slot {
            ModelSlot::Subject => auto_mask::set_subject_model_identified(None, 0),
            ModelSlot::Scene => lcc_pipeline::scene_model::set_scene_model_identified(None, 0),
            ModelSlot::Depth => lcc_pipeline::depth_model::set_depth_model_identified(None, 0),
        }
        assert_eq!(auto_mask::model_identity(slot), 0, "{slot:?}: removed");
    }
    assert_eq!(media::models_identity(), 0, "all removed");
}

/// A render during which the models changed may have used either one: it is shown, and kept under neither key (the key of
/// the one that was there when it began would name a picture that may be the other's).
#[test]
fn a_render_during_which_a_model_was_installed_is_kept_nowhere() {
    let models = Models::take();
    let cache = Scratch::new("during");
    let (mut s, a, _) = launch(&cache.0);
    // the Subject model installs the scene model when the render asks it for a selection
    let installing = || {
        auto_mask::set_subject_model_identified(
            Some(Arc::new(|_: &[u8], _: usize, _: usize| {
                lcc_pipeline::scene_model::set_scene_model_identified(Some(Arc::new(|_: &[u8], _: usize, _: usize| None)), 0x99);
                None
            })),
            0xC,
        );
    };
    installing();
    let before = Kept::of(&mut s, a);
    let before_keys = before.keys().map(|(_, k)| k);
    let generation = auto_mask::model_generation();
    // (a tile: kept at once, where a view is queued for the disk after a quiet moment)
    let r = before.tile.run();
    assert!(r.rendered.is_ok(), "{:?}", r.rendered.err());
    assert_ne!(auto_mask::model_generation(), generation, "the render asked the model, which installed the other");
    assert!(!s.media.rendered.contains(before_keys[1]), "the tile is not kept under the key of the models it began with");
    drop(models);
}

/// The same for a build of 1:1 previews, which decodes first and renders after (its keys are made from the decoded source
/// before the render runs): one during which a model was installed keeps nothing.
#[test]
fn a_one_to_one_build_during_which_a_model_was_installed_keeps_nothing() {
    let models = Models::take();
    let cache = Scratch::new("during-build");
    let (mut s, a, _) = launch(&cache.0);
    auto_mask::set_subject_model_identified(
        Some(Arc::new(|_: &[u8], _: usize, _: usize| {
            lcc_pipeline::scene_model::set_scene_model_identified(Some(Arc::new(|_: &[u8], _: usize, _: usize| None)), 0x99);
            None
        })),
        0xC,
    );
    let p = photo(&s, a);
    let asked = Session::full_view_key(&p, s.view_terms(&p));
    let generation = auto_mask::model_generation();
    let build = crate::cmd::previews::jobs_for(&mut s, a, None);
    assert!(!build.is_empty(), "a photo to build");
    crate::cmd::previews::run_photo(build);
    assert_ne!(auto_mask::model_generation(), generation, "the render asked the model, which installed the other");
    assert!(!s.media.rendered.contains(asked), "the 1:1 preview is not kept under the key of the models it began with");
    drop(models);
}

/// The number the keys hold for the models installed names each model in its own slot, and is built by the one fold
/// every key term uses (`media::models_identity_of` is `media::tagged` over the slots' tags).
#[test]
fn the_models_identity_names_each_model_in_its_own_slot() {
    use media::models_identity_of;
    assert_eq!(models_identity_of([0, 0, 0]), 0, "no model, no identity");
    let m = 0x1234_5678_9abc_def1;
    let (subject, scene, depth) = (models_identity_of([m, 0, 0]), models_identity_of([0, m, 0]), models_identity_of([0, 0, m]));
    for id in [subject, scene, depth] {
        assert_ne!(id, 0, "a model installed is never 'none'");
    }
    assert!(subject != scene && scene != depth && subject != depth, "the same model in another slot is another state");
    assert_ne!(models_identity_of([m, 1, 0]), models_identity_of([1, m, 0]), "which model is in which slot matters");
    assert_ne!(models_identity_of([m, 0, 0]), models_identity_of([m + 2, 0, 0]), "another model in the slot");
    assert_ne!(models_identity_of([m, 5, 0]), models_identity_of([m, 0, 0]), "a second model is a new state");
    assert_ne!(models_identity_of([auto_mask::MODEL_IDENTITY_UNKNOWN, 0, 0]), 0, "an installer that knows nothing of its model still installs one");
    // A key kept on disk is read by the next release: the number of a given set of models is pinned. (The values
    // moved once, when the mixing became the keys' own fold: the release that has this has not shipped.)
    assert_eq!(models_identity_of([m, 0, 0]), GOLDEN_ONE, "the way identities are mixed changed: a kept picture's key moves");
    assert_eq!(models_identity_of([1, 2, 3]), GOLDEN_ALL, "the way identities are mixed changed: a kept picture's key moves");
}

const GOLDEN_ONE: u64 = 0x7fea_1fab_b14e_fd65;
const GOLDEN_ALL: u64 = 0x8b2f_5193_9e70_a0b9;

/// The installers of the three models (the part of each that does not need the model code, so it runs in a build
/// without AI masks too) name the model they install by the files they installed it from, and installing or removing one
/// moves the generation (which empties every cache of the model's results). A model installed without its files'
/// identity (the unidentified setter) would pass every test that installs by the pipeline's setters.
#[test]
fn the_installers_name_the_model_by_its_files_and_move_the_generation() {
    use crate::segment::identity::model_identity;
    use crate::segment::{depth, scene, subject};

    let models = Models::take();
    let dir = Scratch::new("installer-default");
    std::fs::write(dir.0.join("model.safetensors"), vec![3u8; 64]).unwrap();
    std::fs::write(dir.0.join("config.json"), b"{}").unwrap();
    let files = ["config.json", "model.safetensors"];
    let subject_run = |_: &[u8], _: usize, _: usize| None;
    let installs: [(ModelSlot, &dyn Fn()); 3] = [
        (ModelSlot::Subject, &|| subject::install_run(&dir.0, files, Arc::new(subject_run))),
        (ModelSlot::Scene, &|| scene::install_run(&dir.0, files, Arc::new(|_: &[u8], _: usize, _: usize| None))),
        (ModelSlot::Depth, &|| depth::install_run(&dir.0, files, Arc::new(|_: &[u8], _: usize, _: usize| None))),
    ];
    let named = model_identity(&dir.0, files);
    assert!(named != 0 && named != auto_mask::MODEL_IDENTITY_UNKNOWN);
    for (slot, install) in installs {
        let before = auto_mask::model_generation();
        assert!(!auto_mask::has_model(slot), "{slot:?}: none installed yet");
        install();
        assert_eq!(auto_mask::model_identity(slot), named, "{slot:?}: named by the identity of the files it was installed from");
        assert!(auto_mask::has_model(slot), "{slot:?}: installed");
        assert!(auto_mask::model_generation() > before, "{slot:?}: installing moved the generation");
    }
    assert_eq!(auto_mask::model_identities(), [named; 3], "each slot has its own record");
    assert_eq!(media::models_identity(), media::models_identity_of([named; 3]), "and the keys follow the records");
    // another file in the folder is another model, installed again over the first
    std::fs::write(dir.0.join("model.safetensors"), vec![3u8; 65]).unwrap();
    let other = model_identity(&dir.0, files);
    assert_ne!(other, named);
    subject::install_run(&dir.0, files, Arc::new(subject_run));
    assert_eq!(auto_mask::model_identity(ModelSlot::Subject), other, "installed again over the first: the new files' name");
    assert_eq!(auto_mask::model_identity(ModelSlot::Scene), named, "the other slots are as they were");
    drop(models);
}
