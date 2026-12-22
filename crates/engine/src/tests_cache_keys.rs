//! Cache keys carry the same terms everywhere (review 6439, MF-CACHEKEYS, MF2-KEYS): a render's in-memory job key, its
//! grid thumbnail, and its kept view, 1:1 view, variant and face-tile keys all fold in the photo (or its pixels), its
//! settings and what the render depends on beyond them ([`KeyTerms`]), so a changed one is never answered with a
//! picture made before it. The terms are of two kinds: those a launch can recompute from persisted content or state
//! (a denoised picture's name, the fill network, the linear-DNG renderer, which AI models are installed) are in every
//! key; the counters that start again at 0 in each launch (the arrival number, the auto-mask model generation) are
//! only in keys that never leave the process, because a key written to the disk cache must read the same next time.

use lcc_catalog::{Photo, PhotoId};
use lcc_develop::{DevelopSettings, MaskComponent, MaskOp, MaskShape, Spot, SpotMode};
use lcc_preview::Hash128;

use crate::Session;
use crate::media::{self, DenoiseSpec, KeyTerms, SourceLevel};

/// A demo session and two of its photos, which have different pixels (and so different content keys).
fn two_photos() -> (Session, PhotoId, PhotoId) {
    let s = Session::with_demo();
    let ids: Vec<PhotoId> = s.catalog.photos().map(|p| p.id).collect();
    let a = ids[0];
    let content = |id: PhotoId| media::pixels_key(s.catalog.photo(id).unwrap());
    let b = *ids.iter().find(|id| content(**id) != content(a)).expect("the demo has photos of different pixels");
    (s, a, b)
}

/// `s` with `id`'s Denoise amount at `amount` (so a denoised picture changes its renders).
fn with_denoise(s: &mut Session, id: PhotoId, amount: f64) {
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.enhance.denoise = amount;
    assert_eq!(d.denoise_amount() > 0.0, amount > 0.0, "the amount is one a render uses");
    s.set_develop(id, d, "test").unwrap();
}

fn ready_denoise(s: &mut Session, id: PhotoId, key: &str) {
    s.media.denoise.set(id, DenoiseSpec { product: format!("{key}.bin").into(), key: key.into(), ..Default::default() });
}

fn photo(s: &Session, id: PhotoId) -> Photo {
    (**s.catalog.photo(id).unwrap()).clone()
}

/// Every key kind of one photo, by name, for `terms` (as the render at that source level folds them): the six that
/// carry the photo's identity and settings. The in-memory job and preview keys are widened to a [`Hash128`] to compare.
/// Only "memory" is not kept on disk.
fn kinds(p: &Photo, settings: &DevelopSettings, terms: KeyTerms) -> Vec<(&'static str, Hash128)> {
    let level = SourceLevel::Preview;
    let at = terms.at(level);
    let content = media::pixels_key(p);
    let wide = |k: u64| Hash128(u128::from(k));
    vec![
        ("memory", wide(media::memory_key(settings.hash64(), 800, 600, true, level, p.id, media::content_term(&media::pixels_key(p)), at))),
        ("view", Session::view_key(p, true, terms)),
        ("view uncropped", Session::view_key(p, false, terms)),
        ("full view", Session::full_view_key(p, terms)),
        ("variant", Session::variant_key(p, settings, 128, terms)),
        ("thumb", media::thumb_key(&content, settings.hash64(), 256, media::RENDER_CACHE_VERSION, media::sensor_key(p), at.thumb_salt(level))),
    ]
}

/// Setting one named term of a [`KeyTerms`].
type Setter = fn(&mut KeyTerms, u64);

/// The terms a launch can recompute from persisted state, and the counters that start at 0 in each launch.
const STABLE: [(&str, Setter); 4] = [
    ("denoise", |t, v| t.denoise = v),
    ("fill", |t, v| t.fill = v),
    ("linear_dng", |t, v| t.linear_dng = v),
    ("models_installed", |t, v| t.models_installed = v),
];
const PER_PROCESS: [(&str, Setter); 2] = [("model_generation", |t, v| t.model_generation = v), ("arrival", |t, v| t.arrival = v)];

fn with(set: Setter, value: u64) -> KeyTerms {
    let mut t = KeyTerms::default();
    set(&mut t, value);
    t
}

/// A changed stable term moves every kind of key. A changed per-process counter moves the in-memory key and no key that is
/// kept on disk (a counter's value in one launch is another launch's for another state), whatever the counter.
#[test]
fn every_key_kind_folds_the_stable_terms_and_only_the_in_memory_one_the_counters() {
    let (s, a, _) = two_photos();
    let p = photo(&s, a);
    let settings = (*p.develop).clone();
    let plain = kinds(&p, &settings, KeyTerms::default());
    assert_eq!(plain.len(), 6);
    for (term, set) in STABLE {
        let changed = kinds(&p, &settings, with(set, 0x1234_5678_9abc_def1));
        let other = kinds(&p, &settings, with(set, 0x1234_5678_9abc_def2));
        for (i, (name, key)) in plain.iter().enumerate() {
            assert_ne!(*key, changed[i].1, "{name}: a changed {term} changes it");
            assert_ne!(changed[i].1, other[i].1, "{name}: {term} 1 vs 2");
        }
    }
    for (term, set) in PER_PROCESS {
        let counted = kinds(&p, &settings, with(set, 7));
        let again = kinds(&p, &settings, with(set, 9));
        for (i, (name, key)) in plain.iter().enumerate() {
            if *name == "memory" {
                assert_ne!(*key, counted[i].1, "{name}: {term} 0 vs 7");
                assert_ne!(counted[i].1, again[i].1, "{name}: {term} 7 vs 9");
            } else {
                assert_eq!(*key, counted[i].1, "{name}: {term} stays out of a key that is kept on disk");
                assert_eq!(*key, again[i].1, "{name}: {term} 9");
            }
        }
    }
    // (and no kind answers for another's)
    for (name, key) in &plain {
        for (other, k2) in plain.iter().filter(|(o, _)| o != name) {
            assert_ne!(key, k2, "{name} vs {other}");
        }
    }
}

/// Two launches that find a photo in the same state compute the same kept keys, whatever each has counted (arrivals of
/// files, installs of models): the key read from the disk cache is the one the last launch wrote.
#[test]
fn a_photos_kept_keys_do_not_depend_on_what_a_launch_has_counted() {
    let (mut s1, a, _) = two_photos();
    let (mut s2, _, _) = two_photos();
    for s in [&mut s1, &mut s2] {
        with_denoise(s, a, 60.0);
        ready_denoise(s, a, "product-1");
    }
    // the first launch has seen the photo's file arrive twice; the second is a fresh launch
    s1.media.note_arrived(a);
    s1.media.note_arrived(a);
    assert_ne!(s1.media.arrival(a), s2.media.arrival(a));
    let own = (*s1.develop_of(a).unwrap()).clone();
    let kept = |s: &mut Session| {
        let p = photo(s, a);
        let terms = s.view_terms(&p);
        (
            s.loupe_job(a, 800, 600, true).unwrap().view_cache.unwrap().1,
            s.loupe_job(a, 800, 600, false).unwrap().view_cache.unwrap().1,
            Session::full_view_key(&p, terms),
            s.variant_job(a, &own, 128).unwrap().cache.unwrap().1,
            s.face_job(a, lcc_geom::Rect { x0: 0.3, y0: 0.3, x1: 0.5, y1: 0.5 }, 128).unwrap().cache.unwrap().1,
            s.thumb_job(a, 256).unwrap().cache.unwrap().1,
        )
    };
    assert_eq!(kept(&mut s1), kept(&mut s2), "the same state, the same keys, whatever each launch counted");
    // what stays in the process does follow the count: the render of the first launch is not the second's
    assert_ne!(s1.render_job(a, 800, 600, false, true).unwrap().key, s2.render_job(a, 800, 600, false, true).unwrap().key);
    assert_ne!(s1.preview_job(a, 800, 600, true, &own).unwrap().key, s2.preview_job(a, 800, 600, true, &own).unwrap().key);
    // and the state does: the same count with another denoised picture is another key
    ready_denoise(&mut s2, a, "product-2");
    assert_ne!(kept(&mut s1).0, kept(&mut s2).0);
}

/// No combination of the terms' values cancels or collides: an arrival and a model generation that XOR-ed to 0 in one
/// formula (arrival 1 with generation 0, arrival 2 with generation 1) are different states, and two terms with the
/// same value are not no term. Each pair of terms is tried with equal values, each count of the two counters with every other.
#[test]
fn no_two_term_states_share_a_key() {
    // the counters as `key_terms` sets them: the generation plus one
    let state = |generation: u64, arrival: u64| KeyTerms { model_generation: generation + 1, arrival, ..KeyTerms::default() };
    let mut seen: Vec<(u64, u64, u64)> = Vec::new();
    for generation in 0..8 {
        for arrival in 0..8 {
            let fold = state(generation, arrival).fold();
            assert_ne!(fold, 0, "generation {generation}, arrival {arrival} is not 'no term'");
            seen.push((fold, generation, arrival));
        }
    }
    seen.sort_unstable();
    for pair in seen.windows(2) {
        assert_ne!(
            pair[0].0, pair[1].0,
            "(generation {}, arrival {}) and (generation {}, arrival {}) share a key",
            pair[0].1, pair[0].2, pair[1].1, pair[1].2
        );
    }
    assert_ne!(state(0, 1).fold(), state(1, 2).fold());
    assert_ne!(state(1, 2).fold(), state(2, 3).fold());
    // two terms of one value, whichever two, are not the absence of both
    let all: Vec<(&str, Setter)> = STABLE.into_iter().chain(PER_PROCESS).collect();
    for value in [1, 2, 0x2545_f491_4f6c_dd1d, u64::MAX] {
        for (i, (first, set_first)) in all.iter().enumerate() {
            for (second, set_second) in &all[i + 1..] {
                let mut both = KeyTerms::default();
                set_first(&mut both, value);
                set_second(&mut both, value);
                assert_ne!(both.fold(), 0, "{first} and {second} at {value:#x}");
                assert_ne!(both.fold(), with(*set_first, value).fold(), "{first} and {second} at {value:#x} is {first} alone");
                assert_ne!(both.fold(), with(*set_second, value).fold(), "{first} and {second} at {value:#x} is {second} alone");
            }
        }
    }
    // the stable terms alone are the same pairs, in the key kept on disk
    for value in [1, 0x2545_f491_4f6c_dd1d] {
        for (i, (first, set_first)) in STABLE.iter().enumerate() {
            for (second, set_second) in &STABLE[i + 1..] {
                let mut both = KeyTerms::default();
                set_first(&mut both, value);
                set_second(&mut both, value);
                assert_ne!(both.persisted(), 0, "{first} and {second} at {value:#x}");
            }
        }
    }
}

/// `KeyTerms` is the grid thumbnail's salt too, and a render from the preview source is cached apart from one from
/// the thumbnail source (issue #1197); only the stable terms are in it.
#[test]
fn a_thumbnail_from_the_preview_source_is_cached_apart_and_no_counter_is_in_it() {
    let t = KeyTerms { denoise: 9, arrival: 4, model_generation: 3, ..KeyTerms::default() };
    let stable = KeyTerms { denoise: 9, ..KeyTerms::default() };
    assert_eq!(t.thumb_salt(SourceLevel::Thumb), stable.persisted());
    assert_ne!(t.thumb_salt(SourceLevel::Preview), stable.persisted());
    assert_ne!(t.thumb_salt(SourceLevel::Preview), t.thumb_salt(SourceLevel::Full));
    assert_eq!(t.thumb_salt(SourceLevel::Preview), stable.thumb_salt(SourceLevel::Preview), "no counter");
    assert_ne!(KeyTerms::default().thumb_salt(SourceLevel::Preview), 0, "a preview-source thumbnail is apart even with no term");
    assert_eq!(KeyTerms::default().thumb_salt(SourceLevel::Thumb), 0);
    assert_eq!(t.at(SourceLevel::Thumb), KeyTerms { arrival: 0, ..t });
    assert_eq!(t.at(SourceLevel::Preview), t);
    assert_eq!(KeyTerms::default().fold(), 0, "no term, no change to a key");
    assert_eq!(KeyTerms::default().persisted(), 0);
    assert_ne!(KeyTerms { arrival: 1, ..KeyTerms::default() }.fold(), 0);
    assert_eq!(KeyTerms { arrival: 1, model_generation: 5, ..KeyTerms::default() }.persisted(), 0, "a counter is not a stable term");
}

/// The states a photo's stable terms may have been in: each term set now, there or not yet. The current state is first.
#[test]
fn the_stable_states_are_each_set_term_there_or_not_yet() {
    let none = KeyTerms::default();
    assert_eq!(none.stable_states(), vec![none], "nothing set, one state");
    let counters = KeyTerms { arrival: 3, model_generation: 2, ..none };
    assert_eq!(counters.stable_states(), vec![counters], "the counters are no part of it");
    let one = KeyTerms { denoise: 5, ..none };
    assert_eq!(one.stable_states(), vec![one, none]);
    let two = KeyTerms { denoise: 5, fill: 6, arrival: 3, ..none };
    let states = two.stable_states();
    assert_eq!(states.len(), 4);
    assert_eq!(states[0], two, "the current state is first");
    for want in [two, KeyTerms { denoise: 0, ..two }, KeyTerms { fill: 0, ..two }, KeyTerms { denoise: 0, fill: 0, ..two }] {
        assert!(states.contains(&want), "{want:?}");
    }
    let all = KeyTerms { denoise: 1, fill: 2, linear_dng: 3, models_installed: 4, ..none };
    let states = all.stable_states();
    assert_eq!(states.len(), 16);
    let mut keys: Vec<u64> = states.iter().map(|t| t.persisted()).collect();
    keys.sort_unstable();
    keys.dedup();
    assert_eq!(keys.len(), 16, "every state is a key of its own");
}

/// Two photos with the same settings and size never share a key, of any kind a photo's identity is in: the
/// in-memory job key (the loupe's and the hover preview's) and the kept keys of pictures with different pixels.
#[test]
fn two_photos_with_the_same_settings_and_size_have_different_keys() {
    let (mut s, a, b) = two_photos();
    // the same settings on both
    let same = DevelopSettings::default();
    s.set_develop(a, same.clone(), "test").unwrap();
    s.set_develop(b, same.clone(), "test").unwrap();
    let (ja, jb) = (s.render_job(a, 800, 600, false, true).unwrap(), s.render_job(b, 800, 600, false, true).unwrap());
    assert_ne!(ja.key, jb.key, "render job");
    let (pa, pb) = (s.preview_job(a, 800, 600, true, &same).unwrap(), s.preview_job(b, 800, 600, true, &same).unwrap());
    assert_ne!(pa.key, pb.key, "hover preview");
    let (va, vb) = (s.variant_job(a, &same, 128).unwrap(), s.variant_job(b, &same, 128).unwrap());
    assert_ne!(va.key, vb.key, "variant tile");
    assert_ne!(va.cache.as_ref().unwrap().1, vb.cache.as_ref().unwrap().1, "variant tile (cache)");
    let (la, lb) = (s.loupe_job(a, 800, 600, true).unwrap(), s.loupe_job(b, 800, 600, true).unwrap());
    assert_ne!(la.view_cache.as_ref().unwrap().1, lb.view_cache.as_ref().unwrap().1, "kept view");
    let (ta, tb) = (s.thumb_job(a, 256).unwrap(), s.thumb_job(b, 256).unwrap());
    assert_ne!(ta.cache.as_ref().unwrap().1, tb.cache.as_ref().unwrap().1, "grid thumbnail");
    let face = lcc_geom::Rect { x0: 0.3, y0: 0.3, x1: 0.5, y1: 0.5 };
    let (fa, fb) = (s.face_job(a, face, 128).unwrap(), s.face_job(b, face, 128).unwrap());
    assert_ne!(fa.cache.as_ref().unwrap().1, fb.cache.as_ref().unwrap().1, "face tile");
    let (qa, qb) = (s.quick_view_job(a, 800, true).unwrap(), s.quick_view_job(b, 800, true).unwrap());
    assert_ne!(qa.key, qb.key, "quick view");
    let (xa, xb) = (photo(&s, a), photo(&s, b));
    assert_ne!(Session::full_view_key(&xa, s.view_terms(&xa)), Session::full_view_key(&xb, s.view_terms(&xb)), "1:1 view");
    // each kind is stable when asked twice, and moves with the size or the settings
    assert_eq!(ja.key, s.render_job(a, 800, 600, false, true).unwrap().key);
    assert_ne!(ja.key, s.render_job(a, 801, 600, false, true).unwrap().key);
    assert_eq!(pa.key, s.preview_job(a, 800, 600, true, &same).unwrap().key, "same settings twice");
    let mut other = same.clone();
    other.light.exposure = 1.0;
    assert_ne!(pa.key, s.preview_job(a, 800, 600, true, &other).unwrap().key, "other settings");
}

/// A virtual copy shares its master's pixels, and (made so) its settings and size: what keeps its in-memory pictures
/// apart from its master's is the photo's id, which the content term cannot supply. Every key that folds the id moves
/// with it (the job keys of renders, hover previews and grid thumbnails, the quick view's, the kept thumbnail's alias);
/// what is addressed by content and settings alone is one picture for both, as it should be.
#[test]
fn two_photos_with_identical_pixels_and_settings_are_told_apart_by_their_id() {
    let (mut s, master, _) = two_photos();
    s.execute("photo.virtualCopy", &serde_json::json!({"ids": [master.0]})).unwrap();
    let copy = s.catalog.photos().find(|p| p.copy_of == Some(master)).expect("a virtual copy").id;
    let (pm, pc) = (photo(&s, master), photo(&s, copy));
    assert_eq!(media::pixels_key(&pm), media::pixels_key(&pc), "the copy has its master's pixels");
    assert_eq!(pm.develop.hash64(), pc.develop.hash64(), "and its master's settings");
    assert_eq!((pm.width, pm.height), (pc.width, pc.height));
    let own = (*pm.develop).clone();
    let (jm, jc) = (s.render_job(master, 800, 600, false, true).unwrap(), s.render_job(copy, 800, 600, false, true).unwrap());
    assert_ne!(jm.key, jc.key, "render job");
    let (pvm, pvc) = (s.preview_job(master, 800, 600, true, &own).unwrap(), s.preview_job(copy, 800, 600, true, &own).unwrap());
    assert_ne!(pvm.key, pvc.key, "hover preview");
    let (tm, tc) = (s.thumb_job(master, 256).unwrap(), s.thumb_job(copy, 256).unwrap());
    assert_ne!(tm.key, tc.key, "grid thumbnail job");
    let (qm, qc) = (s.quick_view_job(master, 800, true).unwrap(), s.quick_view_job(copy, 800, true).unwrap());
    assert_ne!(qm.key, qc.key, "quick view");
    assert_ne!(media::kept_thumb_key(&pm), media::kept_thumb_key(&pc), "the kept thumbnail's alias: a copy shares the pixels, not the look");
    // the same photo asked twice is the same key (it is the id that moves them, not churn)
    assert_eq!(jm.key, s.render_job(master, 800, 600, false, true).unwrap().key);
    assert_eq!(qm.key, s.quick_view_job(master, 800, true).unwrap().key);
    // what is addressed by pixels and settings is one picture: the copy of a photo is not rendered again for the cache's sake
    let (vm, vc) = (s.loupe_job(master, 800, 600, true).unwrap(), s.loupe_job(copy, 800, 600, true).unwrap());
    assert_eq!(vm.view_cache.as_ref().unwrap().1, vc.view_cache.as_ref().unwrap().1, "kept view");
    assert_eq!(s.variant_job(master, &own, 128).unwrap().cache.unwrap().1, s.variant_job(copy, &own, 128).unwrap().cache.unwrap().1, "variant tile");
}

/// A hover preview of the photo's own settings is the photo's render under another name: it takes the key the render
/// of those settings has, whatever the render depends on (it used to build its own, without the photo).
#[test]
fn a_preview_of_the_photos_own_settings_has_the_render_jobs_key() {
    let (mut s, a, _) = two_photos();
    with_denoise(&mut s, a, 60.0);
    for denoised in [false, true] {
        if denoised {
            ready_denoise(&mut s, a, "product-1");
            s.media.note_arrived(a);
        }
        let own = (*s.develop_of(a).unwrap()).clone();
        for crop in [true, false] {
            let render = s.render_job(a, 640, 480, false, crop).unwrap();
            let preview = s.preview_job(a, 640, 480, crop, &own).unwrap();
            assert_eq!(render.level, preview.level);
            assert_eq!(render.key, preview.key, "denoised: {denoised}, crop: {crop}");
        }
    }
}

/// A denoised picture that becomes ready (or is made again with another key) changes every kind of key of a photo that
/// uses it, and none of a photo whose Denoise amount is 0 or another photo's.
#[test]
fn a_denoised_picture_changes_every_kind_of_key() {
    let (mut s, a, b) = two_photos();
    with_denoise(&mut s, a, 60.0);
    let snap = |s: &mut Session, id: PhotoId| {
        let own = (*s.develop_of(id).unwrap()).clone();
        let p = photo(s, id);
        let terms = s.view_terms(&p);
        (
            s.render_job(id, 800, 600, false, true).unwrap().key,
            s.preview_job(id, 800, 600, true, &own).unwrap().key,
            s.variant_job(id, &own, 128).unwrap().cache.unwrap().1,
            s.face_job(id, lcc_geom::Rect { x0: 0.3, y0: 0.3, x1: 0.5, y1: 0.5 }, 128).unwrap().cache.unwrap().1,
            s.loupe_job(id, 800, 600, true).unwrap().view_cache.unwrap().1,
            Session::full_view_key(&p, terms),
            s.thumb_job(id, 256).unwrap().cache.unwrap().1,
            s.quick_view_job(id, 800, true).unwrap().key,
        )
    };
    let before = snap(&mut s, a);
    let b_before = snap(&mut s, b);
    assert_eq!(before, snap(&mut s, a), "an unchanged state is an unchanged key (no churn)");
    ready_denoise(&mut s, a, "product-1");
    let ready = snap(&mut s, a);
    assert_ne!(before.0, ready.0, "memory");
    assert_ne!(before.1, ready.1, "preview");
    assert_ne!(before.2, ready.2, "variant");
    assert_ne!(before.3, ready.3, "face tile");
    assert_ne!(before.4, ready.4, "kept view");
    assert_ne!(before.5, ready.5, "1:1 view");
    assert_ne!(before.6, ready.6, "grid thumbnail");
    assert_ne!(before.7, ready.7, "quick view");
    // made again with another key: another set of keys
    ready_denoise(&mut s, a, "product-2");
    let again = snap(&mut s, a);
    assert_ne!(ready.0, again.0);
    assert_ne!(ready.1, again.1);
    assert_ne!(ready.2, again.2);
    assert_ne!(ready.3, again.3);
    assert_ne!(ready.4, again.4);
    assert_ne!(ready.5, again.5);
    assert_ne!(ready.6, again.6);
    // another photo's keys are its own
    assert_eq!(b_before, snap(&mut s, b));
    // a photo that doesn't use the product (Denoise 0) keeps its keys when one is made for it
    with_denoise(&mut s, b, 0.0);
    let b_off = snap(&mut s, b);
    ready_denoise(&mut s, b, "product-b");
    assert_eq!(b_off, snap(&mut s, b), "no Denoise, no term");
}

/// A file that arrived from another device moves the keys that stay in memory (the job's, the hover preview's) and no
/// key that is kept on disk: those would not read the same in the next launch. What was kept of the photo's views is
/// dropped instead.
#[test]
fn an_arrived_file_changes_the_in_memory_keys_and_drops_the_kept_views() {
    let (mut s, a, b) = two_photos();
    let own = (*s.develop_of(a).unwrap()).clone();
    let p = photo(&s, a);
    let snap = |s: &mut Session| {
        (
            s.render_job(a, 800, 600, false, true).unwrap().key,
            s.preview_job(a, 800, 600, true, &own).unwrap().key,
            s.loupe_job(a, 800, 600, true).unwrap().view_cache.unwrap().1,
            Session::full_view_key(&p, s.view_terms(&p)),
            s.variant_job(a, &own, 128).unwrap().cache.unwrap().1,
            s.thumb_job(a, 256).unwrap().cache.unwrap().1,
        )
    };
    let before = snap(&mut s);
    let other = s.render_job(b, 800, 600, false, true).unwrap().key;
    // what was kept before the file came: the photo's views and 1:1, its tile and thumbnail, another photo's view
    let kept = [before.2, Session::view_key(&p, false, s.view_terms(&p)), before.3, before.4, before.5];
    let pb = photo(&s, b);
    let others = Session::view_key(&pb, true, s.view_terms(&pb));
    for key in kept.iter().copied().chain([others]) {
        s.media.rendered.put(key, std::sync::Arc::new(lcc_raster::Rgba8::new(2, 2)));
    }
    // (what the device-sync handler does when a file arrives)
    s.media.note_arrived(a);
    crate::device_sync::arrived_file(&mut s.media, &p, lcc_sync::pill::Depth::Thumb, lcc_sync::pill::Depth::Preview);
    let after = snap(&mut s);
    assert_ne!(before.0, after.0, "memory");
    assert_ne!(before.1, after.1, "preview");
    assert_eq!(before.2, after.2, "kept view");
    assert_eq!(before.3, after.3, "1:1 view");
    assert_eq!(before.4, after.4, "variant tile (thumbnail-level source)");
    assert_eq!(before.5, after.5, "grid thumbnail (thumbnail-level source)");
    assert_eq!(other, s.render_job(b, 800, 600, false, true).unwrap().key, "another photo's key stays");
    // the pictures made from the stand-in are gone from the memory and the disk cache, so the loupe renders afresh
    assert!(!s.media.rendered.contains(kept[0]), "the loupe view");
    assert!(!s.media.rendered.contains(kept[1]), "the loupe view without the crop");
    assert!(!s.media.rendered.contains(kept[2]), "the 1:1 preview");
    // and nothing else: a tile and a thumbnail read the thumbnail level anyway, another photo's view is its own
    assert!(s.media.rendered.contains(kept[3]), "the variant tile stays");
    assert!(s.media.rendered.contains(kept[4]), "the grid thumbnail stays");
    assert!(s.media.rendered.contains(others), "another photo's view stays");
}

/// A 1:1 preview built before a denoised picture, a model or a fill network came to the photo is still found by a
/// discard (it is under the key of the state before), as one built since is. Another denoised picture's is not guessed.
#[test]
fn discarding_one_to_one_previews_finds_those_built_before_a_term_appeared() {
    let (mut s, a, b) = two_photos();
    with_denoise(&mut s, a, 60.0);
    let key = |s: &Session, id: PhotoId| {
        let p = photo(s, id);
        Session::full_view_key(&p, s.view_terms(&p))
    };
    let img = || std::sync::Arc::new(lcc_raster::Rgba8::new(2, 2));
    let early = key(&s, a);
    let other_photo = key(&s, b);
    s.media.rendered.put(early, img());
    s.media.rendered.put(other_photo, img());
    // the denoised picture is made: the photo's 1:1 key is another now
    ready_denoise(&mut s, a, "product-1");
    let now = key(&s, a);
    assert_ne!(early, now);
    s.media.rendered.put(now, img());
    assert_eq!(crate::cmd::previews::discard_full(&s, &[a], None).removed, 2, "the one built before and the one built since");
    assert!(!s.media.rendered.contains(early) && !s.media.rendered.contains(now));
    assert!(s.media.rendered.contains(other_photo), "another photo's stays");
    // one built under a denoised picture since made again is another key; only the state before any is guessed
    s.media.rendered.put(now, img());
    ready_denoise(&mut s, a, "product-2");
    s.media.rendered.put(early, img());
    let r = crate::cmd::previews::discard_full(&s, &[a], None);
    assert_eq!(r.removed, 1, "the first state is found, product-1's is not guessed");
    assert!(s.media.rendered.contains(now), "the picture of the earlier product stays for the cache's own eviction");
}

/// What the terms are made of: a Subject mask (the model generation, and which models are installed) and a Content-Aware
/// fill (the fill network) each add terms, the same settings the same ones, and plain settings none.
#[test]
fn the_terms_follow_the_models_and_the_fill() {
    let (s, a, _) = two_photos();
    let p = photo(&s, a);
    let plain = DevelopSettings::default();
    let mut masked = plain.clone();
    masked.masks = vec![lcc_develop::Mask {
        components: vec![MaskComponent { anchor: None, name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Subject }],
        ..Default::default()
    }];
    let mut filled = plain.clone();
    filled.spots = vec![Spot { mode: SpotMode::Fill, ..Default::default() }];
    let t = |d: &DevelopSettings| s.media.key_terms(&p, d);
    assert_eq!(t(&plain), KeyTerms::default(), "a plain render has no term");
    assert_ne!(t(&masked).model_generation, 0, "an AI mask follows the model generation in memory (never 0, so a fresh launch has one)");
    assert_eq!(t(&masked).fill, 0);
    assert_ne!(t(&filled).fill, 0, "a Content-Aware fill follows its network");
    assert_ne!(t(&filled).persisted(), 0, "and that is a term a key kept on disk has");
    assert_eq!((t(&filled).model_generation, t(&filled).models_installed), (0, 0), "no AI mask, no model term");
    assert_ne!(t(&masked), t(&filled));
    // and they reach the keys through the same path as the rest
    let pf = kinds(&p, &filled, t(&filled));
    let pn = kinds(&p, &filled, t(&plain));
    for i in 0..pn.len() {
        assert_ne!(pf[i].1, pn[i].1, "{}", pn[i].0);
    }
    let pm = kinds(&p, &masked, t(&masked));
    let pm0 = kinds(&p, &masked, t(&plain));
    assert_ne!(pm[0].1, pm0[0].1, "the in-memory key follows the model generation");
}
