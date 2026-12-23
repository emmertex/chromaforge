//! What a kept picture was made from is in its key (`KeyTerms::stand_in`): a loupe view, 1:1 preview, grid thumbnail or
//! tile made from the thumbnail that stands in for an original that is not there is kept under the thumbnail's key, so
//! the smart preview that arrives afterwards (or the original's return) is looked for under another and renders afresh.
//! Nothing is removed when a file arrives, so nothing can be put back after it (a job running while it came), and the
//! key reads the same in the next launch.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lcc_catalog::{Photo, PhotoId, Source};
use lcc_preview::Hash128;

use crate::Session;
use crate::media::{self, KeyTerms, SourceRef, StandIn};

/// A synced photo (its original is on no disk), its library folder, and a session with a disk cache in it.
struct Synced {
    s: Session,
    dir: PathBuf,
    id: PhotoId,
}

impl Synced {
    fn new(tag: &str) -> Synced {
        let dir = std::env::temp_dir().join(format!("lcc-stand-in-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p =
            Photo::new(PhotoId(1), Source::File { path: dir.join("Synced/a.jpg").to_string_lossy().to_string() }, "a.jpg", "JPEG", 3000, 2000, "");
        let id = p.id;
        let mut synced = Synced { s: Synced::session(&dir), dir, id };
        synced.s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
        synced
    }

    /// A session on this library: another launch of the app, when `dir` is one an earlier session worked in.
    fn session(dir: &Path) -> Session {
        let mut s = Session::new();
        s.media.smart_dir = Some(crate::smart::dir(dir));
        s.media.thumb_dir = Some(crate::smart::thumb_dir(dir));
        s.media.attach_disk_cache(&dir.join("cache"), 1 << 30);
        s
    }

    /// Another launch: a fresh session with the same photo and the same cache folder.
    fn relaunch(&self) -> Session {
        let mut s = Synced::session(&self.dir);
        s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(self.photo()) }).unwrap();
        s
    }

    /// Where the photo's original is, or would be.
    fn original(&self) -> String {
        match self.photo().source {
            Source::File { path } => path,
            _ => String::new(),
        }
    }

    fn photo(&self) -> Photo {
        (**self.s.catalog.photo(self.id).unwrap()).clone()
    }

    /// The thumbnail device sync brought arrives.
    fn thumbnail_arrives(&self) {
        let path = crate::smart::sharded_file_path(&crate::smart::thumb_dir(&self.dir), &self.photo());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let img = lcc_scenes::demo_library()[0].render(1500, 1000);
        std::fs::write(&path, crate::smart::encode_as(&img, None, &crate::smart::THUMB).unwrap()).unwrap();
    }

    /// The smart preview arrives.
    fn preview_arrives(&self) {
        let path = crate::smart::sharded_file_path(&crate::smart::dir(&self.dir), &self.photo());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, crate::smart::encode(&lcc_scenes::demo_library()[0].render(1600, 1000), None).unwrap()).unwrap();
    }

    fn preview_goes(&self) {
        std::fs::remove_file(crate::smart::sharded_file_path(&crate::smart::dir(&self.dir), &self.photo())).unwrap();
    }

    /// The original comes back: a file at its path, decoded by a loader that gives a picture of its own.
    fn original_returns(&mut self) {
        let path = self.original();
        std::fs::create_dir_all(Path::new(&path).parent().unwrap()).unwrap();
        std::fs::write(&path, b"original").unwrap();
        self.s.media.file_loader = Some(Arc::new(|_path: &str, _max_edge: usize, _options| {
            Ok((lcc_raster::Rgb32f::from_fn(400, 300, |x, y| [x as f32 / 400.0, y as f32 / 300.0, 0.3]), lcc_pipeline::SourceInfo::default()))
        }));
    }
}

impl Synced {
    /// The original is there, and no decoder reads it (a raw this build cannot read, a file cut short).
    fn original_does_not_decode(&mut self) {
        let path = self.original();
        std::fs::create_dir_all(Path::new(&path).parent().unwrap()).unwrap();
        std::fs::write(&path, b"cut short").unwrap();
        self.s.media.file_loader = Some(Arc::new(|_path: &str, _max_edge: usize, _options| Err("this file does not decode".to_string())));
    }

    /// The photo's smart preview, thumbnail and original (`path`s of the files, in the library's own layout).
    fn files(&self) -> Vec<String> {
        let p = self.photo();
        let smart = crate::smart::dir(&self.dir);
        vec![
            self.original(),
            crate::smart::sharded_file_path(&smart, &p).to_string_lossy().to_string(),
            smart.join(crate::smart::file_name(&p)).to_string_lossy().to_string(),
            crate::smart::sharded_file_path(&crate::smart::thumb_dir(&self.dir), &p).to_string_lossy().to_string(),
        ]
    }
}

impl Drop for Synced {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The drawn size the loupe asks for in these tests: within what the 512 px thumbnail makes, so a view made from it is
/// big enough to serve ([`media::fit_cached`]) and only the key can refuse it.
const CANVAS: (usize, usize) = (400, 300);

fn loupe(s: &mut Session, id: PhotoId) -> media::RenderJob {
    s.loupe_job(id, CANVAS.0, CANVAS.1, true).unwrap()
}

fn face(s: &mut Session, id: PhotoId) -> media::RenderJob {
    s.face_job(id, lcc_geom::Rect { x0: 0.45, y0: 0.45, x1: 0.49, y1: 0.50 }, 128).unwrap()
}

fn view_key(job: &media::RenderJob) -> Hash128 {
    job.view_cache.as_ref().unwrap().asked()
}

fn cache_key(job: &media::RenderJob) -> Hash128 {
    job.cache.as_ref().unwrap().asked()
}

/// Wait for the cache's writer thread to write `key` (a view is written after a quiet moment, to disk), and say
/// whether it did.
fn written(s: &Session, key: Hash128) -> bool {
    for _ in 0..100 {
        if s.media.rendered.disk().is_some_and(|d| d.dims(key).is_some()) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    false
}

/// A loupe job built on the thumbnail that stands in, and finishing after the smart preview arrived (its disk write
/// still queued), leaves its picture where nobody looks for it: a loupe built after the arrival renders from the
/// preview, in this launch and in the next. (Before, the arrival removed the picture once and the late write put the
/// stand-in's picture back under the key the removal had cleared.)
#[test]
fn a_loupe_render_finishing_after_the_preview_arrived_is_not_served_to_a_view_built_after() {
    let mut lib = Synced::new("race");
    let id = lib.id;
    lib.thumbnail_arrives();
    let job = loupe(&mut lib.s, id);
    assert!(matches!(&job.source, SourceRef::Smart { proxy, .. } if proxy.stand_in == StandIn::SyncThumb), "built on the thumbnail");
    let on_thumbnail = view_key(&job);
    // the preview arrives while the job runs
    lib.preview_arrives();
    let r = job.run();
    assert!(r.rendered.is_ok(), "{:?}", r.rendered.err());
    assert_eq!(r.loaded.as_ref().map(|s| s.stand_in), Some(StandIn::SyncThumb), "it was made from the thumbnail");
    let after = loupe(&mut lib.s, id);
    assert_ne!(view_key(&after), on_thumbnail, "a view built after the arrival asks under the preview's key");
    assert!(after.cached_view().is_none(), "the picture the thumbnail made is not served to it");
    assert!(!lib.s.media.rendered.contains(view_key(&after)));
    // the queued disk write comes, under the thumbnail's key: nothing is put under the other
    assert!(written(&lib.s, on_thumbnail), "the view made from the thumbnail is kept, under its own key");
    assert!(after.cached_view().is_none(), "not after the write either");
    assert!(lib.s.media.rendered.disk().unwrap().dims(view_key(&after)).is_none(), "nothing is written under the preview's key");
    // and not in the next launch
    let mut next = lib.relaunch();
    let again = loupe(&mut next, id);
    assert_eq!(view_key(&again), view_key(&after), "the key reads the same in the next launch");
    assert!(again.cached_view().is_none());
    // (the picture is there for a lookup that expects the thumbnail: the test can tell a kept view from no view)
    lib.preview_goes();
    let on_thumbnail_again = loupe(&mut lib.s, id);
    assert_eq!(view_key(&on_thumbnail_again), on_thumbnail);
    assert!(on_thumbnail_again.cached_view().is_some(), "the thumbnail's picture serves a view that expects the thumbnail");
    // the preview's own render is kept under its key and served
    lib.preview_arrives();
    let made = loupe(&mut lib.s, id).run();
    assert_eq!(made.loaded.as_ref().map(|s| s.stand_in), Some(StandIn::SmartPreview));
    assert!(loupe(&mut lib.s, id).cached_view().is_some(), "what the preview made is served to a view built on it");
}

/// A face tile cut from the thumbnail above the thumbnail level (a small face in a big photo) is not served once the
/// preview has arrived, in the same launch or after a restart: it has no size gate to refuse it.
#[test]
fn a_face_tile_made_from_the_thumbnail_is_not_served_after_the_preview_arrives_nor_after_a_restart() {
    let mut lib = Synced::new("face");
    let id = lib.id;
    lib.thumbnail_arrives();
    let job = face(&mut lib.s, id);
    assert_eq!(job.level, media::SourceLevel::Preview, "the face is small in the photo: the preview level");
    let on_thumbnail = cache_key(&job);
    assert_eq!(job.run().loaded.map(|s| s.stand_in), Some(StandIn::SyncThumb));
    assert!(lib.s.media.rendered.contains(on_thumbnail), "the tile is kept");
    // the preview arrives: the same tile is asked for under another key, and is rendered from the preview
    lib.preview_arrives();
    let job = face(&mut lib.s, id);
    let on_preview = cache_key(&job);
    assert_ne!(on_preview, on_thumbnail);
    assert!(!lib.s.media.rendered.contains(on_preview), "the thumbnail's tile is not the one asked for");
    // the app was closed in between: another launch asks the same, and finds what the thumbnail made no more than this one
    let mut next = lib.relaunch();
    let relaunched = face(&mut next, id);
    assert_eq!(cache_key(&relaunched), on_preview, "the key reads the same in the next launch");
    assert!(!next.media.rendered.contains(on_preview), "nothing under it yet");
    assert!(next.media.rendered.contains(on_thumbnail), "(the thumbnail's tile is on disk: the test can tell)");
    let r = relaunched.run();
    assert_eq!(r.loaded.map(|s| s.stand_in), Some(StandIn::SmartPreview), "rendered afresh, from the preview");
    assert!(next.media.rendered.contains(on_preview), "and kept under its own key");
}

/// The settings the photo had before an edit (an undo), and a virtual copy that shares the file, do not find a view
/// the thumbnail made either: the stand-in is in every key, not only in the photo's current ones.
#[test]
fn views_of_earlier_settings_and_of_a_virtual_copy_are_not_served_after_the_arrival() {
    let mut lib = Synced::new("settings");
    let id = lib.id;
    lib.thumbnail_arrives();
    let before = (*lib.s.develop_of(id).unwrap()).clone();
    // a virtual copy: it shares its master's file, and (made so) its settings
    lib.s.execute("photo.virtualCopy", &serde_json::json!({"ids": [id.0]})).unwrap();
    let copy = lib.s.catalog.photos().find(|p| p.copy_of == Some(id)).expect("a virtual copy").id;
    // a view under the settings it has, and a view under an edit
    let first = loupe(&mut lib.s, id);
    let first_key = view_key(&first);
    assert_eq!(first.run().loaded.map(|s| s.stand_in), Some(StandIn::SyncThumb));
    assert!(loupe(&mut lib.s, copy).cached_view().is_some(), "(the copy shares its master's view while the thumbnail stands in: the test can tell)");
    let full_before = {
        let p = lib.photo();
        Session::full_view_key(&p, lib.s.view_terms(&p))
    };
    let mut edited = before.clone();
    edited.light.exposure = 0.7;
    lib.s.set_develop(id, edited, "test").unwrap();
    assert!(loupe(&mut lib.s, id).run().rendered.is_ok());
    // the preview arrives, and the edit is undone: the settings the first view was made under are back
    lib.preview_arrives();
    lib.s.set_develop(id, before, "test").unwrap();
    let undone = loupe(&mut lib.s, id);
    assert_ne!(view_key(&undone), first_key, "under the preview's key");
    assert!(undone.cached_view().is_none(), "the view the thumbnail made of these settings is not served");
    let p = lib.photo();
    assert_ne!(Session::full_view_key(&p, lib.s.view_terms(&p)), full_before, "nor the 1:1 preview");
    // the copy: the same file, the same settings, the same key, and no view either
    let copied = loupe(&mut lib.s, copy);
    assert_eq!(view_key(&copied), view_key(&undone), "a copy and its master share their kept view");
    assert!(copied.cached_view().is_none(), "the copy is not served the thumbnail's view");
    // (the view is still kept, for a photo that expects the thumbnail)
    lib.preview_goes();
    let on_thumbnail = loupe(&mut lib.s, copy);
    assert_eq!(view_key(&on_thumbnail), first_key);
    assert!(on_thumbnail.cached_view().is_some());
}

/// A photo whose original is there keeps the keys it always had, and hits: the stand-in term is left out of a key when it
/// is 0, so no ordinary picture is rendered again for it.
#[test]
fn a_photo_whose_original_is_there_has_the_keys_it_had_and_hits() {
    let mut lib = Synced::new("own");
    let id = lib.id;
    lib.original_returns();
    let p = lib.photo();
    let terms = lib.s.view_terms(&p);
    assert_eq!(terms.stand_in, 0, "its own file");
    assert_eq!(terms, KeyTerms::default(), "a photo with nothing else in its keys");
    // the key is the one of a layout without the term (the golden literals of tests_cache_keys pin it for each term)
    let job = loupe(&mut lib.s, id);
    assert_eq!(view_key(&job), media::kept_key(&p, "view", p.develop.hash64(), 1, KeyTerms::default()), "the loupe's view");
    assert_eq!(
        Session::full_view_key(&p, terms),
        Hash128({
            let v = media::kept_key(&p, "view", p.develop.hash64(), 1, KeyTerms::default()).0;
            media::full_of_view(Hash128(v)).0
        }),
        "the 1:1 preview"
    );
    let tile = face(&mut lib.s, id);
    let settings = (*tile.settings).clone();
    assert_eq!(cache_key(&tile), media::kept_key(&p, "variant", settings.hash64(), tile.request.max_w as u64, KeyTerms::default()), "a tile");
    let own = view_key(&job);
    let r = job.run();
    assert!(r.rendered.is_ok(), "{:?}", r.rendered.err());
    assert_eq!(r.loaded.map(|s| s.stand_in), Some(StandIn::Own));
    assert!(loupe(&mut lib.s, id).cached_view().is_some(), "it hits");
    // a thumbnail and a preview beside it change no key while its file is there
    lib.thumbnail_arrives();
    lib.preview_arrives();
    assert_eq!(view_key(&loupe(&mut lib.s, id)), own);
    assert!(loupe(&mut lib.s, id).cached_view().is_some(), "and it still hits");
}

/// Availability not known yet: the render expects the file and finds none, so what it makes from the thumbnail that stands
/// in is kept under the thumbnail's key, never under the file's own (where a job that expects the file would take it for
/// the file's); once the availability is known the picture is found.
#[test]
fn a_stand_in_picture_is_never_kept_under_the_files_own_key() {
    let mut lib = Synced::new("unknown");
    let id = lib.id;
    lib.thumbnail_arrives();
    // not known yet (the probe does not answer until released)
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = stop.clone();
    lib.s.media.availability.set_probe(Arc::new(move |_| {
        while !flag.load(std::sync::atomic::Ordering::Acquire) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        false
    }));
    lib.s.media.availability.run_in_background(Arc::new(|| {}));
    let job = loupe(&mut lib.s, id);
    assert!(matches!(job.source, SourceRef::File { .. }), "the original is tried first");
    let own = view_key(&job);
    let tile = face(&mut lib.s, id);
    let tile_own = cache_key(&tile);
    let build = crate::cmd::previews::jobs_for(&mut lib.s, id, None);
    let full_own = build[0].view_cache.as_ref().unwrap().asked();
    let r = job.run();
    assert_eq!(tile.run().loaded.map(|s| s.stand_in), Some(StandIn::SyncThumb));
    assert!(crate::cmd::previews::run_photo(build), "a 1:1 build");
    stop.store(true, std::sync::atomic::Ordering::Release);
    assert!(!lib.s.media.rendered.contains(tile_own), "no tile under the file's own key");
    assert!(!lib.s.media.rendered.contains(full_own), "no 1:1 preview under the file's own key");
    assert!(r.rendered.is_ok(), "{:?}", r.rendered.err());
    assert_eq!(r.loaded.as_ref().map(|s| s.stand_in), Some(StandIn::SyncThumb), "the worker's fallback found the thumbnail");
    assert!(!lib.s.media.rendered.contains(own), "nothing is kept under the file's own key");
    // the render said what stood in, so the next lookup (the availability still not known) asks under it and finds the
    // picture; a launch that has not rendered the photo yet knows nothing of it, asks under the file's own and renders
    let next = loupe(&mut lib.s, id);
    assert_ne!(view_key(&next), own, "it asks under the thumbnail's key now");
    assert!(next.cached_view().is_some(), "and finds what the render made, though the availability is not known yet");
    let mut other_launch = lib.relaunch();
    let unanswered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    other_launch.media.availability.set_probe(Arc::new({
        let flag = unanswered.clone();
        move |_| {
            while !flag.load(std::sync::atomic::Ordering::Acquire) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            false
        }
    }));
    other_launch.media.availability.run_in_background(Arc::new(|| {}));
    let fresh = loupe(&mut other_launch, id);
    assert_eq!(view_key(&fresh), own, "a launch that has not rendered it asks under the file's own");
    assert!(fresh.cached_view().is_none(), "and finds nothing, and renders");
    unanswered.store(true, std::sync::atomic::Ordering::Release);
    // known now: the picture the thumbnail made is found by a lookup that expects the thumbnail
    lib.s.media.availability = Default::default();
    let known = loupe(&mut lib.s, id);
    assert_ne!(view_key(&known), own);
    assert!(known.cached_view().is_some(), "found once the availability is known");
    let p = lib.photo();
    assert!(lib.s.media.rendered.contains(Session::full_view_key(&p, lib.s.view_terms(&p))), "so is the 1:1 preview a build made");
    let tile_now = cache_key(&face(&mut lib.s, id));
    assert!(lib.s.media.rendered.contains(tile_now), "and the tile");
    // the original reappears: its own file's key, which holds nothing of the thumbnail's
    lib.original_returns();
    let back = loupe(&mut lib.s, id);
    assert_eq!(view_key(&back), own);
    assert!(back.cached_view().is_none(), "the thumbnail's picture is not the file's");
    assert!(back.run().rendered.is_ok());
    assert!(loupe(&mut lib.s, id).cached_view().is_some(), "and the file's own is kept");
}

/// What the prediction says for each state of the files, and that a grid thumbnail (the thumbnail level) never has it.
#[test]
fn the_expected_stand_in_follows_the_files_and_a_grid_thumbnail_ignores_it() {
    let mut lib = Synced::new("predict");
    let id = lib.id;
    let expected = |lib: &Synced| lib.s.media.predicted_stand_in(&lib.photo());
    assert_eq!(expected(&lib), StandIn::Own, "nothing there: no stand-in to expect");
    lib.thumbnail_arrives();
    assert_eq!(expected(&lib), StandIn::SyncThumb);
    lib.preview_arrives();
    assert_eq!(expected(&lib), StandIn::SmartPreview, "the smart preview wins");
    lib.original_returns();
    assert_eq!(expected(&lib), StandIn::Own, "the original is there");
    // a grid thumbnail at the thumbnail level is the same key whatever stands in (and so is a variant at that level)
    let own = (*lib.s.develop_of(id).unwrap()).clone();
    let (thumb_own, variant_own) = (cache_key(&lib.s.thumb_job(id, 256).unwrap()), cache_key(&lib.s.variant_job(id, &own, 128).unwrap()));
    std::fs::remove_file(lib.original()).unwrap();
    assert_eq!(expected(&lib), StandIn::SmartPreview);
    assert_eq!(cache_key(&lib.s.thumb_job(id, 256).unwrap()), thumb_own, "grid thumbnail");
    assert_eq!(cache_key(&lib.s.variant_job(id, &own, 128).unwrap()), variant_own, "variant tile");
    // while a view of the same photo has it
    let on_preview = view_key(&loupe(&mut lib.s, id));
    lib.preview_goes();
    assert_ne!(view_key(&loupe(&mut lib.s, id)), on_preview);
}

/// A discard of 1:1 previews finds those made while the file, or the other stand-in, was what backed the photo, not only
/// those made from the stand-in it has now.
#[test]
fn discarding_one_to_one_previews_finds_those_made_from_another_stand_in() {
    let lib = Synced::new("discard");
    lib.thumbnail_arrives();
    let (p, id) = (lib.photo(), lib.id);
    let now = lib.s.view_terms(&p);
    assert_eq!(now.stand_in, StandIn::SyncThumb.term());
    let keys: Vec<Hash128> = [StandIn::Own, StandIn::SyncThumb, StandIn::SmartPreview]
        .into_iter()
        .map(|from| Session::full_view_key(&p, KeyTerms { stand_in: from.term(), ..now }))
        .collect();
    for key in &keys {
        lib.s.media.rendered.put(*key, Arc::new(lcc_raster::Rgba8::new(2, 2)));
    }
    let r = crate::cmd::previews::discard_full(&lib.s, &[id], None);
    assert_eq!(r.removed, keys.len(), "one made from each: the file's own, the thumbnail and the preview");
    for key in &keys {
        assert!(!lib.s.media.rendered.contains(*key));
    }
}

/// The original known to be missing, and nothing known yet of what would stand in for it: no stand-in is expected (what is
/// not known to be there is not counted on), so no key is looked for that a stand-in's picture could be under.
#[test]
fn a_stand_in_not_yet_known_to_be_there_is_not_expected() {
    let mut lib = Synced::new("not-known");
    lib.thumbnail_arrives();
    lib.preview_arrives();
    let path = lib.original();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = stop.clone();
    lib.s.media.availability.set_probe(Arc::new(move |_| {
        while !flag.load(std::sync::atomic::Ordering::Acquire) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        false
    }));
    lib.s.media.availability.run_in_background(Arc::new(|| {}));
    lib.s.media.availability.removed(&path);
    assert!(lib.s.media.availability.is_offline(&path), "the original is known to be gone");
    let expected = lib.s.media.predicted_stand_in(&lib.photo());
    stop.store(true, std::sync::atomic::Ordering::Release);
    assert_eq!(expected, StandIn::Own, "the files that would stand in are not known to be there yet");
}

/// Every kind of job that asks the cache under a key keeps its picture under the key of what backed the render, made by
/// the same maker as the key it asked under (the job holds one maker, [`media::JobCache`], not a key and a maker set
/// apart): the loupe's view, the 1:1 build's view and a tile, each expecting the thumbnail, are kept under the thumbnail's
/// key when the thumbnail backed them, under the smart preview's when that did, and under the file's own when it did; a
/// render that does not know what backed it keeps under the key it asked.
#[test]
fn a_job_keeps_under_the_key_its_own_maker_makes_for_what_backed_the_render() {
    let mut lib = Synced::new("makers");
    let id = lib.id;
    lib.thumbnail_arrives();
    let p = lib.photo();
    let terms = lib.s.view_terms(&p);
    assert_eq!(terms.stand_in, StandIn::SyncThumb.term(), "the thumbnail is expected");
    let with = |from: StandIn| KeyTerms { stand_in: from.term(), ..terms };
    let view = |from: StandIn| Session::view_key(&p, true, with(from));
    let full = |from: StandIn| Session::full_view_key(&p, with(from));
    let loupe_job = loupe(&mut lib.s, id);
    let build = crate::cmd::previews::jobs_for(&mut lib.s, id, None);
    let one_to_one = build.iter().find_map(|j| j.view_cache.clone()).expect("a 1:1 build keeps a view");
    let tile = face(&mut lib.s, id);
    assert_eq!(tile.level, media::SourceLevel::Preview, "a tile above the thumbnail level has the term in its key");
    let tile = tile.cache.clone().expect("a tile is cached");
    let loupe_cache = loupe_job.view_cache.clone().expect("the loupe keeps a view");
    // (a tile's maker is its own: the one `variant_kept` makes, for the settings and edge of the job)
    let tile_job = face(&mut lib.s, id);
    let tile_with = |from: StandIn| {
        let t = KeyTerms { stand_in: from.term(), ..lib.s.media.key_terms(&p, &tile_job.settings).at(tile_job.level) };
        Session::variant_kept(&p, &tile_job.settings, tile_job.request.max_w, t, Some(tile_job.level)).predicted()
    };
    type KeyOf<'a> = &'a dyn Fn(StandIn) -> Hash128;
    let jobs: [(&str, &media::JobCache, KeyOf); 3] =
        [("the loupe's view", &loupe_cache, &view), ("the 1:1 preview", &one_to_one, &full), ("a tile", &tile, &tile_with)];
    for (what, cache, key_of) in jobs {
        assert_eq!(cache.asked(), key_of(StandIn::SyncThumb), "{what}: asks under the expected stand-in's key");
        for from in [StandIn::Own, StandIn::SyncThumb, StandIn::SmartPreview] {
            assert_eq!(cache.under(Some(from)), key_of(from), "{what}: kept under the key of {from:?}");
        }
        assert_eq!(cache.under(None), cache.asked(), "{what}: not knowing what backed it is the key asked");
        assert_ne!(cache.under(Some(StandIn::Own)), cache.under(Some(StandIn::SmartPreview)), "{what}: the files differ");
    }
}

/// What an executor that decodes nothing but the file's own original (the browser build's render worker) keeps its
/// picture under: the key the maker makes for the original, which is the key asked under for a job that expects the file
/// (the only job the browser build makes: no stand-in is ever expected there), so the worker's write and a later lookup
/// agree. A job built on a stand-in, as the desktop makes them, is kept for the original under another key than it asked
/// under, which is why the worker takes the maker's key and not the asked one.
#[test]
fn the_original_is_kept_under_the_key_a_job_expecting_the_original_asks_under() {
    let mut lib = Synced::new("worker");
    let id = lib.id;
    let written = |job: &media::RenderJob| job.kept_for_original().map(|(_, key)| key);
    let asked = |job: &media::RenderJob| job.cache.as_ref().map(media::JobCache::asked);
    // nothing stands in: every job expects the file, and the worker writes where the lookup looks
    let own = (*lib.s.develop_of(id).unwrap()).clone();
    for (what, job) in [
        ("grid thumbnail", lib.s.thumb_job(id, 256).unwrap()),
        ("variant tile", lib.s.variant_job(id, &own, 128).unwrap()),
        ("face tile", face(&mut lib.s, id)),
    ] {
        assert!(asked(&job).is_some(), "{what} is cached");
        assert_eq!(written(&job), asked(&job), "{what}: the key of the original is the key asked");
    }
    // a thumbnail stands in: the tile (above the thumbnail level) expects it, and the original's picture is not under the
    // key it asks
    lib.thumbnail_arrives();
    let tile = face(&mut lib.s, id);
    assert_ne!(written(&tile), asked(&tile), "a tile built on the thumbnail is not kept for the original under its key");
    // and it is the key a tile built when the original is there asks under
    lib.original_returns();
    let back = face(&mut lib.s, id);
    assert_eq!(written(&back), asked(&back));
    assert_eq!(written(&tile), asked(&back), "the original's tile is under one key, whichever job it was asked by");
}

/// Which kind of stand-in a file is comes from where it was looked for (the smart previews folder, the thumbnails
/// folder), not from what its folder is called: a smart preview kept in a folder the person named `Thumbnails` (whole, or
/// sharded, or one level inside such a folder) is a smart preview, and a thumbnail in a folder called `Smart Previews`
/// or anything else is a thumbnail, both in what the decode records of its source and in what the keys expect of it,
/// whether the file is known to be there (the proxy is the source) or the render worker finds it (the original is tried
/// first).
#[test]
fn a_stand_in_is_what_it_was_chosen_as_whatever_its_folder_is_called() {
    let base = std::env::temp_dir().join(format!("lcc-stand-in-kinds-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let original = base.join("Synced/a.jpg").to_string_lossy().to_string();
    let photo = Photo::new(PhotoId(1), Source::File { path: original }, "a.jpg", "JPEG", 3000, 2000, "");
    let scene = lcc_scenes::demo_library()[0].render(1500, 1000);
    let write_smart = |path: &Path| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, crate::smart::encode(&scene, None).unwrap()).unwrap();
    };
    let write_thumb = |path: &Path| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, crate::smart::encode_as(&scene, None, &crate::smart::THUMB).unwrap()).unwrap();
    };
    let sharded = |dir: &Path| crate::smart::sharded_file_path(dir, &photo);
    let flat = |dir: &Path| dir.join(crate::smart::file_name(&photo));
    #[derive(Clone, Copy)]
    enum Stored {
        Smart,
        FlatSmart,
        Thumb,
    }
    // (what is stored where the smart previews or the thumbnails are kept, and what stands in)
    let layouts = [
        ("smart previews in a folder named Thumbnails", "Thumbnails", "Pics", Stored::Smart, StandIn::SmartPreview),
        ("flat smart previews in a folder named Thumbnails", "Thumbnails", "Pics", Stored::FlatSmart, StandIn::SmartPreview),
        ("smart previews inside a folder named Thumbnails", "Thumbnails/previews", "Pics", Stored::Smart, StandIn::SmartPreview),
        ("flat smart previews inside a folder named Thumbnails", "Thumbnails/previews", "Pics", Stored::FlatSmart, StandIn::SmartPreview),
        ("the library's own smart previews", "lib/Smart Previews", "lib/Thumbnails", Stored::Smart, StandIn::SmartPreview),
        ("a thumbnail in the library's folder", "lib/Smart Previews", "lib/Thumbnails", Stored::Thumb, StandIn::SyncThumb),
        ("a thumbnail in a folder with another name", "lib2/Previews", "lib2/Pics", Stored::Thumb, StandIn::SyncThumb),
        ("a thumbnail in a folder named Smart Previews", "lib3/Previews", "lib3/Smart Previews", Stored::Thumb, StandIn::SyncThumb),
    ];
    for (what, smart_rel, thumb_rel, stored, expected) in layouts {
        let (smart_dir, thumb_dir) = (base.join(smart_rel), base.join(thumb_rel));
        match stored {
            Stored::Smart => write_smart(&sharded(&smart_dir)),
            Stored::FlatSmart => write_smart(&flat(&smart_dir)),
            Stored::Thumb => write_thumb(&sharded(&thumb_dir)),
        }
        let session = |known: bool| {
            let mut s = Session::new();
            s.media.smart_dir = Some(smart_dir.clone());
            s.media.thumb_dir = Some(thumb_dir.clone());
            s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(photo.clone()) }).unwrap();
            if !known {
                // (the probe does not answer until it is released: what is on the disk is not known yet)
                s.media.availability.set_probe(Arc::new(|_| {
                    std::thread::sleep(std::time::Duration::from_millis(400));
                    false
                }));
                s.media.availability.run_in_background(Arc::new(|| {}));
            }
            s
        };
        // known: the proxy is the source, and the keys expect it
        let mut s = session(true);
        let p = (**s.catalog.photo(PhotoId(1)).unwrap()).clone();
        assert_eq!(s.media.predicted_stand_in(&p), expected, "{what}: expected");
        assert_eq!(s.media.key_terms(&p, &p.develop).stand_in, expected.term(), "{what}: in the key");
        let source = s.media.source_ref(&p, media::SourceLevel::Preview);
        assert!(matches!(&source, SourceRef::Smart { proxy, .. } if proxy.stand_in == expected), "{what}: chosen as {expected:?}");
        assert_eq!(source.load_source().unwrap().stand_in, expected, "{what}: decoded as {expected:?}");
        // not known yet: the original is tried first and the worker finds the proxy, which is what it was found as. (The
        // worker looks beside the smart preview's place for a thumbnail only in the library's own layout, where the
        // thumbnails are beside the smart previews: thumbnails kept elsewhere are found once they are known.)
        if matches!(stored, Stored::Thumb) && !smart_rel.ends_with("Smart Previews") {
            let _ = std::fs::remove_dir_all(&base);
            continue;
        }
        let mut s = session(false);
        let source = s.media.source_ref(&p, media::SourceLevel::Preview);
        assert!(matches!(&source, SourceRef::File { fallback: Some(_), .. }), "{what}: the original is tried first");
        assert_eq!(source.load_source().unwrap().stand_in, expected, "{what}: the worker decoded it as {expected:?}");
        let _ = std::fs::remove_dir_all(&base);
    }
    // the library's own thumbnail stands in for a smart preview that is not valid (cut short): what the worker decodes is
    // a thumbnail, whatever the file it was sent for was
    let (smart_dir, thumb_dir) = (base.join("cut/Smart Previews"), base.join("cut/Thumbnails"));
    std::fs::create_dir_all(sharded(&smart_dir).parent().unwrap()).unwrap();
    std::fs::write(sharded(&smart_dir), b"cut short").unwrap();
    write_thumb(&sharded(&thumb_dir));
    let mut s = Session::new();
    s.media.smart_dir = Some(smart_dir.clone());
    s.media.thumb_dir = Some(thumb_dir);
    let source = s.media.origin_ref(&photo, 512);
    let source = match source {
        SourceRef::File { path, content, max_edge, loader, fallback_fit, denoise, options, reduced, .. } => SourceRef::File {
            path,
            content,
            max_edge,
            loader,
            fallback: Some(media::Proxy::smart(sharded(&smart_dir))),
            fallback_fit,
            denoise,
            options,
            reduced,
        },
        other => other,
    };
    assert_eq!(source.load_source().unwrap().stand_in, StandIn::SyncThumb, "a thumbnail stands in for a smart preview cut short");
    // the worker is sent a thumbnail (the smart preview is known to be missing, the original not known to be): it
    // decodes what it was sent as what it was sent, in a folder called anything
    for (what, folder, proxy, expected) in [
        ("a thumbnail", "sent/Smart Previews", media::Proxy::thumb as fn(PathBuf) -> media::Proxy, StandIn::SyncThumb),
        ("a smart preview", "sent/Thumbnails", media::Proxy::smart, StandIn::SmartPreview),
    ] {
        let at = sharded(&base.join(folder));
        if expected == StandIn::SyncThumb {
            write_thumb(&at)
        } else {
            write_smart(&at)
        }
        let sent = match s.media.origin_ref(&photo, 512) {
            SourceRef::File { path, content, max_edge, loader, fallback_fit, denoise, options, reduced, .. } => {
                SourceRef::File { path, content, max_edge, loader, fallback: Some(proxy(at)), fallback_fit, denoise, options, reduced }
            }
            other => other,
        };
        assert_eq!(sent.load_source().unwrap().stand_in, expected, "{what} sent to the worker");
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// An original that is there and does not decode is stood in for by its smart preview though nothing says it is missing:
/// the files predict the file's own, the render reports what stood in, and every request after it asks under that
/// (before, the ask was always the file's own and the write always the stand-in's, so a loupe, a 1:1 preview and a
/// build redid the photo at every request).
#[test]
fn an_original_that_is_there_and_does_not_decode_is_asked_for_under_what_stood_in_after_the_first_render() {
    let mut lib = Synced::new("undecodable");
    let id = lib.id;
    lib.preview_arrives();
    lib.original_does_not_decode();
    assert_eq!(lib.s.media.predicted_stand_in(&lib.photo()), StandIn::Own, "the files say the original is there");
    let job = loupe(&mut lib.s, id);
    let own = view_key(&job);
    let tile = face(&mut lib.s, id);
    let tile_own = cache_key(&tile);
    let r = job.run();
    assert!(r.rendered.is_ok(), "{:?}", r.rendered.err());
    assert_eq!(r.loaded.map(|s| s.stand_in), Some(StandIn::SmartPreview), "the smart preview stood in");
    assert_eq!(tile.run().loaded.map(|s| s.stand_in), Some(StandIn::SmartPreview));
    assert_eq!(lib.s.media.predicted_stand_in(&lib.photo()), StandIn::SmartPreview, "the render said so");
    let again = loupe(&mut lib.s, id);
    assert_ne!(view_key(&again), own);
    assert!(again.cached_view().is_some(), "the next request finds the picture");
    let tile_now = cache_key(&face(&mut lib.s, id));
    assert_ne!(tile_now, tile_own);
    assert!(lib.s.media.rendered.contains(tile_now), "so does a tile");
    // a 1:1 build: made once, and then there already
    assert!(crate::cmd::previews::run_photo(crate::cmd::previews::jobs_for(&mut lib.s, id, None)));
    assert!(crate::cmd::previews::already_built(&crate::cmd::previews::jobs_for(&mut lib.s, id, None)), "the build is not redone");
}

/// What a render reported is believed while the state it was made in holds, and no longer: a file of the photo that
/// arrived from another device, the file replaced (a new content), and the photo's sources forgotten each end it, so the
/// prediction is the files' again and no picture of the old state is served.
#[test]
fn what_a_render_reported_is_believed_only_while_the_state_it_was_made_in_holds() {
    let reported = |tag: &str| {
        let mut lib = Synced::new(tag);
        lib.preview_arrives();
        lib.original_does_not_decode();
        assert!(loupe(&mut lib.s, lib.id).run().rendered.is_ok());
        assert_eq!(lib.s.media.predicted_stand_in(&lib.photo()), StandIn::SmartPreview, "{tag}: reported");
        lib
    };
    // a file arrived
    let mut lib = reported("memo-arrival");
    lib.s.media.note_arrived(lib.id);
    assert_eq!(lib.s.media.predicted_stand_in(&lib.photo()), StandIn::Own, "an arrival ends it");
    // the file was replaced
    let mut lib = reported("memo-replaced");
    lib.s
        .catalog
        .apply(lcc_catalog::Op::SetContent {
            id: lib.id,
            width: 3000,
            height: 2000,
            file_size: 99,
            content_hash: Some("changed-on-disk".into()),
            preview_only: None,
            preview_checked: String::new(),
        })
        .unwrap();
    assert_eq!(lib.s.media.predicted_stand_in(&lib.photo()), StandIn::Own, "a new content ends it");
    // the sources of the photo were forgotten (its file changed)
    let mut lib = reported("memo-forgotten");
    lib.s.media.forget(lib.id);
    assert_eq!(lib.s.media.predicted_stand_in(&lib.photo()), StandIn::Own, "forgetting the photo ends it");
    // another photo's report is not this one's
    let mut lib = reported("memo-other");
    lib.s.media.forget(PhotoId(2));
    assert_eq!(lib.s.media.predicted_stand_in(&lib.photo()), StandIn::SmartPreview, "forgetting another photo changes nothing here");
}

/// The files cannot say which file a worker finds when the cache does not know yet, and a decoded source made from the
/// original may back a render of a photo found offline since: the render's report stands for the files' answer, whatever
/// the cache knows of the files meanwhile (an answer forgotten past its limit does not flip the key), and ends when the
/// original is known to be back.
#[test]
fn a_report_stands_for_the_files_answer_until_the_original_is_known_to_be_back() {
    let mut lib = Synced::new("report");
    let id = lib.id;
    lib.preview_arrives();
    let path = lib.original();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = stop.clone();
    // (no answer about any file but the original, which is told: the smart preview is not known to be there)
    lib.s.media.availability.set_probe(Arc::new(move |_| {
        while !flag.load(std::sync::atomic::Ordering::Acquire) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        false
    }));
    lib.s.media.availability.run_in_background(Arc::new(|| {}));
    lib.s.media.availability.removed(&path);
    assert_eq!(lib.s.media.predicted_stand_in(&lib.photo()), StandIn::Own, "nothing known of the files that would stand in");
    let r = loupe(&mut lib.s, id).run();
    assert_eq!(r.loaded.map(|s| s.stand_in), Some(StandIn::SmartPreview), "the worker found it");
    assert_eq!(lib.s.media.predicted_stand_in(&lib.photo()), StandIn::SmartPreview, "reported, though still not known to be there");
    // the original is back (found by the next check): the report was of the original being away
    lib.s.media.availability.found(&path);
    assert_eq!(lib.s.media.availability.peek(&path), Some(true));
    assert_eq!(lib.s.media.predicted_stand_in(&lib.photo()), StandIn::Own, "the original is back: what stood in is not expected");
    // and gone again: the report of that state holds again
    lib.s.media.availability.removed(&path);
    assert_eq!(lib.s.media.predicted_stand_in(&lib.photo()), StandIn::SmartPreview);
    stop.store(true, std::sync::atomic::Ordering::Release);
}

/// A decoded source made from the original that is still held backs a render of a photo found offline since: the render
/// is made from the file and says so, so the requests after it ask under the file's own key and hit (they asked under the
/// smart preview's, and missed at every request until the source was let go).
#[test]
fn a_held_source_made_from_the_original_backs_a_photo_found_offline_since() {
    let mut lib = Synced::new("held");
    let id = lib.id;
    lib.preview_arrives();
    lib.original_returns();
    let job = loupe(&mut lib.s, id);
    let level = job.level;
    let first = job.run();
    assert_eq!(first.loaded.as_ref().map(|s| s.stand_in), Some(StandIn::Own));
    lib.s.media.insert_source(id, level, first.loaded.unwrap());
    std::fs::remove_file(lib.original()).unwrap();
    let held = loupe(&mut lib.s, id);
    assert!(matches!(held.source, SourceRef::Loaded(_)), "the held source is used");
    assert_eq!(lib.s.media.predicted_stand_in(&lib.photo()), StandIn::SmartPreview, "the files say the original is away");
    let ran = held.run();
    assert!(ran.rendered.is_ok(), "{:?}", ran.rendered.err());
    assert_eq!(lib.s.media.predicted_stand_in(&lib.photo()), StandIn::Own, "it was made from the file");
    assert!(loupe(&mut lib.s, id).cached_view().is_some(), "and the next request finds it");
}

/// What the memo holds is bounded, holds a photo only once the files were wrong about it, and keeps the newest.
#[test]
fn the_memo_of_stand_ins_is_bounded_and_holds_only_what_the_files_got_wrong() {
    let memo = media::StandInMemo::default();
    let basis = |n: u64| media::Basis::of_test(n);
    for n in 0..10u64 {
        memo.learn(PhotoId(n), basis(1), StandIn::Own, StandIn::Own);
    }
    assert_eq!(memo.len(), 0, "the files were right: nothing is held");
    memo.learn(PhotoId(1), basis(1), StandIn::Own, StandIn::SmartPreview);
    assert_eq!(memo.recall(PhotoId(1), basis(1)), Some(StandIn::SmartPreview));
    assert_eq!(memo.recall(PhotoId(1), basis(2)), None, "another state: not believed");
    // right again later: the entry stays, as it is kept up to date
    memo.learn(PhotoId(1), basis(1), StandIn::SmartPreview, StandIn::SyncThumb);
    assert_eq!(memo.recall(PhotoId(1), basis(1)), Some(StandIn::SyncThumb));
    memo.learn(PhotoId(1), basis(1), StandIn::SyncThumb, StandIn::SyncThumb);
    assert_eq!(memo.recall(PhotoId(1), basis(1)), Some(StandIn::SyncThumb), "right again: still held");
    for n in 0..media::MEMO_PHOTOS as u64 + 5 {
        memo.learn(PhotoId(1000 + n), basis(1), StandIn::Own, StandIn::SmartPreview);
        assert!(memo.len() <= media::MEMO_PHOTOS, "bounded");
    }
    let newest = PhotoId(1000 + media::MEMO_PHOTOS as u64 + 4);
    assert_eq!(memo.recall(newest, basis(1)), Some(StandIn::SmartPreview), "the newest is kept");
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Original {
    Decodes,
    Absent,
    DoesNotDecode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Known {
    /// The synchronous availability (a command-line run, a test): every question is a check.
    Synchronous,
    /// The app's: answers kept by a worker, all of them asked and answered.
    Answered,
    /// The app's, in the first moments: nothing answered yet.
    Unanswered,
}

/// The stand-in a render of the photo is made from, worked out from the files as the decode does (the original if it
/// decodes, else the smart preview, else the thumbnail), and `None` for a render that has nothing to be made from.
fn made_from(original: Original, smart: bool, thumb: bool) -> Option<StandIn> {
    match (original, smart, thumb) {
        (Original::Decodes, _, _) => Some(StandIn::Own),
        (_, true, _) => Some(StandIn::SmartPreview),
        (_, false, true) => Some(StandIn::SyncThumb),
        _ => None,
    }
}

/// The stand-in the key asks under is the one the render is made from, whatever the files are and whatever is known of
/// them: for each of an original that decodes, is not there, or is there and does not decode, with and without a smart
/// preview and a thumbnail, with the availability checked at each question, answered, or not answered yet. Where the
/// files say it the first request is right; where they cannot (an original that does not decode, an availability not
/// answered yet) the render's own report makes the request after it right, and that one finds the picture.
#[test]
fn the_stand_in_a_key_asks_under_is_the_one_the_render_is_made_from_for_every_state_of_the_files() {
    let mut cells = 0;
    for original in [Original::Decodes, Original::Absent, Original::DoesNotDecode] {
        for smart in [false, true] {
            for thumb in [false, true] {
                for known in [Known::Synchronous, Known::Answered, Known::Unanswered] {
                    cells += 1;
                    let what = format!("original {original:?}, smart preview {smart}, thumbnail {thumb}, availability {known:?}");
                    let mut lib = Synced::new(&format!("grid-{cells}"));
                    let id = lib.id;
                    if smart {
                        lib.preview_arrives();
                    }
                    if thumb {
                        lib.thumbnail_arrives();
                    }
                    match original {
                        Original::Decodes => lib.original_returns(),
                        Original::DoesNotDecode => lib.original_does_not_decode(),
                        Original::Absent => {}
                    }
                    let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
                    match known {
                        Known::Synchronous => {}
                        Known::Answered => {
                            lib.s.media.availability.run_in_background(Arc::new(|| {}));
                            let files = lib.files();
                            for _ in 0..files.len() * 400 {
                                let all = files.iter().map(|f| lib.s.media.availability.exists(f)).all(|a| a.is_some());
                                if all {
                                    break;
                                }
                                std::thread::sleep(std::time::Duration::from_millis(5));
                            }
                            assert!(files.iter().all(|f| lib.s.media.availability.peek(f).is_some()), "{what}: every file answered");
                        }
                        Known::Unanswered => {
                            let flag = release.clone();
                            lib.s.media.availability.set_probe(Arc::new(move |_| {
                                while !flag.load(std::sync::atomic::Ordering::Acquire) {
                                    std::thread::sleep(std::time::Duration::from_millis(5));
                                }
                                false
                            }));
                            lib.s.media.availability.run_in_background(Arc::new(|| {}));
                        }
                    }
                    let job = loupe(&mut lib.s, id);
                    let first = lib.s.media.predicted_stand_in(&lib.photo());
                    let ran = job.run();
                    let expected = made_from(original, smart, thumb);
                    let Some(expected) = expected else {
                        assert!(ran.rendered.is_err(), "{what}: nothing to render from");
                        assert_eq!(first, StandIn::Own, "{what}: nothing is expected to stand in");
                        release.store(true, std::sync::atomic::Ordering::Release);
                        continue;
                    };
                    assert!(ran.rendered.is_ok(), "{what}: {:?}", ran.rendered.err());
                    let actual = ran.loaded.as_ref().map(|s| s.stand_in);
                    assert_eq!(actual, Some(expected), "{what}: what the render was made from");
                    // the first request: right where the files say it
                    if original != Original::DoesNotDecode && known != Known::Unanswered {
                        assert_eq!(first, expected, "{what}: the first request asks under what the files say");
                    } else {
                        assert_eq!(first, StandIn::Own, "{what}: the files say nothing of it yet");
                    }
                    // the request after the render: right whatever the files could not say, and it finds the picture
                    let after = lib.s.media.predicted_stand_in(&lib.photo());
                    assert_eq!(after, expected, "{what}: the request after the render");
                    let next = loupe(&mut lib.s, id);
                    assert_eq!(next.view_cache.as_ref().map(|c| c.under(Some(expected))), Some(view_key(&next)), "{what}: asked under its kept key");
                    assert!(next.cached_view().is_some(), "{what}: the picture is found");
                    release.store(true, std::sync::atomic::Ordering::Release);
                }
            }
        }
    }
    assert_eq!(cells, 36);
}

/// A thumbnail kept in a folder the library's layout does not put it in (device sync may be told another): the worker
/// finds it only beside the smart previews, so while the availability is not answered the render of a photo with nothing
/// else has nothing to be made from (the render report cannot name it); once answered, the files say it, and the picture
/// made from it is the one asked for.
#[test]
fn a_thumbnail_in_another_folder_is_found_once_the_availability_is_answered_and_asked_under_after() {
    let mut lib = Synced::new("custom-thumbs");
    let id = lib.id;
    let elsewhere = lib.dir.join("elsewhere/Pics");
    lib.s.media.thumb_dir = Some(elsewhere.clone());
    let at = crate::smart::sharded_file_path(&elsewhere, &lib.photo());
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::fs::write(&at, crate::smart::encode_as(&lcc_scenes::demo_library()[0].render(1500, 1000), None, &crate::smart::THUMB).unwrap()).unwrap();
    // not answered yet: the worker looks beside the smart previews and finds none
    let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = release.clone();
    lib.s.media.availability.set_probe(Arc::new(move |_| {
        while !flag.load(std::sync::atomic::Ordering::Acquire) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        false
    }));
    lib.s.media.availability.run_in_background(Arc::new(|| {}));
    assert!(loupe(&mut lib.s, id).run().rendered.is_err(), "not found while the availability is not answered");
    assert_eq!(lib.s.media.predicted_stand_in(&lib.photo()), StandIn::Own);
    release.store(true, std::sync::atomic::Ordering::Release);
    // answered (the file system's answers: the original is not there, the thumbnail is)
    lib.s.media.availability = Default::default();
    assert_eq!(lib.s.media.predicted_stand_in(&lib.photo()), StandIn::SyncThumb, "the files say it");
    let r = loupe(&mut lib.s, id).run();
    assert_eq!(r.loaded.map(|s| s.stand_in), Some(StandIn::SyncThumb));
    assert!(loupe(&mut lib.s, id).cached_view().is_some(), "and the picture made from it is asked for");
}

/// Every kind of job that keeps a picture tells what backed its render, whichever runs first: the loupe's view, a 1:1
/// build, a grid thumbnail, a variant tile and a face tile each, alone, leave the next prediction made from the smart
/// preview that stood in for an original that does not decode.
#[test]
fn every_kind_of_job_reports_what_backed_its_render() {
    type Job = fn(&mut Session, PhotoId) -> Vec<media::RenderJob>;
    let jobs: [(&str, Job); 5] = [
        ("the loupe's view", |s, id| vec![loupe(s, id)]),
        // (the build's view of the photo alone: its grid thumbnail has a report of its own)
        ("a 1:1 build", |s, id| crate::cmd::previews::jobs_for(s, id, None).into_iter().filter(|j| j.view_cache.is_some()).collect()),
        ("a grid thumbnail", |s, id| vec![s.thumb_job(id, 256).unwrap()]),
        ("a variant tile", |s, id| {
            let own = (*s.develop_of(id).unwrap()).clone();
            vec![s.variant_job(id, &own, 128).unwrap()]
        }),
        ("a face tile", |s, id| vec![face(s, id)]),
    ];
    for (n, (what, jobs)) in jobs.into_iter().enumerate() {
        let mut lib = Synced::new(&format!("reports-{n}"));
        let id = lib.id;
        lib.preview_arrives();
        lib.original_does_not_decode();
        assert_eq!(lib.s.media.learned_stand_in_count(), 0);
        for job in jobs(&mut lib.s, id) {
            assert_eq!(job.run().loaded.map(|s| s.stand_in), Some(StandIn::SmartPreview), "{what}");
        }
        assert_eq!(lib.s.media.predicted_stand_in(&lib.photo()), StandIn::SmartPreview, "{what}: reported");
    }
}

/// A photo the files are right about is not held by the memo, and the photo's file changing does not hold the old
/// report.
#[test]
fn a_render_the_files_predicted_leaves_nothing_in_the_memo() {
    let mut lib = Synced::new("right");
    let id = lib.id;
    lib.preview_arrives();
    assert_eq!(lib.s.media.predicted_stand_in(&lib.photo()), StandIn::SmartPreview, "the original is away");
    assert_eq!(loupe(&mut lib.s, id).run().loaded.map(|s| s.stand_in), Some(StandIn::SmartPreview));
    assert_eq!(lib.s.media.learned_stand_in_count(), 0, "the files said it");
}
