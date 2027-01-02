//! The memory a healing or fill spot takes, against the figures [`lcc_pipeline::spot_memory::bytes_per_pixel`] judges
//! it by: the least must not be above what the work takes (a spot that fits would be left out), the most not below it
//! (the allocator would be asked for too little). One test in this binary: dhat counts the whole process.

use lcc_develop::{DevelopSettings, Process, Spot, SpotMode};
use lcc_geom::Point;
use lcc_pipeline::geometry::Frame;
use lcc_raster::Rgb32f;

#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

#[test]
fn what_each_spot_mode_takes_lies_between_its_two_figures() {
    lcc_pipeline::spot_memory::no_probe_for_test(true);
    // (the fill's write to disk is one of its buffers)
    let dir = std::env::temp_dir().join(format!("lc-spot-heap-{}", std::process::id()));
    lcc_pipeline::spots::set_fill_cache_dir(Some(dir.clone()));
    let (w, h) = (900usize, 600usize);
    let photo = Rgb32f::from_fn(w, h, |x, y| {
        let n = ((x * 7919 + y * 104_729) % 97) as f32 / 970.0;
        [0.2 + x as f32 / 4000.0 + n, 0.25 + y as f32 / 4000.0 + n, 0.3 + n]
    });
    let frame = Frame::new(w, h, &DevelopSettings::default(), true);
    let ppl = frame.px_per_long(w);
    let line = |n: usize, a: (f64, f64), b: (f64, f64)| {
        (0..=n).map(|i| i as f64 / n as f64).map(|t| Point::new(a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)).collect::<Vec<_>>()
    };
    // a dot, a thin stroke across the frame (the box is the frame) and a wide one
    let shapes = [(vec![Point::new(0.5, 0.5)], 0.08), (line(300, (0.02, 0.02), (0.98, 0.98)), 0.01), (line(8, (0.2, 0.5), (0.8, 0.5)), 0.25)];
    let modes = [
        (SpotMode::Clone, true),
        (SpotMode::Flat, true),
        (SpotMode::Heal, true),
        (SpotMode::Remove, true),
        (SpotMode::Remove, false),
        (SpotMode::Fill, false),
        (SpotMode::Cable, false),
    ];
    let mut n = 0u32;
    let mut wrong = Vec::new();
    for (mode, source) in modes {
        for process in [Process::V11, Process::LATEST] {
            for (points, size) in &shapes {
                n += 1;
                let mut spot =
                    Spot { mode, points: points.clone(), size: *size, source_offset: source.then(|| Point::new(0.03, 0.02)), ..Default::default() };
                // (each fill is its own: none is found already solved)
                if let Some(p) = spot.points.first_mut() {
                    p.x += f64::from(n) * 1e-4;
                }
                let laid = lcc_pipeline::spots::layout(&spot, &frame, w, h, ppl).expect("laid out");
                let pixels = (laid.bw * laid.bh) as f64;
                let (least, most) = lcc_pipeline::spot_memory::bytes_per_pixel(&spot);
                let mut img = photo.clone();
                let taken = {
                    let _profiler = dhat::Profiler::builder().testing().build();
                    lcc_pipeline::spots::apply_skipping(&mut img, std::slice::from_ref(&spot), &frame, ppl, 1.0, &[], &[], process);
                    dhat::HeapStats::get().max_bytes as f64 / pixels
                };
                assert_ne!(img.data, photo.data, "{mode:?} {process:?}: the spot changed nothing, so nothing was measured");
                if taken < least as f64 * 0.99 || taken > most as f64 * 1.01 {
                    wrong.push(format!(
                        "{mode:?} source={source} {process:?} box {}x{}: {taken:.1} bytes a pixel, not {least}..={most}",
                        laid.bw, laid.bh
                    ));
                }
            }
        }
    }
    let _ = std::fs::remove_dir_all(dir);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
