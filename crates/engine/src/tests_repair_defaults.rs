//! What a photo's mosaic is repaired with, as one value (`files::MosaicRepair`), through the real entry points: the default
//! a raw nobody has edited gets (one definition, not four), the library's merge repair against the app's, and what names
//! a denoised product and a cached merge-preview frame (the settings, the decoder, the camera body's corrections).

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::json;

use crate::Session;
use crate::files::{MosaicRepair, RawOptions, repair_decoded};
use crate::media::LoadOptions;
use crate::merge::{FrameCache, MergeJob};
use crate::sensor_maps;
use crate::tests_sensor::{learn_pixel, meta, mosaic};
use crate::tests_xmp::{synthetic_dng_of, temp_dir};

const W: usize = 96;
const H: usize = 64;

/// A raw of `W` × `H` named `name`, imported into `s` (its camera body goes by `serial`, else by the file name).
fn imported(s: &mut Session, dir: &std::path::Path, name: &str, serial: Option<&str>, seed: u64) -> lcc_catalog::Photo {
    let path = dir.join(name);
    std::fs::write(&path, synthetic_dng_of(W, H, "RGGB", mosaic(W, H, seed, &[]), None, meta(0, serial))).unwrap();
    s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    s.catalog.photos().find(|p| p.file_name == name).unwrap_or_else(|| panic!("{name} was not imported")).as_ref().clone()
}

// ---------------------------------------------------------------------------------------------------------------------
// the default repair is one definition (review finding F06)

/// "The repair a photo gets by default" is defined once, from the develop settings of a fresh raw, and
/// `LoadOptions::default`, `MosaicRepair::default` and `MergeJob::default_repair` are that, so tests that use a default
/// exercise what a photo imported today gets. The reference here is independent of the definition: the settings a
/// freshly imported raw really has in the catalog.
#[test]
fn the_default_repair_is_what_a_freshly_imported_raw_gets() {
    let _keep = sensor_maps::keep_generation();
    let dir = temp_dir("repair-default");
    let mut s = Session::new().with_fs();
    let photo = imported(&mut s, &dir, "_Zd_0001.dng", None, 1);
    let options = LoadOptions::for_photo(&photo);
    let from_photo = MosaicRepair::of(&options, &photo);
    let default = MosaicRepair::default();
    assert_eq!((default.pixel_fix, default.outliers), (from_photo.pixel_fix, from_photo.outliers), "MosaicRepair::default is the fresh photo's");
    assert_eq!(MergeJob::default_repair(), default, "a merge source nothing describes is repaired as the default says");
    // (a plain decode keeps the camera-profile tables, the full-detail demosaic and the highlight range of V16 off: they belong to a photo's render)
    let plain = LoadOptions { defer_tables: false, ahd_blend: false, highlight_headroom: false, ..options.clone() };
    assert_eq!(LoadOptions::default(), plain, "LoadOptions::default is the fresh photo's options, apart from the process-V16 stages");
    assert_eq!((LoadOptions::default().pixel_fix, LoadOptions::default().outliers), (default.pixel_fix, default.outliers));
    // the same, from the develop defaults themselves (a raw's own: pixel repair and Hot pixel removal)
    let fresh = lcc_develop::DevelopSettings::for_raw(5200.0, 3.0);
    assert_eq!((default.pixel_fix, default.outliers), (fresh.sensor.fixes_pixels(), fresh.detail.nr_outliers));
    // (the plain develop defaults of a non-raw photo are the same as far as the repair goes: no outlier pass is switched on
    // by the default for a finished picture, which has no mosaic: `DevelopSettings::default()` keeps it off)
    assert!(!lcc_develop::DevelopSettings::default().detail.nr_outliers);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The size of [`planted`]'s mosaic.
const PW: usize = 200;
const PH: usize = 160;

/// A raw with defects planted in a smooth, noisy scene: hot, dead and stuck samples of each colour and a hot pair of
/// neighbours (a cluster), more than the detector's context guard looks over (16 samples), so each stands alone as a
/// sensor defect does.
fn planted() -> (Vec<u8>, Vec<(usize, usize)>) {
    // (kind: 0 hot, 1 dead, 2 stuck at white), by site; the colours cycle with the sites' parities
    let sites = [
        (30usize, 30usize, 0),
        (71, 30, 1),
        (110, 31, 2),
        (151, 31, 0),
        (30, 70, 1),
        (71, 71, 2),
        (110, 70, 0),
        (111, 70, 0),
        (150, 110, 1),
        (31, 111, 2),
    ];
    let mut data = mosaic(PW, PH, 77, &[]);
    for &(x, y, kind) in &sites {
        let v = &mut data[y * PW + x];
        *v = match kind {
            0 => v.saturating_add(11_000), // hot
            1 => 256,                      // dead
            _ => 16_000,                   // stuck at white
        };
    }
    (synthetic_dng_of(PW, PH, "RGGB", data, None, meta(0, None)), sites.iter().map(|&(x, y, _)| (x, y)).collect())
}

fn samples(raw: &lcc_raw::RawImage) -> &[u16] {
    match &raw.data {
        lcc_raw::RawData::U16(d) => d,
        _ => panic!("not 16-bit samples"),
    }
}

/// Where two mosaics of one file differ, with both values.
fn differences(a: &lcc_raw::RawImage, b: &lcc_raw::RawImage) -> Vec<(usize, usize, u16, u16)> {
    samples(a).iter().zip(samples(b)).enumerate().filter(|(_, (p, q))| p != q).map(|(i, (p, q))| (i % a.width, i / a.width, *p, *q)).collect()
}

/// The library's own merge repair (`lcc_raw::defects::MergeRepair::default`, what a frame loaded without the app gets) and
/// the app's repair of a photo whose body has no map (`repair_pixels` with nothing learnt, then the outlier pass) are the
/// same on planted defects: a merge frame repaired by the library alone is the one the app would have repaired.
/// The two take different routes (`detect` at the correcting thresholds alone against `detect` at the learning
/// thresholds, `refine` to the correcting ones and cluster growth), so this pins that they do not part ways on defects
/// that are clearly there.
#[test]
fn the_librarys_merge_repair_and_the_apps_repair_agree_on_planted_defects() {
    let _maps = sensor_maps::change_generation();
    let _ = sensor_maps::clear("file:Zp", true, true);
    let (bytes, sites) = planted();
    let name = "_Zp_0001.dng";
    let app = |outliers: bool| {
        let mut raw = lcc_raw::decode(&bytes).unwrap();
        let opts = RawOptions { file_name: Some(name.into()), learn: false, ..RawOptions::default() };
        repair_decoded(&mut raw, &bytes, &opts, outliers);
        raw
    };
    let library = |what: lcc_raw::defects::MergeRepair| {
        let mut raw = lcc_raw::decode(&bytes).unwrap();
        raw.repair_for_merge(what);
        raw
    };
    let original = lcc_raw::decode(&bytes).unwrap();
    for (what, outliers) in [("defects only", false), ("defects and outliers", true)] {
        let (a, l) = (app(outliers), library(lcc_raw::defects::MergeRepair { defects: true, outliers }));
        // (both repair every planted site: the sites differ from the original in both)
        let left = |r: &lcc_raw::RawImage| {
            sites.iter().copied().filter(|&(x, y)| samples(r)[y * PW + x] == samples(&original)[y * PW + x]).collect::<Vec<_>>()
        };
        assert_eq!((left(&a), left(&l)), (vec![], vec![]), "{what}: planted sites left as they were by the app's repair and by the library's");
        let d = differences(&a, &l);
        assert!(d.is_empty(), "{what}: the app's repair and the library's differ at {} samples (x, y, app, library): {d:?}", d.len());
    }
    // and the library's default is the two passes on, as the app's default repair has them
    let default = MosaicRepair::default();
    let both = lcc_raw::defects::MergeRepair::default();
    assert_eq!((both.defects, both.outliers), (default.pixel_fix, default.outliers), "the library's default repairs what the app's does");
    let _ = sensor_maps::clear("file:Zp", true, true);
}

/// A repair with the pixel switch off leaves the planted defects and (outliers on) the outlier pass alone takes the
/// ones that are single outlier photosites: neither pass hides the other's switch.
#[test]
fn the_repair_switches_are_independent() {
    let _maps = sensor_maps::change_generation();
    let _ = sensor_maps::clear("file:Zs", true, true);
    let (bytes, _) = planted();
    let run = |pixel_fix: bool, outliers: bool| {
        let mut raw = lcc_raw::decode(&bytes).unwrap();
        let opts = RawOptions { file_name: Some("_Zs_0001.dng".into()), pixel_fix, learn: false, ..RawOptions::default() };
        repair_decoded(&mut raw, &bytes, &opts, outliers);
        raw
    };
    let none = run(false, false);
    assert!(differences(&none, &lcc_raw::decode(&bytes).unwrap()).is_empty(), "both off changes nothing");
    assert!(!differences(&none, &run(true, false)).is_empty(), "pixel repair alone corrects planted defects");
    assert!(!differences(&none, &run(false, true)).is_empty(), "the outlier pass alone replaces planted outliers");
    let _ = sensor_maps::clear("file:Zs", true, true);
}

// ---------------------------------------------------------------------------------------------------------------------
// what names a denoised product and a cached merge frame (review findings F10, F13)

/// A denoised product's name carries the corrections of the photo's camera body, which the decode applies: confirming a
/// pixel names another product for that body's photos, and for no other body's; a change that confirms nothing (one
/// photo showing a candidate) does not rename anything, so the library's ~100 MB products are made again only for what
/// changed. Clearing the map names the first product again. Dropping the body term from the name leaves the picture made
/// before the pixel was confirmed under the same name.
#[test]
fn a_denoised_products_name_follows_its_bodys_confirmed_pixels() {
    use crate::denoise::{mosaic_of, product_key};
    let _maps = sensor_maps::change_generation();
    let dir = temp_dir("repair-product-key");
    let mut s = Session::new().with_fs();
    let (body_a, body_b) = ("SN-RD-PA", "SN-RD-PB");
    let _ = (sensor_maps::clear(body_a, true, true), sensor_maps::clear(body_b, true, true));
    let a = imported(&mut s, &dir, "pa_0001.dng", Some(body_a), 1);
    let b = imported(&mut s, &dir, "pb_0001.dng", Some(body_b), 2);
    let name = |p: &lcc_catalog::Photo| product_key("fingerprint", p, &mosaic_of(p));
    let (a0, b0) = (name(&a), name(&b));
    assert_eq!(a0, name(&a), "the same corrections name the same product");

    // a map that appears with nothing confirmed in it renames nothing (a body's first decode makes its map: the library's
    // products must not be made again for that)
    sensor_maps::update(body_a, "Testmaker", "Sensor Test 1", [W, H], sensor_maps::Half::Pixels, None, |_| ()).unwrap();
    assert_eq!(name(&a), a0, "an empty map renames nothing");
    // one photo showing a candidate: nothing is confirmed, no photo's corrections change
    learn_pixel(body_a, 11, 2);
    assert_eq!((name(&a), name(&b)), (a0.clone(), b0.clone()), "a candidate renames nothing");
    // confirmed: this body's photos are named again, another body's are not
    learn_pixel(body_a, 11, 3);
    let a1 = name(&a);
    assert_ne!(a1, a0, "a pixel confirmed on the body's map names the body's products again");
    assert_eq!(name(&b), b0, "another body's products keep their names");
    // a second pixel is another change
    learn_pixel(body_a, 13, 3);
    assert_ne!(name(&a), a1, "another confirmed pixel is another name");
    // a photo the catalog has no serial for, whose file-name body has nothing confirmed, may be of a body its file names by
    // serial: a pixel confirmed on any body renames its product
    let unknown = imported(&mut s, &dir, "_RD_0001.dng", None, 3);
    let before = name(&unknown);
    learn_pixel(body_b, 15, 3);
    assert_ne!(name(&unknown), before, "a photo of unknown body follows every body's confirmed pixels");
    // the map cleared: the name the photo had without corrections
    sensor_maps::clear(body_a, true, true).unwrap();
    assert_eq!(name(&a), a0, "without the map the product is named as before");
    let _ = sensor_maps::clear(body_b, true, true);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The merge preview's cache key has the same body term: a frame cached before a pixel was confirmed is not served after.
#[test]
fn a_merge_previews_frame_key_follows_its_bodys_confirmed_pixels() {
    let _maps = sensor_maps::change_generation();
    let dir = temp_dir("repair-frame-key");
    let mut s = Session::new().with_fs();
    let (body_a, body_b) = ("SN-RD-FA", "SN-RD-FB");
    let _ = (sensor_maps::clear(body_a, true, true), sensor_maps::clear(body_b, true, true));
    let a = imported(&mut s, &dir, "fa_0001.dng", Some(body_a), 1);
    let b = imported(&mut s, &dir, "fb_0001.dng", Some(body_b), 2);
    let key = |p: &lcc_catalog::Photo| {
        let path = dir.join(&p.file_name).to_string_lossy().into_owned();
        FrameCache::key(&path, 1024, false, MosaicRepair::of(&LoadOptions::for_photo(p), p)).expect("the file is there")
    };
    let (a0, b0) = (key(&a), key(&b));
    assert_eq!(a0, key(&a));
    learn_pixel(body_a, 11, 2);
    assert_eq!((key(&a), key(&b)), (a0.clone(), b0.clone()), "a candidate changes no frame's key");
    learn_pixel(body_a, 11, 3);
    assert_ne!(key(&a), a0, "a confirmed pixel is another key for the body's frames");
    assert_eq!(key(&b), b0, "and not for another body's");
    sensor_maps::clear(body_a, true, true).unwrap();
    assert_eq!(key(&a), a0);
    let _ = sensor_maps::clear(body_b, true, true);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A merge preview job reading `path`, repaired as `repair` says, whose decoded frames go through `cache`.
fn preview_job(path: &str, repair: MosaicRepair, cache: &FrameCache) -> MergeJob {
    let (kind, finish) = crate::merge::parse("merge.hdr", &json!({})).unwrap();
    MergeJob {
        kind,
        finish,
        sources: vec![(lcc_catalog::PhotoId(1), path.to_string())],
        pixel_shift: None,
        preview: Some(1024),
        work_scale: None,
        album: None,
        read: Arc::new(|p: &str| std::fs::read(p).map_err(|e| e.to_string())),
        frames: Some(cache.clone()),
        repair: Arc::new(HashMap::from([(path.to_string(), repair)])),
    }
}

fn worst(a: &lcc_merge::Frame, b: &lcc_merge::Frame) -> f32 {
    assert_eq!((a.image.width, a.image.height), (b.image.width, b.image.height));
    a.image.data.iter().zip(&b.image.data).flat_map(|(p, q)| (0..3).map(move |c| (p[c] - q[c]).abs())).fold(0.0, f32::max)
}

/// Two loads of one file through the real frame cache with the repair setting toggled give two pictures: the second is
/// not the first's cached frame. Pixel repair on and the outlier pass on each repair the planted hot photosite, off they
/// leave it; loading again with a setting already seen is served from the cache (it holds one frame per setting).
/// Dropping the repair from the cache's key serves the first load's frame for the second.
#[test]
fn a_cached_merge_frame_is_not_served_after_the_repair_settings_change() {
    let _keep = sensor_maps::keep_generation();
    let dir = temp_dir("repair-frame-cache");
    let (w, h) = (64usize, 48usize);
    let path = dir.join("_Zq_0001.dng");
    std::fs::write(&path, synthetic_dng_of(w, h, "RGGB", mosaic(w, h, 5, &[(21, 16, 0.7)]), None, meta(0, None))).unwrap();
    let path = path.to_string_lossy().into_owned();
    let cache = FrameCache::default();
    let base = MosaicRepair::default();
    let (off, pixels, outliers) = (
        MosaicRepair { pixel_fix: false, outliers: false, ..base },
        MosaicRepair { pixel_fix: true, outliers: false, ..base },
        MosaicRepair { pixel_fix: false, outliers: true, ..base },
    );
    let load = |r: MosaicRepair| preview_job(&path, r, &cache).load_one(&path, false).unwrap();
    let f_off = load(off);
    assert_eq!(cache.len(), 1);
    let f_pixels = load(pixels);
    assert_eq!(cache.len(), 2, "another setting is another cached frame, not the first one served again");
    let f_outliers = load(outliers);
    assert_eq!(cache.len(), 3);
    assert!(worst(&f_off, &f_pixels) > 0.05, "pixel repair on shows the photosite repaired: {}", worst(&f_off, &f_pixels));
    assert!(worst(&f_off, &f_outliers) > 0.05, "the outlier pass on shows the photosite repaired: {}", worst(&f_off, &f_outliers));
    // each setting's own frame is what is served the second time
    for (r, first) in [(off, &f_off), (pixels, &f_pixels), (outliers, &f_outliers)] {
        assert_eq!(worst(&load(r), first), 0.0, "{r:?}");
    }
    assert_eq!(cache.len(), 3, "and nothing was decoded again");
    let _ = std::fs::remove_dir_all(&dir);
}
