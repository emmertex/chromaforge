//! `<cli> bench-cull FOLDER`: time what culling a shoot costs, headless, on real files.
//!
//! What a wedding photographer does most is open a folder of a few thousand raws, look at each
//! one, rate it and move on. This times the engine side of each step on the files themselves (the
//! desktop app's own frame timings come from `ui.inspect` → `perf.loupeSteps`, see
//! `tools/cull-bench.py`):
//!
//! - browse: reading the folder into the Local view (`library.browse`, the whole folder);
//! - grid thumbnails: the camera JPEG at 512 px for the first screen, on as many threads as the
//!   app renders with;
//! - camera preview at loupe sizes (1280, 2560) and at full size (the 100 % view), one at a time;
//! - the app's render of the loupe (2560 px) from a cold source;
//! - rating: `photo.rate` on many photos in a row, journal included;
//! - import: adding N files in place to a fresh library, and copying M of them into it (`--n 0`:
//!   no import).
//!
//! `--files K` reads only the first K files (by name) of the folder, as browsing reads them: a
//! sample of a folder on a network share, where reading thousands of raws takes hours.
//!
//! Each number is printed as `name: X ms wall` (median, with p95 and n), the format
//! `cargo xtask bench` parses, and the lot as one JSON object with `--json FILE`. Nothing is
//! written next to the photos: every library is made under `--work` (default: a folder in the
//! system temp directory), XMP auto-write stays off, and the source folder is only read. A
//! folder under `--work` is cleared only if a bench made it.
//!
//! A step that fails is not timed: each section says how many gave no picture (`missing`) or
//! failed (`failed`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use lcc_engine::Session;
use lcc_engine::catalog::PhotoId;
use serde_json::{Value, json};

const USAGE: &str = "bench-cull FOLDER [--files K] [--n N] [--copy M] [--work DIR] [--json FILE]";


/// Median, p95 and count of `ms` (milliseconds).
fn stats(ms: &[f64]) -> Value {
    if ms.is_empty() {
        return Value::Null;
    }
    let mut v = ms.to_vec();
    v.sort_by(f64::total_cmp);
    let at = |q: f64| v.get(((v.len() - 1) as f64 * q).round() as usize).copied().unwrap_or(0.0);
    json!({"p50": round(at(0.5)), "p95": round(at(0.95)), "max": round(at(1.0)), "n": v.len()})
}

fn round(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

fn ms_since(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

/// Print one result line the way `xtask bench` parses it (`name: X ms wall`).
fn line(name: &str, s: &Value) {
    if let Some(p50) = s.get("p50").and_then(Value::as_f64) {
        println!("{name}: {p50:.1} ms wall  (p95 {} ms, n {})", s["p95"], s["n"]);
    }
}

/// Left in every folder a bench makes: only such a folder is ever cleared.
const MARK: &str = ".bench-work";

/// The folder `root/name`, empty: made if it isn't there, and cleared only if a bench made it. A folder with anything
/// else in it is the user's (`--work` may name any folder) and is refused.
pub(crate) fn fresh_dir(root: &Path, name: &str) -> Result<PathBuf, String> {
    let d = root.join(name);
    let failed = |e: std::io::Error| format!("{}: {e}", d.display());
    match std::fs::symlink_metadata(&d) {
        Ok(meta) => {
            let ours = meta.is_dir() && (d.join(MARK).is_file() || std::fs::read_dir(&d).map_err(failed)?.next().is_none());
            if !ours {
                return Err(format!("{}: not made by a bench, so it is left as it is: choose another folder", d.display()));
            }
            std::fs::remove_dir_all(&d).map_err(failed)?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(failed(e)),
    }
    std::fs::create_dir_all(&d).map_err(failed)?;
    std::fs::write(d.join(MARK), b"").map_err(failed)?;
    Ok(d)
}

/// What timing a step over several items gave: the milliseconds of each that worked, how many didn't, and the first
/// reason.
struct Timed {
    ms: Vec<f64>,
    failed: usize,
    why: Option<String>,
}

/// Times `step` on each of `items`, one at a time. A step that fails is counted, not timed.
fn timed<T>(items: impl IntoIterator<Item = T>, mut step: impl FnMut(&T) -> Result<(), String>) -> Timed {
    let mut t = Timed { ms: Vec::new(), failed: 0, why: None };
    for item in items {
        let a = Instant::now();
        match step(&item) {
            Ok(()) => t.ms.push(ms_since(a)),
            Err(e) => {
                t.failed += 1;
                t.why.get_or_insert(e);
            }
        }
    }
    t
}

/// Prints a step's times and says what was left out of them; the section of the JSON result, with the count of those
/// under `count`.
fn report(name: &str, t: &Timed, count: &str) -> Value {
    let mut st = stats(&t.ms);
    line(name, &st);
    if t.failed > 0 {
        let why = t.why.as_deref().unwrap_or("");
        println!("{name}: {} of {} {count}, left out of the times: {why}", t.failed, t.failed + t.ms.len());
    }
    if !t.ms.is_empty() || t.failed > 0 {
        crate::set_key(&mut st, count, json!(t.failed));
    }
    st
}

/// Each of `paths` loaded once, `threads` at a time: per picture that loaded, its own time and the time since the start
/// when it was there; and how many gave no picture.
fn load_in_parallel(paths: &[String], threads: usize, load: &(dyn Fn(&str) -> bool + Sync)) -> Result<(Vec<(f64, f64)>, usize), String> {
    let next = AtomicUsize::new(0);
    let t = Instant::now();
    let joined: Vec<_> = std::thread::scope(|sc| {
        let workers: Vec<_> = (0..threads.max(1))
            .map(|_| {
                sc.spawn(|| {
                    let (mut done, mut missing) = (Vec::new(), 0usize);
                    while let Some(p) = paths.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let a = Instant::now();
                        if load(p) {
                            done.push((ms_since(a), ms_since(t)));
                        } else {
                            missing += 1;
                        }
                    }
                    (done, missing)
                })
            })
            .collect();
        // (every worker is joined before any result is looked at)
        workers.into_iter().map(|w| w.join()).collect()
    });
    let (mut done, mut missing) = (Vec::new(), 0usize);
    for worker in joined {
        let (d, m) = worker.map_err(|_| "a thumbnail worker stopped on an internal error: the times would be of part of the screen")?;
        done.extend(d);
        missing += m;
    }
    Ok((done, missing))
}

fn library(dir: &Path) -> Result<Session, String> {
    let mut s = Session::new().with_fs().with_system_clock();
    s.open_library(dir, false).map_err(|e| format!("{}: {e}", dir.display()))?;
    // nothing is ever written next to the photos
    s.execute("library.xmpPreferences", &json!({"autoWrite": false})).map_err(|e| e.to_string())?;
    Ok(s)
}

pub fn run(args: &[String]) -> Result<(), String> {
    let mut folder = None;
    let mut n = 2000usize;
    let mut copy = 200usize;
    let mut work = None;
    let mut json_out = None;
    let mut files = None;
    let mut i = 0;
    while i < args.len() {
        let Some(arg) = args.get(i) else { break };
        let value = |i: usize| args.get(i + 1).cloned().ok_or_else(|| format!("{arg} needs a value\n{USAGE}"));
        match arg.as_str() {
            "--n" => {
                n = value(i)?.parse().map_err(|_| "--n needs a number".to_string())?;
                i += 1;
            }
            "--copy" => {
                copy = value(i)?.parse().map_err(|_| "--copy needs a number".to_string())?;
                i += 1;
            }
            "--files" => {
                files = Some(value(i)?.parse::<usize>().map_err(|_| "--files needs a number".to_string())?);
                i += 1;
            }
            "--work" => {
                work = Some(PathBuf::from(value(i)?));
                i += 1;
            }
            "--json" => {
                json_out = Some(PathBuf::from(value(i)?));
                i += 1;
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            a if a.starts_with("--") => return Err(format!("unknown option {a}\n{USAGE}")),
            a => folder = Some(PathBuf::from(a)),
        }
        i += 1;
    }
    let folder = folder.ok_or_else(|| USAGE.to_string())?;
    if !folder.is_dir() {
        return Err(format!("{}: not a folder", folder.display()));
    }
    let work = work.unwrap_or_else(|| std::env::temp_dir().join(format!("{}-bench-cull-{}", lcc_brand::CLI_BINARY, std::process::id())));
    std::fs::create_dir_all(&work).map_err(|e| format!("{}: {e}", work.display()))?;
    // as many threads as the app renders with on this machine and memory budget
    let threads = lcc_ui_egui::render::default_worker_threads();
    let mut out = json!({"folder": folder.display().to_string(), "threads": threads});

    // --- browse: the whole folder into the Local view -------------------------------------------
    let mut s = library(&fresh_dir(&work, "lib-browse")?)?;
    // `--files K`: only the first K files by name, read as browsing reads them (a sample of a slow
    // network folder)
    let t = Instant::now();
    let (photos, ids): (u64, Vec<PhotoId>) = match files {
        None => {
            let r = s.execute("library.browse", &json!({"path": folder.display().to_string()})).map_err(|e| e.to_string())?;
            (r.get("photos").and_then(Value::as_u64).unwrap_or(0), s.visible_cloned())
        }
        Some(k) => {
            let mut list: Vec<String> = std::fs::read_dir(&folder)
                .map_err(|e| format!("{}: {e}", folder.display()))?
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file() && lcc_engine::import::is_supported(p))
                .map(|p| p.display().to_string())
                .collect();
            list.sort();
            list.truncate(k);
            let r = s.execute("library.import", &json!({"paths": list, "mode": "add", "local": true})).map_err(|e| e.to_string())?;
            let ids: Vec<PhotoId> =
                r.get("imported").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64).map(PhotoId).collect();
            (ids.len() as u64, ids)
        }
    };
    let browse_ms = ms_since(t);
    let what = if files.is_some() { "first files" } else { "whole folder" };
    println!("browse {photos} photos ({what}): {browse_ms:.1} ms wall");
    crate::set_key(&mut out, "browse", json!({"ms": round(browse_ms), "photos": photos, "perPhotoMs": round(browse_ms / photos.max(1) as f64)}));
    let paths: Vec<String> = ids
        .iter()
        .filter_map(|id| match &s.catalog.photo(*id)?.source {
            lcc_engine::catalog::Source::File { path } => Some(path.clone()),
            _ => None,
        })
        .collect();
    if paths.is_empty() {
        return Err(format!("{}: no photos", folder.display()));
    }
    if let Some(out) = &json_out {
        let photos: Vec<&Path> = paths.iter().map(Path::new).collect();
        crate::outputs::check(&[("--json", out)], &photos)?;
    }
    let loader = s.media.preview_loader.clone().ok_or("no preview loader")?;

    // --- grid thumbnails: the first screen, in parallel ------------------------------------------
    let screen: Vec<String> = paths.iter().take(48).cloned().collect();
    let (per, missing) = load_in_parallel(&screen, threads, &|p| loader(p, 512).is_some())?;
    let first = per.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
    let all = per.iter().map(|p| p.1).fold(0.0, f64::max);
    let each = stats(&per.iter().map(|p| p.0).collect::<Vec<_>>());
    if !per.is_empty() {
        println!("grid: first thumbnail: {first:.1} ms wall");
        println!("grid: {} thumbnails: {all:.1} ms wall", per.len());
    }
    line("grid: one 512 px thumbnail", &each);
    if missing > 0 {
        println!("grid: no camera preview from {missing} of {} file(s), left out of the times", screen.len());
    }
    let first = if per.is_empty() { Value::Null } else { json!(round(first)) };
    crate::set_key(&mut out, "thumbs", json!({"firstMs": first, "allMs": round(all), "count": per.len(), "missing": missing, "each": each}));

    // --- camera previews at loupe sizes, one at a time (what a step costs without look-ahead) -----
    let sample: Vec<&String> = paths.iter().skip(48).take(20).collect();
    for edge in [1280usize, 2560, usize::MAX] {
        let t = timed(sample.iter(), |p| loader(p, edge).map(|_| ()).ok_or_else(|| format!("no camera preview in {p}")));
        let name = if edge == usize::MAX { "camera preview full size (100 %)".to_string() } else { format!("camera preview {edge} px") };
        let st = report(&name, &t, "missing");
        crate::set_key(&mut out, if edge == usize::MAX { "cameraFull".to_string() } else { format!("camera{edge}") }, st);
    }

    // --- the app's loupe render (2560 px) from a cold source --------------------------------
    let jobs: Vec<_> = ids.iter().skip(80).take(5).map(|id| s.loupe_job(*id, 2560, 1708, true)).collect();
    let mut jobs = jobs.into_iter();
    let t = timed(0..jobs.len(), |_| {
        let job = jobs.next().flatten().ok_or("no loupe job for a photo")?;
        job.run().rendered.map(|_| ()).map_err(|e| e.to_string())
    });
    let st = report("loupe render 2560 px (cold)", &t, "failed");
    crate::set_key(&mut out, "loupeRender", st);

    // --- rating: a culling pass of keypresses ---------------------------------------------------
    let mut failed = 0;
    let mut why = None;
    let mut ms = Vec::new();
    for (k, id) in ids.iter().take(50).enumerate() {
        // the key acts on the selected photo, as in the loupe
        let selected = s.execute("library.select", &json!({"ids": [id.0], "active": id.0}));
        let a = Instant::now();
        match selected.and_then(|_| s.execute("photo.rate", &json!({"rating": (k % 5) + 1}))) {
            Ok(_) => ms.push(ms_since(a)),
            Err(e) => {
                failed += 1;
                why.get_or_insert(e.to_string());
            }
        }
    }
    let st = report("rate one photo (journal written)", &Timed { ms, failed, why }, "failed");
    crate::set_key(&mut out, "rate", st);
    drop(s);

    // --- import: add in place, then copy ----------------------------------------------------------
    if n == 0 {
        return finish(out, json_out);
    }
    let add: Vec<String> = paths.iter().take(n).cloned().collect();
    let mut s = library(&fresh_dir(&work, "lib-add")?)?;
    let t = Instant::now();
    let r = s.execute("library.import", &json!({"paths": add, "mode": "add"})).map_err(|e| e.to_string())?;
    let add_ms = ms_since(t);
    let added = r.get("imported").and_then(Value::as_array).map(Vec::len).unwrap_or(0);
    println!("import {added} photos in place: {add_ms:.1} ms wall");
    crate::set_key(&mut out, "importAdd", json!({"ms": round(add_ms), "photos": added, "perPhotoMs": round(add_ms / added.max(1) as f64)}));
    drop(s);
    if copy > 0 {
        let some: Vec<String> = paths.iter().take(copy).cloned().collect();
        let lib = fresh_dir(&work, "lib-copy")?;
        let mut s = library(&lib)?;
        let t = Instant::now();
        let r = s
            .execute("library.import", &json!({"paths": some, "mode": "copy", "destination": lib.join("Originals").display().to_string()}))
            .map_err(|e| e.to_string())?;
        let copy_ms = ms_since(t);
        let copied = r.get("imported").and_then(Value::as_array).map(Vec::len).unwrap_or(0);
        println!("import {copied} photos by copying: {copy_ms:.1} ms wall");
        crate::set_key(&mut out, "importCopy", json!({"ms": round(copy_ms), "photos": copied, "perPhotoMs": round(copy_ms / copied.max(1) as f64)}));
        drop(s);
        let _ = std::fs::remove_dir_all(&lib);
    }
    finish(out, json_out)
}

fn finish(out: Value, json_out: Option<PathBuf>) -> Result<(), String> {
    if let Some(p) = json_out {
        std::fs::write(&p, serde_json::to_string_pretty(&out).unwrap_or_default()).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    println!("{}", serde_json::to_string(&out).unwrap_or_default());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_that_fails_is_counted_and_not_timed() {
        let t = timed([1, 2, 3, 4], |n| if n % 2 == 0 { Ok(()) } else { Err(format!("no {n}")) });
        assert_eq!((t.ms.len(), t.failed, t.why.as_deref()), (2, 2, Some("no 1")));
        let section = report("step", &t, "failed");
        assert_eq!((section["n"].as_u64(), section["failed"].as_u64()), (Some(2), Some(2)), "{section}");
        // nothing worked: the section says so rather than being empty
        let section = report("step", &timed([1], |_| Err("x".into())), "failed");
        assert_eq!(section, json!({"failed": 1}));
    }

    #[test]
    fn pictures_that_do_not_load_and_workers_that_stop_are_reported() {
        let paths: Vec<String> = ["a", "bad", "c"].iter().map(|p| p.to_string()).collect();
        let (done, missing) = load_in_parallel(&paths, 2, &|p| p != "bad").unwrap();
        assert_eq!((done.len(), missing), (2, 1));
        #[allow(clippy::panic)]
        let stops = |p: &str| if p == "bad" { panic!("a loader bug") } else { true };
        assert!(load_in_parallel(&paths, 2, &stops).is_err(), "a lost worker's pictures are not quietly left out");
    }
}
