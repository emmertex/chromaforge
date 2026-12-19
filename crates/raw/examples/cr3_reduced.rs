//! Times a CR3's full decode against its reduced (wavelet LL band) decode and compares their colour.
//! `cargo run --release -p lcc-raw --example cr3_reduced -- file.CR3 [min_long]`
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = args.get(1).expect("a CR3 path");
    let min_long: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(512);
    let bytes = std::fs::read(path).unwrap();
    for _ in 0..2 {
        let t = Instant::now();
        let full = lcc_raw::decode(&bytes).unwrap();
        let full_ms = t.elapsed().as_secs_f64() * 1e3;
        let t = Instant::now();
        let reduced = lcc_raw::decode_reduced(&bytes, min_long).unwrap();
        let reduced_ms = t.elapsed().as_secs_f64() * 1e3;
        let Some(small) = reduced else {
            println!("full {full_ms:.1} ms; no reduced decode (lossless or not covered)");
            continue;
        };
        println!(
            "full {}x{} active {:?} crop {:?} black {:?} white {:?}: {full_ms:.1} ms",
            full.width, full.height, full.active_area, full.crop, full.black.values, full.white
        );
        println!(
            "reduced {}x{} active {:?} crop {:?} black {:?} white {:?}: {reduced_ms:.1} ms",
            small.width, small.height, small.active_area, small.crop, small.black.values, small.white
        );
        let k = full.width / small.width;
        let a = full.develop_binned(k * 2, 1.0).unwrap().unwrap();
        let b = small.develop_binned(2, 1.0).unwrap().unwrap();
        let (w, h) = (a.width.min(b.width), a.height.min(b.height));
        println!("binned full {}x{}, reduced {}x{}", a.width, a.height, b.width, b.height);
        let mut sum = [[0f64; 3]; 2];
        let mut diff = [0f64; 3];
        for y in 0..h {
            for x in 0..w {
                let (p, q) = (a.data[y * a.width + x], b.data[y * b.width + x]);
                for c in 0..3 {
                    sum[0][c] += f64::from(p[c]);
                    sum[1][c] += f64::from(q[c]);
                    diff[c] += f64::from((p[c] - q[c]).abs());
                }
            }
        }
        let n = (w * h) as f64;
        for c in 0..3 {
            println!(
                "channel {c}: mean full {:.5} reduced {:.5} ratio {:.4} mean |diff| {:.5}",
                sum[0][c] / n,
                sum[1][c] / n,
                sum[1][c] / sum[0][c],
                diff[c] / n
            );
        }
    }
}
