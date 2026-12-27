//! Pairing raws with Lightroom exports, decoding, registration and sampling.
//!
//! Sources: own design (pairing by camera model and capture time; registration in [`register`]; sampling in
//! [`sample`]).
pub(crate) mod grid;
pub(crate) mod pair;
pub(crate) mod register;
mod sample;

use crate::{Error, Result};
use grid::{Grid, fit_long, height_like, reduce_rgb};
use lcc_camdb::calibration::Editor;
use pair::{Export, ExportCheck, Pair, RawFile};
pub use pair::{baseline_problem, baseline_sliders, edited_groups, has_raw_extension};
use rayon::prelude::*;
use std::path::{Path, PathBuf};

/// A folder of exports, searched with its subfolders. A Lightroom export's look is its `crs:Look/crs:Name`, else its
/// `crs:CameraProfile`, else the name of the folder it sits in (so one root with a subfolder per profile works);
/// another editor's is always the folder.
#[derive(Clone, Debug)]
pub struct ExportSet {
    pub dir: PathBuf,
}

/// What `fit` needs about one photo's white balance.
#[derive(Clone, Debug)]
pub struct White {
    /// Camera neutral (AsShotNeutral, or 1 / multipliers), green-normalised.
    pub neutral: [f64; 3],
    /// Lightroom's temperature and tint for this export (crs:Temperature / crs:Tint), when the export carries it.
    pub lightroom_temp_tint: Option<(f64, f64)>,
    /// File's baseline exposure (EV).
    pub baseline_exposure: f64,
    /// File's `AnalogBalance`, which a camera profile keeps and which is part of how `neutral` reads as a white.
    pub analog_balance: Option<[f64; 3]>,
}

/// One colour pair: our camera RGB (black-subtracted, white = 1, not white-balanced, no matrix) and Lightroom's
/// colour at the same place as linear XYZ D50 (decoded from the export's ICC profile).
#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub camera: [f32; 3],
    pub lightroom_xyz: [f32; 3],
    /// Weight (bin balancing).
    pub weight: f32,
    /// Where the sample sits: normalised `[x, y]` (0..1, cell centre) in our developed frame (default crop, EXIF
    /// orientation), the frame the app's decode renders, so the fit can re-render the raw and read the same place.
    pub pos: [f32; 2],
}

/// The raw file's own colour tags (DNG `ColorMatrix1/2` / `ForwardMatrix1/2`, or a decoder's equivalent), the
/// fit's first choice of prior.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DngMatrices {
    /// `CalibrationIlluminant1/2` (Exif LightSource codes).
    pub illuminant: [u16; 2],
    pub color_matrix: [Option<lcc_color::Mat3>; 2],
    pub forward_matrix: [Option<lcc_color::Mat3>; 2],
}

/// One raw paired with one export of one look.
#[derive(Clone, Debug)]
pub struct PhotoSamples {
    /// Stable anonymous id within this run (index), never a file name.
    pub photo: usize,
    /// The export's look (see [`ExportSet`]), e.g. "Adobe Standard".
    pub look: String,
    pub make: String,
    pub model: String,
    pub white: White,
    pub samples: Vec<Sample>,
    /// Held out for validation (not fitted on).
    pub held_out: bool,
    /// Path of the raw (local only: report and closed loop; never written to the calibration).
    pub raw_path: PathBuf,
    /// Path of the export (local only).
    pub export_path: PathBuf,
    /// The raw's own colour matrices, when it has any.
    pub dng: Option<DngMatrices>,
    /// One of this tool's probe DNGs ([`crate::probe`]): a chart with colour matrices, not a converted photo.
    pub probe: bool,
    /// The raw's lens (Exif `LensModel`), when it names one.
    pub lens: Option<String>,
}

/// Options for collecting.
#[derive(Clone, Debug)]
pub struct CollectOptions {
    /// Long edge of the sampling proxies (default 256).
    pub proxy: usize,
    /// Share of photos held out (default 0.2).
    pub hold_out: f64,
    /// Cap of samples per photo (default 3000).
    pub per_photo: usize,
    /// The editor the exports are from: only Lightroom's can be checked to be at the baseline preset.
    pub editor: Editor,
}

impl Default for CollectOptions {
    fn default() -> Self {
        CollectOptions { proxy: 256, hold_out: 0.2, per_photo: 3000, editor: Editor::Lightroom }
    }
}

/// What collection did, for the console (counts and reasons, never file contents).
#[derive(Clone, Debug, Default)]
pub struct CollectReport {
    pub paired: usize,
    /// (file name, why skipped): printed locally only.
    pub skipped: Vec<(String, String)>,
}

/// Largest file read (bytes): a raw or a 16-bit full-size TIFF stays well below this.
const MAX_FILE: u64 = 2 << 30;
/// Weakest registration accepted (normalised cross-correlation of high-pass log luminance).
const MIN_SCORE: f32 = 0.35;
/// Largest aspect-ratio mismatch between our develop and the export.
const MAX_ASPECT: f64 = 0.03;

pub(crate) fn read_file(p: &Path) -> std::result::Result<Vec<u8>, String> {
    lcc_readcap::read(p, MAX_FILE).map_err(|e| format!("cannot read: {e}"))
}

/// An image file (an export or a render) decoded, box-reduced to no less than `edge`, and oriented, with the matrix
/// from its linear colour to XYZ D50.
pub(crate) fn decode_image(bytes: &[u8], edge: u32) -> std::result::Result<(lcc_raster::Rgb32f, lcc_color::Mat3), lcc_codecs::Error> {
    let d = lcc_codecs::decode(bytes, lcc_codecs::DecodeOptions::fit(edge, edge))?;
    let m = d.space.to_xyz_d50;
    Ok((d.image.into_oriented(lcc_raw::Orientation::from_exif(d.orientation)), m))
}

pub(crate) fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string())
}

/// Our side of one raw at the registration grid: camera RGB, per-cell max channel, white.
struct Ours {
    cam: Grid<[f32; 3]>,
    cam_max: Grid<f32>,
    white: White,
    make: String,
    model: String,
    lens: Option<String>,
    dng: Option<DngMatrices>,
}

/// Decode, develop (camera RGB, no white balance, no matrix), orient and reduce a raw to long edge `reg`.
fn develop_ours(path: &Path, reg: usize) -> std::result::Result<Ours, String> {
    let bytes = read_file(path)?;
    let mut raw = lcc_raw::decode(&bytes).map_err(|e| format!("raw decode failed: {e}"))?;
    // the raw's own lens corrections, as far as the app applies them to the file by default
    if !crate::fit::real::lens_applied_by_default(path, &bytes, &raw) {
        raw.opcodes.list3.retain(|op| !op.is_lens_correction());
    }
    drop(bytes);
    let long = raw.width.max(raw.height);
    // bin to about twice the registration grid (fast), else demosaic
    let k = ((long / reg.saturating_mul(2).max(1)) & !1).max(2);
    let img = match raw.develop_binned(k, 1.0) {
        Ok(Some(img)) => img,
        _ => raw.develop(lcc_raw::Method::Bilinear).map_err(|e| format!("raw develop failed: {e}"))?,
    };
    let img = img.into_oriented(raw.orientation);
    if img.width < 16 || img.height < 16 {
        return Err("raw too small".into());
    }
    let src = Grid { w: img.width, h: img.height, data: img.data };
    let (w, h) = fit_long(src.w, src.h, reg);
    let (cam, cam_max) = reduce_rgb(&src, w, h, |p| p[0].max(p[1]).max(p[2]));
    let white = white_of(&raw.color, raw.wb_multipliers);
    let m = &raw.metadata;
    let c = &raw.color;
    let dng = c.color_matrix.iter().any(Option::is_some).then_some(DngMatrices {
        illuminant: c.illuminant,
        color_matrix: c.color_matrix,
        forward_matrix: c.forward_matrix,
    });
    Ok(Ours {
        dng,
        cam,
        cam_max,
        white,
        make: m.make.clone().unwrap_or_default().trim().to_string(),
        model: m.model.clone().unwrap_or_default().trim().to_string(),
        lens: m.lens_model.as_deref().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string),
    })
}

/// The camera neutral, green-normalised: `AsShotNeutral`, else 1 / vendor multipliers, else the neutral of the
/// as-shot white.
fn white_of(c: &lcc_raw::ColorData, wb: Option<[f32; 3]>) -> White {
    let norm =
        |n: [f64; 3]| -> Option<[f64; 3]> { (n.iter().all(|v| v.is_finite() && *v > 0.0) && n[1] > 0.0).then(|| [n[0] / n[1], 1.0, n[2] / n[1]]) };
    let neutral = c
        .as_shot_neutral
        .and_then(norm)
        .or_else(|| wb.and_then(|m| norm([1.0 / m[0] as f64, 1.0 / m[1] as f64, 1.0 / m[2] as f64])))
        .or_else(|| norm(lcc_raw::color::camera_neutral(c, lcc_raw::color::as_shot_white_of(c, wb))))
        .unwrap_or([1.0; 3]);
    let be = if c.baseline_exposure.is_finite() { c.baseline_exposure } else { 0.0 };
    let analog_balance = c.analog_balance.filter(|a| a.iter().all(|v| v.is_finite() && *v > 0.0));
    White { neutral, lightroom_temp_tint: None, baseline_exposure: be, analog_balance }
}

/// Decode an export to linear XYZ D50, oriented, reduced to width `w`, with each cell's largest linear value in any
/// channel of the export's own colour space (1 = clipped). `h` is our render's height, whose shape it must have.
fn decode_theirs(path: &Path, w: usize, h: usize) -> std::result::Result<(Grid<[f32; 3]>, Grid<f32>), String> {
    let bytes = read_file(path)?;
    let box_edge = u32::try_from(w.saturating_mul(4)).unwrap_or(u32::MAX);
    let (img, m) = decode_image(&bytes, box_edge).map_err(|e| format!("export decode failed: {e}"))?;
    drop(bytes);
    if img.width < 16 || img.height < 16 {
        return Err("export too small".into());
    }
    let src = Grid { w: img.width, h: img.height, data: img.data };
    let Some(got) = height_like(src.w, src.h, w, h, MAX_ASPECT) else {
        return Err(format!(
            "aspect ratio differs from the raw ({:.3} vs {:.3}): cropped or rotated export?",
            src.w as f64 / src.h as f64,
            w as f64 / h.max(1) as f64
        ));
    };
    let (linear, max) = reduce_rgb(&src, w, got, |p| p[0].max(p[1]).max(p[2]));
    Ok((linear.map(|p| m.apply_f32(p)), max))
}

/// Register and sample one export against our develop.
fn pair_samples(ours: &Ours, export: &Path, per_photo: usize) -> std::result::Result<Vec<Sample>, String> {
    let (theirs, theirs_max) = decode_theirs(export, ours.cam.w, ours.cam.h)?;
    let la = register::feature(&ours.cam.map(|p| 0.25 * p[0] + 0.5 * p[1] + 0.25 * p[2]));
    let lb = register::feature(&theirs.map(|p| p[1]));
    let t = register::register(&la, &lb, 0.04, 0.04);
    if t.score < MIN_SCORE {
        return Err(format!("could not register the export with the raw (correlation {:.2})", t.score));
    }
    let s = sample::sample(&ours.cam, &ours.cam_max, &theirs, &theirs_max, &t, per_photo);
    if s.is_empty() {
        return Err("no usable colour samples (all clipped, black or textured)".into());
    }
    Ok(s)
}

/// One export per look of a raw's pairs, so a photo exported twice (TIFF and JPEG) does not count twice: the TIFF,
/// else the first by path. The others go in `skipped`.
fn one_per_look<'a>(mut mine: Vec<&'a Pair>, exports: &[Export], skipped: &mut Vec<(String, String)>) -> Vec<&'a Pair> {
    let tiff = |p: &Path| p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("tif") || e.eq_ignore_ascii_case("tiff"));
    mine.sort_by_key(|p| exports.get(p.export).map(|e| (!tiff(&e.path), e.path.clone())));
    let mut looks: Vec<&str> = Vec::new();
    mine.retain(|p| {
        let Some(e) = exports.get(p.export) else { return false };
        let look = e.look.trim();
        if looks.contains(&look) {
            skipped.push((file_name(&e.path), format!("the raw already has an export with the look {look:?}")));
            return false;
        }
        looks.push(look);
        true
    });
    mine
}

/// Exactly one camera model among `models` (make + model), else an error naming them.
fn single_model(models: &[(String, String)]) -> Result<()> {
    let mut seen: Vec<String> = models.iter().map(|(mk, md)| format!("{mk} {md}").trim().to_string()).collect();
    seen.sort_by_key(|a| a.to_lowercase());
    seen.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    if seen.len() > 1 {
        return Err(Error(format!("one camera model per run, found {}: {}", seen.len(), seen.join(", "))));
    }
    Ok(())
}

/// The raws among `raws` that a probe manifest in their folder lists as one of its files.
fn probe_files<'a>(raws: impl Iterator<Item = &'a Path>) -> std::collections::BTreeSet<PathBuf> {
    let mut folders: std::collections::BTreeMap<&Path, Vec<String>> = std::collections::BTreeMap::new();
    raws.filter(|p| {
        let Some(dir) = p.parent() else { return false };
        let stems = folders
            .entry(dir)
            .or_insert_with(|| crate::probe::read_manifest(dir).map_or_else(|_| Vec::new(), |m| m.files.into_iter().map(|f| f.stem).collect()));
        p.file_stem().and_then(|s| s.to_str()).is_some_and(|s| stems.iter().any(|x| x.eq_ignore_ascii_case(s)))
    })
    .map(Path::to_path_buf)
    .collect()
}

/// Hold out every `round(1 / share)`-th raw (by capture time), never all of them.
fn held_out(order: usize, n: usize, share: f64) -> bool {
    if !(share.is_finite() && share > 0.0) || n < 2 {
        return false;
    }
    let every = ((1.0 / share.min(0.5)).round() as usize).max(2);
    order % every == every - 1
}

/// Raws paired with exports of them (same camera model and capture time, else file name), without decoding:
/// `(raw, export)` paths. `baseline` refuses exports that are not at the baseline preset. Errors only when
/// nothing pairs; the second value lists what was skipped and why.
pub fn pair_files(raws: &[PathBuf], exports: &[ExportSet], baseline: bool) -> Result<(Vec<(PathBuf, PathBuf)>, Vec<(String, String)>)> {
    let mut skipped = Vec::new();
    let raw_files: Vec<RawFile> = pair::raw_files(raws, &mut skipped);
    if raw_files.is_empty() {
        return Err(Error("no raw files found".into()));
    }
    let check = if baseline { ExportCheck::LightroomBaseline } else { ExportCheck::Any };
    let export_files: Vec<Export> = pair::export_files_with(exports, check, &mut skipped);
    if export_files.is_empty() {
        return Err(Error("no usable exports found (TIFF or JPEG)".into()));
    }
    let pairs = pair::pair(&raw_files, &export_files, &mut skipped);
    let out: Vec<(PathBuf, PathBuf)> =
        pairs.iter().filter_map(|p| Some((raw_files.get(p.raw)?.path.clone(), export_files.get(p.export)?.path.clone()))).collect();
    if out.is_empty() {
        return Err(Error("no export could be matched to a raw (same camera model and capture time, or file name)".into()));
    }
    Ok((out, skipped))
}

/// Pair, decode, register and sample. Errors only when nothing usable is found.
pub fn collect(raws: &[PathBuf], exports: &[ExportSet], opts: &CollectOptions) -> Result<(Vec<PhotoSamples>, CollectReport)> {
    let proxy = opts.proxy.clamp(32, 2048);
    let reg = proxy * 2;
    let per_photo = opts.per_photo.clamp(1, 1_000_000);
    let mut report = CollectReport::default();

    let raw_files: Vec<RawFile> = pair::raw_files(raws, &mut report.skipped);
    if raw_files.is_empty() {
        return Err(Error("no raw files found".into()));
    }
    let check = if opts.editor == Editor::Lightroom { ExportCheck::LightroomBaseline } else { ExportCheck::OtherEditor };
    let export_files: Vec<Export> = pair::export_files_with(exports, check, &mut report.skipped);
    if export_files.is_empty() {
        return Err(Error("no usable exports found (16-bit TIFF or JPEG, at the baseline preset)".into()));
    }
    let pairs: Vec<Pair> = pair::pair(&raw_files, &export_files, &mut report.skipped);
    if pairs.is_empty() {
        return Err(Error("no export could be matched to a raw (same camera model and capture time, or file name)".into()));
    }
    // one model per run, over the raws that were paired
    let mut used: Vec<usize> = pairs.iter().map(|p| p.raw).collect();
    used.sort_unstable();
    used.dedup();
    single_model(&used.iter().filter_map(|&i| raw_files.get(i)).map(|r| (r.make.clone(), r.model.clone())).collect::<Vec<_>>())?;

    // hold-out order: capture time, then path
    let mut order = used.clone();
    order.sort_by(|a, b| {
        let (ra, rb) = (raw_files.get(*a), raw_files.get(*b));
        ra.map(|r| (r.time_key, &r.path)).cmp(&rb.map(|r| (r.time_key, &r.path)))
    });
    let n_raws = order.len();
    let probes = probe_files(used.iter().filter_map(|&i| raw_files.get(i)).map(|r| r.path.as_path()));

    let results: Vec<(Vec<PhotoSamples>, Vec<(String, String)>)> = order
        .par_iter()
        .enumerate()
        .map(|(rank, &ri)| {
            let mut out = Vec::new();
            let mut skipped = Vec::new();
            let Some(rf) = raw_files.get(ri) else { return (out, skipped) };
            let mine = one_per_look(pairs.iter().filter(|p| p.raw == ri).collect(), &export_files, &mut skipped);
            let ours = match develop_ours(&rf.path, reg) {
                Ok(o) => o,
                Err(e) => {
                    skipped.push((file_name(&rf.path), e));
                    return (out, skipped);
                }
            };
            for p in mine {
                let Some(ex) = export_files.get(p.export) else { continue };
                match pair_samples(&ours, &ex.path, per_photo) {
                    Ok(samples) => out.push(PhotoSamples {
                        photo: ri,
                        look: ex.look.clone(),
                        make: if ours.make.is_empty() { rf.make.clone() } else { ours.make.clone() },
                        model: if ours.model.is_empty() { rf.model.clone() } else { ours.model.clone() },
                        white: White { lightroom_temp_tint: ex.temp_tint, ..ours.white.clone() },
                        samples,
                        held_out: held_out(rank, n_raws, opts.hold_out),
                        raw_path: rf.path.clone(),
                        export_path: ex.path.clone(),
                        dng: ours.dng,
                        probe: probes.contains(&rf.path),
                        lens: ours.lens.clone(),
                    }),
                    Err(e) => skipped.push((file_name(&ex.path), e)),
                }
            }
            (out, skipped)
        })
        .collect();
    let mut photos = Vec::new();
    for (p, s) in results {
        photos.extend(p);
        report.skipped.extend(s);
    }
    report.paired = photos.len();
    if photos.is_empty() {
        let why = report.skipped.first().map(|(f, w)| format!(" (first: {f}: {w})")).unwrap_or_default();
        return Err(Error(format!("no usable raw/export pairs{why}")));
    }
    // a run with only held-out photos fits nothing: train on them all instead
    if photos.iter().all(|p| p.held_out) {
        for p in &mut photos {
            p.held_out = false;
        }
    }
    Ok((photos, report))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("colourfit-dataset-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn empty_dirs_are_errors() {
        let d = scratch("empty");
        let r = collect(std::slice::from_ref(&d), &[ExportSet { dir: d.clone() }], &CollectOptions::default());
        assert!(r.is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn corrupt_files_are_skipped_not_panics() {
        let d = scratch("corrupt");
        let raws = d.join("raws");
        let ex = d.join("Adobe Color");
        std::fs::create_dir_all(&raws).unwrap();
        std::fs::create_dir_all(&ex).unwrap();
        std::fs::write(raws.join("IMG_0001.CR2"), b"II*\0garbage").unwrap();
        std::fs::write(raws.join("IMG_0002.NEF"), []).unwrap();
        std::fs::write(ex.join("IMG_0001.tif"), b"II*\0\x08\0\0\0\xff\xff").unwrap();
        std::fs::write(ex.join("IMG_0002.jpg"), b"\xff\xd8\xff\xe0 not a jpeg").unwrap();
        let r = collect(&[raws], &[ExportSet { dir: ex }], &CollectOptions::default());
        let Err(e) = r else { panic!("expected an error") };
        assert!(!e.0.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn mixed_models_are_an_error_naming_them() {
        let e = single_model(&[("Canon".into(), "EOS R5".into()), ("Nikon".into(), "Z 6".into()), ("canon".into(), "eos r5".into())]).unwrap_err();
        assert!(e.0.contains("EOS R5") && e.0.contains("Z 6") && e.0.contains("found 2"), "{e}");
        assert!(single_model(&[("A".into(), "B".into()), ("A".into(), "B".into())]).is_ok());
    }

    #[test]
    fn hold_out_share_is_deterministic_and_partial() {
        let n = 20;
        let held: Vec<bool> = (0..n).map(|i| held_out(i, n, 0.2)).collect();
        assert_eq!(held.iter().filter(|h| **h).count(), 4);
        assert!(!(0..1).any(|i| held_out(i, 1, 0.2)));
        assert!(!(0..10).any(|i| held_out(i, 10, 0.0)));
        assert!(!(0..10).any(|i| held_out(i, 10, f64::NAN)));
    }

    #[test]
    fn white_is_green_normalised() {
        let c = lcc_raw::ColorData { as_shot_neutral: Some([0.5, 0.8, 0.6]), ..Default::default() };
        let w = white_of(&c, None);
        assert!((w.neutral[1] - 1.0).abs() < 1e-12 && (w.neutral[0] - 0.625).abs() < 1e-12);
        let c = lcc_raw::ColorData::default();
        let w = white_of(&c, Some([2.0, 1.0, 1.5]));
        assert!((w.neutral[0] - 0.5).abs() < 1e-9);
        let w = white_of(&c, Some([0.0, f32::NAN, 1.0]));
        assert!(w.neutral.iter().all(|v| v.is_finite()));
    }
}

#[cfg(test)]
mod read_tests {
    use super::*;

    #[test]
    fn a_raw_exported_twice_with_one_look_counts_once() {
        let export = |path: &str, look: &str| Export { path: path.into(), look: look.into(), temp_tint: None, model: String::new(), time_key: None };
        let exports = [export("a.jpg", "Adobe Color"), export("a.tif", "Adobe Color"), export("b.jpg", "Adobe Standard")];
        let pairs: Vec<Pair> = (0..3).map(|export| Pair { raw: 0, export }).collect();
        let mut skipped = Vec::new();
        let kept: Vec<usize> = one_per_look(pairs.iter().collect(), &exports, &mut skipped).iter().map(|p| p.export).collect();
        assert_eq!(kept, [1, 2]);
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].0, "a.jpg");
    }

    /// A device or a pipe is not a photo: reading one could block or never end.
    #[cfg(unix)]
    #[test]
    fn only_plain_files_are_read() {
        assert!(read_file(Path::new("/dev/null")).is_err());
        assert!(read_file(Path::new("/")).is_err());
    }
}

#[cfg(test)]
mod raw_extension_tests {
    use std::path::Path;

    #[test]
    fn every_raw_the_app_imports_is_found_by_name() {
        for name in ["a.NEFX", "b.gpr", "c.ari", "d.sr2", "e.mef", "f.k25", "g.mos", "h.ORI", "i.fff"] {
            assert!(super::has_raw_extension(Path::new(name)), "{name}");
        }
        for name in ["a.jpg", "a.tif", "a.xmp", "raw", "a."] {
            assert!(!super::has_raw_extension(Path::new(name)), "{name}");
        }
    }
}

#[cfg(test)]
mod lens_tests {
    use super::*;
    use crate::testraw;

    /// Samples are read where the app's render shows them: a raw's own lens corrections are in the develop exactly
    /// when the app applies them to the raw by default (a DNG's, not an ARW's).
    #[test]
    fn samples_are_read_where_the_apps_render_shows_them() {
        let dir = lcc_testkit::TempDir::new("colourfit-lens");
        let bytes = testraw::dng([0.74, 0.74, 0.86, 0.86], vec![testraw::warp()]);
        let centres = ["a.dng", "a.arw"].map(|name| {
            let path = dir.path().join(name);
            std::fs::write(&path, &bytes).unwrap();
            let ours = develop_ours(&path, 512).map_err(|e| e.to_string()).unwrap();
            let sampled = testraw::bright_centre(ours.cam.w, ours.cam.h, |i| f64::from(ours.cam.data[i][1]));
            let shown = crate::fit::real::render(&path, "lc").unwrap();
            let rendered = testraw::bright_centre(shown.w, shown.h, |i| shown.data[i][1]);
            for c in 0..2 {
                assert!((sampled[c] - rendered[c]).abs() < 0.008, "{name}: sampled {sampled:?}, rendered {rendered:?}");
            }
            sampled
        });
        assert!(centres[0][0] - centres[1][0] > 0.02, "the DNG's warp moves the square: {centres:?}");
    }
}
