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
    job.view_cache.as_ref().unwrap().1
}

fn cache_key(job: &media::RenderJob) -> Hash128 {
    job.cache.as_ref().unwrap().1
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
    assert!(matches!(&job.source, SourceRef::Smart { path, .. } if crate::smart::stand_in_of(path) == StandIn::SyncThumb), "built on the thumbnail");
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
    let full_own = build[0].view_cache.as_ref().unwrap().1;
    let r = job.run();
    assert_eq!(tile.run().loaded.map(|s| s.stand_in), Some(StandIn::SyncThumb));
    assert!(crate::cmd::previews::run_photo(build), "a 1:1 build");
    stop.store(true, std::sync::atomic::Ordering::Release);
    assert!(!lib.s.media.rendered.contains(tile_own), "no tile under the file's own key");
    assert!(!lib.s.media.rendered.contains(full_own), "no 1:1 preview under the file's own key");
    assert!(r.rendered.is_ok(), "{:?}", r.rendered.err());
    assert_eq!(r.loaded.as_ref().map(|s| s.stand_in), Some(StandIn::SyncThumb), "the worker's fallback found the thumbnail");
    assert!(!lib.s.media.rendered.contains(own), "nothing is kept under the file's own key");
    assert!(loupe(&mut lib.s, id).cached_view().is_none(), "a lookup that does not know yet finds nothing, and renders");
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
