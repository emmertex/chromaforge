//! Photo Merge through the command layer: synthetic brackets / panorama views on disk → merged
//! DNG next to the sources → imported, selected, Auto Settings / auto crop applied.

use serde_json::json;

use crate::Session;

#[test]
fn hdr_merge_rejects_over_budget_dimensions_before_reading_sources() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut s = Session::new();
    let mut ids = Vec::new();
    for i in 0..32 {
        let id = s.catalog.alloc_photo_id();
        let path = format!("synthetic-{i}.dng");
        let photo =
            lcc_catalog::Photo::new(id, lcc_catalog::Source::File { path: path.clone() }, &path, "DNG", 65_535, 65_535, "2026-10-16T00:00:00Z");
        s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        ids.push(id.0);
    }

    let reads = std::sync::Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    s.media.file_bytes = Some(std::sync::Arc::new(move |_| {
        count.fetch_add(1, Ordering::Relaxed);
        Err("source reader should not be called".into())
    }));

    let error = s.execute("merge.hdr", &json!({"ids": ids})).unwrap_err().to_string();
    assert!(error.to_lowercase().contains("memory budget"), "{error}");
    assert_eq!(reads.load(Ordering::Relaxed), 0, "Photo Merge read source bytes before rejecting its memory estimate");
}

#[test]
fn hdr_batch_checks_each_bracket_set_before_reading_its_sources() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut s = Session::new();
    let mut ids = Vec::new();
    for (i, (width, height)) in [(65_535, 65_535), (65_535, 65_535), (320, 240), (320, 240)].into_iter().enumerate() {
        let id = s.catalog.alloc_photo_id();
        let path = format!("bracket-{i}.dng");
        let photo =
            lcc_catalog::Photo::new(id, lcc_catalog::Source::File { path: path.clone() }, &path, "DNG", width, height, "2026-10-16T00:00:00Z");
        s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        ids.push(id);
    }
    for pair in [(&ids[0], &ids[1]), (&ids[2], &ids[3])] {
        let op = s.catalog.group_ops(*pair.0, std::slice::from_ref(pair.1), true).unwrap();
        s.catalog.apply(op).unwrap();
    }

    let reads = std::sync::Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    s.media.file_bytes = Some(std::sync::Arc::new(move |_| {
        count.fetch_add(1, Ordering::Relaxed);
        Err("synthetic source has no bytes".into())
    }));

    let result = s.execute("merge.hdrBatch", &json!({"ids": ids.iter().map(|id| id.0).collect::<Vec<_>>()})).unwrap();
    let failed = result["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 2, "{result}");
    assert!(failed[0]["error"].as_str().unwrap().contains("memory budget"), "{result}");
    assert!(failed[1]["error"].as_str().unwrap().contains("synthetic source has no bytes"), "{result}");
    assert_eq!(reads.load(Ordering::Relaxed), 1, "the oversized bracket was read, or the small bracket read more than once");
}

#[test]
fn merge_memory_fallback_is_representable_on_32_bit_targets() {
    use crate::merge::{merge_memory_bytes, unknown_ram_fallback};

    let simulated_32_bit_max = u32::MAX as usize;
    let fallback = unknown_ram_fallback(simulated_32_bit_max);
    assert_eq!(fallback, simulated_32_bit_max, "8 GiB must clamp to the largest representable 32-bit byte count");
    assert!(merge_memory_bytes(Some(fallback), 0) > 0);
    assert!(merge_memory_bytes(None, 0) > 0, "the native unknown-RAM fallback must stay nonzero");
}

#[test]
fn panorama_memory_estimate_allows_projected_canvas_larger_than_source_area() {
    use crate::merge::{MergeKind, estimate_merge_working_bytes};
    use lcc_merge::{Frame, PanoOptions, Projection};

    let frames: Vec<Frame> = lcc_merge::synth::pano_views(240, 180, 210.0, &[-35.0, 0.0, 35.0])
        .unwrap()
        .into_iter()
        .map(|image| Frame::from_linear_rec2020(image, None))
        .collect();
    let source_pixels: usize = frames.iter().map(|frame| frame.width() * frame.height()).sum();
    let options = PanoOptions { projection: Projection::Perspective, max_megapixels: 4.0, ..Default::default() };
    let stitched = lcc_merge::stitch(frames, &options, &|_, _| true).unwrap();
    let output_pixels = stitched.image.width.checked_mul(stitched.image.height).unwrap();
    assert!(output_pixels > source_pixels, "fixture must reproduce output larger than source area");

    let bounded_frames: Vec<Frame> = lcc_merge::synth::pano_views(240, 180, 210.0, &[-35.0, 0.0, 35.0])
        .unwrap()
        .into_iter()
        .map(|image| Frame::from_linear_rec2020(image, None))
        .collect();
    let bounded = lcc_merge::pano::stitch_within_limits(
        bounded_frames,
        &options,
        lcc_merge::pano::OutputLimits { pixels: source_pixels, ..lcc_merge::pano::OutputLimits::NONE },
        &|_, _| true,
    )
    .unwrap();
    let bounded_pixels = bounded.image.width.checked_mul(bounded.image.height).unwrap();
    assert!(bounded_pixels <= source_pixels, "bounded canvas uses {bounded_pixels} pixels above its {source_pixels}-pixel limit");
    assert!(bounded_pixels < output_pixels, "the native canvas should be scaled down to fit the pixel limit");

    // the plan leaves room for the photos and a panorama of at least one photo's size: the canvas itself is held at run
    // time to what memory leaves (above), so the native canvas does not decide whether the merge may run (#2238)
    let estimated = estimate_merge_working_bytes(&MergeKind::Panorama { pano: options }, &[(240, 180); 3], None).unwrap();
    let one_photo = 240 * 180;
    assert!(
        estimated >= source_pixels * 12 + one_photo * 36 && estimated >= one_photo * 68,
        "estimated panorama working set {estimated} must cover the photos and a one-photo canvas"
    );
}

/// Issue #2238: a 15-photo HDR panorama (five brackets of three 45 MP raws) was refused as soon as a projection was
/// picked. Its preview reads four photos at a time, its full merge one bracket at a time, and the stitch holds its
/// canvas to the memory left: on a 16 GB computer both run, and photos too many for memory are read smaller instead of
/// the merge being refused.
#[test]
fn a_large_hdr_panorama_fits_in_memory_instead_of_being_refused() {
    use crate::merge::{MIN_WORK_EDGE, MergeKind, estimate_merge_working_bytes, plan_merge_memory, planned_canvas_pixels};
    use lcc_merge::{PanoOptions, Projection};
    let gib = 1usize << 30;
    // 16 GB: three quarters, less the app's 4 GB cache budget
    let available = 8 * gib;
    let photo = (8256u32, 5504u32);
    for projection in [Projection::Auto, Projection::Spherical, Projection::Cylindrical, Projection::Perspective] {
        let pano = PanoOptions { projection, ..Default::default() };
        for bracket in [3, 0] {
            let kind = MergeKind::HdrPanorama { hdr: Default::default(), pano: pano.clone(), bracket };
            let preview = estimate_merge_working_bytes(&kind, &[photo; 15], Some(crate::merge::PREVIEW_EDGE)).unwrap();
            assert!(preview <= available, "{projection:?} bracket {bracket}: the preview needs {preview} bytes");
            let (work, full) = plan_merge_memory(&kind, &[photo; 15], available).unwrap();
            assert!(full <= available, "{projection:?} bracket {bracket}: {full} bytes planned");
            if bracket == 3 {
                assert_eq!(work, None, "{projection:?}: five brackets of three fit at full size");
            }
        }
        let plain = MergeKind::Panorama { pano: pano.clone() };
        let preview = estimate_merge_working_bytes(&plain, &[photo; 15], Some(crate::merge::PREVIEW_EDGE)).unwrap();
        assert!(preview <= available, "{projection:?}: the panorama preview needs {preview} bytes");
        // 60 photos of 45 MP (33 GB as frames) are read smaller, the largest size that fits, never below the floor
        let (work, full) = plan_merge_memory(&plain, &[photo; 60], available).unwrap();
        let work = work.expect("60 photos of 45 MP do not fit at full size in 8 GiB");
        assert!(full <= available && work.edge >= MIN_WORK_EDGE && work.edge < 8256 && work.area > 1.0, "{work:?} {full}");
        // and they are read small enough to leave the panorama the largest canvas memory allows (the blend's limit), not
        // as large as memory holds them, which leaves a canvas of about one of them
        let best = available / 68;
        for count in [15, 60] {
            let (work, _) = plan_merge_memory(&plain, &vec![photo; count], available).unwrap();
            let canvas = planned_canvas_pixels(&vec![photo; count], work, available).unwrap();
            assert!(canvas * 100 >= best * 95, "{projection:?} {count} photos: a canvas of {canvas} pixels, {best} possible ({work:?})");
        }
        let hdr60 = MergeKind::HdrPanorama { hdr: Default::default(), pano: pano.clone(), bracket: 3 };
        let (work, full) = plan_merge_memory(&hdr60, &[photo; 60], available).unwrap();
        assert!(work.is_some() && full <= available, "{work:?} {full}");
    }
    // refused only when even the smallest working size can't fit, with the way out in the message
    let kind = MergeKind::Panorama { pano: Default::default() };
    let e = plan_merge_memory(&kind, &[photo; 15], 256 << 20).unwrap_err();
    assert!(e.contains("fewer photos"), "{e}");
    // hostile sizes: no panic, an error or a plan
    assert!(plan_merge_memory(&kind, &[(u32::MAX, u32::MAX); 3], usize::MAX).is_err());
    assert!(plan_merge_memory(&kind, &[(0, 10); 3], available).is_err());
    assert!(plan_merge_memory(&kind, &[], available).is_err());
    let _ = plan_merge_memory(&kind, &[(u32::MAX, 1); 4], available);
    let _ = plan_merge_memory(&kind, &[(1, 1); 4], 0);
    let odd = MergeKind::HdrPanorama { hdr: Default::default(), pano: Default::default(), bracket: usize::MAX };
    let _ = plan_merge_memory(&odd, &[photo; 5], available);
    let nan = MergeKind::Panorama { pano: PanoOptions { max_megapixels: f64::NAN, ..Default::default() } };
    assert!(plan_merge_memory(&nan, &[photo; 3], available).is_err());
}

/// Issue #2238: a full-size panorama planned to read its photos smaller ([`crate::merge::WorkScale`]) reads every frame at
/// that edge, leaves the preview frame cache alone, and reports the memory limit with the native size of the photos'
/// own resolution.
#[test]
fn a_panorama_read_smaller_to_fit_reads_its_frames_at_the_work_edge() {
    use crate::merge::{FrameCache, MergeJob, MergeKind, WorkScale};
    use lcc_merge::{PanoOptions, Projection};
    let dir = temp_dir("pano-work-scale");
    let mut paths = Vec::new();
    for (i, v) in lcc_merge::synth::pano_views(480, 360, 420.0, &[-25.0, 0.0, 25.0]).unwrap().into_iter().enumerate() {
        let img = v.to_srgb8();
        let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
        let p = dir.join(format!("W_{i}.png"));
        std::fs::write(&p, png).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let cache = FrameCache::default();
    let job = |work_scale: Option<WorkScale>| MergeJob {
        kind: MergeKind::Panorama { pano: PanoOptions { projection: Projection::Cylindrical, ..Default::default() } },
        finish: Default::default(),
        sources: paths.iter().enumerate().map(|(i, p)| (lcc_catalog::PhotoId(i as u64 + 1), p.clone())).collect(),
        pixel_shift: None,
        preview: None,
        work_scale,
        album: None,
        read: std::sync::Arc::new(|p: &str| std::fs::read(p).map_err(|e| e.to_string())),
        frames: Some(cache.clone()),
        repair: Default::default(),
    };
    let full = job(None).run(&|_, _| true).unwrap().info;
    let scaled = job(Some(WorkScale { edge: 240, area: 4.0 }));
    for p in &paths {
        let f = scaled.load_one(p, true).unwrap();
        assert_eq!(f.image.width.max(f.image.height), 240, "{p}");
    }
    let info = scaled.run(&|_, _| true).unwrap().info;
    assert!(cache.is_empty(), "a full-size merge read smaller must not fill the preview frame cache");
    assert_eq!(info["limit"], "memory", "{info}");
    let (mp, native, full_native) =
        (info["megapixels"].as_f64().unwrap(), info["nativeMegapixels"].as_f64().unwrap(), full["nativeMegapixels"].as_f64().unwrap());
    // a quarter of the pixels read, so about a quarter of the panorama; its native size is that of the photos' own
    assert!(mp < full_native * 0.4 && mp > full_native * 0.15, "{info} vs {full}");
    assert!((native / full_native - 1.0).abs() < 0.1, "{info} vs {full}");
    let _ = std::fs::remove_dir_all(&dir);
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lc-merge-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn import(s: &mut Session, paths: Vec<String>) -> Vec<u64> {
    let r = s.execute("library.import", &json!({"paths": paths})).unwrap();
    r["imported"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect()
}

#[test]
fn hdr_merge_command_creates_and_imports_a_dng() {
    let dir = temp_dir("hdr");
    let mut paths = Vec::new();
    for (i, b) in lcc_merge::synth::bracket_dngs(480, 320, &[-2.0, 0.0, 2.0]).unwrap().into_iter().enumerate() {
        let p = dir.join(format!("IMG_{i}.dng"));
        std::fs::write(&p, b).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids = import(&mut s, paths);
    assert_eq!(ids.len(), 3);
    // preview: rendered PNG, nothing added
    let png = dir.join("preview.png");
    let pv = s.execute("merge.hdr", &json!({"ids": ids, "deghost": "medium", "preview": true, "showOverlay": true, "previewPath": png})).unwrap();
    assert!(png.exists() && pv["previewSize"][0].as_u64().unwrap() > 100, "{pv}");
    assert_eq!(s.catalog.photos().count(), 3);
    let ev: Vec<f64> = pv["ev"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    assert!((ev[0] + 2.0).abs() < 0.1 && (ev[2] - 2.0).abs() < 0.1, "{ev:?}");
    // full merge
    let r = s.execute("merge.hdr", &json!({"ids": ids, "autoSettings": true, "stack": true})).unwrap();
    let path = r["path"].as_str().unwrap();
    assert!(path.ends_with("IMG_0-HDR.dng"), "{path}");
    assert_eq!(r["reused"].as_bool(), Some(false));
    let id = lcc_catalog::PhotoId(r["id"].as_u64().unwrap());
    let p = s.catalog.photo(id).unwrap().clone();
    assert_eq!((p.width, p.height), (480, 320));
    assert_eq!(p.kind, lcc_catalog::MediaKind::Raw);
    assert_eq!(s.selection.active, Some(id));
    let d = s.develop_of(id).unwrap();
    assert!(d.light.exposure != 0.0 || d.light.highlights != 0.0, "auto settings applied");
    let img = s.render_now(id, 256, 256).unwrap();
    assert_eq!(img.image.width, 256);
    let st = s.catalog.stack_of(id).expect("merge result stacked").clone();
    assert_eq!(st.top(), Some(id));
    assert_eq!(st.photos[1..].iter().map(|p| p.0).collect::<Vec<_>>(), ids);
    assert!(st.collapsed);
    assert_eq!(s.visible_cloned(), vec![id]);
    // A repeated deterministic merge reuses the existing content instead of publishing an
    // unimported uniquely named orphan.
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.73})).unwrap();
    let edited = s.develop_of(id).unwrap().as_ref().clone();
    let stack_before = s.catalog.stack_of(id).unwrap().clone();
    let undo_before = s.undo.len();
    let r2 = s.execute("merge.hdr", &json!({"ids": ids, "autoSettings": true, "stack": true})).unwrap();
    assert_eq!(r2["id"].as_u64(), Some(id.0));
    assert_eq!(r2["reused"].as_bool(), Some(true));
    assert_eq!(r2["path"].as_str(), Some(path));
    assert!(!dir.join("IMG_0-HDR-2.dng").exists(), "duplicate merge left an orphan");
    assert_eq!(s.catalog.photos().count(), 4);
    assert_eq!(s.undo.len(), undo_before, "reusing merge content added an undo step");
    assert_eq!(s.develop_of(id).unwrap().as_ref(), &edited, "reusing merge content changed edits");
    assert_eq!(s.catalog.stack_of(id), Some(&stack_before), "reusing merge content changed stack");
    // the type filter finds merge results (and only them)
    s.execute("library.filter", &json!({"merged": "hdr"})).unwrap();
    let found: std::collections::HashSet<_> = s.catalog.query(&s.filter, &Default::default()).into_iter().collect();
    assert_eq!(found, [id].into_iter().collect());
    let _ = std::fs::remove_dir_all(&dir);
}

/// An HDR merge or a focus stack writes the reference photo's lens corrections into its DNG: a reference whose opcode list the
/// reader could not read whole (4097 opcodes: one past the cap) is refused with the message that says so and names that
/// photo, and no file is made; the list at the cap (4096) merges.
#[test]
fn an_hdr_merge_or_focus_stack_is_refused_when_the_reference_photos_opcode_list_was_not_read_whole() {
    for (ops, whole) in [(4097usize, false), (4096, true)] {
        let dir = temp_dir(&format!("hdr-unread-{ops}"));
        let mut paths = Vec::new();
        // (every photo is given the list: whichever the merge takes as its reference carries it)
        for (i, b) in lcc_merge::synth::bracket_dngs(120, 80, &[-2.0, 0.0, 2.0]).unwrap().into_iter().enumerate() {
            let p = dir.join(format!("IMG_{i}.dng"));
            std::fs::write(&p, crate::tests_xmp::with_opcode_list3(&b, ops, None)).unwrap();
            paths.push(p.to_string_lossy().to_string());
        }
        let mut s = Session::new().with_fs();
        let ids = import(&mut s, paths.clone());
        let before = std::fs::read_dir(&dir).unwrap().count();
        for cmd in ["merge.hdr", "merge.focusStack"] {
            let got = s.execute(cmd, &json!({"ids": ids, "align": false}));
            if whole {
                assert!(got.is_ok(), "{cmd}: {ops} opcodes are read whole: {got:?}");
            } else {
                let said = got.expect_err(cmd).to_string();
                assert!(paths.iter().any(|p| said.contains(p.as_str())), "{cmd}: names the reference photo: {said}");
                assert!(said.contains("1 of its opcodes could not be read, so a copy would silently lose them"), "{cmd}: {said}");
                assert_eq!(std::fs::read_dir(&dir).unwrap().count(), before, "{cmd}: no file was made");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// An HDR merge keeps the reference frame's lens corrections. The sources carry an off-centre `WarpRectilinear` and
/// `FixVignetteRadial` for their active area and have a default crop; the merged DNG must give "Enable Profile
/// Corrections" the same correction as the reference photo, upright and for a vertical bracket (whose DNG keeps the
/// pixels unturned).
#[test]
fn hdr_merge_keeps_the_reference_frames_lens_corrections() {
    use lcc_geom::{Orientation, Point};
    use lcc_pipeline::optics::{embedded_vignette_gain, embedded_warp};
    use lcc_raw::Opcode;
    for orientation in [Orientation::Normal, Orientation::Rotate90] {
        let dir = temp_dir(&format!("hdr-lens-{orientation:?}"));
        let mut paths = Vec::new();
        for (i, b) in lcc_merge::synth::bracket_dngs(480, 320, &[-2.0, 0.0, 2.0]).unwrap().into_iter().enumerate() {
            let mut raw = lcc_raw::decode(&b).unwrap();
            raw.crop = lcc_raw::Rect::new(10, 6, 452, 304);
            raw.orientation = orientation;
            raw.metadata.orientation = Some(orientation);
            raw.opcodes.list3 = vec![
                Opcode::WarpRectilinear {
                    planes: vec![[0.96, 0.05, -0.012, 0.002, 0.001, -0.0005]],
                    center: [0.48, 0.53],
                    header: Default::default(),
                },
                Opcode::FixVignetteRadial { k: [0.35, -0.05, 0.01, 0.0, 0.0], center: [0.48, 0.53], header: Default::default() },
            ];
            let p = dir.join(format!("IMG_{i}.dng"));
            std::fs::write(&p, lcc_raw::write_dng(&raw, &Default::default()).unwrap()).unwrap();
            paths.push(p.to_string_lossy().to_string());
        }
        let mut s = Session::new().with_fs();
        let ids = import(&mut s, paths);
        let r = s.execute("merge.hdr", &json!({"ids": ids})).unwrap();
        assert_eq!(r["reference"].as_u64(), Some(ids[1]), "{r}");
        let merged = s.catalog.photo(lcc_catalog::PhotoId(r["id"].as_u64().unwrap())).unwrap().clone();
        let reference = s.catalog.photo(lcc_catalog::PhotoId(ids[1])).unwrap().clone();
        let expect = if orientation == Orientation::Normal { (452, 304) } else { (304, 452) };
        assert_eq!(((merged.width, merged.height), (reference.width, reference.height)), (expect, expect));
        let a = reference.embedded_lens.clone().expect("the source's correction");
        let b = merged.embedded_lens.clone().expect("the merged DNG carries the reference frame's correction");
        let (wa, wb) = (a.warp.unwrap(), b.warp.unwrap());
        let (va, vb) = (a.vignette.unwrap(), b.vignette.unwrap());
        let (w, h) = (expect.0 as f64, expect.1 as f64);
        for (x, y) in [(0.0, 0.0), (w, h), (w, 0.0), (0.0, h), (w * 0.3, h * 0.7), (w * 0.5, h * 0.5)] {
            let p = Point::new(x, y);
            for ch in 0..3 {
                let (pa, pb) = (embedded_warp(&wa, p, ch, w, h), embedded_warp(&wb, p, ch, w, h));
                assert!((pa.x - pb.x).abs() < 1e-6 && (pa.y - pb.y).abs() < 1e-6, "{orientation:?} {p:?}: {pa:?} vs {pb:?}");
            }
            let (ga, gb) = (embedded_vignette_gain(&va, p, w, h), embedded_vignette_gain(&vb, p, w, h));
            assert!((ga - gb).abs() < 1e-9, "{orientation:?} {p:?}: {ga} vs {gb}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The merge preview shows the picture as the library will: a DNG's lens corrections are on, so a preview of frames
/// with a vignette correction has brighter corners than one of the same frames without.
#[test]
fn a_merge_preview_applies_the_lens_corrections_the_library_will() {
    use lcc_raw::Opcode;
    let preview = |corrected: bool| {
        let dir = temp_dir(&format!("preview-lens-{corrected}"));
        let mut paths = Vec::new();
        for (i, b) in lcc_merge::synth::bracket_dngs(320, 224, &[-2.0, 0.0, 2.0]).unwrap().into_iter().enumerate() {
            let mut raw = lcc_raw::decode(&b).unwrap();
            if corrected {
                raw.opcodes.list3 = vec![Opcode::FixVignetteRadial { k: [0.9, 0.0, 0.0, 0.0, 0.0], center: [0.5, 0.5], header: Default::default() }];
            }
            let p = dir.join(format!("IMG_{i}.dng"));
            std::fs::write(&p, lcc_raw::write_dng(&raw, &Default::default()).unwrap()).unwrap();
            paths.push(p.to_string_lossy().to_string());
        }
        let mut s = Session::new().with_fs();
        let ids = import(&mut s, paths);
        let png = dir.join("preview.png");
        s.execute("merge.hdr", &json!({"ids": ids, "preview": true, "autoSettings": false, "previewPath": png})).unwrap();
        let (img, _) = crate::files::load_bytes(&std::fs::read(&png).unwrap(), 4096).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        img
    };
    // the mean of a 16 px square with its top left corner at (x, y)
    let mean = |img: &lcc_raster::Rgb32f, x: usize, y: usize| -> f32 {
        (y..y + 16).flat_map(|j| (x..x + 16).map(move |i| (i, j))).map(|(i, j)| img.get(i, j)[1]).sum::<f32>() / 256.0
    };
    let (with, without) = (preview(true), preview(false));
    assert_eq!((with.width, with.height), (without.width, without.height));
    let corners = |img: &lcc_raster::Rgb32f| {
        [(0, 0), (img.width - 16, 0), (0, img.height - 16), (img.width - 16, img.height - 16)].map(|(x, y)| mean(img, x, y)).iter().sum::<f32>()
    };
    let middle = |img: &lcc_raster::Rgb32f| mean(img, img.width / 2 - 8, img.height / 2 - 8);
    assert!((middle(&with) / middle(&without) - 1.0).abs() < 0.05, "the middle is as it was: {} vs {}", middle(&with), middle(&without));
    assert!(corners(&with) > 1.2 * corners(&without), "corners {} vs {}", corners(&with), corners(&without));
}

/// An HDR panorama whose positions were metered differently: each merged bracket keeps its reference frame's exposure,
/// so the stitch starts from the gains that bring the positions together instead of meeting in the middle.
#[test]
fn an_hdr_panorama_starts_from_the_brackets_exposures() {
    let dir = temp_dir("hdr-pano-exposure");
    let views = lcc_merge::synth::pano_views(480, 360, 420.0, &[-18.0, 18.0]).unwrap();
    let color = lcc_merge::FrameColor::Linear { to_xyz_d50: lcc_color::bradford(lcc_color::D65, lcc_color::D50).mul(&lcc_color::SRGB.to_xyz()) };
    let mut paths = Vec::new();
    // the second position was metered one stop brighter: twice the time, twice the values
    for (p, (view, metered)) in views.iter().zip([0.0f64, 1.0]).enumerate() {
        for (i, ev) in [-2.0f64, 0.0].into_iter().enumerate() {
            let k = 2f32.powf((ev + metered) as f32);
            let img = view.map(|v| v.map(|v| (v * k).min(1.0)));
            let meta = lcc_meta::Metadata {
                exposure_time: Some(2f64.powf(ev + metered) / 125.0),
                f_number: Some(8.0),
                iso: Some(100),
                ..Default::default()
            };
            let dng =
                lcc_merge::write_linear_dng(&img, &color, lcc_geom::Orientation::Normal, &meta, 0.0, lcc_merge::DngSamples::U16, &[], 0).unwrap();
            let path = dir.join(format!("P{p}_{i}.dng"));
            std::fs::write(&path, dng).unwrap();
            paths.push(path.to_string_lossy().to_string());
        }
    }
    let mut s = Session::new().with_fs();
    let ids = import(&mut s, paths);
    let r = s.execute("merge.hdrPanorama", &json!({"ids": ids, "bracket": 2, "projection": "cylindrical", "autoSettings": false})).unwrap();
    let gains: Vec<f64> = r["gains"].as_array().unwrap().iter().map(|g| g.as_f64().unwrap()).collect();
    assert!((gains[0] - 1.0).abs() < 0.1 && (gains[1] - 0.5).abs() < 0.05, "{gains:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same for a `WarpRectilinear2` (DNG 1.6, opcode 14) reference frame, whose valid radii end at 1: re-expressed for
/// the default crop (which loses the image's farthest corner, so the crop's radii are 1 / s past that) the merged DNG
/// used to carry an opcode its own reader refuses, and the correction was gone with no sign of it.
#[test]
fn hdr_merge_keeps_a_warp_rectilinear2_reference_frames_lens_correction() {
    use lcc_geom::Point;
    use lcc_pipeline::optics::embedded_stage;
    use lcc_raw::Opcode;
    let dir = temp_dir("hdr-lens-wr2");
    let mut set = [0.0; lcc_raw::opcodes::WR2_LEN];
    set[..4].copy_from_slice(&[0.97, 0.03, -0.02, 0.004]);
    (set[15], set[16], set[17], set[18]) = (0.001, -0.0005, 0.0, 1.0);
    let mut paths = Vec::new();
    for (i, b) in lcc_merge::synth::bracket_dngs(480, 320, &[-2.0, 0.0, 2.0]).unwrap().into_iter().enumerate() {
        let mut raw = lcc_raw::decode(&b).unwrap();
        raw.crop = lcc_raw::Rect::new(10, 6, 452, 304);
        raw.opcodes.list3 =
            vec![Opcode::WarpRectilinear2 { planes: vec![set; 3], center: [0.48, 0.53], reciprocal: false, header: Default::default() }];
        let p = dir.join(format!("IMG_{i}.dng"));
        std::fs::write(&p, lcc_raw::write_dng(&raw, &Default::default()).unwrap()).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids = import(&mut s, paths);
    let r = s.execute("merge.hdr", &json!({"ids": ids})).unwrap();
    let merged = s.catalog.photo(lcc_catalog::PhotoId(r["id"].as_u64().unwrap())).unwrap().clone();
    let reference = s.catalog.photo(lcc_catalog::PhotoId(ids[1])).unwrap().clone();
    let a = reference.embedded_lens.clone().expect("the source's correction");
    let b = merged.embedded_lens.clone().expect("the merged DNG carries the reference frame's WarpRectilinear2 correction");
    let (sa, sb) = (a.stages[0].as_ref().expect("the source's stage"), b.stages[0].as_ref().expect("the merged DNG's stage"));
    let (w, h) = (452.0, 304.0);
    // (at pixel centres: the radii of every pixel are at most 1, which is all the clamp to 1 may rely on)
    for (x, y) in [(0.5, 0.5), (w - 0.5, h - 0.5), (w - 0.5, 0.5), (0.5, h - 0.5), (w * 0.3, h * 0.7), (w * 0.5, h * 0.5)] {
        let p = Point::new(x, y);
        for ch in 0..3 {
            let (pa, pb) = (embedded_stage(sa, p, ch, w, h), embedded_stage(sb, p, ch, w, h));
            assert!((pa.x - pb.x).abs() < 1e-6 && (pa.y - pb.y).abs() < 1e-6, "{p:?}: {pa:?} vs {pb:?}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Raws without colour matrices of their own (CR2, NEF, ARW…) merge into a DNG with the colour they open with,
/// not with no colour at all (issue #965: an HDR merge of CR2s rendered green and dark).
#[test]
fn a_merge_of_raws_without_colour_matrices_keeps_their_colour() {
    let dir = temp_dir("hdr-colour");
    let neutral = [0.5, 1.0, 0.7];
    let mut paths = Vec::new();
    for (i, b) in lcc_merge::synth::bracket_dngs(240, 160, &[-1.0, 0.0, 1.0]).unwrap().into_iter().enumerate() {
        // the same pixels with a white balance but no colour matrices
        let mut raw = lcc_raw::decode(&b).unwrap();
        raw.color = lcc_raw::ColorData { as_shot_neutral: Some(neutral), ..Default::default() };
        let p = dir.join(format!("IMG_{i}.dng"));
        std::fs::write(&p, lcc_raw::write_dng(&raw, &Default::default()).unwrap()).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids = import(&mut s, paths);
    let r = s.execute("merge.hdr", &json!({"ids": ids, "autoSettings": false})).unwrap();
    let merged = lcc_raw::decode(&std::fs::read(r["path"].as_str().unwrap()).unwrap()).unwrap();
    assert!(lcc_raw::color::has_matrix(&merged.color), "{:?}", merged.color);
    let got = merged.color.as_shot_neutral.expect("the sources' white balance");
    assert!(got.iter().zip(neutral).all(|(a, b)| (a - b).abs() < 1e-3), "{got:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hdr_merge_refuses_stale_result_before_writing() {
    let dir = temp_dir("hdr-stale");
    let mut paths = Vec::new();
    for (i, b) in lcc_merge::synth::bracket_dngs(240, 160, &[-2.0, 0.0, 2.0]).unwrap().into_iter().enumerate() {
        let p = dir.join(format!("IMG_{i}.dng"));
        std::fs::write(&p, b).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids = import(&mut s, paths.clone());
    let first = s.execute("merge.hdr", &json!({"ids": ids, "autoSettings": false})).unwrap();
    let id = lcc_catalog::PhotoId(first["id"].as_u64().unwrap());
    let path = first["path"].as_str().unwrap().to_string();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.73})).unwrap();
    let edited = s.develop_of(id).unwrap().as_ref().clone();
    let stack_before = s.catalog.stack_of(id).cloned();

    std::fs::remove_file(&path).unwrap();
    let undo_before = s.undo.len();
    // a result whose file was removed is written again where it was (issue #1712), for the same photo with its edits
    let missing = s.execute("merge.hdr", &json!({"ids": ids, "autoSettings": true})).expect("a removed result is restored");
    assert_eq!((missing["id"].as_u64(), missing["path"].as_str(), missing["reused"].as_bool()), (Some(id.0), Some(path.as_str()), Some(true)));
    assert!(std::path::Path::new(&path).exists());
    assert!(!dir.join("IMG_0-HDR-2.dng").exists());
    assert_eq!(s.undo.len(), undo_before);
    assert_eq!(s.develop_of(id).unwrap().as_ref(), &edited, "repair changed edits");
    assert_eq!(s.catalog.stack_of(id).cloned(), stack_before);

    std::fs::write(&path, std::fs::read(&paths[0]).unwrap()).unwrap();
    let changed_bytes = std::fs::read(&path).unwrap();
    let changed = s.execute("merge.hdr", &json!({"ids": ids, "autoSettings": true}));
    assert!(changed.as_ref().unwrap_err().to_string().contains("missing or changed"));
    assert_eq!(std::fs::read(&path).unwrap(), changed_bytes);
    assert!(!dir.join("IMG_0-HDR-2.dng").exists());
    assert_eq!(s.undo.len(), undo_before);
    assert_eq!(s.develop_of(id).unwrap().as_ref(), &edited, "changed-source repair changed edits");
    assert_eq!(s.catalog.stack_of(id).cloned(), stack_before);

    s.execute("photo.delete", &json!({"ids": [id.0]})).unwrap();
    let deleted_bytes = std::fs::read(&path).unwrap();
    let undo_after_delete = s.undo.len();
    let failed = s.execute("merge.hdr", &json!({"ids": ids, "autoSettings": false}));
    assert!(failed.as_ref().unwrap_err().to_string().contains("deleted"));
    assert_eq!(std::fs::read(&path).unwrap(), deleted_bytes);
    assert!(!dir.join("IMG_0-HDR-3.dng").exists(), "failed import left an orphan");
    assert_eq!(s.undo.len(), undo_after_delete);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn panorama_command_with_auto_crop() {
    let dir = temp_dir("pano");
    let mut paths = Vec::new();
    for (i, v) in lcc_merge::synth::pano_views(480, 360, 420.0, &[-25.0, 0.0, 25.0]).unwrap().into_iter().enumerate() {
        let img = v.to_srgb8();
        let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
        let p = dir.join(format!("P_{i}.png"));
        std::fs::write(&p, png).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids = import(&mut s, paths);
    let r = s.execute("merge.panorama", &json!({"ids": ids, "projection": "cylindrical", "autoCrop": true, "autoSettings": false})).unwrap();
    assert_eq!(r["projection"], "cylindrical");
    assert_eq!(r["used"].as_array().unwrap().len(), 3);
    let id = lcc_catalog::PhotoId(r["id"].as_u64().unwrap());
    let p = s.catalog.photo(id).unwrap().clone();
    assert!(p.width > 800 && p.height > 300, "{}×{}", p.width, p.height);
    let crop = s.develop_of(id).unwrap().crop.geometry.rect;
    assert!(crop.width() < 1.0 && crop.width() * crop.height() > 0.5, "{crop:?}");
    // the photos' own resolution, so nothing held it back (issue #1455)
    let (mp, native) = (r["megapixels"].as_f64().unwrap(), r["nativeMegapixels"].as_f64().unwrap());
    assert!((mp / native - 1.0).abs() < 0.02 && r["limit"].is_null(), "{r}");
    // a size asked for says so
    let small =
        s.execute("merge.panorama", &json!({"ids": ids, "projection": "cylindrical", "autoSettings": false, "maxMegapixels": native / 2.0})).unwrap();
    assert_eq!(small["limit"], "asked", "{small}");
    assert!(small["megapixels"].as_f64().unwrap() <= native / 2.0 * 1.02, "{small}");
    // too few photos
    assert!(s.execute("merge.panorama", &json!({"ids": [ids[0]]})).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// How strongly coloured a linear picture is: the mean spread between its channels, per unit of brightness.
fn colourfulness(img: &lcc_raster::Rgb32f) -> f32 {
    let (mut spread, mut level) = (0.0, 0.0);
    for p in img.data.iter().filter(|p| p.iter().any(|v| *v > 0.0)) {
        spread += p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2]);
        level += (p[0] + p[1] + p[2]) / 3.0;
    }
    spread / level
}

/// Issue #752: a merge of JPEGs holds their display RGB in the DNG, so the profile of the camera in their metadata
/// (made for that camera's sensor RGB) must not develop it: OM-1 JPEGs came out oversaturated once the OM-1 had one.
#[test]
fn a_merge_of_jpegs_from_a_profiled_camera_keeps_their_colour() {
    crate::camera_profiles::install_dcps();
    let (make, model) = ("OM Digital Solutions", "OM-1");
    assert!(lcc_raw::dcp::resolve("", Some(make), model).is_some(), "the camera needs a profile for this to test anything");
    let meta = lcc_meta::Metadata { make: Some(make.into()), model: Some(model.into()), ..Default::default() };
    let xmp = lcc_meta::write_xmp(&meta, None);
    let dir = temp_dir("jpeg-colour");
    let encode = |v: &lcc_raster::Rgb32f| {
        let img = v.to_srgb8();
        let encoded = lcc_codecs::EncodeMeta { xmp: Some(&xmp), ..Default::default() };
        lcc_codecs::encode_jpeg(&lcc_codecs::EncodeImage::rgba8(&img), 95, lcc_codecs::ChromaSubsampling::S444, &encoded).unwrap()
    };
    let (sharp, views) = lcc_merge::synth::focus_bracket(480, 320, 3).unwrap();
    let mut paths = Vec::new();
    for (i, v) in views.iter().enumerate() {
        let p = dir.join(format!("F_{i}.jpg"));
        std::fs::write(&p, encode(v)).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids = import(&mut s, paths);
    let r = s.execute("merge.focusStack", &json!({"ids": ids, "autoSettings": false})).unwrap();
    let dng = std::fs::read(r["path"].as_str().unwrap()).unwrap();
    assert_eq!(lcc_raw::decode(&dng).unwrap().metadata.model.as_deref(), Some(model));
    let (merged, _) = crate::files::load_bytes(&dng, 1024).unwrap();
    let (source, _) = crate::files::load_bytes(&encode(&sharp), 1024).unwrap();
    let (got, want) = (colourfulness(&merged), colourfulness(&source));
    assert!((got / want - 1.0).abs() < 0.05, "merged colourfulness {got}, source {want}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// HDR for Each Bracket Set: two stacks of brackets → two merged DNGs, each next to its first photo; photos that form
/// no set are refused.
#[test]
fn hdr_batch_merges_each_stack() {
    let dir = temp_dir("hdr-batch");
    let mut paths = Vec::new();
    // different exposures, or the import would take set B for duplicates of set A
    for (set, evs) in [("A", [-2.0, 0.0, 2.0]), ("B", [-1.5, 0.5, 2.5])] {
        for (i, b) in lcc_merge::synth::bracket_dngs(240, 160, &evs).unwrap().into_iter().enumerate() {
            let p = dir.join(format!("{set}_{i}.dng"));
            std::fs::write(&p, b).unwrap();
            paths.push(p.to_string_lossy().to_string());
        }
    }
    let mut s = Session::new().with_fs();
    let ids = import(&mut s, paths);
    assert_eq!(ids.len(), 6);
    let err = s.execute("merge.hdrBatch", &json!({"ids": [ids[0]]})).unwrap_err().to_string();
    assert!(err.contains("no bracket sets"), "{err}");
    s.execute("stack.group", &json!({"ids": ids[..3]})).unwrap();
    s.execute("stack.group", &json!({"ids": ids[3..]})).unwrap();
    let r = s.execute("merge.hdrBatch", &json!({"ids": [ids[0], ids[3]], "autoSettings": false})).unwrap();
    let merged = r["merged"].as_array().unwrap();
    assert_eq!(merged.len(), 2, "{r}");
    assert!(r["failed"].as_array().unwrap().is_empty(), "{r}");
    let names: Vec<&str> = merged.iter().map(|m| m["path"].as_str().unwrap()).collect();
    assert!(names[0].ends_with("A_0-HDR.dng") && names[1].ends_with("B_0-HDR.dng"), "{names:?}");
    assert_eq!(s.catalog.photos().count(), 8);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #1455: a panorama keeps its photos' resolution, held to what fits in memory beside them
/// (never below the 40 MP every panorama used to have), and never above a size asked for.
#[test]
fn panorama_size_is_held_to_memory() {
    use crate::merge::MIN_FITTED_MEGAPIXELS;
    // beside the app's old 1.5 GiB budget, whatever this process's is (it follows the computer and
    // `{ENV_PREFIX}_MEMORY_MB`)
    let fit_in_memory = |o: &lcc_merge::PanoOptions, px: f64, ram: Option<usize>| crate::merge::fit_in_memory_beside(o, px, ram, 3 << 29);
    let full = lcc_merge::PanoOptions::default();
    let gb = |g: usize| Some(g << 30);
    let photos = 5.0 * 51e6; // five 51 MP photos
    let mp = |o: lcc_merge::PanoOptions| o.max_megapixels;
    assert_eq!(mp(fit_in_memory(&full, photos, gb(512))), lcc_merge::pano::MAX_MEGAPIXELS, "plenty of memory: the full size");
    let m16 = mp(fit_in_memory(&full, photos, gb(16)));
    assert!(m16 > MIN_FITTED_MEGAPIXELS && m16 < 512.0, "16 GB: {m16} MP");
    assert!(mp(fit_in_memory(&full, photos, gb(32))) > m16, "more memory, more pixels");
    assert_eq!(mp(fit_in_memory(&full, photos, gb(4))), MIN_FITTED_MEGAPIXELS, "never below 40 MP");
    let asked = lcc_merge::PanoOptions { max_megapixels: 20.0, ..full.clone() };
    assert_eq!(mp(fit_in_memory(&asked, photos, gb(16))), 20.0, "a size asked for is kept when it fits");
    assert_eq!(fit_in_memory(&full, 1e6, None), fit_in_memory(&full, 1e6, gb(8)), "memory unknown: taken as 8 GB");
}

/// A photo named twice is merged once (issue #1947): `[a, a, a]` is one photo, too few to merge, and `[a, b, a, b]`
/// merges two frames rather than holding four in memory.
#[test]
fn a_photo_named_twice_is_merged_once() {
    let dir = temp_dir("dup-ids");
    let mut paths = Vec::new();
    for (i, b) in lcc_merge::synth::bracket_dngs(96, 64, &[-1.0, 1.0]).unwrap().into_iter().enumerate() {
        let p = dir.join(format!("IMG_{i}.dng"));
        std::fs::write(&p, b).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids = import(&mut s, paths);
    let (a, b) = (ids[0], ids[1]);
    for cmd in ["merge.hdr", "merge.panorama"] {
        let e = s.execute(cmd, &json!({"ids": [a, a, a], "preview": true})).unwrap_err();
        assert!(e.to_string().contains("at least 2"), "{cmd}: {e}");
    }
    let (kind, finish) = crate::merge::parse("merge.hdr", &json!({})).unwrap();
    let job = s.plan_merge(kind, finish, &[a, b, a, b, a].map(lcc_catalog::PhotoId), true).unwrap();
    assert_eq!(job.sources.iter().map(|(p, _)| p.0).collect::<Vec<_>>(), vec![a, b]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn focus_stack_command_creates_and_imports_a_dng() {
    let dir = temp_dir("focus");
    let mut paths = Vec::new();
    let (_, frames) = lcc_merge::synth::focus_bracket(480, 320, 4).unwrap();
    for (i, v) in frames.into_iter().enumerate() {
        let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&v.to_srgb8()), &lcc_codecs::EncodeMeta::default()).unwrap();
        let p = dir.join(format!("F_{i}.png"));
        std::fs::write(&p, png).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids = import(&mut s, paths);
    // preview: nothing added
    let png = dir.join("preview.png");
    let pv = s.execute("merge.focusStack", &json!({"ids": ids, "preview": true, "previewPath": png})).unwrap();
    assert!(png.exists() && pv["previewSize"][0].as_u64().unwrap() > 100, "{pv}");
    assert_eq!(s.catalog.photos().count(), 4);
    // picked in any order, the photos stack in shooting order (capture time, then file name): each is
    // aligned to its neighbour
    let picked = [ids[2], ids[0], ids[3], ids[1]];
    let r = s.execute("merge.focusStack", &json!({"ids": picked, "autoSettings": false, "stack": true})).unwrap();
    assert!(r["path"].as_str().unwrap().ends_with("F_0-Focus.dng"), "{r}");
    // the most magnified (last) frame is the reference
    assert_eq!(r["reference"], ids[3]);
    let models: Vec<&str> = r["alignment"].as_array().unwrap().iter().map(|a| a["model"].as_str().unwrap()).collect();
    assert_eq!(models, ["similarity", "similarity", "similarity", "reference"], "{r}");
    assert_eq!(r["skipped"], json!([]));
    assert!(r["ev"].as_array().unwrap().iter().all(|v| v.as_f64().unwrap() == 0.0), "{r}");
    let id = lcc_catalog::PhotoId(r["id"].as_u64().unwrap());
    let p = s.catalog.photo(id).unwrap().clone();
    assert_eq!((p.width, p.height), (480, 320));
    assert_eq!(s.catalog.stack_of(id).expect("stacked on its sources").top(), Some(id));
    s.execute("library.filter", &json!({"merged": "focusStack"})).unwrap();
    assert_eq!(s.catalog.query(&s.filter, &Default::default()), vec![id]);
    assert!(s.execute("merge.focusStack", &json!({"ids": [ids[0]]})).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A preview whose options change reads and decodes its photos once: the second (another deghost amount) takes
/// them from the session's frame cache.
#[test]
fn a_changed_preview_reuses_its_decoded_photos() {
    let dir = temp_dir("preview-cache");
    let mut paths = Vec::new();
    for (i, b) in lcc_merge::synth::bracket_dngs(320, 240, &[-2.0, 0.0, 2.0]).unwrap().into_iter().enumerate() {
        let p = dir.join(format!("IMG_{i}.dng"));
        std::fs::write(&p, b).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids = import(&mut s, paths);
    let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let r = reads.clone();
    s.media.file_bytes = Some(std::sync::Arc::new(move |path: &str| {
        r.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::fs::read(path).map_err(|e| e.to_string())
    }));
    let count = || reads.load(std::sync::atomic::Ordering::Relaxed);
    s.execute("merge.hdr", &json!({"ids": ids, "preview": true})).unwrap();
    assert_eq!(count(), 3);
    assert_eq!(s.media.merge_frames.len(), 3);
    s.execute("merge.hdr", &json!({"ids": ids, "preview": true, "deghost": "high"})).unwrap();
    assert_eq!(count(), 3, "the second preview read its photos again");
    // the full-size merge doesn't use (or fill) the preview cache
    s.execute("merge.hdr", &json!({"ids": ids, "autoSettings": false})).unwrap();
    assert_eq!(count(), 6);
    assert_eq!(s.media.merge_frames.len(), 3);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn merge_memory_estimate_is_checked_and_uses_a_controlled_budget() {
    use crate::merge::{MergeKind, check_merge_memory_budget, estimate_merge_working_bytes, merge_memory_bytes};

    let kind = MergeKind::Hdr { hdr: Default::default() };
    let small = estimate_merge_working_bytes(&kind, &[(100, 100), (100, 100)], None).unwrap();
    let larger = estimate_merge_working_bytes(&kind, &[(200, 100), (200, 100)], None).unwrap();
    assert!(larger > small, "larger inputs must estimate more working memory: {small} → {larger}");

    let required = estimate_merge_working_bytes(&kind, &[(5_000, 5_000), (5_000, 5_000)], None).unwrap();
    let error = check_merge_memory_budget(required, 256 << 20).unwrap_err();
    assert!(error.contains("merge memory budget") && error.contains("lower-resolution"), "{error}");
    assert_eq!(merge_memory_bytes(Some(8 << 30), 1 << 30), 5 << 30, "75% of RAM less the cache budget");

    let kinds = [
        kind.clone(),
        MergeKind::Panorama { pano: Default::default() },
        MergeKind::HdrPanorama { hdr: Default::default(), pano: Default::default(), bracket: 3 },
    ];
    for kind in kinds {
        let needed = estimate_merge_working_bytes(&kind, &[(5_000, 5_000), (5_000, 5_000), (5_000, 5_000), (5_000, 5_000)], None).unwrap();
        assert!(check_merge_memory_budget(needed, 256 << 20).is_err(), "{kind:?} bypassed the controlled budget");
    }

    assert!(estimate_merge_working_bytes(&kind, &[(0, 100), (100, 100)], None).is_err(), "zero dimensions must be refused");
    assert!(estimate_merge_working_bytes(&kind, &[(u32::MAX, u32::MAX), (1, 1)], None).is_err(), "overflow must be refused");
}

/// Merge to Layers (#769): `layers: true` also writes a layered PSD of the aligned frames, named with their exposure
/// steps, with the merged result at the bottom when asked, added to the library and stacked under the DNG.
#[test]
fn hdr_merge_writes_aligned_layers() {
    let dir = temp_dir("hdr-layers");
    let mut paths = Vec::new();
    for (i, b) in lcc_merge::synth::bracket_dngs(240, 160, &[-2.0, 0.0, 2.0]).unwrap().into_iter().enumerate() {
        let p = dir.join(format!("IMG_{i}.dng"));
        std::fs::write(&p, b).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids = import(&mut s, paths);
    let r = s
        .execute("merge.hdr", &json!({"ids": ids, "autoSettings": false, "stack": true, "layers": true, "includeMerged": true, "bitDepth": 8}))
        .unwrap();
    let lpath = r["layers"]["path"].as_str().expect("layers written").to_string();
    assert!(lpath.ends_with("IMG_0-HDR-Layers.psd"), "{lpath}");
    let f = lcc_psd::PsdFile::from_bytes(&std::fs::read(&lpath).unwrap()).unwrap();
    assert_eq!((f.header.width, f.header.height, f.header.depth), (240, 160, 8));
    let names: Vec<String> = (0..4).map(|i| f.layer(i).unwrap().name().to_string()).collect();
    assert_eq!(names[0], "Merged", "{names:?}");
    // the first source on top, each named with its exposure step
    assert!(names[3].starts_with("IMG_0 (EV \u{2212}2"), "{names:?}");
    assert!(names[2].starts_with("IMG_1 (EV 0"), "{names:?}");
    // imported and stacked under the merged DNG with the sources
    let dng = lcc_catalog::PhotoId(r["id"].as_u64().unwrap());
    let lid = lcc_catalog::PhotoId(r["layers"]["id"].as_u64().unwrap());
    let st = s.catalog.stack_of(dng).expect("stacked").clone();
    assert_eq!(st.top(), Some(dng));
    assert!(st.photos.contains(&lid) && ids.iter().all(|i| st.photos.contains(&lcc_catalog::PhotoId(*i))));
    // a preview never writes layers; non-HDR merges refuse them
    s.execute("merge.hdr", &json!({"ids": ids, "preview": true, "layers": true})).unwrap();
    assert!(!dir.join("IMG_0-HDR-Layers-2.psd").exists());
    assert!(s.execute("merge.panorama", &json!({"ids": ids, "layers": true})).is_err());
    assert!(s.execute("merge.hdr", &json!({"ids": ids, "layers": true, "layersFormat": "tiff"})).is_err());
    // issue #1712: repeating the same merge reuses the DNG and the layered document (import would refuse a copy as a
    // duplicate), writing no second file of either
    let opts = json!({"ids": ids, "autoSettings": false, "stack": true, "layers": true, "includeMerged": true, "bitDepth": 8});
    let dpath = r["path"].as_str().unwrap().to_string();
    let again = s.execute("merge.hdr", &opts).expect("a repeated merge succeeds");
    assert_eq!(again["reused"], json!(true));
    assert_eq!((again["id"].as_u64(), again["layers"]["id"].as_u64()), (Some(dng.0), Some(lid.0)));
    assert_eq!(again["layers"]["path"].as_str(), Some(lpath.as_str()));
    assert!(!dir.join("IMG_0-HDR-Layers-2.psd").exists() && !dir.join("IMG_0-HDR-2.dng").exists());
    // both result files removed outside the app: the merge writes them again where they were, for the same photos
    std::fs::remove_file(&dpath).unwrap();
    std::fs::remove_file(&lpath).unwrap();
    let restored = s.execute("merge.hdr", &opts).expect("a merge whose results were removed restores them");
    assert_eq!((restored["id"].as_u64(), restored["layers"]["id"].as_u64()), (Some(dng.0), Some(lid.0)));
    assert_eq!((restored["path"].as_str(), restored["layers"]["path"].as_str()), (Some(dpath.as_str()), Some(lpath.as_str())));
    assert!(std::path::Path::new(&dpath).exists() && std::path::Path::new(&lpath).exists());
    let psd = std::fs::read(&lpath).unwrap();
    assert!(lcc_psd::PsdFile::from_bytes(&psd).is_ok());
    // a layered file that exists but changed is never replaced: the merge says to relink or remove it
    std::fs::write(&lpath, b"not the layered document").unwrap();
    let err = s.execute("merge.hdr", &opts).unwrap_err().to_string();
    assert!(err.contains("layered result") && err.contains("relink or remove"), "{err}");
    assert_eq!(std::fs::read(&lpath).unwrap(), b"not the layered document");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Upstream #3745 (issue #3741): a merge started from an album puts its result in that album (Lightroom Classic adds
/// the merged photo to the source collection). A merge started from All Photos, or from a smart album, adds to no album.
#[test]
fn a_merge_started_from_an_album_joins_that_album() {
    let dir = temp_dir("hdr-album");
    let mut paths = Vec::new();
    for (i, b) in lcc_merge::synth::bracket_dngs(320, 240, &[-2.0, 0.0, 2.0]).unwrap().into_iter().enumerate() {
        let p = dir.join(format!("IMG_{i}.dng"));
        std::fs::write(&p, b).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids = import(&mut s, paths);
    s.execute("library.selectAll", &json!({})).unwrap();
    let album = s.execute("album.create", &json!({"name": "Bracketed", "addSelected": true})).unwrap()["id"].as_u64().unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
    assert_eq!(s.visible().len(), 3);
    let r = s.execute("merge.hdr", &json!({"ids": ids, "autoSettings": false})).unwrap();
    let id = lcc_catalog::PhotoId(r["id"].as_u64().unwrap());
    let album_id = lcc_catalog::AlbumId(album);
    assert_eq!(s.catalog.albums_of(id), vec![album_id], "the merged photo joins the album it was merged from");
    assert!(s.visible_cloned().contains(&id), "the result shows in the album the user is looking at");
    s.execute("album.removePhotos", &json!({"id": album, "ids": [id.0]})).unwrap();
    assert!(s.catalog.albums_of(id).is_empty());
    assert!(s.catalog.photo(id).is_some());
    // from All Photos, no album gains the result
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    let r = s.execute("merge.hdr", &json!({"ids": ids, "autoSettings": false, "deghost": "low"})).unwrap();
    let id = lcc_catalog::PhotoId(r["id"].as_u64().unwrap());
    assert!(s.catalog.albums_of(id).is_empty(), "a merge from All Photos adds to no album");
    // a smart album can't hold photos: the merge from one still succeeds and adds to nothing
    let smart = s.execute("album.createSmart", &json!({"name": "Raws"})).unwrap()["id"].as_u64().unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": smart})).unwrap();
    let r = s.execute("merge.hdr", &json!({"ids": ids, "autoSettings": false, "deghost": "high"})).unwrap();
    let id = lcc_catalog::PhotoId(r["id"].as_u64().unwrap());
    let smart_album = s.catalog.album(lcc_catalog::AlbumId(smart)).unwrap();
    assert!(smart_album.photos.is_empty() && s.catalog.albums_of(id).iter().all(|a| *a == smart_album.id), "a smart album gains nothing");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A header-only synthetic NEF: Exif and a Nikon maker note with the pixel-shift numbers of frame `index` of a series of
/// `shots` (4, 8, 16 or 32; 0 for a lone frame) as the Z 8 writes them: tag `0x0034` says 16 in every mode, the mode is
/// byte 4 of `0x005e`, the frame number is byte 8 of `0x0056` and byte 5 of `0x005e` is its slot (the number, but
/// number + 12 for frames 5 to 8 of an 8-shot series). All values invented; no pixels.
fn pixel_shift_header(index: u8, shots: u16, shutter: f64) -> Vec<u8> {
    pixel_shift_header_with(index, shots, shutter, 5000)
}

/// [`pixel_shift_header`] with the exposure counter of frame `n` being `counter_base + n`.
fn pixel_shift_header_with(index: u8, shots: u16, shutter: f64, counter_base: u32) -> Vec<u8> {
    pixel_shift_header_at(index, shots, shutter, counter_base, 9, Some(format!("{:02}", u32::from(index) * 6)))
}

/// [`pixel_shift_header_with`] with the capture time 07:08:`second` and the sub-second time as given (`None`: the file has
/// no `SubSecTimeOriginal`).
fn pixel_shift_header_at(index: u8, shots: u16, shutter: f64, counter_base: u32, second: u32, sub: Option<String>) -> Vec<u8> {
    use lcc_tiff::{ByteOrder, IfdBuilder, TiffWriter, Value, tags as t, writer::rational};
    let mode = match shots {
        4 => 1,
        8 => 2,
        16 => 3,
        32 => 4,
        _ => 0,
    };
    let slot = if shots == 8 && index > 4 { index + 12 } else { index };
    let mut note = IfdBuilder::new();
    note.set(0x0034, Value::Short(vec![16]));
    let mut a = vec![0u8; 16];
    a[8] = index;
    note.set(0x0056, Value::Undefined(a));
    let mut b = vec![0u8; 28];
    b[4] = mode;
    b[5] = slot;
    note.set(0x005e, Value::Undefined(b));
    note.set(0x00a7, Value::Long(vec![counter_base + u32::from(index)]));
    let mut maker = b"Nikon\0\x02\0\0\0".to_vec();
    maker.extend(TiffWriter::new(ByteOrder::Little, false).write(&[note]).unwrap());
    let mut exif = IfdBuilder::new();
    exif.set(t::MAKER_NOTE, Value::Undefined(maker));
    exif.set(t::EXPOSURE_TIME, Value::Rational(vec![rational(shutter)]));
    exif.set(t::DATE_TIME_ORIGINAL, Value::Ascii(format!("2030:05:06 07:08:{second:02}")));
    if let Some(sub) = sub {
        exif.set(0x9291, Value::Ascii(sub));
    }
    let mut ifd0 = IfdBuilder::new();
    ifd0.set(t::MAKE, Value::Ascii("NIKON CORPORATION".into()));
    ifd0.set(t::MODEL, Value::Ascii("NIKON Z 8".into()));
    ifd0.set_child(t::EXIF_IFD, exif);
    TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap()
}

/// Photo Merge ▸ Pixel Shift finds the series among the selected photos in any order, puts frame 01 first, and says what
/// is wrong with a selection that is not one complete series.
#[test]
fn pixel_shift_plans_a_series_in_order_and_refuses_the_rest() {
    let mut s = Session::new();
    let mut ids = Vec::new();
    let mut files = std::collections::HashMap::new();
    // frames added newest first, so the catalog order is the reverse of the series
    for i in (1..=16u8).rev() {
        let id = s.catalog.alloc_photo_id();
        let path = format!("synthetic-shift-{i}.nef");
        let photo = lcc_catalog::Photo::new(id, lcc_catalog::Source::File { path: path.clone() }, &path, "NEF", 8256, 5504, "2030-05-06T07:08:09");
        s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        files.insert(path, pixel_shift_header(i, 16, 0.01));
        ids.push(id);
    }
    let odd = s.catalog.alloc_photo_id();
    let odd_path = "synthetic-odd.nef".to_string();
    s.catalog
        .apply(lcc_catalog::Op::AddPhoto {
            photo: Box::new(lcc_catalog::Photo::new(
                odd,
                lcc_catalog::Source::File { path: odd_path.clone() },
                &odd_path,
                "NEF",
                8256,
                5504,
                "2030-05-06T07:08:09",
            )),
        })
        .unwrap();
    files.insert(odd_path, pixel_shift_header(1, 16, 0.02));
    let files = std::sync::Arc::new(files);
    s.media.file_bytes = Some(std::sync::Arc::new(move |p: &str| files.get(p).cloned().ok_or_else(|| format!("no {p}"))));
    let sources = |ids: &[lcc_catalog::PhotoId]| -> Vec<(lcc_catalog::PhotoId, String)> {
        ids.iter().map(|id| (*id, s.catalog.photo(*id).map(|p| p.file_name.clone()).unwrap())).collect()
    };
    let (ordered, plan) = s.plan_pixel_shift(&sources(&ids)).unwrap();
    assert_eq!(plan.count, 16);
    assert_eq!(ordered[0].1, "synthetic-shift-1.nef");
    assert_eq!(ordered[15].1, "synthetic-shift-16.nef");
    assert_eq!(plan.frames.iter().map(|f| f.index).collect::<Vec<_>>(), (1..=16).collect::<Vec<_>>());
    assert_eq!(plan.frames[2].counter, 5003);
    assert_eq!(plan.frames[0].file_name, "synthetic-shift-1.nef");
    // 15 frames
    let msg = s.plan_pixel_shift(&sources(&ids[1..])).unwrap_err().to_string();
    assert!(msg.contains("Pixel Shift") && msg.contains("frame 16"), "{msg}");
    // a frame with another exposure
    let mut mixed = ids[1..].to_vec();
    mixed.push(odd);
    let msg = s.plan_pixel_shift(&sources(&mixed)).unwrap_err().to_string();
    assert!(msg.contains("exposure"), "{msg}");
    // through the command, the plan runs before anything is read for merging; the same refusal comes back
    let err = s.execute("merge.pixelShift", &json!({"ids": ids[1..].iter().map(|i| i.0).collect::<Vec<_>>()})).unwrap_err().to_string();
    assert!(err.contains("frame 16"), "{err}");
}

/// A series whose files have no sub-second time (the whole seconds of its frames read 0 or 1 s apart although the burst is
/// 0.12 s) is planned, not refused for its timing; one whose sub-second times are broken text is read as one without; a
/// real jump of 20 s inside it is still refused.
#[test]
fn pixel_shift_plans_a_series_without_sub_second_times_and_still_refuses_a_real_gap() {
    // frame i is taken 0.12 s * i after 07:08:09.000, and a jump is 20 s more for the frames after frame `jump_after`
    let plan = |sub: &dyn Fn(u32) -> Option<String>, jump_after: Option<u8>| {
        let mut s = Session::new();
        let mut files = std::collections::HashMap::new();
        let mut sources = Vec::new();
        for i in 1..=16u8 {
            let id = s.catalog.alloc_photo_id();
            let path = format!("synthetic-whole-{i}.nef");
            let photo =
                lcc_catalog::Photo::new(id, lcc_catalog::Source::File { path: path.clone() }, &path, "NEF", 8256, 5504, "2030-05-06T07:08:09");
            s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
            let ms = u32::from(i) * 120;
            let jump = if jump_after.is_some_and(|j| i > j) { 20 } else { 0 };
            files.insert(path.clone(), pixel_shift_header_at(i, 16, 0.01, 5000, 9 + ms / 1000 + jump, sub(ms % 1000)));
            sources.push((id, path));
        }
        let files = std::sync::Arc::new(files);
        s.media.file_bytes = Some(std::sync::Arc::new(move |p: &str| files.get(p).cloned().ok_or_else(|| format!("no {p}"))));
        s.plan_pixel_shift_checked(&sources).map(|(_, plan)| plan.count)
    };
    let timing =
        |e: &crate::merge::PixelShiftRefusal| matches!(e, crate::merge::PixelShiftRefusal::Series(lcc_raw::pixel_shift::SeriesError::TimeGap));
    assert_eq!(plan(&|ms| Some(format!("{ms:03}")), None), Ok(16), "with sub-seconds");
    assert_eq!(plan(&|_| None, None), Ok(16), "without any sub-second time: whole seconds, 0 or 1 s apart");
    assert_eq!(plan(&|_| Some("1.5".into()), None), Ok(16), "sub-seconds that are not digits are no sub-seconds");
    assert!(timing(&plan(&|_| None, Some(8)).unwrap_err()), "a 20 s jump is refused without sub-seconds");
    assert!(timing(&plan(&|ms| Some(format!("{ms:03}")), Some(8)).unwrap_err()), "and with them");
}

/// What a pixel-shift merge takes from the catalog: the keywords of every frame (hierarchy kept, each once whatever its
/// case) and frame 01's descriptive fields; not the rating, colour label or flag, and not another frame's fields.
#[test]
fn pixel_shift_takes_the_keyword_union_and_frame_ones_descriptive_fields_but_no_marks() {
    use lcc_catalog::{ColorLabel, Flag, Op, Photo, Source};
    let mut s = Session::new();
    let mut ids = Vec::new();
    for i in 0..3u8 {
        let id = s.catalog.alloc_photo_id();
        let path = format!("synthetic-kw-{i}.nef");
        let mut photo = Photo::new(id, Source::File { path: path.clone() }, &path, "NEF", 100, 100, "2030-05-06T07:08:09");
        let strs = |v: &[&str]| v.iter().map(|k| k.to_string()).collect::<Vec<_>>();
        photo.meta.keywords = match i {
            0 => strs(&["travel|Italy|Rome", "macro"]),
            1 => strs(&["Macro", "rock", "travel|Italy|Rome"]),
            _ => strs(&["lichen", "travel|Italy"]),
        };
        photo.meta.creator = format!("Creator {i}");
        photo.meta.title = format!("Title {i}");
        photo.meta.caption = if i == 0 { "Caption 0".into() } else { String::new() };
        photo.meta.city = format!("City {i}");
        photo.meta.gps = Some((10.0 + f64::from(i), 20.0));
        photo.meta.copyright = format!("Copyright {i}");
        photo.rating = 4;
        photo.flag = Flag::Pick;
        photo.label = Some(ColorLabel::Red);
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        ids.push(id);
    }
    let m = super::merge::pixel_shift_metadata(&s.catalog, &ids);
    assert_eq!(m.keywords, ["travel", "Italy", "Rome", "macro", "rock", "lichen"], "each name once, whatever its case");
    assert_eq!(m.hierarchical_keywords, ["travel|Italy|Rome", "macro", "rock", "lichen", "travel|Italy"]);
    assert_eq!(
        (m.artist.as_deref(), m.title.as_deref(), m.caption.as_deref(), m.city.as_deref()),
        (Some("Creator 0"), Some("Title 0"), Some("Caption 0"), Some("City 0"))
    );
    assert_eq!(m.copyright.as_deref(), Some("Copyright 0"));
    assert_eq!(m.gps.map(|g| (g.latitude, g.longitude)), Some((10.0, 20.0)));
    assert_eq!((m.rating, m.label.clone(), m.capture_time), (None, None, None), "marks and the file's own facts are not taken");
    // another order: frame 01 is whichever comes first
    let rev: Vec<_> = ids.iter().rev().copied().collect();
    let m = super::merge::pixel_shift_metadata(&s.catalog, &rev);
    assert_eq!(m.artist.as_deref(), Some("Creator 2"));
    assert_eq!(m.caption, None, "an empty field stays empty");
    assert!(m.keywords.contains(&"lichen".to_string()) && m.keywords.contains(&"Macro".to_string()));
}

/// A merged DNG, once imported, has frame 01's capture time (sub-seconds and offset included), the union keywords and the
/// descriptive fields, and is not dated by its file time.
#[test]
fn an_imported_pixel_shift_dng_has_its_capture_time_and_keywords() {
    use lcc_geom::Orientation;
    use lcc_merge::pixelshift::{DngPacking, DngSource, Merger, SHOT_16, write_dng};
    use lcc_raw::{BlackLevel, Cfa, ColorData, RawData, RawFormat, RawImage, Rect};
    let (w, h) = (24usize, 24usize);
    let frame = |k: usize| RawImage {
        format: RawFormat::Nef,
        width: w,
        height: h,
        cpp: 1,
        data: RawData::U16((0..w * h).map(|i| 1100 + ((i * 7 + k * 13) % 3000) as u16).collect()),
        cfa: Cfa::bayer("RGGB"),
        bits: 14,
        black: BlackLevel::uniform(1008.0),
        white: vec![16383.0],
        active_area: Rect::new(0, 0, w, h),
        crop: Rect::new(2, 2, 20, 20),
        orientation: Orientation::Normal,
        color: ColorData::default(),
        wb_multipliers: None,
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: Default::default(),
        metadata: Default::default(),
        lens_metadata: Default::default(),
    };
    let mut merger = Merger::new(&SHOT_16, &frame(0)).unwrap();
    for k in 0..16 {
        merger.add_frame(k, &frame(k)).unwrap();
    }
    let merged = merger.finish().unwrap();
    let time = "2025-08-07T11:22:27.150+02:00";
    let metadata = lcc_meta::Metadata {
        make: Some("NIKON CORPORATION".into()),
        model: Some("NIKON Z 8".into()),
        capture_time: lcc_meta::DateTime::parse_iso(time),
        keywords: vec!["travel".into(), "Italy".into(), "Rome".into(), "macro".into()],
        hierarchical_keywords: vec!["travel|Italy|Rome".into(), "macro".into()],
        artist: Some("Test Creator".into()),
        city: Some("Testville".into()),
        ..Default::default()
    };
    let provenance =
        lcc_raw::merge_provenance::Provenance { engine: 1, shot_count: 16, reference: 1, scale: 2, window: None, frames: vec![], registration: None };
    let color = ColorData { as_shot_neutral: Some([0.54, 1.0, 0.7]), ..Default::default() };
    let dng = write_dng(
        merged,
        DngSource { metadata, color, orientation: Orientation::Normal, lens: vec![], unread_opcodes: 0, provenance, preview: None },
        DngPacking::Deflate,
    )
    .unwrap();
    let dir = std::env::temp_dir().join(format!("lcc-ps-meta-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("merged-PixelShift.dng"), &dng).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [dir.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"].as_array().unwrap().len(), 1, "{r}");
    let p = s.catalog.photos().next().unwrap();
    assert_eq!(p.captured.as_deref(), Some(time));
    assert_eq!(p.captured_fallback, None, "dated by the file, not by its modification time");
    assert_eq!(p.meta.keywords, ["travel|Italy|Rome", "macro"]);
    assert_eq!((p.meta.creator.as_str(), p.meta.city.as_str()), ("Test Creator", "Testville"));
    assert_eq!(p.meta.camera_model, "NIKON Z 8");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A pixel-shift merge started from the app's menu: the result is imported, selected and stacked over its frames,
/// and opens with default develop settings, as a newly imported NEF does (no Auto Settings).
#[test]
fn a_pixel_shift_merge_from_the_menu_opens_unedited_and_stacked() {
    let dir = std::env::temp_dir().join(format!("lcc-ps-menu-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut s = Session::new().with_fs();
    let mut ids = Vec::new();
    for i in 1..=16u8 {
        let path = dir.join(format!("frame-{i:02}.nef"));
        std::fs::write(&path, pixel_shift_header(i, 16, 0.01)).unwrap();
        let path = path.to_string_lossy().to_string();
        let id = s.catalog.alloc_photo_id();
        let photo = lcc_catalog::Photo::new(id, lcc_catalog::Source::File { path: path.clone() }, &path, "NEF", 8256, 5504, "2030-05-06T07:08:09");
        s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        ids.push(id);
    }
    // what the Photo Merge dialog sends for this command with its own defaults (Auto Settings on, Create Stack off)
    let dialog = json!({"command": "merge.pixelShift", "align": true, "deghost": "none", "showOverlay": false, "autoSettings": true,
        "stack": false, "projection": "auto", "boundaryWarp": 0.0, "autoCrop": true, "fillEdges": false, "bracket": 0, "includeMerged": true});
    let (kind, finish) = crate::merge::parse_dialog(dialog["command"].as_str().unwrap(), &dialog).unwrap();
    let job = s.plan_merge(kind, finish, &ids, false).unwrap();
    let out = crate::merge::MergeOutput {
        dng: crate::tests_xmp::synthetic_dng_with(None, lcc_meta::Metadata::default()),
        preview: None,
        crop: None,
        info: json!({}),
        layers: None,
    };
    let info = s.finish_merge(&job, out).unwrap();
    let id = lcc_catalog::PhotoId(info["id"].as_u64().unwrap());
    let photo = s.catalog.photo(id).unwrap();
    assert!(!photo.is_edited(), "opens unedited, as a newly imported file does: {:?}", photo.develop.light);
    assert!(photo.history.is_empty(), "no history steps");
    assert!(
        photo.history.iter().all(|h| h.label != "Auto"),
        "no Auto Settings step: {:?}",
        photo.history.iter().map(|h| &h.label).collect::<Vec<_>>()
    );
    let stack = s.catalog.stack_of(id).expect("stacked over its frames");
    assert_eq!(stack.photos.len(), 17, "the result and its 16 frames");
    assert_eq!(s.active(), Some(id));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A small merged DNG (the merge's own writer), without a first frame's JPEG.
fn synthetic_merged_dng() -> Vec<u8> {
    synthetic_merged_dng_with(vec![], None)
}

/// A small merged DNG whose provenance block lists `frames`.
fn synthetic_merged_dng_with(
    frames: Vec<lcc_raw::merge_provenance::SourceFrame>,
    registration: Option<lcc_raw::merge_provenance::Registration>,
) -> Vec<u8> {
    use lcc_geom::Orientation;
    use lcc_merge::pixelshift::{DngPacking, DngSource, Merger, SHOT_16, write_dng};
    use lcc_raw::{BlackLevel, Cfa, ColorData, RawData, RawFormat, RawImage, Rect};
    let (w, h) = (24usize, 24usize);
    let frame = |k: usize| RawImage {
        format: RawFormat::Nef,
        width: w,
        height: h,
        cpp: 1,
        data: RawData::U16((0..w * h).map(|i| 1100 + ((i * 7 + k * 13) % 3000) as u16).collect()),
        cfa: Cfa::bayer("RGGB"),
        bits: 14,
        black: BlackLevel::uniform(1008.0),
        white: vec![16383.0],
        active_area: Rect::new(0, 0, w, h),
        crop: Rect::new(2, 2, 20, 20),
        orientation: Orientation::Normal,
        color: ColorData::default(),
        wb_multipliers: None,
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: Default::default(),
        metadata: Default::default(),
        lens_metadata: Default::default(),
    };
    let mut merger = Merger::new(&SHOT_16, &frame(0)).unwrap();
    for k in 0..16 {
        merger.add_frame(k, &frame(k)).unwrap();
    }
    // a body no camera table names, so its raw edits white balance relative to as shot
    let metadata = lcc_meta::Metadata { make: Some("NIKON CORPORATION".into()), model: Some("NIKON Z 0".into()), ..Default::default() };
    let provenance = lcc_raw::merge_provenance::Provenance { engine: 1, shot_count: 16, reference: 1, scale: 2, window: None, frames, registration };
    let color = ColorData { as_shot_neutral: Some([0.54, 1.0, 0.7]), baseline_exposure: 0.018, ..Default::default() };
    write_dng(
        merger.finish().unwrap(),
        DngSource { metadata, color, orientation: Orientation::Normal, lens: vec![], unread_opcodes: 0, provenance, preview: None },
        DngPacking::Deflate,
    )
    .unwrap()
}

/// The report of how a file's colour starts (`photo.sourceReport`).
fn colour_report(file: &[u8], tag: &str) -> serde_json::Value {
    let dir = std::env::temp_dir().join(format!("lcc-ps-colour-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.dng"), file).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [dir.to_string_lossy()]})).unwrap();
    let id = r["imported"][0].as_u64().expect("imported");
    let report = s.execute("photo.sourceReport", &json!({"ids": [id]})).unwrap()["photos"][0]["report"].clone();
    let _ = std::fs::remove_dir_all(&dir);
    report
}

/// A pixel-shift merge starts its colour as the camera's raw does (white balance relative to as shot, no colour tags
/// of the file); a DNG of any other writer, with the same data and tags, starts as it always did.
#[test]
fn a_merged_dng_starts_its_colour_like_the_cameras_raw_and_a_normal_dng_does_not() {
    let merged = colour_report(&synthetic_merged_dng(), "merged");
    assert_eq!(merged["format"], "Nef", "{merged}");
    assert_eq!(merged["whiteBalance"], "relative", "{merged}");
    assert_ne!(merged["colour"]["kind"], "file", "{merged}");
    assert_eq!(merged["dngProfile"]["toneCurve"], false, "{merged}");
    // a DNG with colour tags: its own
    let normal = colour_report(&crate::tests_xmp::synthetic_dng_with(None, lcc_meta::Metadata::default()), "normal");
    assert_eq!(normal["format"], "Dng", "{normal}");
    assert_eq!(normal["colour"]["kind"], "file", "{normal}");
    assert_eq!(normal["whiteBalance"], "absolute", "{normal}");
}

/// The frames of a series of `shots` (0: lone frames) as photos with header-only files in `dir`, named `<prefix>-NN.nef`.
fn mode_series(s: &mut Session, dir: &std::path::Path, prefix: &str, shots: u16, count: u8) -> Vec<(lcc_catalog::PhotoId, String)> {
    std::fs::create_dir_all(dir).unwrap();
    (1..=count)
        .map(|i| {
            let name = format!("{prefix}-{i:02}.nef");
            let path = dir.join(&name).to_string_lossy().to_string();
            std::fs::write(&path, pixel_shift_header(if shots == 0 { 0 } else { i }, shots, 0.01)).unwrap();
            let id = s.catalog.alloc_photo_id();
            let photo =
                lcc_catalog::Photo::new(id, lcc_catalog::Source::File { path: path.clone() }, &name, "NEF", 8256, 5504, "2031-01-01T00:00:00");
            s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
            (id, path)
        })
        .collect()
}

/// A series of 4, 8 or 32 shots is told by its mode byte and refused by name, whichever of its frames are chosen: its
/// first 16 frames are never taken for a 16-shot series (`0x0034` says 16 in every mode). Mixed modes and frames that are
/// not pixel-shift frames get their own refusals; the 16-shot series plans as before.
#[test]
fn a_series_of_another_pixel_shift_mode_is_refused_by_name_and_never_taken_for_16_shots() {
    use crate::merge::PixelShiftRefusal as R;
    use lcc_raw::pixel_shift::SeriesError;
    let dir = std::env::temp_dir().join(format!("lcc-ps-modes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut s = Session::new().with_fs();
    let s32 = mode_series(&mut s, &dir, "s32", 32, 32);
    let s8 = mode_series(&mut s, &dir, "s8", 8, 8);
    let s4 = mode_series(&mut s, &dir, "s4", 4, 4);
    let s16 = mode_series(&mut s, &dir, "s16", 16, 16);
    let lone = mode_series(&mut s, &dir, "lone", 0, 2);
    let refusal = |sel: &[(lcc_catalog::PhotoId, String)]| s.plan_pixel_shift_checked(sel).unwrap_err();
    for (what, sel, shots) in [
        ("all 32 frames", &s32[..], 32),
        ("the first 16 frames of 32", &s32[..16], 32),
        ("the last 16 frames of 32", &s32[16..], 32),
        ("all 8 frames", &s8[..], 8),
        ("the first 4 frames of 8", &s8[..4], 8),
        ("all 4 frames", &s4[..], 4),
    ] {
        assert_eq!(refusal(sel), R::Unsupported(shots), "{what}");
    }
    // frames of different modes
    let mut mixed = s4.clone();
    mixed.push(s16[0].clone());
    assert!(matches!(refusal(&mixed), R::Series(SeriesError::MixedCount(_))), "{:?}", refusal(&mixed));
    // lone frames, alone and among the frames of a series
    assert!(matches!(refusal(&lone), R::NotFrame { .. }), "{:?}", refusal(&lone));
    let mut with_lone = s16.clone();
    with_lone.push(lone[0].clone());
    assert!(matches!(refusal(&with_lone), R::NotFrame { .. }), "{:?}", refusal(&with_lone));
    // the 16-shot series is planned as before
    assert_eq!(s.plan_pixel_shift_checked(&s16).unwrap().1.count, 16);
    // through the command nothing is merged or written
    let ids: Vec<u64> = s32[..16].iter().map(|(id, _)| id.0).collect();
    let err = s.execute("merge.pixelShift", &json!({"ids": ids})).unwrap_err().to_string();
    assert!(err.contains("32-shot") && err.contains("not supported yet"), "{err}");
    assert!(std::fs::read_dir(&dir).unwrap().filter_map(Result::ok).all(|e| e.file_name().to_string_lossy().ends_with(".nef")), "no file written");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The first 16 frames of a 32-shot series are not a complete 16-shot series, although tag `0x0034` says 16 in every mode:
/// the detection that read `0x0034` as the shot count accepted them and the merge would have run.
#[test]
fn the_first_16_frames_of_a_32_shot_series_are_not_taken_for_a_16_shot_series() {
    let dir = std::env::temp_dir().join(format!("lcc-ps-first16-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut s = Session::new().with_fs();
    let s32 = mode_series(&mut s, &dir, "s32", 32, 32);
    let planned = s.plan_pixel_shift_checked(&s32[..16]);
    assert!(planned.is_err(), "the first 16 frames of a 32-shot series were accepted as a complete 16-shot series");
    assert_eq!(planned.unwrap_err(), crate::merge::PixelShiftRefusal::Unsupported(32));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The pixel-shift figures the merge uses (the placement table, the noise level, the camera-filled rows) are the Z 8's:
/// a complete series of another body is refused by name, and nothing is written.
#[test]
fn a_series_from_a_body_that_has_not_been_measured_is_refused_by_name() {
    let dir = std::env::temp_dir().join(format!("lcc-ps-body-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut s = Session::new().with_fs();
    let other = mode_series(&mut s, &dir, "z9", 16, 16);
    for (_, path) in &other {
        let mut bytes = std::fs::read(path).unwrap();
        let at = bytes.windows(9).position(|w| w == b"NIKON Z 8").unwrap();
        bytes[at..at + 9].copy_from_slice(b"NIKON Z 9");
        std::fs::write(path, bytes).unwrap();
    }
    let refused = s.plan_pixel_shift_checked(&other).unwrap_err();
    assert!(matches!(&refused, crate::merge::PixelShiftRefusal::UnsupportedCamera { camera } if camera.contains("Z 9")), "{refused:?}");
    let ids: Vec<u64> = other.iter().map(|(id, _)| id.0).collect();
    let err = s.execute("merge.pixelShift", &json!({"ids": ids})).unwrap_err().to_string();
    assert!(err.contains("NIKON Z 9"), "{err}");
    assert!(std::fs::read_dir(&dir).unwrap().filter_map(Result::ok).all(|e| e.file_name().to_string_lossy().ends_with(".nef")), "no file written");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A merged DNG whose XMP says how it was made.
fn merged_dng_made(registration: Option<lcc_raw::merge_provenance::Registration>) -> Vec<u8> {
    use lcc_geom::Orientation;
    use lcc_merge::pixelshift::{DngPacking, DngSource, Merger, SHOT_16, write_dng};
    use lcc_raw::{BlackLevel, Cfa, ColorData, RawData, RawFormat, RawImage, Rect};
    let (w, h) = (24usize, 24usize);
    let frame = |k: usize| RawImage {
        format: RawFormat::Nef,
        width: w,
        height: h,
        cpp: 1,
        data: RawData::U16((0..w * h).map(|i| 1100 + ((i * 7 + k * 13) % 3000) as u16).collect()),
        cfa: Cfa::bayer("RGGB"),
        bits: 14,
        black: BlackLevel::uniform(1008.0),
        white: vec![16383.0],
        active_area: Rect::new(0, 0, w, h),
        crop: Rect::new(2, 2, 20, 20),
        orientation: Orientation::Normal,
        color: ColorData::default(),
        wb_multipliers: None,
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: Default::default(),
        metadata: Default::default(),
        lens_metadata: Default::default(),
    };
    let mut merger = Merger::new(&SHOT_16, &frame(0)).unwrap();
    for k in 0..16 {
        merger.add_frame(k, &frame(k)).unwrap();
    }
    let metadata = lcc_meta::Metadata { make: Some("NIKON CORPORATION".into()), model: Some("NIKON Z 8".into()), ..Default::default() };
    let engine = if registration.as_ref().is_some_and(|r| r.registered) {
        lcc_raw::merge_provenance::ENGINE_REGISTERED
    } else {
        lcc_raw::merge_provenance::ENGINE
    };
    let frames = (1..=16u16)
        .map(|i| lcc_raw::merge_provenance::SourceFrame {
            index: i,
            file_name: format!("frame-{i:02}.nef"),
            captured: String::new(),
            counter: 100 + u32::from(i),
        })
        .collect();
    let provenance = lcc_raw::merge_provenance::Provenance { engine, shot_count: 16, reference: 1, scale: 2, window: None, frames, registration };
    write_dng(
        merger.finish().unwrap(),
        DngSource {
            metadata,
            color: ColorData::default(),
            orientation: Orientation::Normal,
            lens: vec![],
            unread_opcodes: 0,
            provenance,
            preview: None,
        },
        DngPacking::Deflate,
    )
    .unwrap()
}

/// How a merge was made is in the file's XMP and, when the file is imported on its own, in the catalog: registered with
/// its verdict and models, plain with its reason, and a file from before registration says nothing.
#[test]
fn how_a_pixel_shift_merge_was_made_is_in_the_file_and_the_catalog() {
    use lcc_raw::merge_provenance::{Registration, from_dng};
    let registered = Registration {
        registered: true,
        verdict: Some("equal".into()),
        reason: None,
        gains: true,
        tiles: 54,
        models: (0..16).map(|k| [k as f32 * 0.5, -0.25, 1.5e-6, -2.0e-6]).collect(),
        made_at: Some("2030-01-02T03:04:05.678Z".into()),
    };
    let plain =
        Registration { registered: false, verdict: None, reason: Some("noTexture".into()), gains: false, tiles: 0, models: vec![], made_at: None };
    for (tag, made) in [("registered", Some(registered)), ("plain", Some(plain)), ("old", None)] {
        let file = merged_dng_made(made.clone());
        assert_eq!(from_dng(&file).unwrap().registration, made, "{tag}: the file says how it was made");
        let dir = std::env::temp_dir().join(format!("lcc-ps-how-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("frame-01-PixelShift.dng"), &file).unwrap();
        let mut s = Session::new().with_fs();
        let r = s.execute("library.import", &json!({"paths": [dir.to_string_lossy()]})).unwrap();
        let id = lcc_catalog::PhotoId(r["imported"][0].as_u64().expect("imported"));
        let sources = s.catalog.photo(id).unwrap().merge_sources.clone().expect("a merge that knows its frames");
        let expected = made.as_ref().map(|m| lcc_catalog::MergeRegistration {
            registered: m.registered,
            verdict: m.verdict.clone(),
            reason: m.reason.clone(),
            gains: m.gains,
        });
        assert_eq!(sources.registration, expected, "{tag}: the catalog says it too");
        assert_eq!(sources.engine, if made.as_ref().is_some_and(|m| m.registered) { 2 } else { 1 }, "{tag}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A pixel-shift merge is registered unless the plain merge is asked for; one that would not fit in memory is planned
/// as plain with the reason kept; a kind written by an earlier build (no `registered` field) reads as registered.
#[test]
fn a_pixel_shift_merge_is_registered_by_default_and_plain_when_asked_or_too_big() {
    use crate::merge::{MergeKind, parse};
    let kind = |p: serde_json::Value| parse("merge.pixelShift", &p).unwrap().0;
    assert_eq!(kind(json!({})), MergeKind::PixelShift { registered: true });
    assert_eq!(kind(json!({"method": "registered"})), MergeKind::PixelShift { registered: true });
    assert_eq!(kind(json!({"method": "plain"})), MergeKind::PixelShift { registered: false });
    let e = parse("merge.pixelShift", &json!({"method": "magic"})).err().unwrap().to_string();
    assert!(e.contains("method"), "{e}");
    assert_eq!(serde_json::from_value::<MergeKind>(json!({"kind": "pixelShift"})).unwrap(), MergeKind::PixelShift { registered: true });
    // the same series planned with room for the registered merge, and with room for the plain one only (45 megapixels:
    // 80 bytes a pixel registered, 64 plain)
    let dir = std::env::temp_dir().join(format!("lcc-ps-budget-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut s = Session::new().with_fs();
    let frames = mode_series(&mut s, &dir, "s16", 16, 16);
    let ids: Vec<lcc_catalog::PhotoId> = frames.iter().map(|(id, _)| *id).collect();
    let gib = 1usize << 30;
    for (registered, available, limited, ok) in
        [(true, 8 * gib, false, true), (true, 3 * gib + gib / 4, true, true), (true, gib, true, false), (false, 8 * gib, false, true)]
    {
        let k = MergeKind::PixelShift { registered };
        let finish = parse("merge.pixelShift", &json!({})).unwrap().1;
        let planned = s.plan_merge_with_budget(k, finish, &ids, false, available);
        assert_eq!(planned.is_ok(), ok, "registered {registered} with {available} bytes");
        if let Ok(job) = planned {
            assert_eq!(job.pixel_shift.unwrap().memory_limited, limited, "registered {registered} with {available} bytes");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The reasons a series was not registered have a code and plain words, and every code the registration can give is one.
#[test]
fn every_reason_a_series_is_not_registered_has_words() {
    use crate::merge_pixel_shift::{REASON_MEMORY, reason_code, reason_message};
    use lcc_merge::pixelshift_registered::gate::{GateResult, GateVerdict};
    use lcc_merge::pixelshift_registered::register::FallbackReason as F;
    let worse = GateResult { verdict: GateVerdict::Worse, holdout: 3, e_nom: 1.0, e_meas: 2.0, gain: -1.0, t: -5.0, t_crit: 2.9 };
    let all = [F::NoTexture, F::NoStart, F::FrameCount(8), F::DeadFrame, F::TooFewTiles { usable: 3, needed: 8 }, F::MeasuredWorse(worse)];
    let codes: Vec<&str> = all.iter().map(reason_code).chain([REASON_MEMORY]).collect();
    assert_eq!(codes, ["noTexture", "noMatch", "noMatch", "deadFrame", "tooFewTiles", "measuredWorse", "memory"]);
    let words: std::collections::BTreeSet<&str> = codes.iter().map(|c| reason_message(c)).collect();
    assert_eq!(words.len(), 5, "texture, matching, a dead frame, reliability, memory: {words:?}");
    assert!(words.iter().all(|w| w.chars().next().is_some_and(char::is_lowercase) && !w.ends_with('.')), "{words:?}");
}

/// A pixel-shift job that is stopped before it has decoded anything ends with "cancelled" and writes nothing.
#[test]
fn a_cancelled_pixel_shift_job_stops_before_anything_is_decoded() {
    let dir = std::env::temp_dir().join(format!("lcc-ps-cancel-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut s = Session::new().with_fs();
    let frames = mode_series(&mut s, &dir, "s16", 16, 16);
    let ids: Vec<lcc_catalog::PhotoId> = frames.iter().map(|(id, _)| *id).collect();
    for registered in [true, false] {
        let (kind, finish) = crate::merge::parse("merge.pixelShift", &json!({"method": if registered { "registered" } else { "plain" }})).unwrap();
        let job = s.plan_merge(kind, finish, &ids, false).unwrap();
        let before = std::fs::read_dir(&dir).unwrap().count();
        let err = job.run(&|_, _| false).err().expect("cancelled");
        assert_eq!(err, "cancelled");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), before, "nothing written");
    }
    assert_eq!(s.catalog.len(), 16, "no photo added");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Finishes a pixel-shift job with a made-up result of `method` (the real merge needs real frames), made at second `at`.
fn finish_made(s: &mut Session, ids: &[lcc_catalog::PhotoId], method: &str, at: u32) -> serde_json::Value {
    use lcc_raw::merge_provenance::Registration;
    let registered = method == "registered";
    let (kind, finish) = crate::merge::parse("merge.pixelShift", &json!({"method": method})).unwrap();
    let job = s.plan_merge(kind, finish, ids, false).unwrap();
    let made = Registration {
        registered,
        verdict: registered.then(|| "better".to_string()),
        reason: None,
        gains: false,
        tiles: if registered { 60 } else { 0 },
        models: vec![],
        made_at: Some(format!("2030-01-01T00:00:{at:02}.000Z")),
    };
    let info = json!({"kind": "pixelShift", "method": method, "registration": {"registered": registered, "verdict": made.verdict, "reason": null, "gains": false, "tiles": made.tiles}});
    let out = crate::merge::MergeOutput { dng: merged_dng_made(Some(made)), preview: None, crop: None, info, layers: None };
    s.finish_merge(&job, out).unwrap()
}

/// A merge of a series that already has one is not refused: the registered result keeps `-PixelShift.dng`, the plain one is
/// `-PixelShift-Plain.dng`, a taken name gets the next number, nothing is replaced, every result is its own photo with its
/// own provenance, and all of them sit in one stack with the frames.
#[test]
fn several_pixel_shift_merges_of_one_series_each_get_their_own_file_photo_and_place_in_the_stack() {
    for (tag, order) in [
        ("rp", ["registered", "plain"].as_slice()),
        ("pr", ["plain", "registered"].as_slice()),
        ("rr", ["registered", "registered"].as_slice()),
        ("pp", ["plain", "plain"].as_slice()),
        ("rpr", ["registered", "plain", "registered"].as_slice()),
    ] {
        let dir = std::env::temp_dir().join(format!("lcc-ps-several-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = Session::new().with_fs();
        let frames = mode_series(&mut s, &dir, "s16", 16, 16);
        let ids: Vec<lcc_catalog::PhotoId> = frames.iter().map(|(id, _)| *id).collect();
        let (mut registered_n, mut plain_n) = (0, 0);
        let mut made: Vec<(lcc_catalog::PhotoId, String, Vec<u8>)> = Vec::new();
        for (n, method) in order.iter().enumerate() {
            let r = finish_made(&mut s, &ids, method, n as u32 + 1);
            let id = lcc_catalog::PhotoId(r["id"].as_u64().unwrap());
            let path = r["path"].as_str().unwrap().to_string();
            let count = if *method == "registered" { &mut registered_n } else { &mut plain_n };
            *count += 1;
            let base = if *method == "registered" { "s16-01-PixelShift" } else { "s16-01-PixelShift-Plain" };
            let expected = if *count == 1 { format!("{base}.dng") } else { format!("{base}-{count}.dng") };
            assert_eq!(std::path::Path::new(&path).file_name().unwrap().to_string_lossy(), expected, "{tag}: merge {n} ({method})");
            assert_eq!(r["reused"], false, "{tag}: merge {n} is a new file");
            made.push((id, path.clone(), std::fs::read(&path).unwrap()));
            // its own provenance, in the catalog and in the file
            let regs = s.catalog.photo(id).unwrap().merge_sources.clone().unwrap().registration.unwrap();
            assert_eq!(regs.registered, *method == "registered", "{tag}: merge {n}");
            let file = lcc_raw::merge_provenance::from_dng(&made[n].2).unwrap().registration.unwrap();
            assert_eq!(file.registered, *method == "registered");
            // all the merges and the frames are one stack, the newest on top
            let stack = s.catalog.stack_of(id).expect("stacked").photos.clone();
            assert_eq!(stack.len(), 16 + n + 1, "{tag}: merge {n}");
            assert_eq!(stack[0], id, "{tag}: the newest merge on top");
            assert!(made.iter().all(|(m, _, _)| stack.contains(m)) && ids.iter().all(|f| stack.contains(f)), "{tag}");
        }
        // nothing earlier was replaced, and no two results are the same photo or the same bytes
        for (_, path, bytes) in &made {
            assert_eq!(&std::fs::read(path).unwrap(), bytes, "{tag}: not replaced");
        }
        let unique: std::collections::BTreeSet<&Vec<u8>> = made.iter().map(|m| &m.2).collect();
        assert_eq!(unique.len(), made.len(), "{tag}: every merge its own file");
        assert_eq!(s.catalog.len(), 16 + made.len(), "{tag}");
        // the frames are still a series (Photo Merge's question for the other kinds depends on it), and a result is not one
        assert!(s.plan_pixel_shift_checked(&frames).is_ok(), "{tag}");
        let mut with_result = frames.clone();
        with_result[15] = (made[0].0, made[0].1.clone());
        assert!(s.plan_pixel_shift_checked(&with_result).is_err(), "{tag}");
        // Delete Merge Sources on the first result takes frames 2 to 16; the other results stay, with frame 01, and theirs
        // finds the frames already gone
        let first = made[0].0;
        let r = delete_sources_of(&mut s, first).unwrap();
        assert_eq!((r["deleted"].as_u64(), r["missing"].as_u64()), (Some(15), Some(0)), "{tag}");
        let live: Vec<lcc_catalog::PhotoId> =
            s.catalog.stack_of(first).unwrap().photos.iter().copied().filter(|p| !s.catalog.photo(*p).unwrap().deleted).collect();
        assert_eq!(live.len(), made.len() + 1, "{tag}: the results and frame 01: {live:?}");
        for (id, _, _) in &made[1..] {
            let (present, _) = s.merge_sources_to_delete(*id).unwrap();
            assert!(present.is_empty(), "{tag}: its frames are already gone");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

fn frame_captured(i: u8) -> String {
    format!("2030-05-06T07:08:09.{:03}+02:00", u32::from(i) * 6)
}

fn restore_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("lcc-ps-restore-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Photos named `<prefix>-NN.nef` in `dir` for the frames `which` of a 16-shot series (header-only files on disk when
/// `content` is None, else these bytes for every file), with the capture times the frames have.
fn add_series(
    s: &mut Session,
    dir: &std::path::Path,
    prefix: &str,
    counter_base: u32,
    shutter: f64,
    which: &[u8],
    content: Option<&[u8]>,
) -> Vec<(u8, lcc_catalog::PhotoId)> {
    std::fs::create_dir_all(dir).unwrap();
    which
        .iter()
        .map(|&i| {
            let name = format!("{prefix}-{i:02}.nef");
            let path = dir.join(&name).to_string_lossy().to_string();
            match content {
                Some(bytes) => std::fs::write(&path, bytes).unwrap(),
                None => std::fs::write(&path, pixel_shift_header_with(i, 16, shutter, counter_base)).unwrap(),
            }
            let id = s.catalog.alloc_photo_id();
            let mut photo = lcc_catalog::Photo::new(id, lcc_catalog::Source::File { path }, &name, "NEF", 8256, 5504, "2031-01-01T00:00:00");
            photo.captured = Some(frame_captured(i));
            s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
            (i, id)
        })
        .collect()
}

/// The frames a provenance block lists for the series `<prefix>-NN.nef` whose counters start at `counter_base`.
fn listed(prefix: &str, counter_base: u32) -> Vec<lcc_raw::merge_provenance::SourceFrame> {
    (1..=16u8)
        .map(|i| lcc_raw::merge_provenance::SourceFrame {
            index: u16::from(i),
            file_name: format!("{prefix}-{i:02}.nef"),
            captured: frame_captured(i),
            counter: counter_base + u32::from(i),
        })
        .collect()
}

/// Import a merged DNG called `name`, listing `frames`, from `into`; its photo and the photo found for each listed frame.
fn import_merged_as(
    s: &mut Session,
    into: &std::path::Path,
    name: &str,
    frames: Vec<lcc_raw::merge_provenance::SourceFrame>,
) -> (lcc_catalog::PhotoId, Vec<Option<lcc_catalog::PhotoId>>) {
    std::fs::create_dir_all(into).unwrap();
    let path = into.join(name);
    // the registration says when it was made, so that two merges listing the same frames are two different files
    let made =
        lcc_raw::merge_provenance::Registration { made_at: Some(format!("2030-01-01T00:00:{:02}.000Z", name.len() % 60)), ..Default::default() };
    std::fs::write(&path, synthetic_merged_dng_with(frames, Some(made))).unwrap();
    let r = s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    let id = lcc_catalog::PhotoId(r["imported"][0].as_u64().expect("imported"));
    let sources = s.catalog.photo(id).unwrap().merge_sources.clone().expect("a merge remembers what its file listed");
    (id, sources.frames.iter().map(|f| f.photo).collect())
}

/// Delete Merge Sources of `id` (it acts on the selected photo).
fn delete_sources_of(s: &mut Session, id: lcc_catalog::PhotoId) -> crate::Result<serde_json::Value> {
    s.selection = crate::Selection::single(id);
    s.execute("merge.deleteSources", &json!({"id": id.0}))
}

fn import_merged(
    s: &mut Session,
    into: &std::path::Path,
    frames: Vec<lcc_raw::merge_provenance::SourceFrame>,
) -> (lcc_catalog::PhotoId, Vec<Option<lcc_catalog::PhotoId>>) {
    import_merged_as(s, into, "merged-PixelShift.dng", frames)
}

#[test]
fn a_merged_files_frames_are_found_again_when_everything_agrees() {
    let mut s = Session::new().with_fs();
    let dir = restore_dir("found");
    // frames 3 and 7 are not in the library
    let here = [1u8, 2, 4, 5, 6, 8, 9, 10, 11, 12, 13, 14, 15, 16];
    let frames = add_series(&mut s, &dir, "frame", 5000, 0.01, &here, None);
    let (id, found) = import_merged(&mut s, &dir, listed("frame", 5000));
    for (k, photo) in found.iter().enumerate() {
        let want = frames.iter().find(|(i, _)| usize::from(*i) == k + 1).map(|(_, p)| *p);
        assert_eq!(*photo, want, "frame {}", k + 1);
    }
    let (present, missing) = s.merge_sources_to_delete(id).unwrap();
    assert_eq!((present.len(), missing), (13, 2), "frame 1 stays, 2 are not there");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A crafted block that lists unrelated photos (same file names and capture times, in the same folder) finds none of
/// them: they are not pixel-shift frames, so Delete Merge Sources has nothing to act on.
#[test]
fn a_provenance_naming_unrelated_photos_finds_none_of_them() {
    for (tag, content) in [("junk", Some(&b"this is not a pixel-shift frame"[..])), ("plain", Some(&b""[..]))] {
        let mut s = Session::new().with_fs();
        let dir = restore_dir(tag);
        let all: Vec<u8> = (1..=16).collect();
        let photos = add_series(&mut s, &dir, "frame", 5000, 0.01, &all, content);
        let (id, found) = import_merged(&mut s, &dir, listed("frame", 5000));
        assert!(found.iter().all(Option::is_none), "{tag}: {found:?}");
        assert_eq!(s.merge_sources_to_delete(id), Some((vec![], 15)));
        assert!(s.execute("merge.deleteSources", &json!({"id": id.0})).is_err(), "{tag}");
        assert!(photos.iter().all(|(_, p)| !s.catalog.photo(*p).unwrap().deleted), "{tag}: nothing was deleted");
        let _ = std::fs::remove_dir_all(&dir);
    }
    // photos whose files are not even there
    let mut s = Session::new().with_fs();
    let dir = restore_dir("absent");
    let all: Vec<u8> = (1..=16).collect();
    add_series(&mut s, &dir, "frame", 5000, 0.01, &all, None);
    for i in 1..=16 {
        std::fs::remove_file(dir.join(format!("frame-{i:02}.nef"))).unwrap();
    }
    let (_, found) = import_merged(&mut s, &dir, listed("frame", 5000));
    assert!(found.iter().all(Option::is_none));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Frames of another series (real frames, in the same folder, with the names and capture times the block lists) are not
/// the frames it says: their numbers or exposure counters differ from what the block lists for them.
#[test]
fn a_provenance_naming_frames_of_another_series_finds_none_of_them() {
    let mut s = Session::new().with_fs();
    let dir = restore_dir("other-series");
    let all: Vec<u8> = (1..=16).collect();
    add_series(&mut s, &dir, "frame", 5000, 0.01, &all, None);
    add_series(&mut s, &dir, "other", 9000, 0.01, &all, None);
    // the other series' names, with the first series' counters
    let (_, found) = import_merged(&mut s, &dir, listed("other", 5000));
    assert!(found.iter().all(Option::is_none), "counters of another series");
    let _ = std::fs::remove_dir_all(&dir);
    // the other series' names and counters, with the frame numbers turned around
    let mut s = Session::new().with_fs();
    let dir = restore_dir("other-numbers");
    add_series(&mut s, &dir, "other", 9000, 0.01, &all, None);
    let mut turned = listed("other", 9000);
    for f in &mut turned {
        f.index = 17 - f.index;
    }
    let (_, found) = import_merged(&mut s, &dir, turned);
    assert!(found.iter().all(Option::is_none), "numbers turned around");
    let _ = std::fs::remove_dir_all(&dir);
}

/// One photo that is not the frame it is said to be spoils the lot: the frames found together must be one series.
#[test]
fn a_provenance_with_one_wrong_frame_finds_none() {
    let mut s = Session::new().with_fs();
    let dir = restore_dir("one-wrong");
    let rest: Vec<u8> = (1..=16).filter(|i| *i != 9).collect();
    add_series(&mut s, &dir, "frame", 5000, 0.01, &rest, None);
    // frame 9 has the right name and capture time but another exposure
    add_series(&mut s, &dir, "frame", 5000, 0.02, &[9], None);
    let (_, found) = import_merged(&mut s, &dir, listed("frame", 5000));
    assert!(found.iter().all(Option::is_none), "{found:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The merged file's folder is the frames' folder: the same names and capture times in another folder are not found.
#[test]
fn a_provenance_naming_frames_in_another_folder_finds_none_of_them() {
    let mut s = Session::new().with_fs();
    let dir = restore_dir("folders");
    let all: Vec<u8> = (1..=16).collect();
    // real frames elsewhere, and look-alikes (not frames) next to the merged file
    add_series(&mut s, &dir.join("frames"), "frame", 5000, 0.01, &all, None);
    let (_, found) = import_merged(&mut s, &dir.join("merged"), listed("frame", 5000));
    assert!(found.iter().all(Option::is_none), "{found:?}");
    let mut s = Session::new().with_fs();
    add_series(&mut s, &dir.join("frames"), "frame", 5000, 0.01, &all, None);
    add_series(&mut s, &dir.join("decoys"), "frame", 5000, 0.01, &all, Some(b"decoy"));
    let (_, found) = import_merged(&mut s, &dir.join("decoys"), listed("frame", 5000));
    assert!(found.iter().all(Option::is_none), "{found:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Delete Merge Sources acts only on photos that are what the merge recorded: its own, with the recorded file name,
/// not the merged photo itself, not a merge, each at most once.
#[test]
fn delete_merge_sources_never_acts_on_a_photo_that_is_not_what_was_recorded() {
    let mut s = Session::new().with_fs();
    let dir = restore_dir("delete-guard");
    let all: Vec<u8> = (1..=16).collect();
    let frames = add_series(&mut s, &dir, "frame", 5000, 0.01, &all, None);
    let (id, _) = import_merged(&mut s, &dir, listed("frame", 5000));
    let frame = |i: u8| frames.iter().find(|(n, _)| *n == i).map(|(_, p)| *p).unwrap();
    let plain = add_series(&mut s, &dir, "plain", 1, 0.01, &[1], None)[0].1;
    let merge_itself = frame(6);
    s.catalog
        .apply(lcc_catalog::Op::SetMergeSources {
            id: merge_itself,
            sources: Some(Box::new(lcc_catalog::MergeSources {
                engine: 1,
                shot_count: 16,
                reference: 1,
                scale: 2,
                frames: vec![],
                registration: None,
            })),
        })
        .unwrap();
    let entry = |photo: lcc_catalog::PhotoId, index: u16, name: &str| lcc_catalog::MergeSource {
        photo: Some(photo),
        index,
        file_name: name.to_string(),
        captured: String::new(),
        counter: 0,
    };
    let sources = lcc_catalog::MergeSources {
        engine: 1,
        shot_count: 16,
        reference: 1,
        scale: 2,
        frames: vec![
            entry(frame(1), 1, "frame-01.nef"),
            entry(id, 2, "merged-PixelShift.dng"),
            entry(plain, 3, "frame-03.nef"),
            entry(frame(4), 4, "frame-04.nef"),
            entry(frame(4), 5, "frame-04.nef"),
            entry(merge_itself, 6, "frame-06.nef"),
            entry(frame(7), 7, "frame-07.nef"),
        ],
        registration: None,
    };
    s.catalog.apply(lcc_catalog::Op::SetMergeSources { id, sources: Some(Box::new(sources)) }).unwrap();
    let (present, missing) = s.merge_sources_to_delete(id).unwrap();
    assert_eq!(present, vec![frame(4), frame(7)], "only the two that are what was recorded, once");
    assert_eq!(missing, 4);
    s.execute("merge.deleteSources", &json!({"id": id.0})).unwrap();
    let deleted: Vec<bool> = [frame(1), id, plain, frame(4), merge_itself, frame(7)].iter().map(|p| s.catalog.photo(*p).unwrap().deleted).collect();
    assert_eq!(deleted, [false, false, false, true, false, true]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Two merged DNGs of one series, each imported on its own, list the same frames: both restore all of them. The first
/// Delete Merge Sources moves frames 2 to 16; the second finds them missing and acts on nothing, so the merges and frame 1
/// stay.
#[test]
fn two_merges_listing_the_same_frames_restore_them_both_and_the_second_delete_finds_nothing_left() {
    let mut s = Session::new().with_fs();
    let dir = restore_dir("two-merges");
    let all: Vec<u8> = (1..=16).collect();
    let frames = add_series(&mut s, &dir, "frame", 5000, 0.01, &all, None);
    let (first, found1) = import_merged_as(&mut s, &dir, "frame-01-PixelShift.dng", listed("frame", 5000));
    let (second, found2) = import_merged_as(&mut s, &dir, "frame-01-PixelShift-Plain.dng", listed("frame", 5000));
    let want: Vec<Option<lcc_catalog::PhotoId>> = frames.iter().map(|(_, p)| Some(*p)).collect();
    assert_eq!((&found1, &found2), (&want, &want), "each merge is checked on its own and finds every frame");
    assert_eq!(s.merge_sources_to_delete(first).map(|(p, m)| (p.len(), m)), Some((15, 0)));
    assert_eq!(s.merge_sources_to_delete(second).map(|(p, m)| (p.len(), m)), Some((15, 0)));
    let r = s.execute("merge.deleteSources", &json!({"id": first.0})).unwrap();
    assert_eq!((r["deleted"].as_u64(), r["missing"].as_u64()), (Some(15), Some(0)));
    let state = |s: &Session| -> Vec<bool> { frames.iter().map(|(_, p)| s.catalog.photo(*p).unwrap().deleted).collect() };
    let after_first = state(&s);
    assert_eq!(after_first.iter().filter(|d| **d).count(), 15);
    assert!(!after_first[0], "frame 1 stays");
    // the second one: the frames are gone, nothing else is touched
    let (present, missing) = s.merge_sources_to_delete(second).unwrap();
    assert_eq!((present.len(), missing), (0, 15));
    assert!(delete_sources_of(&mut s, second).is_err());
    assert_eq!(state(&s), after_first);
    assert!(!s.catalog.photo(first).unwrap().deleted && !s.catalog.photo(second).unwrap().deleted);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A crafted second DNG beside a real merge lists the same frames with data that does not match (other counters, other
/// frame numbers, another series' names): it finds none, whichever was imported first, and neither its delete nor the
/// real merge's touches anything it should not.
#[test]
fn a_crafted_second_merge_listing_the_same_frames_with_wrong_data_finds_none_and_changes_nothing() {
    for (tag, crafted_first) in [("after", false), ("before", true)] {
        let mut s = Session::new().with_fs();
        let dir = restore_dir(&format!("crafted-{tag}"));
        let all: Vec<u8> = (1..=16).collect();
        let frames = add_series(&mut s, &dir, "frame", 5000, 0.01, &all, None);
        let other = add_series(&mut s, &dir, "other", 9000, 0.01, &all, None);
        let mut wrong_counters = listed("frame", 5000);
        wrong_counters.iter_mut().for_each(|f| f.counter += 100);
        let mut turned = listed("frame", 5000);
        turned.iter_mut().for_each(|f| f.index = 17 - f.index);
        let mut one_wrong = listed("frame", 5000);
        one_wrong[8].counter = 1;
        let crafted: [(&str, Vec<lcc_raw::merge_provenance::SourceFrame>); 4] =
            [("crafted-1.dng", wrong_counters), ("crafted-2.dng", turned), ("crafted-3.dng", one_wrong), ("crafted-4.dng", listed("other", 5000))];
        let mut real = None;
        let mut bad = Vec::new();
        if !crafted_first {
            real = Some(import_merged_as(&mut s, &dir, "frame-01-PixelShift.dng", listed("frame", 5000)));
        }
        for (name, listing) in crafted {
            let (id, found) = import_merged_as(&mut s, &dir, name, listing);
            assert!(found.iter().all(Option::is_none), "{tag} {name}: {found:?}");
            bad.push(id);
        }
        if crafted_first {
            real = Some(import_merged_as(&mut s, &dir, "frame-01-PixelShift.dng", listed("frame", 5000)));
        }
        let (real, found) = real.unwrap();
        assert!(found.iter().all(Option::is_some), "{tag}: the real merge finds its frames");
        for id in &bad {
            assert_eq!(s.merge_sources_to_delete(*id), Some((vec![], 15)), "{tag}");
            assert!(delete_sources_of(&mut s, *id).is_err(), "{tag}");
        }
        let live = |s: &Session, set: &[(u8, lcc_catalog::PhotoId)]| set.iter().filter(|(_, p)| !s.catalog.photo(*p).unwrap().deleted).count();
        assert_eq!((live(&s, &frames), live(&s, &other)), (16, 16), "{tag}: nothing was deleted by the crafted ones");
        let r = delete_sources_of(&mut s, real).unwrap();
        assert_eq!(r["deleted"].as_u64(), Some(15), "{tag}");
        assert_eq!((live(&s, &frames), live(&s, &other)), (1, 16), "{tag}: frames 2 to 16 of the series, and only those");
        assert!(bad.iter().chain([&real]).all(|p| !s.catalog.photo(*p).unwrap().deleted), "{tag}: the merges stay");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// the frames of a merge are repaired before anything reads them (review finding F03)

/// The scene a pixel-shift series samples: a smooth gradient with a little deterministic noise, at output node `(x, y)`
/// of colour `c`, in the synthetic DNG's counts (black 256, white 16000).
fn series_scene(x: usize, y: usize, c: usize) -> u16 {
    let h =
        (x as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (y as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F) ^ (c as u64 + 1).wrapping_mul(0x1656_67B1);
    (3000 + 3 * x + 2 * y + 150 * c + (h >> 33) as usize % 21) as u16
}

/// Writes the 16 frames of a pixel-shift series of a `w × h` RGGB sensor into `dir` (named `<prefix>-NN.dng`); every
/// frame holds a hot photosite at site `hot` when it is given, +11000 counts, the same site in every frame (a sensor
/// defect). Returns their paths.
fn write_series(dir: &std::path::Path, prefix: &str, (w, h): (usize, usize), hot: Option<(usize, usize)>) -> Vec<String> {
    let cfa = lcc_raw::Cfa::bayer("RGGB").unwrap();
    lcc_merge::pixelshift::SHOT_16
        .shifts
        .iter()
        .enumerate()
        .map(|(k, &(dx, dy))| {
            let mut data: Vec<u16> =
                (0..w * h).map(|i| series_scene(2 * (i % w) + dx, 2 * (i / w) + dy, cfa.color_at(i % w, i / w) as usize)).collect();
            if let Some((x, y)) = hot {
                data[y * w + x] += 11_000;
            }
            let path = dir.join(format!("{prefix}-{:02}.dng", k + 1));
            std::fs::write(&path, crate::tests_xmp::synthetic_dng_of(w, h, "RGGB", data, None, Default::default())).unwrap();
            path.to_string_lossy().into_owned()
        })
        .collect()
}

/// The plain pixel-shift merge of the 16 files at `paths` (a job of its own: the frames need no catalog), decoded.
fn merge_series_files(paths: &[String]) -> lcc_raw::RawImage {
    use crate::merge::{MergeJob, PixelShiftFrame, PixelShiftPlan};
    let (kind, finish) = crate::merge::parse("merge.pixelShift", &json!({"method": "plain"})).unwrap();
    let job = MergeJob {
        kind,
        finish,
        sources: paths.iter().enumerate().map(|(i, p)| (lcc_catalog::PhotoId(i as u64 + 1), p.clone())).collect(),
        pixel_shift: Some(PixelShiftPlan {
            count: 16,
            frames: (1..=16)
                .map(|i| PixelShiftFrame {
                    index: i,
                    file_name: format!("f{i}.dng"),
                    captured: "2030-05-06T07:08:09".into(),
                    counter: 5000 + u32::from(i),
                })
                .collect(),
            metadata: Default::default(),
            memory_limited: false,
        }),
        preview: None,
        work_scale: None,
        album: None,
        read: std::sync::Arc::new(|p: &str| std::fs::read(p).map_err(|e| e.to_string())),
        frames: None,
        repair: Default::default(),
    };
    let out = job.run(&|_, _| true).unwrap();
    lcc_raw::decode(&out.dng).unwrap()
}

/// A sensor defect is in the same place in every frame of a Pixel Shift series, and a merge puts each frame's sample on its
/// own node of a 4 × 4 block: unrepaired, the one hot photosite is a 4 × 4 block of identical outliers in the merged DNG
/// that nothing can tell from the scene afterwards. Repaired as each frame is read, the merge is the merge of the clean
/// series (within what replacing one photosite by its neighbours' median costs), and nothing is learnt into the camera
/// body's map.
#[test]
fn a_defective_photosite_in_every_pixel_shift_frame_is_not_a_block_of_outliers_in_the_merge() {
    let _maps = crate::sensor_maps::change_generation();
    let dir = temp_dir("ps-defect");
    // (a frame this size gives the outlier pass the samples it fits its noise model to: a series is repaired by that pass across
    // its frames now, and a frame of 48 × 40 has too few for a model)
    let size = (160usize, 120usize);
    let clean = merge_series_files(&write_series(&dir, "_Zm-clean", size, None));
    // (the body of `_Zn…` files is `file:Zn`: nothing has a map for it)
    let hot = merge_series_files(&write_series(&dir, "_Zn", size, Some((20, 16))));
    let (lcc_raw::RawData::U16(a), lcc_raw::RawData::U16(b)) = (&clean.data, &hot.data) else { panic!("merged samples are 16-bit") };
    assert_eq!((clean.width, clean.height, a.len()), (hot.width, hot.height, b.len()));
    assert_eq!(clean.cpp, 3);
    // the node block of the defective site: (40..44, 32..36), in the red channel (site (20, 16) of an RGGB sensor)
    let worst = a.iter().zip(b).map(|(x, y)| i32::from(*x).abs_diff(i32::from(*y))).max().unwrap();
    let blocks = a.iter().zip(b).filter(|(x, y)| i32::from(**x).abs_diff(i32::from(**y)) > 1000).count();
    assert_eq!(blocks, 0, "{blocks} samples of the merge sit more than 1000 counts off the clean merge");
    assert!(worst < 400, "the repaired photosite costs {worst} counts against 11000 for the defect");
    assert!(crate::sensor_maps::get("file:Zn").is_none(), "a merge learns nothing into the camera body's map");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The pixel-shift merge job over the files at `paths`, as [`merge_series_files`] runs it, its result or its refusal, and how
/// many files it read.
fn run_series_files(paths: &[String]) -> (std::result::Result<crate::merge::MergeOutput, String>, usize) {
    use crate::merge::{MergeJob, PixelShiftFrame, PixelShiftPlan};
    let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (kind, finish) = crate::merge::parse("merge.pixelShift", &json!({"method": "plain"})).unwrap();
    let job = MergeJob {
        kind,
        finish,
        sources: paths.iter().enumerate().map(|(i, p)| (lcc_catalog::PhotoId(i as u64 + 1), p.clone())).collect(),
        pixel_shift: Some(PixelShiftPlan {
            count: 16,
            frames: (1..=16)
                .map(|i| PixelShiftFrame {
                    index: i,
                    file_name: format!("f{i}.dng"),
                    captured: "2030-05-06T07:08:09".into(),
                    counter: 5000 + u32::from(i),
                })
                .collect(),
            metadata: Default::default(),
            memory_limited: false,
        }),
        preview: None,
        work_scale: None,
        album: None,
        read: {
            let reads = reads.clone();
            std::sync::Arc::new(move |p: &str| {
                reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                std::fs::read(p).map_err(|e| e.to_string())
            })
        },
        frames: None,
        repair: Default::default(),
    };
    let got = job.run(&|_, _| true);
    (got, reads.load(std::sync::atomic::Ordering::Relaxed))
}

/// A pixel-shift merge carries frame 01's opcode list into its DNG, so a frame 01 whose list the reader could not read whole
/// (past the cap of 4096 opcodes, or truncated) is refused, before the merge is spent, with the message that says the list
/// is damaged or too long and that the original is untouched; the boundary is the first opcode not read (4096 is merged, and
/// carried whole, 4097 is not). The frames and the folder are as they were, and a damaged frame that is not frame 01 is
/// not a reason (its list is not carried).
#[test]
fn a_pixel_shift_merge_is_refused_when_frame_01s_opcode_list_was_not_read_whole() {
    let dir = temp_dir("ps-unread");
    let size = (48usize, 40usize);
    let paths = write_series(&dir, "_Zu", size, None);
    let frame1 = std::fs::read(&paths[0]).unwrap();
    let listing = |dir: &std::path::Path| {
        let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap())
            .map(|e| (e.file_name().to_string_lossy().to_string(), std::fs::read(e.path()).unwrap()))
            .collect();
        v.sort();
        v
    };
    for (what, ops, declared, unread) in
        [("4096, the most a list reads", 4096, None, 0usize), ("4097, one past it", 4097, None, 1), ("a truncated list", 2, Some(9u32), 7)]
    {
        std::fs::write(&paths[0], crate::tests_xmp::with_opcode_list3(&frame1, ops, declared)).unwrap();
        let before = listing(&dir);
        let (got, reads) = run_series_files(&paths);
        assert_eq!(before, listing(&dir), "{what}: no file written, none touched");
        if unread == 0 {
            assert!(reads >= 16, "{what}: every frame was read to merge: {reads}");
            let out = got.unwrap_or_else(|e| panic!("{what}: {e}"));
            let merged = lcc_raw::decode(&out.dng).unwrap();
            assert_eq!((merged.opcodes.list3.len(), merged.opcodes.unread), (ops, 0), "{what}: the list is carried whole");
        } else {
            let e = got.err().unwrap_or_else(|| panic!("{what}: written"));
            assert!(e.starts_with(&format!("{}: ", paths[0])), "{what}: names frame 01: {e}");
            assert!(e.contains(&format!("{unread} of its opcodes could not be read, so a copy would silently lose them")), "{what}: {e}");
            assert!(e.contains("original file is untouched"), "{what}: {e}");
            assert_eq!(reads, 1, "{what}: refused after frame 01, before the other fifteen are read and merged");
        }
    }
    // a frame that is not the first has its list cut: nothing of it is carried, so the merge goes on
    std::fs::write(&paths[0], &frame1).unwrap();
    let other = std::fs::read(&paths[5]).unwrap();
    std::fs::write(&paths[5], crate::tests_xmp::with_opcode_list3(&other, 4097, None)).unwrap();
    assert!(run_series_files(&paths).0.is_ok(), "only frame 01's opcodes are carried");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A selected collapsed stack stands for all its photos in a merge, as for ratings and labels; an expanded
/// stack, a lone photo and explicit `ids` are taken as they are.
#[test]
fn a_collapsed_stack_stands_for_its_photos_in_a_merge() {
    let mut s = Session::new();
    let mut ids = Vec::new();
    for i in 0..4 {
        let id = s.catalog.alloc_photo_id();
        let path = format!("stacked-{i}.dng");
        let photo =
            lcc_catalog::Photo::new(id, lcc_catalog::Source::File { path: path.clone() }, &path, "DNG", 65_535, 65_535, "2026-12-06T00:00:00Z");
        s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        ids.push(id);
    }
    s.media.file_bytes = Some(std::sync::Arc::new(|_| Err("source reader should not be called".into())));
    let nums = |v: Vec<lcc_catalog::PhotoId>| v.into_iter().map(|p| p.0).collect::<Vec<_>>();
    let [a, b, c, d] = [ids[0], ids[1], ids[2], ids[3]];
    let group = |s: &mut Session, top: lcc_catalog::PhotoId, rest: &[lcc_catalog::PhotoId], collapsed: bool| {
        let op = s.catalog.group_ops(top, rest, collapsed).unwrap();
        s.catalog.apply(op).unwrap();
    };
    group(&mut s, a, &[b, c], true);

    // the stack alone: its three photos, and the merge runs on them (it is refused for its size, not for the count)
    s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
    assert_eq!(nums(s.mark_targets(&json!({})).unwrap()), nums(vec![a, b, c]));
    assert_eq!(s.selected_with_stacks().len(), 3);
    let error = s.execute("merge.hdr", &json!({})).unwrap_err().to_string();
    assert!(error.to_lowercase().contains("memory budget"), "{error}");

    // with another photo: each photo once
    s.execute("library.select", &json!({"ids": [d.0, a.0]})).unwrap();
    assert_eq!(nums(s.mark_targets(&json!({})).unwrap()), nums(vec![d, a, b, c]));

    // explicit ids are used as given
    assert_eq!(nums(s.mark_targets(&json!({"ids": [a.0]})).unwrap()), vec![a.0]);
    assert_eq!(nums(s.mark_targets(&json!({"id": a.0})).unwrap()), vec![a.0]);

    // a lone photo that is in no stack is still one photo, and an expanded stack stands for nothing but its selection
    s.execute("library.select", &json!({"ids": [d.0]})).unwrap();
    assert_eq!(s.selected_with_stacks().len(), 1);
    s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
    s.execute("stack.toggle", &json!({})).unwrap();
    s.execute("library.select", &json!({"ids": [a.0, b.0]})).unwrap();
    assert_eq!(nums(s.mark_targets(&json!({})).unwrap()), nums(vec![a, b]));
}

/// Issue #2237: an HDR panorama's bracket size (`bracket = 0`) is found from the photos' EXIF even when the camera
/// metered each position again (aperture priority, auto ISO: a Sony a6400's brackets), from the exposure compensation
/// auto-exposure bracketing writes, and not from a burst at one exposure or from unreadable values.
#[test]
fn hdr_panorama_bracket_size_is_found_from_exif() {
    use crate::merge::{BracketExposure, detect_bracket};
    let ev = |v: &[f64]| v.iter().map(|&e| BracketExposure { ev: Some(e), bias: None }).collect::<Vec<_>>();
    let bias = |v: &[f64]| v.iter().map(|&b| BracketExposure { ev: None, bias: Some(b) }).collect::<Vec<_>>();
    // manual exposure: the same exposures at each position
    assert_eq!(detect_bracket(&ev(&[0.0, -2.0, 2.0, 0.0, -2.0, 2.0, 0.0, -2.0, 2.0])), Some(3));
    // aperture priority at f/8, ISO 100, a Sony-order 0/−1/+1 bracket: each position metered again, nominal speeds
    let shutter = |t: &[f64]| {
        t.iter()
            .map(|&t| {
                let m = lcc_meta::Metadata {
                    exposure_time: Some(t),
                    f_number: Some(8.0),
                    iso: Some(100),
                    exposure_bias: Some(0.0),
                    ..Default::default()
                };
                BracketExposure::of(&m)
            })
            .collect::<Vec<_>>()
    };
    let drifting = shutter(&[1.0 / 250.0, 1.0 / 500.0, 1.0 / 125.0, 1.0 / 100.0, 1.0 / 200.0, 1.0 / 50.0, 1.0 / 160.0, 1.0 / 320.0, 1.0 / 80.0]);
    assert_eq!(detect_bracket(&drifting), Some(3), "a re-metered bracket at each position");
    // auto ISO at one shutter speed, 5-shot brackets ±⅔ EV, two positions
    let iso = |i: &[u32]| {
        i.iter()
            .map(|&iso| {
                BracketExposure::of(&lcc_meta::Metadata {
                    exposure_time: Some(1.0 / 125.0),
                    f_number: Some(5.6),
                    iso: Some(iso),
                    ..Default::default()
                })
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(detect_bracket(&iso(&[400, 250, 640, 160, 1000, 800, 500, 1250, 320, 2000])), Some(5));
    // the exposure compensation auto-exposure bracketing writes, with the exposures unreadable
    assert_eq!(detect_bracket(&bias(&[0.0, -1.0, 1.0, 0.0, -1.0, 1.0])), Some(3));
    let mut mixed = bias(&[0.0, -0.7, 0.7, 0.0, -0.7, 0.7, 0.0, -0.7, 0.7, 0.0, -0.7, 0.7]);
    mixed[4].ev = Some(3.0);
    assert_eq!(detect_bracket(&mixed), Some(3));

    // not brackets: a burst at one exposure, one position only, a run that steps differently, nothing to read
    assert_eq!(detect_bracket(&ev(&[5.0; 6])), None);
    assert_eq!(detect_bracket(&bias(&[0.0; 6])), None);
    assert_eq!(detect_bracket(&ev(&[0.0, -2.0, 2.0])), None);
    assert_eq!(detect_bracket(&ev(&[0.0, -2.0, 2.0, 0.0, 2.0, -2.0])), None);
    assert_eq!(detect_bracket(&[BracketExposure::default(); 6]), None);
    assert_eq!(detect_bracket(&[]), None);
    // hostile values never panic and never count
    let hostile = lcc_meta::Metadata {
        exposure_time: Some(f64::NAN),
        f_number: Some(f64::INFINITY),
        iso: Some(0),
        exposure_bias: Some(f64::NAN),
        ..Default::default()
    };
    assert_eq!(BracketExposure::of(&hostile), BracketExposure::default());
    for v in [f64::MAX, f64::MIN, f64::MIN_POSITIVE, 0.0] {
        let _ = detect_bracket(&ev(&[v, -v, v, -v]));
        let _ = detect_bracket(&bias(&[v, 0.0, v, 0.0, v, 0.0]));
    }
}

/// Issue #2237: an HDR panorama merges its photos in shooting order whatever order they were picked in (its brackets
/// are runs of consecutive shots), and when the bracket size cannot be found it says where to set it.
#[test]
fn hdr_panorama_orders_its_photos_and_explains_an_unknown_bracket() {
    let mut s = Session::new();
    let times = ["2026-10-16T10:00:04", "2026-10-16T10:00:00", "2026-10-16T10:00:00", "2026-10-16T10:00:04"];
    let mut ids = Vec::new();
    for (i, t) in times.iter().enumerate() {
        let id = s.catalog.alloc_photo_id();
        let path = format!("DSC0{}.ARW", [3, 1, 2, 4][i]);
        let mut photo = lcc_catalog::Photo::new(id, lcc_catalog::Source::File { path: path.clone() }, &path, "ARW", 64, 48, "2026-10-16T00:00:00Z");
        photo.captured = Some(t.to_string());
        s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        ids.push(id);
    }
    let (kind, finish) = crate::merge::parse("merge.hdrPanorama", &json!({})).unwrap();
    let job = s.plan_merge(kind, finish, &ids, true).unwrap();
    let names: Vec<&str> = job.sources.iter().map(|(_, p)| p.as_str()).collect();
    assert_eq!(names, ["DSC01.ARW", "DSC02.ARW", "DSC03.ARW", "DSC04.ARW"]);

    s.media.file_bytes = Some(std::sync::Arc::new(|_| Ok(b"not a photo".to_vec())));
    let ids: Vec<u64> = ids.iter().map(|i| i.0).collect();
    let e = s.execute("merge.hdrPanorama", &json!({"ids": ids, "preview": true})).unwrap_err().to_string();
    assert!(e.contains(crate::merge::BRACKET_NOT_DETECTED), "{e}");
    assert!(e.contains("Photos per bracket"), "{e}");
}

/// A focus stack reads its small versions [`lcc_merge::focus::PARALLEL_LOADS`] at a time, each perhaps a whole
/// decode: the memory estimate holds that many decoders, for a full-size merge and a preview.
#[test]
fn the_focus_stack_estimate_holds_its_parallel_decodes() {
    use crate::merge::{DECODE_WORKING_BYTES_PER_PIXEL, MergeKind, PREVIEW_EDGE, estimate_merge_working_bytes};
    let kind = MergeKind::FocusStack { focus: lcc_merge::FocusOptions::default() };
    let photo = (6000u32, 4000u32);
    let decodes = lcc_merge::focus::PARALLEL_LOADS * DECODE_WORKING_BYTES_PER_PIXEL * (6000 * 4000);
    assert!(estimate_merge_working_bytes(&kind, &[photo; 12], None).unwrap() >= decodes);
    let threads = lcc_merge::focus::PARALLEL_LOADS.min(rayon::current_num_threads());
    let decodes = threads * DECODE_WORKING_BYTES_PER_PIXEL * (6000 * 4000);
    assert!(estimate_merge_working_bytes(&kind, &[photo; 12], Some(PREVIEW_EDGE)).unwrap() >= decodes);
}

/// A FIFO in place of a frame is refused as unreadable, not waited on.
#[cfg(unix)]
#[test]
fn a_fifo_as_a_pixel_shift_frame_is_refused() {
    let dir = lcc_testkit::TempDir::new("lc-fifo-frame");
    let fifo = dir.join("pipe.nef");
    if !lcc_testkit::make_fifo(&fifo) {
        lcc_testkit::skip!(System, "mkfifo is not available");
        return;
    }
    let path = fifo.to_string_lossy().into_owned();
    let refused = lcc_testkit::within(20, move || {
        let mut s = Session::new();
        let id = s.catalog.alloc_photo_id();
        s.plan_pixel_shift_checked(&[(id, path)]).map(|_| ())
    })
    .expect("a FIFO must not be opened");
    assert!(matches!(refused, Err(crate::merge::PixelShiftRefusal::Unreadable { .. })));
}
