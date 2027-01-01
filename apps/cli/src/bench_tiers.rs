//! `<cli> bench-tiers FOLDER --out DIR [--browse]`: the culling tiers of raws, headless, on real files.
//!
//! Imports every raw in FOLDER in place into a fresh library under `--work` (nothing is written next to the
//! photos), or with `--browse` only browses the folder (the Import tab: photos not imported), and, for each photo:
//! - times the grid thumbnail (512 px, the loupe's first picture) the way it was made before (the whole raw
//!   decoded) and now (a CR3's coarsest wavelet levels only, `lcc_raw::decode_reduced`);
//! - renders the loupe's second picture (1600 px, `Session::better_job`) and its sharp picture (2560 px);
//! - measures how far the tiers differ in colour, brightness and framing: each picture is averaged into a 48-cell
//!   wide grid and compared cell by cell in CIELAB (ΔE 1976), so detail (what the tiers are meant to add) does not
//!   count, while a colour, tone or framing change does;
//! - checks that no view (grid cell, loupe, 1:1) would show the camera's embedded JPEG first;
//! - checks that stepping back to a photo shows its cached render (no render).
//!
//! Writes `tiers.json` and, per photo, `NAME-t1.ppm` (512), `NAME-t1-old.ppm`, `NAME-t3.ppm` (2560) under `--out`.

use std::path::{Path, PathBuf};
use std::time::Instant;

use lcc_engine::Session;
use lcc_engine::catalog::PhotoId;
use serde_json::{Value, json};

const USAGE: &str = "bench-tiers FOLDER --out DIR [--work DIR] [--files K] [--browse]";
const GRID: usize = 48;

fn ms_since(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

fn srgb_to_linear(v: f64) -> f64 {
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

/// Linear sRGB → CIELAB (D65).
fn lab(rgb: [f64; 3]) -> [f64; 3] {
    let [r, g, b] = rgb;
    let x = (0.4124 * r + 0.3576 * g + 0.1805 * b) / 0.95047;
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let z = (0.0193 * r + 0.1192 * g + 0.9505 * b) / 1.08883;
    let f = |t: f64| if t > 0.008856 { t.cbrt() } else { 7.787 * t + 16.0 / 116.0 };
    let (fx, fy, fz) = (f(x), f(y), f(z));
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

/// The picture averaged (in linear light) into a `GRID`-wide grid of cells, as CIELAB.
fn cells(img: &lcc_raster::Rgba8) -> (usize, usize, Vec<[f64; 3]>) {
    let (w, h) = (img.width.max(1), img.height.max(1));
    let gw = GRID;
    let gh = ((GRID * h) as f64 / w as f64).round().max(1.0) as usize;
    let mut sum = vec![([0f64; 3], 0usize); gw * gh];
    for y in 0..h {
        for x in 0..w {
            let Some(p) = img.data.get(y * w + x) else { continue };
            let (cx, cy) = ((x * gw / w).min(gw - 1), (y * gh / h).min(gh - 1));
            if let Some(c) = sum.get_mut(cy * gw + cx) {
                for (acc, &v) in c.0.iter_mut().zip(p.iter()) {
                    *acc += srgb_to_linear(f64::from(v) / 255.0);
                }
                c.1 += 1;
            }
        }
    }
    (gw, gh, sum.into_iter().map(|(s, n)| lab([s[0] / n.max(1) as f64, s[1] / n.max(1) as f64, s[2] / n.max(1) as f64])).collect())
}

/// Mean and 95th-percentile ΔE76 and mean ΔL* between two pictures' cells; `None` when their grids differ
/// (a different aspect ratio: framing changed).
fn compare(a: &lcc_raster::Rgba8, b: &lcc_raster::Rgba8) -> Value {
    let (aw, ah, ac) = cells(a);
    let (bw, bh, bc) = cells(b);
    if (aw, ah) != (bw, bh) {
        return json!({"framing": format!("{}x{} vs {}x{}", a.width, a.height, b.width, b.height)});
    }
    let mut de: Vec<f64> = ac.iter().zip(&bc).map(|(p, q)| ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2)).sqrt()).collect();
    let dl = ac.iter().zip(&bc).map(|(p, q)| q[0] - p[0]).sum::<f64>() / ac.len().max(1) as f64;
    let mean = de.iter().sum::<f64>() / de.len().max(1) as f64;
    de.sort_by(f64::total_cmp);
    let p95 = de.get(((de.len().saturating_sub(1)) as f64 * 0.95) as usize).copied().unwrap_or(0.0);
    json!({"meanDeltaE": (mean * 100.0).round() / 100.0, "p95DeltaE": (p95 * 100.0).round() / 100.0, "meanDeltaL": (dl * 100.0).round() / 100.0})
}

fn write_ppm(path: &Path, img: &lcc_raster::Rgba8) -> Result<(), String> {
    let mut out = format!("P6\n{} {}\n255\n", img.width, img.height).into_bytes();
    for p in &img.data {
        out.extend_from_slice(&p[..3]);
    }
    std::fs::write(path, out).map_err(|e| format!("{}: {e}", path.display()))
}

/// Render `job` from the file (no cached result, nothing kept), timed.
fn render_cold(mut job: lcc_engine::media::RenderJob) -> Result<(f64, lcc_raster::Rgba8, bool), String> {
    job.cache = None;
    job.latest = None;
    job.kept = None;
    job.view_cache = None;
    let t = Instant::now();
    let r = job.run();
    let ms = ms_since(t);
    let reduced = r.loaded.as_ref().is_some_and(|l| l.reduced);
    r.rendered.map(|x| (ms, x.image, reduced))
}

/// One photo's numbers.
struct Tiers {
    row: Value,
    camera_jpeg: bool,
    old_ms: f64,
    new_ms: f64,
    full_ms: f64,
    /// `None`: this file has no second picture between the thumbnail and the full loupe (only some raws do).
    better_ms: Option<f64>,
}

/// Times each tier of one photo and writes their pictures. Leaves the session's reduced loader unset when it fails
/// part way; the caller puts it back.
fn tier_times(s: &mut Session, id: PhotoId, name: &str, out_dir: &Path) -> Result<Tiers, String> {
    // the views' first pictures: would any be the camera JPEG (or a draft made from it)?
    let thumb = s.thumb_job(id, 512).ok_or("no thumbnail job")?;
    let grid_jpeg = s.quick_thumb_job(&thumb).is_some_and(|q| q.embedded.is_some() || q.draft.is_some());
    let loupe_jpeg = s.quick_view_job(id, 2560, true).is_some_and(|q| q.embedded.is_some() || q.draft.is_some());
    let full_jpeg = s.embedded_full_job(id, 8192).is_some();
    let reduced = s.media.reduced_loader.take();
    let old = s.thumb_job(id, 512);
    s.media.reduced_loader = reduced;
    let (t_old, img_old, _) = render_cold(old.ok_or("no thumbnail job")?)?;
    let new = s.thumb_job(id, 512).ok_or("no thumbnail job")?;
    let (t_new, img_new, used_reduced) = render_cold(new)?;
    let better = s.better_job(id, true).map(render_cold).transpose()?;
    let full = s.loupe_job(id, 2560, 2560, true).ok_or("no loupe job")?;
    let (t_full, img_full, _) = render_cold(full)?;
    write_ppm(&out_dir.join(format!("{name}-t1.ppm")), &img_new)?;
    write_ppm(&out_dir.join(format!("{name}-t1-old.ppm")), &img_old)?;
    write_ppm(&out_dir.join(format!("{name}-t3.ppm")), &img_full)?;
    if let Some((_, img, _)) = &better {
        write_ppm(&out_dir.join(format!("{name}-t2.ppm")), img)?;
    }
    let row = json!({
        "photo": name,
        "cameraJpegFirst": {"grid": grid_jpeg, "loupe": loupe_jpeg, "oneToOne": full_jpeg},
        "thumbOldMs": t_old.round(),
        "thumbNewMs": t_new.round(),
        "loupeMs": t_full.round(),
        "betterMs": better.as_ref().map(|b| b.0.round()),
        "betterReduced": better.as_ref().map(|b| b.2),
        "t2Size": better.as_ref().map(|b| [b.1.width, b.1.height]),
        "t2VsT3": better.as_ref().map(|b| compare(&b.1, &img_full)),
        "t1VsT2": better.as_ref().map(|b| compare(&img_new, &b.1)),
        "reducedDecode": used_reduced,
        "t1Size": [img_new.width, img_new.height],
        "t3Size": [img_full.width, img_full.height],
        "t1VsT3": compare(&img_new, &img_full),
        "t1OldVsT3": compare(&img_old, &img_full),
        "t1VsT1Old": compare(&img_new, &img_old),
    });
    let camera_jpeg = grid_jpeg || loupe_jpeg || full_jpeg;
    Ok(Tiers { row, camera_jpeg, old_ms: t_old, new_ms: t_new, full_ms: t_full, better_ms: better.map(|b| b.0) })
}

pub fn run(args: &[String]) -> Result<(), String> {
    let mut folder = None;
    let mut work = None;
    let mut out_dir = None;
    let mut files = usize::MAX;
    let mut browse = false;
    let mut i = 0;
    while i < args.len() {
        let Some(arg) = args.get(i) else { break };
        let value = |i: usize| args.get(i + 1).cloned().ok_or_else(|| format!("{arg} needs a value\n{USAGE}"));
        match arg.as_str() {
            "--work" => {
                work = Some(PathBuf::from(value(i)?));
                i += 1;
            }
            "--out" => {
                out_dir = Some(PathBuf::from(value(i)?));
                i += 1;
            }
            "--browse" => browse = true,
            "--files" => {
                files = value(i)?.parse().map_err(|_| "--files needs a number".to_string())?;
                i += 1;
            }
            a if a.starts_with("--") => return Err(format!("unknown option {a}\n{USAGE}")),
            a => folder = Some(PathBuf::from(a)),
        }
        i += 1;
    }
    let folder = folder.ok_or_else(|| USAGE.to_string())?;
    let out_dir = out_dir.ok_or_else(|| USAGE.to_string())?;
    std::fs::create_dir_all(&out_dir).map_err(|e| format!("{}: {e}", out_dir.display()))?;
    let work = work.unwrap_or_else(|| out_dir.join("work"));
    let lib = crate::bench_cull::fresh_dir(&work, "lib")?;
    let mut s = Session::new().with_fs().with_system_clock();
    s.open_library(&lib, false).map_err(|e| format!("{}: {e}", lib.display()))?;
    s.execute("library.xmpPreferences", &json!({"autoWrite": false})).map_err(|e| e.to_string())?;
    let mut list: Vec<String> = std::fs::read_dir(&folder)
        .map_err(|e| format!("{}: {e}", folder.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && lcc_engine::import::is_supported(p))
        .map(|p| p.display().to_string())
        .collect();
    list.sort();
    list.truncate(files);
    let ids: Vec<PhotoId> = if browse {
        // the Import tab: the folder's photos are browsed (catalogued as not imported), never imported
        s.execute("library.browse", &json!({"path": folder.display().to_string(), "subfolders": false})).map_err(|e| e.to_string())?;
        let file_name = |p: &str| Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let names: std::collections::HashSet<String> = list.iter().map(|p| file_name(p)).collect();
        let mut v: Vec<(String, PhotoId)> = s
            .catalog
            .photos()
            .filter(|p| p.local)
            .filter_map(|p| match &p.source {
                // (the browse spells the folder its own way: matched by file name)
                lcc_engine::catalog::Source::File { path } if names.contains(&file_name(path)) => Some((path.clone(), p.id)),
                _ => None,
            })
            .collect();
        v.sort();
        v.into_iter().map(|(_, id)| id).collect()
    } else {
        let r = s.execute("library.import", &json!({"paths": list, "mode": "add"})).map_err(|e| e.to_string())?;
        r.get("imported").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64).map(PhotoId).collect()
    };
    println!("{} {} photos", if browse { "browsed" } else { "imported" }, ids.len());
    let reduced = s.media.reduced_loader.clone();
    let mut rows = Vec::new();
    let mut failed = Vec::new();
    let (mut old_ms, mut new_ms, mut t2_ms, mut t3_ms) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut camera_jpeg_views = 0usize;
    for id in &ids {
        let name = match s.catalog.photo(*id).map(|p| p.source.clone()) {
            Some(lcc_engine::catalog::Source::File { path }) => {
                Path::new(&path).file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
            }
            _ => continue,
        };
        // one photo that fails is said so and left out; the others' numbers are kept
        let tiers = tier_times(&mut s, *id, &name, &out_dir);
        s.media.reduced_loader.clone_from(&reduced);
        match tiers {
            Ok(t) => {
                println!("{}", t.row);
                camera_jpeg_views += usize::from(t.camera_jpeg);
                old_ms.push(t.old_ms);
                new_ms.push(t.new_ms);
                t3_ms.push(t.full_ms);
                t2_ms.extend(t.better_ms);
                rows.push(t.row);
            }
            Err(e) => {
                eprintln!("bench-tiers: {name}: {e}");
                failed.push(json!({"photo": name, "error": e}));
            }
        }
    }
    if rows.is_empty() && !failed.is_empty() {
        return Err(format!("bench-tiers: none of the {} photo(s) could be timed", failed.len()));
    }
    // stepping back: the loupe's quick picture of a photo whose view was rendered (and kept) is its cached render
    let mut revisits = Vec::new();
    for id in ids.iter().take(6) {
        let Some(job) = s.loupe_job(*id, 2560, 2560, true) else { continue };
        let r = job.run();
        s.accept(&r);
    }
    // (a view render is kept in the cache on a background thread)
    let waited = std::time::Instant::now();
    while s.media.rendered.queued_bytes() > 0 && waited.elapsed() < std::time::Duration::from_secs(30) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    for id in ids.iter().take(6) {
        let Some(q) = s.quick_view_job(*id, 2560, true) else { continue };
        let r = q.run();
        revisits.push(json!({"photo": id.0, "shown": format!("{:?}", r.quick)}));
    }
    // (`null` where nothing was timed: no second picture for any of these files, say)
    let median = |v: &mut Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v.get(v.len() / 2).map(|m| m.round())
    };
    let summary = json!({
        "photos": rows.len(),
        "failed": failed.len(),
        "browsed": browse,
        "photosWithCameraJpegFirst": camera_jpeg_views,
        "thumbOldMedianMs": median(&mut old_ms),
        "thumbNewMedianMs": median(&mut new_ms),
        "loupeMedianMs": median(&mut t3_ms),
        "betterMedianMs": median(&mut t2_ms),
        "revisits": revisits,
    });
    println!("{summary}");
    let all = json!({"summary": summary, "photos": rows, "failed": failed});
    let path = out_dir.join("tiers.json");
    std::fs::write(&path, serde_json::to_string_pretty(&all).unwrap_or_default()).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(())
}
