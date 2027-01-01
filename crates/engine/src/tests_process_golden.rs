//! The golden set of processes V1 to V9: every photo of the CC0 raw corpus and a few procedural scenes, rendered
//! under each frozen process with the import defaults, a busy edit, a 16-bit ProPhoto export and an HDR edit (and a raw's
//! full-size, demosaiced decode with the import defaults), must
//! keep the exact pixels they had when the hashes were recorded (on main at Clyde's V8, before process V17 was
//! stacked on it). A newer process may change anything; an older one never changes a saved photo's look.
//!
//! Nine procedural V8 hashes (the edit, 16-bit and HDR renders of three scenes; V1 to V7 and the plain renders are as
//! recorded) were re-recorded when CF staging was merged: V8's dithered output flips a few pixels' rounding on the
//! joint colour NR changes that came with staging (FIXREV-D50 / D52 / D55 in `nrc_joint`).
//!
//! The hashes are per platform (`tests/data/process-golden/<os>-<arch>.json`: the maths libraries round the last
//! bit differently), so a platform without a file skips. The corpus part runs on the raws with
//! recorded hashes that are there ([`lcc_testkit::corpus`]); the scenes always run where there are hashes.
//! Record (only on the commit the set is frozen at): `<PREFIX>_PROCESS_GOLDEN_WRITE=1 cargo test -p lcc-engine
//! --lib process_golden -- --ignored --nocapture`, with the corpus present.

use crate::media::LoadOptions;
use lcc_develop::{DevelopSettings, Hdr, Process};
use lcc_pipeline::{OutputDepth, OutputSpace, RenderRequest, SourceInfo};
use lcc_raster::Rgb32f;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Long edge of every render (and of the raw decodes, which bin to it).
const EDGE: usize = 512;
/// A decode limit above every raw's size: the full-size, demosaiced decode of an export.
const FULL: usize = 1 << 20;

/// The frozen processes.
fn frozen() -> Vec<Process> {
    Process::ALL.into_iter().filter(|p| p.version().0 <= 8).collect()
}

fn fnv(h: &mut u64, bytes: &[u8]) {
    for b in bytes {
        *h ^= u64::from(*b);
        *h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
}

fn golden_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/process-golden").join(format!("{}-{}.json", std::env::consts::OS, std::env::consts::ARCH))
}

/// The edits every picture is rendered with, as (name, settings, request).
fn variants(base: &DevelopSettings) -> Vec<(&'static str, DevelopSettings, RenderRequest)> {
    let fit = RenderRequest::fit(EDGE, EDGE);
    let mut edit = base.clone();
    (edit.light.exposure, edit.light.contrast, edit.light.highlights, edit.light.shadows) = (0.7, 20.0, -60.0, 55.0);
    (edit.light.whites, edit.light.blacks) = (25.0, -15.0);
    (edit.effects.clarity, edit.effects.texture, edit.effects.dehaze) = (20.0, 15.0, 10.0);
    (edit.color.vibrance, edit.color.saturation) = (25.0, -10.0);
    (edit.detail.nr_luminance, edit.detail.nr_color, edit.detail.sharpen_amount) = (35.0, 40.0, 50.0);
    (edit.grain.amount, edit.grain.size, edit.grain.seed) = (20.0, 30.0, 7);
    let deep = RenderRequest { depth: OutputDepth::U16, space: OutputSpace::ProPhoto, ..fit };
    let mut hdr = edit.clone();
    // every field set: a newer process may start new HDR edits at another headroom
    hdr.hdr = Hdr { enabled: true, max_ev: 3.0, ..hdr.hdr };
    let hdr_req = RenderRequest { depth: OutputDepth::F32Hdr, ..fit };
    vec![("default", base.clone(), fit), ("edit", edit.clone(), fit), ("edit16", edit, deep), ("hdr", hdr, hdr_req)]
}

/// Hash of a render: its 8-bit picture and, when there is one, its deep picture.
fn render_hash(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest) -> String {
    let r = lcc_pipeline::render(src, info, s, req);
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    fnv(&mut h, &(r.image.width as u64).to_le_bytes());
    fnv(&mut h, &(r.image.height as u64).to_le_bytes());
    for p in &r.image.data {
        fnv(&mut h, p);
    }
    if let Some(d) = &r.deep {
        match &d.samples {
            lcc_pipeline::DeepSamples::U16(v) => v.iter().for_each(|x| fnv(&mut h, &x.to_le_bytes())),
            lcc_pipeline::DeepSamples::F32(v) => v.iter().for_each(|x| fnv(&mut h, &x.to_bits().to_le_bytes())),
        }
    }
    format!("{h:016x}")
}

/// The renders of the procedural scenes: key → hash.
fn render_scenes() -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (i, scene) in lcc_scenes::demo_library().iter().take(4).enumerate() {
        let src = scene.render_fit_serial(EDGE);
        for p in frozen() {
            let base = DevelopSettings { process: p.version(), ..DevelopSettings::default() };
            for (name, s, req) in variants(&base) {
                out.insert(format!("scene{i}|V{}|{name}", p.version().0), render_hash(&src, &SourceInfo::default(), &s, &req));
            }
        }
    }
    out
}

/// The renders of one raw: key → hash ("error: …" when it doesn't decode).
fn render_raw(file: &str, bytes: &[u8]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut decoded: Vec<(LoadOptions, Result<(Rgb32f, SourceInfo), String>)> = Vec::new();
    let mut full: Vec<(LoadOptions, Result<(Rgb32f, SourceInfo), String>)> = Vec::new();
    for p in frozen() {
        // the import defaults of a raw, then this process; the decode follows the settings as a photo's does
        let probe = DevelopSettings { process: p.version(), ..DevelopSettings::default() };
        let options = LoadOptions::of(&probe);
        if !decoded.iter().any(|(o, _)| *o == options) {
            let d = crate::files::load_bytes_with(bytes, EDGE, options.clone());
            decoded.push((options.clone(), d));
        }
        let Some((_, d)) = decoded.iter().find(|(o, _)| *o == options) else { continue };
        let (src, info) = match d {
            Ok(d) => d,
            Err(e) => {
                out.insert(format!("{file}|V{}|decode", p.version().0), format!("error: {e}"));
                continue;
            }
        };
        let mut base = DevelopSettings::for_raw(info.as_shot_temp, info.as_shot_tint);
        base.process = p.version();
        for (name, s, req) in variants(&base) {
            out.insert(format!("{file}|V{}|{name}", p.version().0), render_hash(src, info, &s, &req));
        }
        // the full-size decode an export or a 1:1 preview makes (demosaiced, not binned), rendered at EDGE
        if !full.iter().any(|(o, _)| *o == options) {
            full.push((options.clone(), crate::files::load_bytes_with(bytes, FULL, options.clone())));
        }
        let Some((_, Ok((src, info)))) = full.iter().find(|(o, _)| *o == options) else { continue };
        out.insert(format!("{file}|V{}|full", p.version().0), render_hash(src, info, &base, &RenderRequest::fit(EDGE, EDGE)));
    }
    out
}

/// Every render of the golden set: the scenes and each raw of the corpus.
fn render_set(raws: &[PathBuf]) -> BTreeMap<String, String> {
    let mut out = render_scenes();
    for path in raws {
        let file = path.file_name().unwrap().to_string_lossy();
        out.extend(render_raw(&file, &std::fs::read(path).unwrap()));
    }
    out
}

#[test]
#[ignore = "records the golden set: run on the commit it is frozen at"]
fn process_golden_record_with_the_corpus() {
    if lcc_brand::env_os("PROCESS_GOLDEN_WRITE").is_none() {
        return;
    }
    let raws = lcc_testkit::corpus::files("raw");
    assert!(!raws.is_empty() && !lcc_testkit::corpus::scoped(), "the whole corpus belongs in the golden set");
    crate::camera_profiles::install_dcps();
    let first = render_set(&raws);
    // a render that isn't the same twice can't be frozen
    let again = render_set(&raws);
    let unstable: Vec<&String> = first.keys().filter(|k| first.get(*k) != again.get(*k)).collect();
    assert!(unstable.is_empty(), "not deterministic: {unstable:?}");
    let path = golden_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_json::to_string_pretty(&first).unwrap() + "\n").unwrap();
    eprintln!("wrote {} renders to {}", first.len(), path.display());
}

/// This platform's recorded hashes, or `None` with the skip recorded.
#[track_caller]
fn golden() -> Option<BTreeMap<String, String>> {
    let Ok(text) = std::fs::read_to_string(golden_path()) else {
        lcc_testkit::skip!(Input, "no golden hashes for this platform ({})", golden_path().display());
        return None;
    };
    Some(serde_json::from_str(&text).unwrap())
}

/// The picture a golden key is a render of: a scene, or a raw's file name.
fn picture(key: &str) -> &str {
    key.split('|').next().unwrap_or(key)
}

/// Every recorded render of `name` is among `now`, with the same hash.
fn assert_unchanged(golden: &BTreeMap<String, String>, name: &str, now: &BTreeMap<String, String>) {
    let mut checked = 0usize;
    let mut changed = Vec::new();
    // a raw that didn't decode when the set was frozen may decode now (a reader fix is not a look change)
    for (key, want) in golden.iter().filter(|(k, want)| picture(k) == name && !want.starts_with("error:")) {
        checked += 1;
        match now.get(key) {
            Some(got) if got == want => {}
            got => changed.push(format!("{key}: {want} → {}", got.map_or("missing", |g| g.as_str()))),
        }
    }
    assert!(changed.is_empty(), "{} of {checked} frozen renders changed:\n{}", changed.len(), changed.join("\n"));
}

#[test]
fn processes_v1_to_v8_render_the_golden_scenes_unchanged() {
    let Some(golden) = golden() else { return };
    let now = render_scenes();
    let scenes: BTreeSet<&str> = golden.keys().map(|k| picture(k)).filter(|p| p.starts_with("scene")).collect();
    assert!(!scenes.is_empty(), "the golden set has scenes");
    for scene in scenes {
        assert_unchanged(&golden, scene, &now);
    }
}

#[test]
fn processes_v1_to_v8_render_the_golden_corpus_raws_unchanged() {
    let Some(golden) = golden() else { return };
    // (installs the bundled calibrations, and no other test empties them meanwhile)
    let _lock = crate::camera_profiles::test_library_lock();
    let raws: BTreeSet<&str> = golden.keys().map(|k| picture(k)).filter(|p| !p.starts_with("scene")).collect();
    let raws: Vec<&str> = raws.into_iter().collect();
    lcc_testkit::corpus::each_case("raw", &raws, |name, bytes, _| assert_unchanged(&golden, name, &render_raw(name, &bytes)));
}
