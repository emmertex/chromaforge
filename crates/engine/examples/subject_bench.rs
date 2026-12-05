//! Subject model (BiRefNet) speed and agreement on real photos: the CPU, each graphics card alone, and both cards
//! together (the app's runner), with the mask IoU of each card against the CPU.
//!
//! `cargo run --release -p lcc-engine --features sam --example subject_bench -- MODEL_DIR PHOTO_DIR [--cpu N]`
//! (`PHOTO_DIR`: JPEGs, ideally ~1024 px on the long edge as the app gives the model; `--cpu N`: only the first N
//! photos on the CPU, which takes ~10 s each; `--scene DIR`: also the scene model in DIR, CPU vs each card).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lcc_engine::segment::subject::runner::{Matte, Runner};
use lcc_gpu::birefnet::{CARDS, Card};

fn iou(a: &[f32], b: &[f32]) -> f64 {
    let (mut inter, mut union) = (0u64, 0u64);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (*x >= 0.5, *y >= 0.5);
        inter += u64::from(x && y);
        union += u64::from(x || y);
    }
    if union == 0 { 1.0 } else { inter as f64 / union as f64 }
}

fn mean_abs(a: &[f32], b: &[f32]) -> f64 {
    a.iter().zip(b).map(|(x, y)| f64::from((x - y).abs())).sum::<f64>() / a.len().max(1) as f64
}

/// The scene model: CPU vs each card, with the IoU of the class maps (probability ≥ 0.5, all classes).
fn scene(dir: &str, imgs: &[(String, Vec<u8>, usize, usize)], cpu_n: usize) -> Result<(), String> {
    use lcc_engine::segment::scene::runner::SceneRunner;
    let r = SceneRunner::new(PathBuf::from(dir));
    let mut cpu_ms = Vec::new();
    let mut refs = Vec::new();
    for (i, (name, rgb, w, h)) in imgs.iter().enumerate() {
        if i >= cpu_n {
            refs.push(None);
            continue;
        }
        let t = Instant::now();
        let s = r.on_cpu(rgb, *w, *h)?;
        let e = ms(t.elapsed());
        println!("scene cpu      {name}: {e:8.1} ms, {} instances", s.instances.len());
        cpu_ms.push(e);
        refs.push(Some(s));
    }
    for card in CARDS {
        let t = Instant::now();
        let Some((_, rgb, w, h)) = imgs.first() else { break };
        if let Err(e) = r.segment_on(card, rgb, *w, *h) {
            println!("scene {}: {e}", card.id());
            continue;
        }
        println!("scene {:8} load + first photo: {:.0} ms", card.id(), ms(t.elapsed()));
        let (mut times, mut ious) = (Vec::new(), Vec::new());
        for ((name, rgb, w, h), reference) in imgs.iter().zip(&refs) {
            let t = Instant::now();
            let s = r.segment_on(card, rgb, *w, *h)?;
            let e = ms(t.elapsed());
            times.push(e);
            match reference {
                Some(c) => {
                    let j = iou(&s.probs, &c.probs);
                    ious.push(j);
                    println!(
                        "scene {:8} {name}: {e:7.1} ms  class-map IoU vs CPU {j:.5}  instances {} vs {}",
                        card.id(),
                        s.instances.len(),
                        c.instances.len()
                    );
                }
                None => println!("scene {:8} {name}: {e:7.1} ms", card.id()),
            }
        }
        let avg = |v: &[f64]| v.iter().sum::<f64>() / v.len().max(1) as f64;
        let (weights, run) = r.memory_on(card)?;
        println!(
            "SCENE {:8}: {:.1} ms/photo avg (CPU {:.1}); class-map IoU vs CPU min {:.5} avg {:.5}; {} MiB of weights, {} MiB per photo",
            card.id(),
            avg(&times),
            avg(&cpu_ms),
            ious.iter().cloned().fold(f64::INFINITY, f64::min),
            avg(&ious),
            weights >> 20,
            run >> 20
        );
    }
    Ok(())
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(model), Some(photos)) = (args.first(), args.get(1)) else {
        return Err("usage: subject_bench MODEL_DIR PHOTO_DIR [--cpu N]".into());
    };
    let cpu_n = args.iter().position(|a| a == "--cpu").and_then(|i| args.get(i + 1)).and_then(|v| v.parse::<usize>().ok()).unwrap_or(usize::MAX);
    let mut files: Vec<PathBuf> = std::fs::read_dir(photos)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("jpg")))
        .collect();
    files.sort();
    let mut imgs = Vec::new();
    for f in &files {
        let bytes = std::fs::read(f).map_err(|e| e.to_string())?;
        let d = lcc_codecs::decode(&bytes, lcc_codecs::DecodeOptions::default()).map_err(|e| format!("{}: {e}", f.display()))?;
        let s = d.to_srgb8();
        let rgb: Vec<u8> = s.data.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
        imgs.push((f.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), rgb, s.width as usize, s.height as usize));
    }
    println!("{} photos, model {model}", imgs.len());
    if let Some(dir) = args.iter().position(|a| a == "--scene").and_then(|i| args.get(i + 1)) {
        scene(dir, &imgs, cpu_n)?;
    }
    let runner = Arc::new(Runner::new(PathBuf::from(model)));

    // the CPU (the reference)
    let mut reference: Vec<Option<Matte>> = Vec::new();
    let mut cpu_ms = Vec::new();
    for (i, (name, rgb, w, h)) in imgs.iter().enumerate() {
        if i >= cpu_n {
            reference.push(None);
            continue;
        }
        let t = Instant::now();
        let m = runner.on_cpu(rgb, *w, *h)?;
        let e = ms(t.elapsed());
        println!("cpu      {name} {w}×{h}: {e:8.1} ms ({})", m.on);
        cpu_ms.push(e);
        reference.push(Some(m));
    }

    // each card alone
    let mut per_card: Vec<(Card, String, Vec<f64>, Vec<f64>, Vec<f64>)> = Vec::new();
    for card in CARDS {
        let t = Instant::now();
        let first = match imgs.first() {
            Some((_, rgb, w, h)) => runner.predict_on(card, rgb, *w, *h),
            None => break,
        };
        let first = match first {
            Ok(m) => m,
            Err(e) => {
                println!("{}: {e}", card.id());
                continue;
            }
        };
        println!("{:8} load + first photo: {:.0} ms on {}", card.id(), ms(t.elapsed()), first.on);
        let (mut times, mut ious, mut maes) = (Vec::new(), Vec::new(), Vec::new());
        for ((name, rgb, w, h), r) in imgs.iter().zip(&reference) {
            let t = Instant::now();
            let m = runner.predict_on(card, rgb, *w, *h)?;
            let e = ms(t.elapsed());
            times.push(e);
            match r {
                Some(r) => {
                    let (j, d) = (iou(&m.data, &r.data), mean_abs(&m.data, &r.data));
                    ious.push(j);
                    maes.push(d);
                    println!("{:8} {name}: {e:7.1} ms  IoU vs CPU {j:.5}  mean |Δ| {d:.6}", card.id());
                }
                None => println!("{:8} {name}: {e:7.1} ms", card.id()),
            }
        }
        let (weights, run) = runner.memory_on(card)?;
        println!("{:8} device memory: {} MiB of weights; the card's largest photo run so far {} MiB", card.id(), weights >> 20, run >> 20);
        per_card.push((card, first.on, times, ious, maes));
    }

    // both cards together through the app's runner (second card first), two photos at a time
    let next = Arc::new(AtomicUsize::new(0));
    let imgs = Arc::new(imgs);
    let t = Instant::now();
    let workers: Vec<_> = (0..2)
        .map(|_| {
            let (runner, next, imgs) = (runner.clone(), next.clone(), imgs.clone());
            std::thread::spawn(move || -> Result<Vec<String>, String> {
                let mut on = Vec::new();
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some((name, rgb, w, h)) = imgs.get(i) else { return Ok(on) };
                    let t = Instant::now();
                    let m = runner.predict(rgb, *w, *h)?;
                    println!("both     {name}: {:7.1} ms on {}", ms(t.elapsed()), m.on);
                    on.push(m.on);
                }
            })
        })
        .collect();
    let mut used = Vec::new();
    for w in workers {
        used.extend(w.join().map_err(|_| "a worker panicked".to_string())??);
    }
    let both = t.elapsed();

    let avg = |v: &[f64]| v.iter().sum::<f64>() / v.len().max(1) as f64;
    let min = |v: &[f64]| v.iter().cloned().fold(f64::INFINITY, f64::min);
    println!();
    println!("SUMMARY ({} photos)", imgs.len());
    if !cpu_ms.is_empty() {
        println!("  CPU:            {:8.1} ms/photo avg ({} photos)", avg(&cpu_ms), cpu_ms.len());
    }
    for (card, on, times, ious, maes) in &per_card {
        println!(
            "  {:8} {on}: {:7.1} ms/photo avg, {:.1} min; IoU vs CPU min {:.5} avg {:.5}; mean |Δ| max {:.6}",
            card.id(),
            avg(times),
            min(times),
            ious.iter().cloned().fold(f64::INFINITY, f64::min),
            avg(ious),
            maes.iter().cloned().fold(0.0, f64::max),
        );
    }
    let mut counts: Vec<(String, usize)> = Vec::new();
    for u in used {
        match counts.iter_mut().find(|(n, _)| *n == u) {
            Some((_, c)) => *c += 1,
            None => counts.push((u, 1)),
        }
    }
    println!(
        "  both cards:     {:7.1} ms/photo ({:.2} photos/s) wall; {counts:?}",
        ms(both) / imgs.len().max(1) as f64,
        imgs.len() as f64 / both.as_secs_f64()
    );
    Ok(())
}
