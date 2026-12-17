//! A Develop frame in the Compact layout, timed: `cargo test -p lcc-ui-egui tests_look_perf -- --ignored --nocapture`.
//! Prints the median and mean of 60 frames (UI pass, tessellation and software paint) so a change to the look
//! can be compared before and after.

use serde_json::json;

use crate::headless::Headless;
use crate::tests_classic::{T, run};
use crate::{LccApp, Services};

#[test]
#[ignore = "a timing, run on demand"]
fn a_compact_develop_frame_is_timed() {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    h.settle(std::time::Duration::from_secs(120));
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    // Classic first and Compact after, in one process under the same load: the numbers to compare are the two
    // medians (the first Compact result before the look was 5.07 ms against Classic's frame on an idle machine)
    for (name, on) in [("CLASSIC", false), ("COMPACT", true), ("CLASSIC", false), ("COMPACT", true)] {
        run(&mut h, "view.compactLayout", json!({"on": on}));
        for _ in 0..10 {
            h.step();
        }
        let mut ms: Vec<f64> = (0..60)
            .map(|_| {
                let t = std::time::Instant::now();
                h.step();
                t.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        ms.sort_by(f64::total_cmp);
        let mean = ms.iter().sum::<f64>() / ms.len() as f64;
        println!("DEVELOP-FRAME {name} median {:.2} ms, mean {:.2} ms, min {:.2} ms, max {:.2} ms", ms[ms.len() / 2], mean, ms[0], ms[ms.len() - 1]);
    }
}
