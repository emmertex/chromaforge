//! `ca_sheet <migan|lama|patchmatch> <model.onnx|-> <in.ppm> <out.ppm> <cx> <cy> <rx> <ry>`: fills an ellipse of a photo
//! (binary 8-bit PPM, sRGB) the way Remove's Content-Aware does (scene-linear in, the hole's pixels replaced), and
//! writes the whole photo. `patchmatch` runs the retired PatchMatch completion for comparison. Used for the
//! before/after sheets; prints the time.
use std::io::{Read, Write};
use std::path::Path;

use lcc_inpaint::ai::{Kind, Runner};

fn read_ppm(path: &str) -> Option<(usize, usize, Vec<u8>)> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut all = Vec::new();
    f.read_to_end(&mut all).ok()?;
    let mut pos = 0;
    let mut tok = || {
        while all.get(pos).is_some_and(|b| b.is_ascii_whitespace()) {
            pos += 1;
        }
        let s = pos;
        while all.get(pos).is_some_and(|b| !b.is_ascii_whitespace()) {
            pos += 1;
        }
        std::str::from_utf8(&all[s..pos]).ok().map(str::to_owned)
    };
    if tok()? != "P6" {
        return None;
    }
    let (w, h): (usize, usize) = (tok()?.parse().ok()?, tok()?.parse().ok()?);
    tok()?;
    pos += 1;
    Some((w, h, all.get(pos..pos + w * h * 3)?.to_vec()))
}

fn decode(v: u8) -> f32 {
    let v = f32::from(v) / 255.0;
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

fn encode(v: f32) -> u8 {
    let v = v.clamp(0.0, 1.0);
    let s = if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
    (s * 255.0 + 0.5) as u8
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 9 {
        return eprintln!("usage: ca_sheet <migan|lama|patchmatch> <model.onnx|-> <in.ppm> <out.ppm> <cx> <cy> <rx> <ry>");
    }
    let n = |i: usize| a[i].parse::<f32>().unwrap_or(0.0);
    let (cx, cy, rx, ry) = (n(5), n(6), n(7), n(8));
    let Some((w, h, px)) = read_ppm(&a[3]) else { return eprintln!("cannot read {}", a[3]) };
    let mut img: Vec<[f32; 3]> = px.as_chunks::<3>().0.iter().map(|p| [decode(p[0]), decode(p[1]), decode(p[2])]).collect();
    let (x0, y0) = (((cx - rx - 3.0).floor().max(0.0)) as usize, ((cy - ry - 3.0).floor().max(0.0)) as usize);
    let (x1, y1) = (((cx + rx + 3.0).ceil() as usize).min(w), ((cy + ry + 3.0).ceil() as usize).min(h));
    let (bw, bh) = (x1 - x0, y1 - y0);
    let inside = |x: usize, y: usize, grow: f32| {
        let (dx, dy) = ((x as f32 + 0.5 - cx) / (rx + grow), (y as f32 + 0.5 - cy) / (ry + grow));
        dx * dx + dy * dy <= 1.0
    };
    let hole: Vec<bool> = (0..bw * bh).map(|i| inside(x0 + i % bw, y0 + i / bw, 1.0)).collect();
    let t = std::time::Instant::now();
    let out = match a[1].as_str() {
        "patchmatch" => {
            // the retired path: PatchMatch on the box with a little context, on sqrt values
            let (cx0, cy0) = (x0.saturating_sub(bw), y0.saturating_sub(bh));
            let (cx1, cy1) = ((x1 + bw).min(w), (y1 + bh).min(h));
            let (cw, ch) = (cx1 - cx0, cy1 - cy0);
            let flat: Vec<f32> = (0..cw * ch).flat_map(|i| img[(cy0 + i / cw) * w + cx0 + i % cw].map(|v| v.max(0.0).sqrt())).collect();
            let chole: Vec<bool> = (0..cw * ch).map(|i| inside(cx0 + i % cw, cy0 + i / cw, 1.0)).collect();
            let done = lcc_inpaint::complete(cw, ch, 3, &flat, &chole, &lcc_inpaint::CompleteParams::default())
                .unwrap_or_else(|| lcc_inpaint::membrane_fill(cw, ch, 3, &flat, &chole));
            Some(
                (0..bw * bh)
                    .map(|i| {
                        let (x, y) = (x0 + i % bw - cx0, y0 + i / bw - cy0);
                        let k = (y * cw + x) * 3;
                        [done[k] * done[k], done[k + 1] * done[k + 1], done[k + 2] * done[k + 2]]
                    })
                    .collect::<Vec<_>>(),
            )
        }
        k => {
            let Some(kind) = Kind::parse(k) else { return eprintln!("unknown kind {k}") };
            let runner = match Runner::load(kind, Path::new(&a[2])) {
                Ok(r) => r,
                Err(e) => return eprintln!("load: {e}"),
            };
            lcc_inpaint::ai::fill_box(&runner, &img, (w, h), (x0, y0, bw, bh), &hole, &|| false)
        }
    };
    eprintln!("{} ms", t.elapsed().as_millis());
    let Some(out) = out else { return eprintln!("no result (the hole does not fit)") };
    for i in 0..bw * bh {
        if hole[i] {
            img[(y0 + i / bw) * w + x0 + i % bw] = out[i];
        }
    }
    let Ok(mut f) = std::fs::File::create(&a[4]) else { return eprintln!("cannot write {}", a[4]) };
    let _ = write!(f, "P6\n{w} {h}\n255\n");
    let bytes: Vec<u8> = img.iter().flat_map(|p| p.map(encode)).collect();
    let _ = f.write_all(&bytes);
}
