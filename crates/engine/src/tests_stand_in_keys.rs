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
use crate::media::{self, Backing, KeyTerms, Made, SourceRef, StandIn};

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

/// The key `job` keeps its view under when its render `r` is done: what it was made from and with, as the render says
/// (`Made`), which the key it asked under (made from the files' answer before the file was read) may not be.
fn kept_view_key(job: &media::RenderJob, r: &media::RenderResult) -> Hash128 {
    job.view_key_for(r.loaded.as_ref().map(|s| Made::of(s.backing()))).expect("the job keeps a view")
}

/// [`kept_view_key`] of the job's own cache.
fn kept_cache_key(job: &media::RenderJob, r: &media::RenderResult) -> Hash128 {
    job.cache_key_for(r.loaded.as_ref().map(|s| Made::of(s.backing()))).expect("the job is cached")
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
    let asked = view_key(&job);
    let ran_as = job.clone();
    // the preview arrives while the job runs
    lib.preview_arrives();
    let r = job.run();
    assert!(r.rendered.is_ok(), "{:?}", r.rendered.err());
    assert_eq!(r.loaded.as_ref().map(|s| s.stand_in), Some(StandIn::SyncThumb), "it was made from the thumbnail");
    // (kept under the thumbnail file's version, which the key it asked under, made before the file was read, does not name)
    let on_thumbnail = kept_view_key(&ran_as, &r);
    assert_ne!(on_thumbnail, asked, "the version of the file the render read is in the key it keeps under");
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
    // (the picture is there for a lookup that expects the thumbnail: the test can tell a kept view from no view. What
    // the render reported of the thumbnail's file is still believed: the files are as they were when it ran)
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
    let ran_as = job.clone();
    let r = job.run();
    assert_eq!(r.loaded.as_ref().map(|s| s.stand_in), Some(StandIn::SyncThumb));
    let on_thumbnail = kept_cache_key(&ran_as, &r);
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
    let ran_as = relaunched.clone();
    let r = relaunched.run();
    assert_eq!(r.loaded.as_ref().map(|s| s.stand_in), Some(StandIn::SmartPreview), "rendered afresh, from the preview");
    assert!(next.media.rendered.contains(kept_cache_key(&ran_as, &r)), "and kept under its own key");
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
    let ran_as = first.clone();
    let r = first.run();
    assert_eq!(r.loaded.as_ref().map(|s| s.stand_in), Some(StandIn::SyncThumb));
    let first_key = kept_view_key(&ran_as, &r);
    // (the copy has not rendered yet: what its master's render reported is the master's. Its first request asks under
    // the files' answer and renders once; the same file at the same version, then it shares its master's view)
    let copy_first = loupe(&mut lib.s, copy);
    assert!(copy_first.cached_view().is_none(), "the copy's first request does not know the file's version");
    let ran_as = copy_first.clone();
    let r = copy_first.run();
    assert_eq!(kept_view_key(&ran_as, &r), first_key, "a copy and its master share their kept view");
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
    // known now (the answers are the file system's): the files' answer says the thumbnail stands in, and not which version
    // of it, which only a render that read it knows: this is the one request that does not find the picture the thumbnail
    // made, and what it renders is the same file and so the same keys
    lib.s.media.availability = Default::default();
    let known = loupe(&mut lib.s, id);
    assert_ne!(view_key(&known), own);
    assert!(known.cached_view().is_none(), "the first request after the answer does not know the file's version");
    assert!(known.run().rendered.is_ok());
    let known = loupe(&mut lib.s, id);
    assert!(known.cached_view().is_some(), "found once the availability is known and a render has read the file");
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

/// A discard of 1:1 previews finds the one made from the stand-in that backed the photo when the original is back (the
/// stand-in the session thinks backs the photo now is not what a discard looks under: it is the original), and the one
/// made from the file's own. What was made in an earlier launch from a stand-in that this launch has not rendered is
/// under a version of the file that nothing here can name, and is left to the cache's size limit.
#[test]
fn discarding_one_to_one_previews_finds_the_one_made_from_the_stand_in_after_the_original_is_back() {
    let mut lib = Synced::new("discard");
    let id = lib.id;
    lib.thumbnail_arrives();
    // a 1:1 build while the thumbnail stands in
    let build = crate::cmd::previews::jobs_for(&mut lib.s, id, None);
    let made_from_thumbnail = build[0].view_key_for(Some(Made::of(Backing::of(StandIn::SyncThumb, 0)))).unwrap();
    assert!(crate::cmd::previews::run_photo(build), "a 1:1 build");
    let p = lib.photo();
    let kept: Vec<Hash128> = lib.s.media.discard_terms(&p).iter().map(|t| Session::full_view_key(&p, *t)).collect();
    assert_eq!(kept.len(), 2, "the file's own, and what the last render of the photo reported");
    let on_thumbnail = kept[1];
    assert_ne!(on_thumbnail, made_from_thumbnail, "the version of the thumbnail's file is in it");
    assert!(lib.s.media.rendered.contains(on_thumbnail), "the build kept its 1:1 preview under the thumbnail file's version");
    // one more made while the original was there
    let own = kept[0];
    lib.s.media.rendered.put(own, Arc::new(lcc_raster::Rgba8::new(2, 2)));
    // the original is back: nothing the session expects of the photo is a stand-in's any more
    lib.original_returns();
    assert_eq!(lib.s.media.predicted_stand_in(&p), StandIn::Own);
    let r = crate::cmd::previews::discard_full(&lib.s, &[id], None);
    assert_eq!(r.removed, 2, "the file's own and the thumbnail's");
    assert!(!lib.s.media.rendered.contains(own));
    assert!(!lib.s.media.rendered.contains(on_thumbnail), "the one made from the thumbnail is found though the original is back");
}

/// What was made in an earlier launch from a stand-in is under a version of the file that this launch, which has not
/// rendered the photo, cannot name: a discard does not find it (it is left to the cache's size limit, which is the
/// pin of what is not done here, not a promise).
#[test]
fn a_discard_does_not_find_a_stand_in_picture_of_an_earlier_launch_that_this_one_has_not_rendered() {
    let mut lib = Synced::new("discard-earlier");
    let id = lib.id;
    lib.thumbnail_arrives();
    assert!(crate::cmd::previews::run_photo(crate::cmd::previews::jobs_for(&mut lib.s, id, None)));
    let p = lib.photo();
    let earlier = Session::full_view_key(&p, lib.s.media.discard_terms(&p)[1]);
    assert!(lib.s.media.rendered.contains(earlier), "the first launch built it");
    let next = lib.relaunch();
    assert!(next.media.rendered.contains(earlier), "(it is on disk: the test can tell)");
    let r = crate::cmd::previews::discard_full(&next, &[id], None);
    assert_eq!(r.removed, 0, "this launch has not read the thumbnail: it has no version to look under");
    assert!(next.media.rendered.contains(earlier));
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
            assert_eq!(cache.under(Some(Made::of(Backing::unversioned(from)))), key_of(from), "{what}: kept under the key of {from:?}");
        }
        assert_eq!(cache.under(None), cache.asked(), "{what}: not knowing what backed it is the key asked");
        assert_ne!(
            cache.under(Some(Made::of(Backing::OWN))),
            cache.under(Some(Made::of(Backing::unversioned(StandIn::SmartPreview)))),
            "{what}: the files differ"
        );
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
            in_memory: None,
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
            SourceRef::File { path, content, max_edge, loader, fallback_fit, denoise, options, reduced, .. } => SourceRef::File {
                path,
                content,
                max_edge,
                loader,
                fallback: Some(proxy(at)),
                fallback_fit,
                denoise,
                options,
                reduced,
                in_memory: None,
            },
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
    let kind = Backing::unversioned;
    for n in 0..10u64 {
        memo.learn(PhotoId(n), basis(1), kind(StandIn::Own), kind(StandIn::Own));
    }
    assert_eq!(memo.len(), 0, "the files were right: nothing is held");
    memo.learn(PhotoId(1), basis(1), kind(StandIn::Own), kind(StandIn::SmartPreview));
    assert_eq!(memo.recall(PhotoId(1), basis(1), kind(StandIn::Own)), Some(kind(StandIn::SmartPreview)));
    assert_eq!(memo.recall(PhotoId(1), basis(2), kind(StandIn::Own)), None, "another state: not believed");
    assert_eq!(memo.recall(PhotoId(1), basis(1), kind(StandIn::SyncThumb)), None, "the files say something else now: not believed");
    // right again later: the entry stays, as it is kept up to date
    memo.learn(PhotoId(1), basis(1), kind(StandIn::SmartPreview), kind(StandIn::SyncThumb));
    assert_eq!(memo.recall(PhotoId(1), basis(1), kind(StandIn::SmartPreview)), Some(kind(StandIn::SyncThumb)));
    memo.learn(PhotoId(1), basis(1), kind(StandIn::SyncThumb), kind(StandIn::SyncThumb));
    assert_eq!(memo.recall(PhotoId(1), basis(1), kind(StandIn::SyncThumb)), Some(kind(StandIn::SyncThumb)), "right again: still held");
    // the file's version is learned too: the files' guess has none, so a stand-in is held at once
    let file = Backing::of(StandIn::SyncThumb, 77);
    memo.learn(PhotoId(2), basis(1), kind(StandIn::SyncThumb), file);
    assert_eq!(memo.recall(PhotoId(2), basis(1), kind(StandIn::SyncThumb)), Some(file));
    assert_eq!(memo.last(PhotoId(2)), Some(file), "and is what a discard looks under, whatever the state now");
    assert_eq!(memo.recall(PhotoId(2), basis(2), kind(StandIn::SyncThumb)), None);
    for n in 0..media::MEMO_PHOTOS as u64 + 5 {
        memo.learn(PhotoId(1000 + n), basis(1), kind(StandIn::Own), kind(StandIn::SmartPreview));
        assert!(memo.len() <= media::MEMO_PHOTOS, "bounded");
    }
    let newest = PhotoId(1000 + media::MEMO_PHOTOS as u64 + 4);
    assert_eq!(memo.recall(newest, basis(1), kind(StandIn::Own)), Some(kind(StandIn::SmartPreview)), "the newest is kept");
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
                    assert_eq!(
                        next.view_cache.as_ref().map(|c| c.under(ran.loaded.as_ref().map(|s| Made::of(s.backing())))),
                        Some(view_key(&next)),
                        "{what}: asked under its kept key"
                    );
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

/// A photo whose original is there is not held by the memo; one a stand-in backs is held with the version of its file
/// (which the files known to be there cannot say), and the photo's file changing does not hold the old report.
#[test]
fn a_render_of_the_files_own_leaves_nothing_in_the_memo_and_a_stand_ins_leaves_the_version_of_its_file() {
    let mut lib = Synced::new("right");
    let id = lib.id;
    lib.preview_arrives();
    assert_eq!(lib.s.media.predicted_stand_in(&lib.photo()), StandIn::SmartPreview, "the original is away");
    assert_eq!(lib.s.media.predicted_backing(&lib.photo()), Backing::unversioned(StandIn::SmartPreview), "the files do not say which version");
    assert_eq!(loupe(&mut lib.s, id).run().loaded.map(|s| s.stand_in), Some(StandIn::SmartPreview));
    assert_eq!(lib.s.media.learned_stand_in_count(), 1, "the render says which version of the file it read");
    let version = lib.s.media.predicted_backing(&lib.photo());
    assert_eq!(version.stand_in, StandIn::SmartPreview);
    assert_ne!(version.version, 0, "a file that is there has a version");
    // the original is there: the files are right, and nothing of it is held for another photo
    let mut lib = Synced::new("right-own");
    lib.original_returns();
    assert_eq!(loupe(&mut lib.s, lib.id).run().loaded.map(|s| s.stand_in), Some(StandIn::Own));
    assert_eq!(lib.s.media.learned_stand_in_count(), 0, "the files said it");
}

/// A thumbnail sent again over a thumbnail, or a smart preview made again over one, is the same kind of stand-in and
/// another file: what was kept of the old one is found by no key of the new, in this launch and the next, and is not
/// removed (a photo that goes back to the old file finds it).
#[test]
fn a_thumbnail_sent_again_is_another_file_and_what_was_kept_of_the_old_one_is_not_served() {
    let mut lib = Synced::new("resent");
    let id = lib.id;
    lib.thumbnail_arrives();
    let job = loupe(&mut lib.s, id);
    let ran_as = job.clone();
    let r = job.run();
    assert_eq!(r.loaded.as_ref().map(|s| s.stand_in), Some(StandIn::SyncThumb));
    let old = kept_view_key(&ran_as, &r);
    let before = loupe(&mut lib.s, id);
    assert_eq!(view_key(&before), old, "the next request asks under the file it read");
    assert!(before.cached_view().is_some());
    // the same kind of file arrives again, a different one
    let p = lib.photo();
    let path = crate::smart::sharded_file_path(&crate::smart::thumb_dir(&lib.dir), &p);
    let img = lcc_scenes::demo_library()[0].render(1200, 800);
    std::fs::write(&path, crate::smart::encode_as(&img, None, &crate::smart::THUMB).unwrap()).unwrap();
    lib.s.media.note_arrived(id);
    crate::device_sync::arrived_file(&mut lib.s.media, &p, lcc_sync::pill::Depth::Thumb, lcc_sync::pill::Depth::Thumb);
    assert_eq!(lib.s.media.predicted_stand_in(&p), StandIn::SyncThumb, "the same kind");
    let after = loupe(&mut lib.s, id);
    assert_ne!(view_key(&after), old, "another key");
    assert!(after.cached_view().is_none(), "the old file's picture is not served");
    let ran_as = after.clone();
    let r = after.run();
    let new = kept_view_key(&ran_as, &r);
    assert_ne!(new, old, "kept under the new file's version");
    assert!(loupe(&mut lib.s, id).cached_view().is_some(), "and found by the request after");
    assert!(lib.s.media.rendered.contains(old), "the old file's picture is not removed");
    // the next launch: the same file, the same versions: nothing of the old is served, and a render finds the new one
    let mut next = lib.relaunch();
    let again = loupe(&mut next, id);
    assert!(again.cached_view().is_none(), "a launch that has not read the file does not know its version");
    let ran_as = again.clone();
    let r = again.run();
    assert_eq!(kept_view_key(&ran_as, &r), new, "it reads the file there is: the new version");
    assert!(loupe(&mut next, id).cached_view().is_some());
}

/// What an arrival outdates is dropped: the decoded sources made from a file that the arrival replaced or bettered (the
/// original, the same kind of stand-in again, the better stand-in), not those it leaves as they were (a thumbnail that
/// comes while the smart preview is held, or while nothing is).
#[test]
fn an_arrival_drops_the_decoded_sources_it_outdates_and_only_those() {
    use lcc_sync::pill::Depth;
    let mut lib = Synced::new("drops");
    let id = lib.id;
    lib.thumbnail_arrives();
    let job = loupe(&mut lib.s, id);
    let level = job.level;
    let held = job.run().loaded.expect("a decoded source");
    let p = lib.photo();
    for (old, came, drops) in [
        (Depth::Thumb, Depth::Thumb, true),
        (Depth::Preview, Depth::Preview, true),
        (Depth::Thumb, Depth::Preview, true),
        (Depth::Preview, Depth::Full, true),
        (Depth::Thumb, Depth::Full, true),
        (Depth::Full, Depth::Full, true),
        (Depth::Preview, Depth::Thumb, false),
        (Depth::None, Depth::Thumb, false),
        (Depth::None, Depth::Preview, false),
    ] {
        lib.s.media.insert_source(id, level, held.clone());
        assert!(lib.s.media.has_source(id, level));
        crate::device_sync::arrived_file(&mut lib.s.media, &p, old, came);
        assert_eq!(!lib.s.media.has_source(id, level), drops, "{came:?} arriving where {old:?} was held");
    }
}

/// The original arriving at the photo's own path is known to be there at once, not when its answer is next checked (until
/// then a loupe asked under the stand-in's key and was served its picture while the decode read the original).
#[test]
fn the_original_arriving_is_known_to_be_there_at_once() {
    let mut lib = Synced::new("original-arrives");
    lib.preview_arrives();
    let path = lib.original();
    lib.s.media.availability.run_in_background(Arc::new(|| {}));
    lib.s.media.availability.removed(&path);
    assert_eq!(lib.s.media.availability.peek(&path), Some(false), "known to be gone");
    let p = lib.photo();
    // (the preview and the thumbnail arriving say nothing of the original)
    crate::device_sync::arrived_file(&mut lib.s.media, &p, lcc_sync::pill::Depth::None, lcc_sync::pill::Depth::Preview);
    assert_eq!(lib.s.media.availability.peek(&path), Some(false));
    crate::device_sync::arrived_file(&mut lib.s.media, &p, lcc_sync::pill::Depth::Preview, lcc_sync::pill::Depth::Full);
    assert_eq!(lib.s.media.availability.peek(&path), Some(true), "the original is there now");
    assert_eq!(lib.s.media.predicted_stand_in(&p), StandIn::Own, "so nothing stands in for it");
}

/// A render that finishes after a file arrived, made from the stand-in that was there when it began, is not kept as the
/// photo's decoded source: the arrival dropped what was held of the photo, and the late result would put it back (the photo
/// then keeps being drawn from the thumbnail).
#[test]
fn a_stand_ins_decode_that_an_arrival_outdated_is_not_kept_by_the_session() {
    let mut lib = Synced::new("accept");
    let id = lib.id;
    lib.thumbnail_arrives();
    let job = loupe(&mut lib.s, id);
    let level = job.level;
    // the preview arrives while the job runs
    lib.preview_arrives();
    lib.s.media.note_arrived(id);
    let p = lib.photo();
    crate::device_sync::arrived_file(&mut lib.s.media, &p, lcc_sync::pill::Depth::Thumb, lcc_sync::pill::Depth::Preview);
    let r = job.run();
    assert_eq!(r.loaded.as_ref().map(|s| s.stand_in), Some(StandIn::SyncThumb), "made from the thumbnail");
    lib.s.accept(&r);
    assert!(!lib.s.media.has_source(id, level), "the thumbnail's decode is not held again");
    // a job built after the arrival is made from the preview, and its decode is kept
    let r = loupe(&mut lib.s, id).run();
    assert_eq!(r.loaded.as_ref().map(|s| s.stand_in), Some(StandIn::SmartPreview));
    lib.s.accept(&r);
    assert!(lib.s.media.has_source(id, level), "the preview's decode is");
}

/// The loupe's slot key follows what stands in for the photo at every size, as its kept view's key does: a loupe small
/// enough to read the thumbnail level is drawn from the smart preview once it has arrived, and the slot is asked again.
/// A grid thumbnail's does not (its picture is kept under the thumbnail level's terms).
#[test]
fn the_loupes_slot_key_moves_with_the_file_that_stands_in_at_every_size() {
    let mut lib = Synced::new("slot");
    let id = lib.id;
    lib.thumbnail_arrives();
    let small = loupe(&mut lib.s, id);
    assert_eq!(small.level, media::SourceLevel::Thumb, "the loupe reads the thumbnail level at this size");
    let big = lib.s.loupe_job(id, 2000, 1500, true).unwrap();
    assert_ne!(big.level, media::SourceLevel::Thumb);
    let grid = lib.s.thumb_job(id, 256).unwrap();
    lib.preview_arrives();
    let (small_after, big_after) = (loupe(&mut lib.s, id), lib.s.loupe_job(id, 2000, 1500, true).unwrap());
    assert_ne!(small_after.key, small.key, "the small loupe is asked for again");
    assert_ne!(big_after.key, big.key, "and the big one");
    assert_eq!(lib.s.thumb_job(id, 256).unwrap().key, grid.key, "a grid thumbnail is what it was");
    // (the kept view's key moved as well: the two follow the same terms)
    assert_ne!(view_key(&small_after), view_key(&small));
}

/// A face tile cut from the camera's preview (not read from a stand-in) is kept for the photo's own file, whatever the job
/// expected: a photo whose original does not decode is predicted to be stood in for, and its tile cut from the file's own
/// embedded preview is under the file's key.
#[test]
fn a_face_tile_cut_from_the_files_own_preview_is_kept_under_the_files_own_key() {
    let mut lib = Synced::new("cut");
    let id = lib.id;
    lib.preview_arrives();
    lib.original_does_not_decode();
    // the render reports what stood in (the smart preview): the tile's job expects it from now on
    assert_eq!(loupe(&mut lib.s, id).run().loaded.map(|s| s.stand_in), Some(StandIn::SmartPreview));
    let mut tile = face(&mut lib.s, id);
    assert_eq!(lib.s.media.predicted_stand_in(&lib.photo()), StandIn::SmartPreview);
    let (w, h) = (3000, 2000);
    tile.preview_cut = Some(crate::face_tiles::PreviewCut {
        path: lib.original(),
        loader: Arc::new(move |_, _| Some(lcc_raster::Rgba8::new(w, h))),
        want: 512,
        min: 100,
        rect: lcc_geom::Rect { x0: 0.45, y0: 0.45, x1: 0.49, y1: 0.50 },
        aspect: 1.5,
        edge: 128,
    });
    let asked = cache_key(&tile);
    assert!(!lib.s.media.rendered.contains(asked), "(nothing is under it yet)");
    let r = tile.run();
    assert!(r.rendered.is_ok(), "{:?}", r.rendered.err());
    assert!(r.loaded.is_none(), "cut, not rendered");
    assert!(!lib.s.media.rendered.contains(asked), "not under the key of the stand-in it expected");
    // the key a job that expects the file asks under (what the render reported is forgotten: the files say it is there)
    lib.s.media.forget(id);
    let own = cache_key(&face(&mut lib.s, id));
    assert_ne!(own, asked, "the job expected the stand-in, whose key is not the file's");
    assert!(lib.s.media.rendered.contains(own), "kept for the file's own");
}

/// What the film inputs of the original are for a photo whose source lacks the white scale a base curve divides by (a smart
/// preview, or a decode that sets none), and what comes of a picture made without them. The original's bytes decide: a
/// file that does not decode is a failure the machine may have caused (a half-copied file, an allocator that refused), a
/// picture that is not a raw has no inputs and never will.
impl Synced {
    /// The original is there with `bytes` on disk, the loader reads it as a raw whose decode sets `white_scale`, and the
    /// photo has `base_curve`: with no white scale and a base curve the render asks the original's file (not the loader)
    /// for the film inputs.
    fn original_is_a_raw(&mut self, bytes: &[u8], white_scale: Option<f32>, base_curve: &str) {
        let path = self.original();
        std::fs::create_dir_all(Path::new(&path).parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        self.s.media.file_loader = Some(Arc::new(move |_path: &str, _max_edge: usize, _options| {
            Ok((
                lcc_raster::Rgb32f::from_fn(400, 300, |x, y| [x as f32 / 400.0, y as f32 / 300.0, 0.3]),
                lcc_pipeline::SourceInfo { raw: true, white_scale, ..Default::default() },
            ))
        }));
        let mut develop = (*self.photo().develop).clone();
        develop.profile.base_curve = base_curve.into();
        let op = lcc_catalog::Op::SetDevelop { id: self.id, settings: Arc::new(develop), label: "curve".into(), edited: None };
        self.s.catalog.apply(op).unwrap();
    }

    /// [`Self::original_is_a_raw`] with no white scale and a base curve: the case that asks for the inputs.
    fn original_is_a_raw_without_a_white_scale(&mut self, bytes: &[u8]) {
        self.original_is_a_raw(bytes, None, "base:Linear");
    }

    /// The original is replaced by `bytes` (another size, so another stamp wherever the filesystem keeps a time).
    fn original_is_replaced_by(&self, bytes: &[u8]) {
        std::fs::write(self.original(), bytes).unwrap();
    }
}

fn a_png() -> Vec<u8> {
    lcc_codecs::encode_png(&lcc_codecs::EncodeImage::new(8, 8, 3, lcc_codecs::Samples::U8(&[90u8; 8 * 8 * 3])), &lcc_codecs::EncodeMeta::default())
        .unwrap()
}

/// A picture made while the original's film inputs were a failure (a file that does not decode) is shown and not kept, in
/// memory or on disk, so the lookup's retry has something to recover: once the file is another one (the finished copy) the
/// next render finds the inputs, or finds that there are none, and is kept. A file that is not a raw has none to find
/// and is an answer: its picture is kept at once. (Before, the picture of a transient failure stayed current in the cache
/// under a key that does not name the failure.)
#[test]
fn a_picture_made_without_film_inputs_it_could_not_get_is_not_kept_and_the_next_one_is() {
    let mut lib = Synced::new("film-failure");
    let id = lib.id;
    lib.original_is_a_raw_without_a_white_scale(b"cut short");
    let first = loupe(&mut lib.s, id);
    let view = view_key(&first);
    let r = first.clone().run();
    assert!(r.rendered.is_ok(), "{:?}", r.rendered.err());
    assert_eq!(r.loaded.as_ref().map(|s| s.stand_in), Some(StandIn::Own), "it was made from the file's own picture");
    let made = first.made_by(r.loaded.as_ref().unwrap());
    assert!(!made.keepable(), "a render that went without the inputs it asked for says so");
    assert!(!lib.s.media.rendered.contains(view), "not kept in memory");
    // the file is whole now (a finished copy: another size, another stamp, so the memo of the failure is no obstacle)
    lib.original_is_replaced_by(&a_png());
    let again = loupe(&mut lib.s, id);
    assert_eq!(view_key(&again), view, "the failure is no term of the key: the same key");
    let r = again.clone().run();
    assert!(again.made_by(r.loaded.as_ref().unwrap()).keepable(), "a file that is not a raw is an answer");
    assert!(written(&lib.s, view), "and its picture is kept, on disk too");
    // nothing was written under the key while the inputs were a failure: the file on disk is the later render's, so a
    // later launch is served what the inputs make (not what their absence made)
    assert!(lib.s.media.rendered.disk().unwrap().dims(view).is_some());
}

/// The same for a batch that decodes first and writes after (building previews): it keeps under the same rule, the
/// render's own, so a picture made without the inputs it could not get is not written by the batch either.
#[test]
fn a_preview_build_does_not_keep_a_picture_made_without_film_inputs_it_could_not_get() {
    let mut lib = Synced::new("film-failure-batch");
    let id = lib.id;
    lib.original_is_a_raw_without_a_white_scale(b"cut short");
    let jobs = crate::cmd::previews::jobs_for(&mut lib.s, id, Some(512));
    let view = view_key(&jobs[0]);
    assert!(crate::cmd::previews::run_photo(jobs), "the render itself is fine");
    assert!(!lib.s.media.rendered.contains(view), "but the build did not keep it");
    lib.original_is_replaced_by(&a_png());
    let jobs = crate::cmd::previews::jobs_for(&mut lib.s, id, Some(512));
    assert_eq!(view_key(&jobs[0]), view);
    assert!(crate::cmd::previews::run_photo(jobs));
    assert!(lib.s.media.rendered.contains(view), "once the inputs are an answer it does");
}

/// What a render asks for it takes: a photo whose source has its white scale, or one without a base curve, asks for none
/// and is kept whatever its original is (here a file that does not decode, which would fail the lookup if it were made).
/// (The control of the two tests above: the cause is the failed lookup, not a render of a raw that is not kept.)
#[test]
fn a_render_that_asks_for_no_film_inputs_is_kept_whatever_the_original_is() {
    for (what, white_scale, curve) in [("a source with its white scale", Some(1.0), "base:Linear"), ("a photo without a base curve", None, "")] {
        let mut lib = Synced::new("film-not-asked");
        let id = lib.id;
        lib.original_is_a_raw(b"cut short", white_scale, curve);
        let job = loupe(&mut lib.s, id);
        let r = job.clone().run();
        assert!(r.rendered.is_ok(), "{what}: {:?}", r.rendered.err());
        assert!(job.made_by(r.loaded.as_ref().unwrap()).keepable(), "{what}: asks for no film inputs");
        assert!(written(&lib.s, view_key(&job)), "{what}: kept");
    }
}
