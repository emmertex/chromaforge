//! Cache keys carry the same terms everywhere (review 6439, MF-CACHEKEYS): a render's in-memory job key, its grid
//! thumbnail, and its kept view, 1:1 view, variant and face-tile keys all fold in the photo (or its pixels), its
//! settings and what the render depends on beyond them ([`KeyTerms`]: the denoised picture, the auto-mask model
//! generation, the fill-model stamp, the linear-DNG term, and the arrival of a file from another device), so a changed
//! one is never answered with a picture made before it.

use lcc_catalog::{Photo, PhotoId};
use lcc_develop::{DevelopSettings, MaskComponent, MaskOp, MaskShape, Spot, SpotMode};
use lcc_preview::{Hash128, Hasher128};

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

/// The kinds a changed `salt` must move are all of them; the kinds a changed arrival must move are all but the grid
/// thumbnail, whose key leaves it out on purpose (cached by its own key, [`KeyTerms::at`]).
#[test]
fn every_key_kind_folds_the_same_terms() {
    let (s, a, _) = two_photos();
    let p = photo(&s, a);
    let settings = (*p.develop).clone();
    let base = KeyTerms::default();
    let plain = kinds(&p, &settings, base);
    let salted = kinds(&p, &settings, KeyTerms { salt: 0x1234_5678_9abc_def1, ..base });
    let arrived = kinds(&p, &settings, KeyTerms { arrival: 7, ..base });
    assert_eq!(plain.len(), 6);
    for (i, (name, key)) in plain.iter().enumerate() {
        assert_ne!(*key, salted[i].1, "{name}: a changed denoise / model / fill-model term changes it");
        if *name == "thumb" {
            assert_eq!(*key, arrived[i].1, "{name}: arrival stays out of a grid thumbnail's key");
        } else {
            assert_ne!(*key, arrived[i].1, "{name}: a file arrived from another device changes it");
        }
        // (and no kind answers for another's)
        for (other, k2) in plain.iter().filter(|(o, _)| o != name) {
            assert_ne!(*key, *k2, "{name} vs {other}");
        }
    }
    // different terms, different salts: one kind's key is never the same for two salts
    let other = kinds(&p, &settings, KeyTerms { salt: 0x1234_5678_9abc_def2, ..base });
    for (i, (name, _)) in plain.iter().enumerate() {
        assert_ne!(salted[i].1, other[i].1, "{name}");
    }
}

/// No term is the old key: a render without any keeps the key it had before there were terms, so a library's existing
/// kept views, 1:1 previews, tiles and thumbnails stay valid (`RENDER_CACHE_VERSION` is not bumped).
#[test]
fn a_render_without_terms_keeps_its_old_key() {
    let (s, a, _) = two_photos();
    let p = photo(&s, a);
    let settings = (*p.develop).clone();
    let profiles = crate::camera_profiles::cache_key();
    let sensor = media::sensor_key(&p);
    // the keys as they were built before the terms were shared (the formulas, written out)
    let old = |kind: &str, settings_hash: u64, shape: u64| {
        let mut k = Hasher128::new();
        k.str(&media::pixels_key(&p)).str(kind).u64(settings_hash).u64(shape).u64(media::RENDER_CACHE_VERSION).u64(profiles).u64(sensor);
        k.finish()
    };
    let none = KeyTerms::default();
    assert_eq!(Session::variant_key(&p, &settings, 128, none), old("variant", settings.hash64(), 128));
    assert_eq!(Session::view_key(&p, true, none), old("view", p.develop.hash64(), 1));
    // (the grid thumbnail: no salt is the key without one)
    let content = media::pixels_key(&p);
    let plain = media::thumb_key(&content, settings.hash64(), 256, media::RENDER_CACHE_VERSION, sensor, 0);
    let mut k = Hasher128::new();
    k.str(&content).u64(settings.hash64()).u64(256).u64(media::RENDER_CACHE_VERSION).u64(profiles).u64(sensor);
    assert_eq!(plain, k.finish());
    // the linear-DNG term alone is what it was: the whole salt of such a render
    let term = 0x55aa_u64;
    let mut with = Hasher128::new();
    with.str(&media::pixels_key(&p))
        .str("variant")
        .u64(settings.hash64())
        .u64(128)
        .u64(media::RENDER_CACHE_VERSION)
        .u64(profiles)
        .u64(sensor)
        .u64(term);
    assert_eq!(Session::variant_key(&p, &settings, 128, KeyTerms { salt: term, arrival: 0 }), with.finish());
}

/// `KeyTerms` is the grid thumbnail's salt too, and a render from the preview source is cached apart from one from
/// the thumbnail source (issue #1197).
#[test]
fn a_thumbnail_from_the_preview_source_is_cached_apart_and_arrival_stays_out_of_it() {
    let t = KeyTerms { salt: 9, arrival: 4 };
    assert_eq!(t.thumb_salt(SourceLevel::Thumb), 9);
    assert_ne!(t.thumb_salt(SourceLevel::Preview), 9);
    assert_ne!(t.thumb_salt(SourceLevel::Preview), t.thumb_salt(SourceLevel::Full));
    assert_eq!(t.at(SourceLevel::Thumb), KeyTerms { salt: 9, arrival: 0 });
    assert_eq!(t.at(SourceLevel::Preview), t);
    assert_eq!(KeyTerms::default().fold(), 0, "no term, no change to a key");
    assert_ne!(KeyTerms { salt: 0, arrival: 1 }.fold(), 0);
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

/// A file that arrived from another device changes every key of the photo except the thumbnail-source ones (a variant
/// tile and a grid thumbnail are cached by their own key and the better file changes little of them).
#[test]
fn an_arrived_file_changes_the_keys_of_what_reads_it() {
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
    s.media.note_arrived(a);
    let after = snap(&mut s);
    assert_ne!(before.0, after.0, "memory");
    assert_ne!(before.1, after.1, "preview");
    assert_ne!(before.2, after.2, "kept view");
    assert_ne!(before.3, after.3, "1:1 view");
    assert_eq!(before.4, after.4, "variant tile (thumbnail-level source)");
    assert_eq!(before.5, after.5, "grid thumbnail (thumbnail-level source)");
    assert_eq!(other, s.render_job(b, 800, 600, false, true).unwrap().key, "another photo's key stays");
}

/// What the terms are made of: a Subject mask (the model generation) and a Content-Aware fill (the fill model) each
/// add one, the same settings the same one, and plain settings none.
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
    assert_eq!(t(&plain).salt, 0, "a plain render has no term");
    assert_ne!(t(&masked).salt, 0, "an AI mask follows the model");
    assert_ne!(t(&filled).salt, 0, "a Content-Aware fill follows its network");
    assert_ne!(t(&masked), t(&filled));
    assert_eq!(t(&masked), t(&masked.clone()), "stable");
    // and they reach the keys through the same path as the rest
    let (pm, pf) = (kinds(&p, &masked, t(&masked)), kinds(&p, &filled, t(&filled)));
    let pn = kinds(&p, &plain, t(&plain));
    for i in 0..pn.len() {
        assert_ne!(pm[i].1, pn[i].1, "{}", pn[i].0);
        assert_ne!(pf[i].1, pn[i].1, "{}", pn[i].0);
    }
}
