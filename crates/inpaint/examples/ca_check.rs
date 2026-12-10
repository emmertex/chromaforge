//! `cargo run --release -p lcc-inpaint --example ca_check -- <migan|lama> <model.onnx>`: runs the model on a synthetic
//! 512 × 512 picture and prints a few pixels and the time (compared with ONNX Runtime's answer in the notes). With
//! `--features lcc-onnxrt/ort` and `CHROMAFORGE_ONNXRUNTIME` naming the library, LaMa runs on ONNX Runtime.
use std::path::Path;

use lcc_inpaint::ai::{Kind, Runner, SIZE};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (Some(kind), Some(path)) = (args.get(1).and_then(|k| Kind::parse(k)), args.get(2)) else {
        eprintln!("usage: ca_check <migan|lama> <model.onnx>");
        return;
    };
    let t = std::time::Instant::now();
    let runner = match Runner::load(kind, Path::new(path)) {
        Ok(r) => r,
        Err(e) => return eprintln!("load: {e}"),
    };
    let on = if runner.on_onnx_runtime() { "ONNX Runtime" } else { "the built-in runner" };
    eprintln!("loaded on {on} in {} ms", t.elapsed().as_millis());
    let mut rgb = vec![[0.0f32; 3]; SIZE * SIZE];
    let mut hole = vec![false; SIZE * SIZE];
    for y in 0..SIZE {
        for x in 0..SIZE {
            let (r, g, b) = (x as f32 * 255.0 / SIZE as f32, y as f32 * 255.0 / SIZE as f32, 128.0 + 60.0 * (x as f32 / 9.0).sin());
            rgb[y * SIZE + x] = [r, g, b].map(|c| (c.clamp(0.0, 255.0)).floor() / 255.0);
            hole[y * SIZE + x] = (200..300).contains(&y) && (150..330).contains(&x);
        }
    }
    let t = std::time::Instant::now();
    match runner.run(&rgb, &hole, &|| false) {
        Ok(out) => {
            eprintln!("{} ms", t.elapsed().as_millis());
            for (x, y) in [(10, 10), (240, 250), (200, 220), (300, 280), (400, 400)] {
                let p = out[y * SIZE + x];
                println!("({x},{y}) {:.1} {:.1} {:.1}", p[0] * 255.0, p[1] * 255.0, p[2] * 255.0);
            }
        }
        Err(e) => eprintln!("run: {e}"),
    }
}
