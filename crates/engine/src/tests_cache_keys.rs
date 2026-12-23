//! Cache keys carry the same terms everywhere (review 6439, MF-CACHEKEYS, MF2-KEYS): a render's in-memory job key, its
//! grid thumbnail, and its kept view, 1:1 view, variant and face-tile keys all fold in the photo (or its pixels), its
//! settings and what the render depends on beyond them ([`KeyTerms`]), so a changed one is never answered with a
//! picture made before it. The terms are of two kinds: those a launch can recompute from persisted content or state
//! (a denoised picture's name, the fill network, the linear-DNG renderer, which AI models are installed and which files
//! they are, what backed the render: the photo's own file or the stand-in for it) are in every key; the counters that start again at 0 in each launch (the arrival number, the auto-mask model generation) are
//! only in keys that never leave the process, because a key written to the disk cache must read the same next time.

use lcc_catalog::{Photo, PhotoId};
use lcc_develop::{DevelopSettings, MaskComponent, MaskOp, MaskShape, Spot, SpotMode};
use lcc_preview::Hash128;

use crate::Session;
use crate::media::{self, Class, DenoiseSpec, KeyTerms, SourceLevel};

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
        ("memory", wide(media::memory_key(settings.hash64(), 800, 600, true, level, p.id, media::photo_content_term(p), at))),
        ("view", Session::view_key(p, true, terms)),
        ("view uncropped", Session::view_key(p, false, terms)),
        ("full view", Session::full_view_key(p, terms)),
        ("variant", Session::variant_key(p, settings, 128, terms)),
        ("thumb", media::thumb_key(&content, settings.hash64(), 256, media::RENDER_CACHE_VERSION, media::sensor_key(p), at.thumb_salt(level))),
    ]
}

/// Setting one named term of a [`KeyTerms`].
type Setter = fn(&mut KeyTerms, u64);

/// The terms a launch can recompute from persisted state, and the counters that start at 0 in each launch: the two
/// lists are the table's own ([`KeyTerms::TERMS`]), so a term added to it is in every test that goes over them.
fn terms_of(class: Class) -> Vec<(&'static str, Setter)> {
    KeyTerms::TERMS.iter().filter(|t| t.class == class).map(|t| (t.name, t.set)).collect()
}

fn stable() -> Vec<(&'static str, Setter)> {
    terms_of(Class::Stable)
}

fn per_process() -> Vec<(&'static str, Setter)> {
    terms_of(Class::PerProcess)
}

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
    for (term, set) in stable() {
        let changed = kinds(&p, &settings, with(set, 0x1234_5678_9abc_def1));
        let other = kinds(&p, &settings, with(set, 0x1234_5678_9abc_def2));
        for (i, (name, key)) in plain.iter().enumerate() {
            assert_ne!(*key, changed[i].1, "{name}: a changed {term} changes it");
            assert_ne!(changed[i].1, other[i].1, "{name}: {term} 1 vs 2");
        }
    }
    for (term, set) in per_process() {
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
            s.loupe_job(a, 800, 600, true).unwrap().view_cache.unwrap().asked(),
            s.loupe_job(a, 800, 600, false).unwrap().view_cache.unwrap().asked(),
            Session::full_view_key(&p, terms),
            s.variant_job(a, &own, 128).unwrap().cache.unwrap().asked(),
            s.face_job(a, lcc_geom::Rect { x0: 0.3, y0: 0.3, x1: 0.5, y1: 0.5 }, 128).unwrap().cache.unwrap().asked(),
            s.thumb_job(a, 256).unwrap().cache.unwrap().asked(),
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
    let all: Vec<(&str, Setter)> = stable().into_iter().chain(per_process()).collect();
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
        let stable = stable();
        for (i, (first, set_first)) in stable.iter().enumerate() {
            for (second, set_second) in &stable[i + 1..] {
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

/// The states a photo's stable terms may have been in: each term set now, as it is or as it was before, in every
/// combination. The current state is first.
#[test]
fn the_stable_states_are_each_set_term_as_it_was_before_in_every_combination() {
    let none = KeyTerms::default();
    assert_eq!(none.stable_states(), vec![none], "nothing set, one state");
    let counters = KeyTerms { arrival: 3, model_generation: 2, ..none };
    assert_eq!(counters.stable_states(), vec![counters], "the counters are no part of it");
    let one = KeyTerms { denoise: 5, ..none };
    assert_eq!(one.stable_states(), vec![one, none]);
    let two = KeyTerms { denoise: 5, linear_dng: 6, arrival: 3, ..none };
    let states = two.stable_states();
    assert_eq!(states.len(), 4);
    assert_eq!(states[0], two, "the current state is first");
    for want in [two, KeyTerms { denoise: 0, ..two }, KeyTerms { linear_dng: 0, ..two }, KeyTerms { denoise: 0, linear_dng: 0, ..two }] {
        assert!(states.contains(&want), "{want:?}");
    }
    // (every term set, to values no network has, and every AI model installed: the most states there are, each a key of its
    // own)
    let models = crate::tests_model_keys::Models::take();
    models.install_all();
    let mut all = KeyTerms::default();
    for (_, set) in stable() {
        set(&mut all, 0x7777);
    }
    let states = all.stable_states();
    assert_eq!(states.len(), KeyTerms::max_stable_states(), "a term has fewer earlier values than its row allows for, or more");
    assert_eq!(states.len(), 240, "2 (denoise) * 4 (fill) * 2 (linear DNG) * 5 (no model, each of three alone) * 3 (stand-in)");
    assert!(states.len() <= media::MAX_STABLE_STATES);
    assert_eq!(states[0], all);
    let mut keys: Vec<u64> = states.iter().map(|t| t.persisted()).collect();
    keys.sort_unstable();
    keys.dedup();
    assert_eq!(keys.len(), states.len(), "every state is a key of its own");
}

/// A term's earlier values are never cut short by its row's `up_to` (a value dropped is a 1:1 preview a discard does
/// not find), whatever the term is now: each row's count holds for a value the term cannot have and for each it can.
#[test]
fn no_earlier_value_of_a_term_is_dropped_by_its_bound() {
    for term in KeyTerms::TERMS {
        let stamps = lcc_pipeline::spots::fill_model_stamps();
        for now in [1, 0x7777, u64::MAX].into_iter().chain(stamps) {
            let mut earlier = (term.earlier)(now);
            earlier.retain(|v| *v != now);
            earlier.sort_unstable();
            earlier.dedup();
            assert!(earlier.len() <= term.max_earlier, "{}: {} earlier values of {now:#x}, up to {}", term.name, earlier.len(), term.max_earlier);
            if term.class == Class::PerProcess {
                assert!(earlier.is_empty() && term.max_earlier == 0, "{}: a counter has no earlier state", term.name);
            }
        }
    }
    assert!(KeyTerms::max_stable_states() <= media::MAX_STABLE_STATES);
}

/// What backed a render is in a kept key by its value, which is kept on disk: the three values are written here and not
/// read back from the enum (swapping two of them would move every key a stand-in made without moving a test), the list of
/// variants is the whole enum (a fourth variant stops this from compiling until it is listed and given a value), and
/// every one has its own value.
#[test]
fn the_stand_in_values_are_pinned_by_literals_and_the_list_holds_every_stand_in() {
    use media::StandIn;
    assert_eq!((StandIn::Own.term(), StandIn::SyncThumb.term(), StandIn::SmartPreview.term()), (0, 1, 2));
    assert_eq!(StandIn::ALL, &[StandIn::Own, StandIn::SyncThumb, StandIn::SmartPreview]);
    for stand_in in StandIn::ALL {
        // (exhaustive: a variant added to the enum is a compile error here, which is where it is listed in the test above)
        match stand_in {
            StandIn::Own | StandIn::SyncThumb | StandIn::SmartPreview => {}
        }
    }
    let mut terms: Vec<u64> = StandIn::ALL.iter().map(|s| s.term()).collect();
    terms.dedup();
    assert_eq!(terms.len(), StandIn::ALL.len(), "no two share a value");
    assert_eq!(StandIn::default(), StandIn::Own);
}

/// Each stand-in but the one now is an earlier state of a photo that has a stand-in now, for any of the three: the states
/// a discard of 1:1 previews looks under hold a picture made from each, and the row's bound is what holds them all. Read
/// from the list of stand-ins, not from the row's own function (`no_earlier_value_of_a_term_is_dropped_by_its_bound`
/// measures that against its own output).
#[test]
fn every_other_stand_in_is_an_earlier_state_of_a_photo_that_has_one() {
    use media::StandIn;
    let row = KeyTerms::TERMS.iter().find(|t| t.name == "stand_in").expect("the stand-in's row");
    assert!(row.max_earlier >= StandIn::ALL.len() - 1, "the bound holds every other stand-in");
    for now in StandIn::ALL.iter().filter(|s| **s != StandIn::Own) {
        let mut want: Vec<u64> = StandIn::ALL.iter().map(|s| s.term()).filter(|t| *t != now.term()).collect();
        want.sort_unstable();
        let mut got = (row.earlier)(now.term());
        got.sort_unstable();
        assert_eq!(got, want, "{now:?}: the others");
        let states = KeyTerms { stand_in: now.term(), ..KeyTerms::default() }.stable_states();
        for from in StandIn::ALL {
            assert!(states.iter().any(|t| t.stand_in == from.term()), "now {now:?}: a picture made from {from:?} is looked for");
        }
        assert_eq!(states[0].stand_in, now.term(), "the current one first");
    }
    assert!((row.earlier)(0x7777).len() <= row.max_earlier, "a value no stand-in has is held to the bound too");
}

/// The fill network a photo's 1:1 preview was made with may be any the app has (none installed, either network): the
/// states hold each, whichever is in use now.
#[test]
fn the_stable_states_hold_every_fill_network() {
    let stamps = lcc_pipeline::spots::fill_model_stamps();
    assert!(stamps.len() >= 2 && !stamps.contains(&0), "a stamp for no network and each network, none of them 'no term'");
    let mut distinct = stamps.clone();
    distinct.sort_unstable();
    distinct.dedup();
    assert_eq!(distinct.len(), stamps.len());
    for now in &stamps {
        let states = KeyTerms { fill: *now, ..KeyTerms::default() }.stable_states();
        assert_eq!(states.len(), stamps.len(), "this one and each other");
        assert_eq!(states[0].fill, *now);
        for stamp in &stamps {
            assert!(states.iter().any(|t| t.fill == *stamp), "now {now:#x}: {stamp:#x}");
        }
    }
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
    assert_ne!(va.cache.as_ref().unwrap().asked(), vb.cache.as_ref().unwrap().asked(), "variant tile (cache)");
    let (la, lb) = (s.loupe_job(a, 800, 600, true).unwrap(), s.loupe_job(b, 800, 600, true).unwrap());
    assert_ne!(la.view_cache.as_ref().unwrap().asked(), lb.view_cache.as_ref().unwrap().asked(), "kept view");
    let (ta, tb) = (s.thumb_job(a, 256).unwrap(), s.thumb_job(b, 256).unwrap());
    assert_ne!(ta.cache.as_ref().unwrap().asked(), tb.cache.as_ref().unwrap().asked(), "grid thumbnail");
    let face = lcc_geom::Rect { x0: 0.3, y0: 0.3, x1: 0.5, y1: 0.5 };
    let (fa, fb) = (s.face_job(a, face, 128).unwrap(), s.face_job(b, face, 128).unwrap());
    assert_ne!(fa.cache.as_ref().unwrap().asked(), fb.cache.as_ref().unwrap().asked(), "face tile");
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
    assert_eq!(vm.view_cache.as_ref().unwrap().asked(), vc.view_cache.as_ref().unwrap().asked(), "kept view");
    assert_eq!(
        s.variant_job(master, &own, 128).unwrap().cache.unwrap().asked(),
        s.variant_job(copy, &own, 128).unwrap().cache.unwrap().asked(),
        "variant tile"
    );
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
            s.variant_job(id, &own, 128).unwrap().cache.unwrap().asked(),
            s.face_job(id, lcc_geom::Rect { x0: 0.3, y0: 0.3, x1: 0.5, y1: 0.5 }, 128).unwrap().cache.unwrap().asked(),
            s.loupe_job(id, 800, 600, true).unwrap().view_cache.unwrap().asked(),
            Session::full_view_key(&p, terms),
            s.thumb_job(id, 256).unwrap().cache.unwrap().asked(),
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

/// A file that arrived from another device moves the keys that stay in memory (the job's, the hover preview's, the
/// slot of a variant or face tile) and no key that is kept on disk: those would not read the same in the next launch,
/// and what was made from what stood in for the file is told apart by the stand-in's own term instead
/// (`tests_stand_in_keys`). Nothing is removed by the arrival. For a photo whose original is there the arrival changes
/// no kept key at all; its slot keys still move, so a view that shows the tile asks again.
#[test]
fn an_arrived_file_moves_the_slot_keys_and_no_key_kept_on_disk() {
    let (mut s, a, b) = two_photos();
    let own = (*s.develop_of(a).unwrap()).clone();
    let p = photo(&s, a);
    // (a face small in the photo: its tile reads the preview level, where an arrival counts)
    let face_rect = lcc_geom::Rect { x0: 0.30, y0: 0.30, x1: 0.31, y1: 0.31 };
    // (the slot key `.key` is what a view keeps its texture under; `.cache` is the kept picture's key)
    let snap = |s: &mut Session| {
        let (variant, face) = (s.variant_job(a, &own, 128).unwrap(), s.face_job(a, face_rect, 128).unwrap());
        (
            s.render_job(a, 800, 600, false, true).unwrap().key,
            s.preview_job(a, 800, 600, true, &own).unwrap().key,
            s.loupe_job(a, 800, 600, true).unwrap().view_cache.unwrap().asked(),
            Session::full_view_key(&p, s.view_terms(&p)),
            (variant.key, variant.cache.unwrap().asked()),
            (face.key, face.cache.unwrap().asked()),
            s.thumb_job(a, 256).unwrap().cache.unwrap().asked(),
        )
    };
    assert_eq!(s.face_job(a, face_rect, 128).unwrap().level, SourceLevel::Preview, "the face tile reads the preview level");
    let before = snap(&mut s);
    let other = s.render_job(b, 800, 600, false, true).unwrap().key;
    let (other_variant, other_face) = (s.variant_job(b, &own, 128).unwrap().key, s.face_job(b, face_rect, 128).unwrap().key);
    // what was kept before the file came
    let kept = [before.2, Session::view_key(&p, false, s.view_terms(&p)), before.3, before.4.1, before.5.1, before.6];
    for key in kept {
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
    // the slot keys move with the arrival, the kept keys of the same tiles do not (R41: `^ terms.fold()`)
    assert_eq!(before.4.0, after.4.0, "variant tile (thumbnail level): the better file changes little of it");
    assert_eq!(before.4.1, after.4.1, "variant tile: its kept picture's key is the same");
    assert_ne!(before.5.0, after.5.0, "face tile: the slot asks again");
    assert_eq!(before.5.1, after.5.1, "face tile: the kept picture's key is the same");
    assert_eq!(before.6, after.6, "grid thumbnail");
    // the slot key of a tile follows each counter (the arrival above, and the auto-mask model generation, which only an
    // install moves: the pure function of the tile's kept key and terms is asserted, not a process-wide counter)
    let ck = Hash128(0x1234_5678_9abc_def0_1234_5678_9abc_def0);
    let slot = |t: KeyTerms| media::slot_key(ck, t);
    assert_ne!(slot(KeyTerms { model_generation: 1, ..KeyTerms::default() }), slot(KeyTerms { model_generation: 2, ..KeyTerms::default() }));
    assert_ne!(slot(KeyTerms { arrival: 1, ..KeyTerms::default() }), slot(KeyTerms::default()));
    assert_eq!(slot(KeyTerms::default()), (ck.0 as u64) ^ ((ck.0 >> 64) as u64), "no term, the kept key's own two halves");
    // another photo's keys are its own, and nothing was removed
    assert_eq!(other, s.render_job(b, 800, 600, false, true).unwrap().key, "another photo's key stays");
    assert_eq!(other_variant, s.variant_job(b, &own, 128).unwrap().key);
    assert_eq!(other_face, s.face_job(b, face_rect, 128).unwrap().key);
    for key in kept {
        assert!(s.media.rendered.contains(key), "an arrival removes nothing");
    }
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

/// Every file of the disk cache in `dir`, made `days` days old (what a 1:1 preview kept that long ago looks like on disk).
fn age_the_cache_files(dir: &std::path::Path, days: u64) {
    let then = std::time::SystemTime::now() - std::time::Duration::from_secs(days * 24 * 3600);
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            age_the_cache_files(&path, days);
        } else {
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(then).unwrap();
        }
    }
}

/// The library's automatic discard ("discard 1:1 previews after"; `old_full_previews`, the second place that looks for a
/// photo's 1:1 previews under the keys of its earlier states, beside `discard_full`) finds a preview that is old enough
/// though it was made before a denoised picture or a fill network came to the photo, and leaves one that is recent. (A
/// discard that looked only under the photo's key now would find neither.)
#[test]
fn the_automatic_discard_finds_old_one_to_one_previews_made_before_a_term_appeared() {
    let cache = lcc_testkit::TempDir::new("lc-cache-keys-auto-discard");
    let (mut s, a, b) = two_photos();
    s.media.attach_disk_cache(cache.path(), 1 << 30);
    assert_eq!(s.preview_prefs.discard_full, crate::cmd::previews::DiscardAfter::Month, "the default: a month");
    let img = || std::sync::Arc::new(lcc_raster::Rgba8::new(2, 2));
    let key = |s: &Session, id: PhotoId| {
        let p = photo(s, id);
        Session::full_view_key(&p, s.view_terms(&p))
    };

    // a: before its denoised picture was made; b: before it was a Content-Aware fill on any network but the one in use
    with_denoise(&mut s, a, 60.0);
    let a_early = key(&s, a);
    let mut d = (*s.develop_of(b).unwrap()).clone();
    d.spots = vec![Spot { mode: SpotMode::Fill, ..Default::default() }];
    s.set_develop(b, d, "test").unwrap();
    let pb = photo(&s, b);
    let b_now_terms = s.view_terms(&pb);
    let b_other: Vec<Hash128> = lcc_pipeline::spots::fill_model_stamps()
        .into_iter()
        .filter(|fill| *fill != b_now_terms.fill)
        .map(|fill| Session::full_view_key(&pb, KeyTerms { fill, ..b_now_terms }))
        .collect();
    assert!(!b_other.is_empty(), "there is a network state other than the one in use (none installed, at least)");
    s.media.rendered.put(a_early, img());
    for k in &b_other {
        s.media.rendered.put(*k, img());
    }
    age_the_cache_files(cache.path(), 40);
    // (made since, so not old: the one under each photo's key now)
    ready_denoise(&mut s, a, "product-1");
    let a_now = key(&s, a);
    assert_ne!(a_early, a_now);
    s.media.rendered.put(a_now, img());
    let b_now = key(&s, b);
    assert!(!b_other.contains(&b_now));
    s.media.rendered.put(b_now, img());

    let r = crate::cmd::previews::auto_discard(&s);
    assert_eq!(r.removed, 1 + b_other.len(), "the old one made before the denoised picture, and each old one made on another network");
    assert_eq!(r.kept, 2, "the two recent ones, one under each photo's key now");
    assert!(!s.media.rendered.contains(a_early));
    assert!(b_other.iter().all(|k| !s.media.rendered.contains(*k)));
    assert!(s.media.rendered.contains(a_now) && s.media.rendered.contains(b_now), "a recent one stays");

    // and when 1:1 previews never expire, nothing is looked for
    s.preview_prefs.discard_full = crate::cmd::previews::DiscardAfter::Never;
    s.media.rendered.put(a_early, img());
    age_the_cache_files(cache.path(), 400);
    assert_eq!(crate::cmd::previews::auto_discard(&s), Default::default());
    assert!(s.media.rendered.contains(a_early));
}

/// What the terms are made of: a Subject mask (the model generation, and which models are installed and which files they are) and a Content-Aware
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
    assert_eq!((t(&filled).model_generation, t(&filled).models_identity), (0, 0), "no AI mask, no model term");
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

/// The renderer version the golden numbers below were taken at.
const GOLDEN_VERSION: u64 = 101;

/// The value each stable term has in the golden states (no tag or other term can stand for it).
const GOLDEN_VALUE: u64 = 0x2545_f491_4f6c_dd1d;

/// What a state's keys are, in this order: the stable terms as one number, a kept view (cropped, uncropped), a variant
/// tile, and a grid thumbnail made from each source level (thumbnail, preview, original).
fn golden_of(terms: KeyTerms) -> [u128; 7] {
    let mut p =
        Photo::new(PhotoId(7), lcc_catalog::Source::File { path: "/golden.jpg".into() }, "golden.jpg", "jpeg", 100, 80, "2026-01-01T00:00:00");
    p.content_hash = Some("golden-content".into());
    // (the machine's own camera profiles and sensor maps are given: only the layout is pinned here)
    let (profiles, sensor, settings_hash) = (0x1111_2222_3333_4444, 0x5555_6666_7777_8888, 0x0123_4567_89ab_cdef);
    let kept = |kind: &str, shape: u64| media::kept_key_of(&p, kind, settings_hash, shape, profiles, sensor, terms).0;
    let thumb = |level: SourceLevel| {
        media::thumb_key_of("golden-content", settings_hash, 256, GOLDEN_VERSION, profiles, sensor, terms.at(level).thumb_salt(level)).0
    };
    [
        u128::from(terms.persisted()),
        kept("view", 1),
        kept("view", 0),
        kept("variant", 128),
        thumb(SourceLevel::Thumb),
        thumb(SourceLevel::Preview),
        thumb(SourceLevel::Full),
    ]
}

/// The keys of the golden states, as taken at [`GOLDEN_VERSION`]: each stable term alone (by its name in
/// [`KeyTerms::TERMS`]), none, and all of them.
///
/// A key kept on disk is read by the next launch, so its layout (the order of what [`media::kept_key_of`] and
/// [`media::thumb_key_of`] mix in, each term's tag, how the terms are folded to one number, the tag of a source level) is
/// a promise to every picture already kept. These numbers pin it: when one of them changes the layout has, which
/// must be accompanied by a bump of `RENDER_CACHE_VERSION` (so what was kept is not read as the new layout's) and a
/// regeneration of this table at the new version, in the same commit. A new stable term is one more row.
const GOLDEN: &[(&str, [u128; 7])] = &[
    (
        "denoise",
        [
            0x69ac_632e_14c1_cd93,
            0xa135_c037_9268_fbdc_7bf8_5fdb_9968_be1e,
            0x10f6_eacc_4c96_fbd1_145c_422b_7bcd_d71a,
            0xcb63_fc25_a23c_db17_04eb_915d_a05b_bca8,
            0x1865_9172_e618_005a_bf9b_adf0_24a1_8186,
            0x612e_010e_056a_a892_e9fd_d96f_f467_6950,
            0x9cf0_add5_9031_1475_13b2_1715_2dcd_e9bf,
        ],
    ),
    (
        "fill",
        [
            0x23a3_1747_5684_b1cd,
            0xeeb8_3137_9a66_b551_8735_cbf4_ace0_19eb,
            0x5b86_4d27_dcd5_9a4d_f986_fe01_6360_ce8d,
            0xb4e3_210d_636e_db45_a029_2f63_d4db_235c,
            0x25ac_bb55_3538_e96a_7459_df1d_1da0_9e10,
            0x0221_a125_422d_6125_aeda_9e8c_5bdd_b371,
            0x6679_3aee_2936_2d98_9818_36f5_7ffb_47f6,
        ],
    ),
    (
        "linear_dng",
        [
            0x9dec_293f_5933_4791,
            0x8f53_857e_77ec_fa27_d101_4981_863f_9cc0,
            0x7cd5_459a_2571_25fb_2a87_fc96_2cf7_757f,
            0x0eb0_444f_e9b7_4850_bd5f_0cb1_8413_b586,
            0x69fc_8340_2423_7927_67c9_3d75_5517_2b90,
            0x13d4_568a_1a0f_dccd_08e5_f871_a403_49cd,
            0x4f7e_e7e0_c411_896d_c8d2_3b72_9d42_edc1,
        ],
    ),
    (
        "models_identity",
        [
            0x03e9_0081_7dba_1f71,
            0xdcd8_21b3_ad5f_1517_ef34_101e_50e6_36b9,
            0x0aa3_12a8_e824_98ee_445a_0ef8_bf6a_de98,
            0xdc19_8115_a54e_8cac_e85e_b95e_f343_d765,
            0xf137_9d0b_ea3a_02d3_a56b_e6ba_cc83_c144,
            0x8b84_c9a7_5d63_ecc3_1cb0_1bdd_375f_f1fb,
            0xe8c4_5858_51ff_2460_87a5_be5d_f9aa_9595,
        ],
    ),
    (
        "stand_in",
        [
            0x2e5b_0278_96b0_ea13,
            0xe475_b9f0_a6e7_d01f_3eb7_33dc_abf3_9a9f,
            0x3e95_44e7_4b15_40e3_e651_8cdc_2a06_76e8,
            0xa2b6_8420_facc_5cb4_3eab_fbfa_3638_007d,
            0xe555_158a_f1cc_50aa_7b00_7aea_1ee5_e17e,
            0x4446_9f33_ad05_19b5_e0c0_804b_1a65_5f2e,
            0xc282_6abc_9fee_aaa5_099b_2065_2344_02e0,
        ],
    ),
    (
        "stand_in_file",
        [
            0xa746_bcb4_94a3_0f79,
            0xdbc1_244d_36f2_9dd1_2c76_f3a1_ab2c_b5cf,
            0xaec2_f6b9_45f1_c9b2_4ddf_b232_f096_26ff,
            0xe71f_e9f0_a78d_404a_ccd3_5e0e_fc32_3595,
            0xe555_158a_f1cc_50aa_7b00_7aea_1ee5_e17e,
            0xaaa6_fe24_7f49_2ae2_8984_3c88_1c2a_e9b4,
            0x4f99_42a7_506b_7469_bbc9_011b_0944_ccbd,
        ],
    ),
    (
        "none",
        [
            0x0000_0000_0000_0000,
            0xb16b_2dd3_2588_6f5b_0818_4bf9_ce00_4b1e,
            0x06e6_eba8_e53e_e6f6_acfd_730a_1fad_4d43,
            0xadec_a91b_80e1_34ee_94b6_6b8a_a4c5_0a90,
            0xe555_158a_f1cc_50aa_7b00_7aea_1ee5_e17e,
            0xc625_afab_8c23_aab9_b6f2_2a82_c7dc_70e3,
            0x5bb9_c26c_0030_e082_99b9_152e_22fe_a91c,
        ],
    ),
    (
        "all but stand_in",
        [
            0x14af_adbf_00c1_38ef,
            0xe4b6_430f_662f_e8dc_b6f9_7987_e848_280b,
            0x4080_36b3_e0cc_4ff2_3231_8c30_de4c_d70e,
            0xd2e8_8b6c_1d3a_1eeb_12c9_6b97_2bbb_91de,
            0x5383_fb7e_3fef_349e_23c6_a006_3646_9270,
            0x14e7_9620_b29a_6967_953b_5bfb_820c_81a4,
            0x0fd6_738e_d68a_7003_e884_881f_0d37_e398,
        ],
    ),
    (
        "all",
        [
            0x4688_044a_1cb2_b827,
            0xf872_13e8_3669_fd9e_ef72_6f51_2b13_d865,
            0x45c2_602f_1306_6bda_a7ea_0582_b4e5_59ea,
            0xe065_ba9a_2f54_4dfb_5037_e9c9_3999_e7e6,
            0x5383_fb7e_3fef_349e_23c6_a006_3646_9270,
            0xfaad_612f_cc82_34c9_6544_6da3_a7ee_6a17,
            0xf6be_883c_15cb_efef_19aa_0b6f_6806_b476,
        ],
    ),
];

#[test]
fn the_kept_keys_layout_is_pinned_by_golden_keys_of_the_renderer_version() {
    assert_eq!(
        media::RENDER_CACHE_VERSION,
        GOLDEN_VERSION,
        "RENDER_CACHE_VERSION moved: regenerate GOLDEN at the new version (and set GOLDEN_VERSION) from golden_of"
    );
    let golden = |name: &str| GOLDEN.iter().find(|(n, _)| *n == name).map(|(_, keys)| *keys);
    let (mut all, mut all_but_stand_in) = (KeyTerms::default(), KeyTerms::default());
    for (name, set) in stable() {
        let alone = with(set, GOLDEN_VALUE);
        assert_eq!(Some(golden_of(alone)), golden(name), "{name} alone: the layout of a kept key changed without a version bump");
        set(&mut all, GOLDEN_VALUE);
        if name != "stand_in" && name != "stand_in_file" {
            set(&mut all_but_stand_in, GOLDEN_VALUE);
        }
    }
    assert_eq!(Some(golden_of(KeyTerms::default())), golden("none"), "no term");
    assert_eq!(Some(golden_of(all)), golden("all"), "every stable term");
    // The invariant that keeps every ordinary picture hitting: the stand-in term is left out of a key when it is 0 (the
    // photo's own file), so the keys of a photo whose original is there are those of the layout before the term existed.
    // These literals were taken before it was added and have not moved since.
    assert_eq!(Some(golden_of(all_but_stand_in)), golden("all but stand_in"), "the terms there were before the stand-in's");
    assert_eq!(golden_of(KeyTerms { stand_in: 0, stand_in_file: 0, ..all }), golden_of(all_but_stand_in), "a stand-in of 0 is no term");
    // (a thumbnail from the thumbnail-level source never has it: grid thumbnails are what they were)
    for name in ["stand_in", "stand_in_file"] {
        assert_eq!(golden(name).map(|k| k[4]), golden("none").map(|k| k[4]), "a grid thumbnail from the thumbnail level has no {name}");
    }
    // (a row for each term and no other: a term is added with its golden keys)
    assert_eq!(GOLDEN.len(), stable().len() + 3, "a row for every stable term, none, all, and all but the stand-in's");
    // (a counter is no part of a kept key)
    let counted = KeyTerms { model_generation: 9, arrival: 4, ..all };
    assert_eq!(golden_of(counted), golden_of(all), "a per-process counter reached a kept key");
}

/// Two different terms with the same value are not the same key (a tag used twice, or a term that stands for another
/// once it is folded), whatever the value, in every key that carries it.
#[test]
fn no_two_different_terms_with_the_same_value_give_the_same_key() {
    let terms: Vec<(&str, Class, Setter)> = KeyTerms::TERMS.iter().map(|t| (t.name, t.class, t.set)).collect();
    assert!(terms.len() >= 6);
    for value in [1, 2, 7, 0x2545_f491_4f6c_dd1d, u64::MAX] {
        for (i, (first, first_class, set_first)) in terms.iter().enumerate() {
            for (second, second_class, set_second) in &terms[i + 1..] {
                let (a, b) = (with(*set_first, value), with(*set_second, value));
                assert_ne!(a.fold(), b.fold(), "{first} and {second} at {value:#x}: the in-memory number");
                if *first_class == Class::Stable && *second_class == Class::Stable {
                    assert_ne!(a.persisted(), b.persisted(), "{first} and {second} at {value:#x}: the persisted number");
                    for level in [SourceLevel::Thumb, SourceLevel::Preview, SourceLevel::Full] {
                        assert_ne!(a.thumb_salt(level), b.thumb_salt(level), "{first} and {second} at {value:#x}: a thumbnail from {level:?}");
                    }
                    assert_ne!(golden_of(a), golden_of(b), "{first} and {second} at {value:#x}: a kept key");
                }
            }
        }
    }
    // the tags themselves: no two terms share one, and neither is a source level's or the stable part's
    let mut tags: Vec<u64> = KeyTerms::TERMS.iter().map(|t| t.tag).chain([media::TERM_LEVEL, media::TERM_PERSISTED]).collect();
    let count = tags.len();
    tags.sort_unstable();
    tags.dedup();
    assert_eq!(tags.len(), count, "a tag is used twice");
    assert!(!tags.contains(&0));
}

/// What `golden_of` takes for the first photo is also what is asked of a photo's key by the loupe, the 1:1 view and the
/// tile (their keys are made by `kept_key`, which is `kept_key_of` with the machine's own two numbers).
#[test]
fn a_kept_key_is_its_layout_with_the_machines_own_profiles_and_sensor_maps() {
    let (s, a, _) = two_photos();
    let p = photo(&s, a);
    let terms = KeyTerms { denoise: 3, fill: 5, ..KeyTerms::default() };
    let at = |profiles: u64, sensor: u64| media::kept_key_of(&p, "view", 9, 1, profiles, sensor, terms);
    assert_eq!(media::kept_key(&p, "view", 9, 1, terms), at(crate::camera_profiles::cache_key(), media::sensor_key(&p)));
    assert_ne!(at(1, 2), at(2, 2), "the camera profiles");
    assert_ne!(at(1, 2), at(1, 3), "the sensor maps");
}

/// A 1:1 preview built when the photo's Content-Aware fill used another network, or none was installed, is found by a
/// discard, whichever network is in use now.
#[test]
fn discarding_one_to_one_previews_finds_those_built_with_another_fill_network() {
    let (mut s, a, _) = two_photos();
    let mut d = (*s.develop_of(a).unwrap()).clone();
    d.spots = vec![Spot { mode: SpotMode::Fill, ..Default::default() }];
    s.set_develop(a, d, "test").unwrap();
    let p = photo(&s, a);
    let now = s.view_terms(&p);
    assert_ne!(now.fill, 0, "a Content-Aware fill has a network's stamp");
    let img = || std::sync::Arc::new(lcc_raster::Rgba8::new(2, 2));
    // a 1:1 preview kept under each network state there is (the one in use now among them)
    let keys: Vec<Hash128> =
        lcc_pipeline::spots::fill_model_stamps().into_iter().map(|fill| Session::full_view_key(&p, KeyTerms { fill, ..now })).collect();
    for key in &keys {
        s.media.rendered.put(*key, img());
    }
    assert!(keys.contains(&Session::full_view_key(&p, now)), "the one now is among them");
    let r = crate::cmd::previews::discard_full(&s, &[a], None);
    assert_eq!(r.removed, keys.len(), "one built with each network, or none, is found");
    for key in &keys {
        assert!(!s.media.rendered.contains(*key));
    }
    // and one made under a value no network has is not guessed
    let odd = Session::full_view_key(&p, KeyTerms { fill: 0x1234, ..now });
    s.media.rendered.put(odd, img());
    assert_eq!(crate::cmd::previews::discard_full(&s, &[a], None).removed, 0);
    assert!(s.media.rendered.contains(odd));
}

/// A picture is kept under the denoised picture it took, as its source says, not under the one the job was built asking for:
/// a denoised picture redone between the job's building and its run (the key it asked under is the old product's) is kept
/// under the new product's, where a request that is made now asks; a source that took none (the saved picture could not
/// be read) is kept as one with no denoise; a stand-in, which has no denoised picture, keeps what it asked under.
#[test]
fn a_picture_is_kept_under_the_denoised_picture_it_took_not_the_one_the_job_was_built_with() {
    use lcc_raster::Rgb32f;
    use std::sync::Arc;

    let (mut s, a, _) = two_photos();
    with_denoise(&mut s, a, 0.5);
    ready_denoise(&mut s, a, "old");
    let job = s.thumb_job(a, 256).unwrap();
    // the denoised picture was redone while the job waited
    ready_denoise(&mut s, a, "new");
    let on_new = s.thumb_job(a, 256).unwrap().cache.as_ref().unwrap().asked();
    assert_ne!(job.cache.as_ref().unwrap().asked(), on_new, "the product is in the key");
    let image = || Arc::new(Rgb32f::new(8, 8));
    let took = |twin: Option<&str>| {
        let mut source = media::DecodedSource::new(image(), None);
        source.denoised = twin.map(|key| Arc::new(media::Twin::from_product(image(), key)));
        source
    };
    let kept = |source: &media::DecodedSource| job.cache_key_for(Some(job.made_by(source))).unwrap();
    assert_eq!(kept(&took(Some("new"))), on_new, "the picture it took is the new product's");
    assert_ne!(kept(&took(Some("old"))), on_new, "and a job that took the old one is kept under the old one's key");
    assert_eq!(kept(&took(Some("old"))), job.cache.as_ref().unwrap().asked(), "(as it asked)");
    // no denoised picture was read: kept as a render with none
    s.media.denoise = Default::default();
    let on_none = s.thumb_job(a, 256).unwrap().cache.as_ref().unwrap().asked();
    assert_ne!(on_none, on_new);
    assert_eq!(kept(&took(None)), on_none, "a render that took none is not kept as the denoised one");
    // a stand-in has none to take: it keeps what the job asked under
    let mut proxy = took(None);
    proxy.stand_in = media::StandIn::SmartPreview;
    assert_eq!(kept(&proxy), job.cache_key_for(Some(media::Made::of(proxy.backing()))).unwrap());
    assert_eq!(job.made_by(&proxy), media::Made::of(proxy.backing()), "nothing else is known of a stand-in's render");
}

/// The 1:1 preview's key is made from the view's by one rule, which is kept on disk: a literal pins it.
#[test]
fn the_one_to_one_key_is_made_from_the_view_key_by_a_pinned_rule() {
    let view = Hash128(0x0123_4567_89ab_cdef_fedc_ba98_7654_3210);
    let full = media::full_of_view(view);
    assert_ne!(full, view);
    assert_eq!(full, Hash128(0x6f44_9e05_2551_084c_004f_7ead_cf2c_f88c), "the layout of a 1:1 preview's key changed without a version bump");
}
