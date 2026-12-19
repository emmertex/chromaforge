//! What a Pixel Shift merge repairs in its frames: the body's confirmed pixels in every frame, and across the series the
//! photosites that are outliers in most of its frames, but not light that fell on one photosite of one frame (a speck of a
//! scene, which the merge places on the sensor's finer grid and must keep).

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::json;

use crate::files::{MosaicRepair, SeriesDefects, series_defect_quorum, series_defects};
use crate::merge::MergeJob;
use crate::sensor_maps;
use crate::tests_sensor::{meta, mosaic};
use crate::tests_xmp::synthetic_dng_of;

const W: usize = 96;
const H: usize = 64;
const BODY: &str = "SN-PS-REPAIR";

fn samples(raw: &lcc_raw::RawImage) -> &[u16] {
    match &raw.data {
        lcc_raw::RawData::U16(d) => d,
        _ => panic!("not 16-bit samples"),
    }
}

/// A defective photosite of the body's map, in every frame (and corrected by the map).
const MAPPED: (usize, usize) = (11, 7);
/// A defective photosite the map does not know: hot in every frame.
const HOT: (usize, usize) = (40, 30);
/// Specks: light on one photosite in some frames (the frames it is in), the sensor having moved by a photosite between them.
const SPECKS: [((usize, usize), &[usize]); 3] = [((60, 20), &[2, 5, 9]), ((20, 40), &[4]), ((80, 50), &[1, 3, 7, 11])];

fn frame_bytes(k: usize) -> Vec<u8> {
    let mut hot = vec![(MAPPED.0, MAPPED.1, 0.7), (HOT.0, HOT.1, 0.7)];
    for &((x, y), frames) in &SPECKS {
        if frames.contains(&k) {
            hot.push((x, y, 0.6));
        }
    }
    synthetic_dng_of(W, H, "RGGB", mosaic(W, H, 100 + k as u64, &hot), None, meta(0, Some(BODY)))
}

/// A job over 16 synthetic frames held in memory, each repaired as `repair_of(k)` says.
fn series_job(repair_of: impl Fn(usize) -> MosaicRepair) -> (MergeJob, Vec<String>, Vec<Vec<u8>>) {
    let paths: Vec<String> = (0..16).map(|k| format!("series-frame-{k:02}.dng")).collect();
    let files: Vec<Vec<u8>> = (0..16).map(frame_bytes).collect();
    let held: Arc<HashMap<String, Vec<u8>>> = Arc::new(paths.iter().cloned().zip(files.iter().cloned()).collect());
    let (kind, finish) = crate::merge::parse("merge.hdr", &json!({})).unwrap();
    let job = MergeJob {
        kind,
        finish,
        sources: paths.iter().enumerate().map(|(k, p)| (lcc_catalog::PhotoId(k as u64 + 1), p.clone())).collect(),
        pixel_shift: None,
        preview: None,
        work_scale: None,
        album: None,
        read: Arc::new(move |p: &str| held.get(p).cloned().ok_or_else(|| format!("{p}: not there"))),
        frames: None,
        repair: Arc::new(paths.iter().enumerate().map(|(k, p)| (p.clone(), repair_of(k))).collect()),
    };
    (job, paths, files)
}

fn decoded(job: &MergeJob, path: &str, bytes: &[u8]) -> lcc_raw::RawImage {
    job.decode(path)(bytes).unwrap()
}

/// The series' own repair keeps what a single frame shows. A speck on one photosite of a few frames survives in every
/// frame it is in; a photosite that is hot in every frame is repaired in all of them, and so is the body's confirmed pixel;
/// the merge that repaired each frame on its own (`prepare`) replaced the specks, which is the hole the merged speck had.
#[test]
fn a_speck_on_single_photosites_survives_and_a_photosite_hot_in_every_frame_is_repaired() {
    let _maps = sensor_maps::change_generation();
    let _ = sensor_maps::clear(BODY, true, true);
    confirm_mosaic_pixel(BODY, MAPPED);
    let (job, paths, files) = series_job(|_| MosaicRepair::default());

    let defects = job.scan_series_defects(&|_, _| true).unwrap();
    assert_eq!(defects.size, [W, H]);
    assert_eq!(defects.sites, vec![HOT], "only the photosite hot in every frame is defective ({defects:?})");
    assert_eq!(defects.frames, 16);
    assert!(defects.candidates > 1, "the specks were seen as outliers in single frames, and not taken ({defects:?})");

    let at = |r: &lcc_raw::RawImage, (x, y): (usize, usize)| i32::from(samples(r)[y * W + x]);
    for (k, (path, bytes)) in paths.iter().zip(&files).enumerate() {
        let original = decoded(&job, path, bytes);
        let mut series = decoded(&job, path, bytes);
        job.prepare_series(path, &defects)(&mut series, bytes);
        // the specks, in the frames they are in: untouched, bit for bit
        for &(site, frames) in &SPECKS {
            if frames.contains(&k) {
                assert_eq!(at(&series, site), at(&original, site), "frame {k}: the speck at {site:?} was kept");
            }
        }
        // the hot photosite is replaced by what its neighbours show, in every frame
        let neighbour = at(&original, (HOT.0 + 2, HOT.1));
        assert!((at(&series, HOT) - neighbour).abs() < 200, "frame {k}: hot photosite {} against its neighbour {neighbour}", at(&series, HOT));
        assert!(at(&original, HOT) - neighbour > 5000, "frame {k}: the planted photosite was really hot");
        // the body's confirmed pixel is corrected without any comparison of frames
        let mapped = at(&original, (MAPPED.0 + 2, MAPPED.1));
        assert!((at(&series, MAPPED) - mapped).abs() < 300, "frame {k}: the body's pixel {} against {mapped}", at(&series, MAPPED));
        // nothing else changed
        let changed: Vec<usize> = (0..W * H).filter(|&i| samples(&series)[i] != samples(&original)[i]).collect();
        assert_eq!(changed.len(), 2, "frame {k}: only the hot photosite and the body's pixel changed: {changed:?}");
    }

    // the repair every frame had before (its own outlier pass) took the specks out: the test sees the difference
    let (path, bytes) = (&paths[2], &files[2]);
    let original = decoded(&job, path, bytes);
    let mut alone = decoded(&job, path, bytes);
    job.prepare(path)(&mut alone, bytes);
    assert!(
        (at(&alone, (60, 20)) - at(&original, (60, 20))).abs() > 3000,
        "a frame repaired on its own loses its speck: {} against {}",
        at(&alone, (60, 20)),
        at(&original, (60, 20))
    );
    let _ = sensor_maps::clear(BODY, true, true);
}

/// A photo whose outlier pass is switched off is neither looked at nor repaired by what the others found, and the quorum
/// counts the frames that were looked at.
#[test]
fn a_frame_with_the_outlier_pass_off_keeps_its_photosites_and_the_others_still_find_the_defect() {
    let _maps = sensor_maps::change_generation();
    let _ = sensor_maps::clear(BODY, true, true);
    let off = |k: usize| MosaicRepair { outliers: k == 3, ..MosaicRepair::default() };
    // frame 3 alone has the pass on: one frame is no series
    let (job, ..) = series_job(off);
    assert_eq!(job.scan_series_defects(&|_, _| true).unwrap().sites, Vec::<(usize, usize)>::new(), "one frame found nothing");
    let (job, paths, files) = series_job(|k| MosaicRepair { outliers: k != 0, ..MosaicRepair::default() });
    let defects = job.scan_series_defects(&|_, _| true).unwrap();
    // (no map here: the photosite a body map would cover is hot in every frame too, and the series finds it as well)
    assert_eq!((defects.frames, defects.sites.clone()), (15, vec![MAPPED, HOT]), "15 frames looked at, both hot photosites in all of them");
    let original = decoded(&job, &paths[0], &files[0]);
    let mut first = decoded(&job, &paths[0], &files[0]);
    job.prepare_series(&paths[0], &defects)(&mut first, &files[0]);
    assert_eq!(samples(&first)[HOT.1 * W + HOT.0], samples(&original)[HOT.1 * W + HOT.0], "frame 0's own switch is off: its photosite is left");
    let _ = sensor_maps::clear(BODY, true, true);
}

/// The quorum is three quarters of the frames looked at (12 of 16, 3 of 4), and a photosite one frame short is not defective.
#[test]
fn a_photosite_is_defective_when_it_is_an_outlier_in_three_quarters_of_the_frames() {
    assert_eq!(
        (series_defect_quorum(16), series_defect_quorum(8), series_defect_quorum(4), series_defect_quorum(2), series_defect_quorum(1)),
        (12, 6, 3, 2, 2)
    );
    let frames = |sites_in: &dyn Fn(usize) -> Vec<(usize, usize)>| -> Vec<([usize; 2], Vec<(usize, usize)>)> {
        (0..16).map(|k| ([W, H], sites_in(k))).collect()
    };
    // (10, 10) in 12 frames, (20, 20) in 11, (30, 30) in all, (40, 40) in 12 but at a different place in each of them
    let found = series_defects(&frames(&|k| {
        let mut v = vec![(30, 30), (40 + k, 40)];
        if k < 12 {
            v.push((10, 10));
        }
        if k < 11 {
            v.push((20, 20));
        }
        v.sort_unstable();
        v
    }));
    assert_eq!(found.sites, vec![(10, 10), (30, 30)]);
    assert_eq!((found.frames, found.size), (16, [W, H]));
    // frames of another size are not part of the series (they are not compared place by place)
    let mut mixed = frames(&|_| vec![(5, 5)]);
    mixed[0].0 = [W + 1, H];
    mixed[1].0 = [W + 1, H];
    let found = series_defects(&mixed);
    assert_eq!((found.frames, found.sites), (14, vec![(5, 5)]));
    assert_eq!(series_defects(&[]), SeriesDefects::default());
}

/// Confirm photosite `(x, y)` of a mosaic on `body`'s map: the same hot sample found in photos of three capture periods
/// (`crate::tests_sensor::confirm_pixel` confirms a three-sample pixel, which a mosaic has no use for).
fn confirm_mosaic_pixel(body: &str, (x, y): (usize, usize)) {
    use lcc_raw::defects::{Defect, DefectKind};
    let found = [Defect { x: x as u32, y: y as u32, s: 0, kind: DefectKind::Hot, level: 0.2 }];
    let mut changed = false;
    for k in 0..3u32 {
        let shot = sensor_maps::Shot {
            fingerprint: 0x5e7_1000 + u64::from(k),
            captured: Some(format!("2026-09-27T1{k}:00:00")),
            exposure: Some(0.01),
            iso: Some(400),
            f_number: Some(8.0),
        };
        let photo = sensor_maps::PhotoSensor {
            make: "Testmaker".into(),
            model: "Sensor Test 1".into(),
            sensor: [W, H],
            place: sensor_maps::Place::Unstated,
            cpp: 1,
        };
        changed |= sensor_maps::learn_pixels_from(body, &photo, || shot, &found, false) == sensor_maps::PixelOutcome::Counted { changed: true };
    }
    assert!(changed, "{body}: the map took the pixel");
}
