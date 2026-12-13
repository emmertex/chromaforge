//! The phone viewer's GPU memory: the Detail view of a photo on a phone-sized screen (1080 × 2340 physical pixels at
//! 2.8125 pixels a point, the Modern layout), with a phone's memory limits (a 7 GB phone's budget, its render
//! workers and stage-cache share), on this computer's GPU. What the renderer's device buffers peak at
//! (`lcc_engine::gpu::memory`) while the photo opens, while its neighbours are prepared, on moving to the next one
//! and zoomed to 1:1.
//!
//! The measurement runs in a process of its own (the pool's counters are the process's; tests running beside it would
//! count too): `the_phone_viewer_holds_gpu_memory_in_proportion_to_the_screen` runs `measure_phone_viewer` in a child
//! and checks its numbers. To read the table:
//! `cargo test -p lcc-ui-egui --release measure_phone_viewer -- --ignored --nocapture --test-threads=1`.
//! Both tests are `#[ignore]`d (the bounds are GPU-dependent): `cargo test -p lcc-ui-egui --lib -- --ignored tests_phone_viewer_memory`.

use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::render::Slot;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(300);

/// The phone: a Samsung S23's screen and RAM.
const SCREEN_PX: [f32; 2] = [1080.0, 2340.0];
const PPP: f32 = 2.8125;
const PHONE_RAM: usize = 7 << 30;

/// Marks the child's result line on its standard output.
const RESULT: &str = "PHONE_VIEWER_MEMORY ";
/// Set in the child process.
const CHILD: &str = "LCC_PHONE_VIEWER_MEMORY_CHILD";

fn exec(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    h.settle(SETTLE);
    r
}

/// The demo library with a raw's default edit on every photo (capture sharpening and colour noise reduction, which
/// is what a phone's photos, raws or their smart previews, have), on a phone's screen, in the Modern layout, with a
/// phone's memory limits.
fn phone() -> Headless {
    let budget = lcc_engine::memory::set_budget(PHONE_RAM / 8);
    let shares = lcc_engine::memory::shares(budget, true);
    // what a phone build sets (`cfg!(target_os = "android")`)
    crate::region::set_screen_sized(true);
    lcc_engine::gpu::set_view_source_share(lcc_engine::memory::PHONE_VIEW_SOURCE_SHARE);
    lcc_engine::gpu::set_unified_memory(true);
    lcc_engine::gpu::set_nr_band_cap(Some(lcc_engine::memory::nr_band_cap(budget)));
    let mut session = lcc_engine::Session::with_demo();
    let raw_look = std::sync::Arc::new(lcc_develop::DevelopSettings::for_raw(5500.0, 0.0));
    let ids: Vec<_> = session.catalog.photos().map(|p| p.id).collect();
    for id in ids {
        let op = lcc_catalog::Op::SetDevelop { id, settings: raw_look.clone(), label: "raw defaults".into(), edited: None };
        session.catalog.apply(op).expect("the edit applies");
    }
    let mut app = LccApp::new(session, Services { png: None, ..Default::default() });
    app.renderer = crate::render::Renderer::with_worker_threads(shares.workers);
    app.renderer.stage_budget_override = Some(shares.stage_cache);
    let mut h = Headless::new(app, [SCREEN_PX[0] / PPP, SCREEN_PX[1] / PPP], PPP);
    assert_eq!(exec(&mut h, "view.modernLayout", json!({"on": true}))["ok"], true);
    h
}

/// What one step held.
fn phase(h: &Headless, name: &str) -> Value {
    let m = lcc_engine::gpu::memory();
    let held = h.app.renderer.memory();
    let main = h.app.renderer.textures.get(&Slot::Main).map(|t| t.size);
    json!({
        "phase": name,
        "peakAllocated": m.peak,
        "allocated": m.allocated,
        "pooled": m.pooled,
        "stageCacheGpu": held["stageCaches"]["gpuBytes"],
        "stageCacheCpu": held["stageCaches"]["cpuBytes"],
        "tiles": held["tiles"]["bytes"],
        "main": main,
        "sharedSource": lcc_engine::gpu::shared_source_bytes(),
    })
}

fn main_shows(h: &Headless, id: lcc_catalog::PhotoId) -> bool {
    h.app.renderer.textures.get(&Slot::Main).is_some_and(|t| t.photo == id && t.quick.is_none()) && !h.app.renderer.is_pending(Slot::Main)
}

/// Run in a child process by the test below (alone, it prints the table).
#[test]
#[ignore = "a measurement in a process of its own: run by the_phone_viewer_holds_gpu_memory_in_proportion_to_the_screen"]
fn measure_phone_viewer() {
    if !lcc_engine::gpu::available() {
        lcc_testkit::skip!(Gpu, "no GPU adapter");
        println!("{RESULT}null");
        return;
    }
    let mut h = phone();
    let ids = h.app.session.visible_cloned();
    let first = ids[0];
    // from the grid (nothing of a photo's render on the device yet)
    let r = h.request("ui.set", json!({"module": "library", "view": "photoGrid"}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "library.select", json!({"ids": [first.0]}));
    // (what a first look at a photo left on the device goes: the measurement starts from nothing)
    h.app.trim_memory(false);
    h.app.renderer.release(Slot::Main);
    let mut phases = Vec::new();

    // the photo opens in the viewer (Library's Detail view); its neighbours are prepared once it shows
    lcc_engine::gpu::trim_pool(0);
    lcc_engine::gpu::reset_memory_peak();
    let r = h.request("engine.execute", json!({"command": "view.detail", "params": {}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(SETTLE, |h| main_shows(h, first)), "the photo renders");
    phases.push(phase(&h, "open"));
    lcc_engine::gpu::reset_memory_peak();
    h.settle(SETTLE);
    phases.push(phase(&h, "neighbours"));

    // on to the next photo (prepared already), and its own neighbours
    lcc_engine::gpu::reset_memory_peak();
    let r = h.request("engine.execute", json!({"command": "library.next", "params": {}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let next = ids[1];
    assert!(h.step_until(SETTLE, |h| h.app.session.active() == Some(next) && main_shows(h, next)), "the next photo shows");
    h.settle(SETTLE);
    phases.push(phase(&h, "next"));

    // zoomed to 1:1, and back to the whole photo
    lcc_engine::gpu::reset_memory_peak();
    exec(&mut h, "view.zoom100", json!({}));
    phases.push(phase(&h, "zoom 1:1"));
    lcc_engine::gpu::reset_memory_peak();
    exec(&mut h, "view.zoomFit", json!({}));
    phases.push(phase(&h, "fit again"));

    let screen = h.view.ctx.content_rect().size() * h.view.ctx.pixels_per_point();
    let full = h.app.session.catalog.photo(next).map_or(0, |p| u64::from(p.width) * u64::from(p.height) * 12);
    let out = json!({"screen": [screen.x, screen.y], "phases": phases, "fullSourceBytes": full});
    if std::env::var_os(CHILD).is_none() {
        print_table(&out);
    }
    println!("{RESULT}{out}");
}

fn mb(v: &Value) -> String {
    format!("{:.0}", v.as_f64().unwrap_or(0.0) / f64::from(1 << 20))
}

fn print_table(out: &Value) {
    eprintln!("screen {}", out["screen"]);
    eprintln!("{:<10} {:>9} {:>8} {:>8} {:>9} {:>9}", "phase", "peak MB", "end MB", "pooled", "stages", "tiles");
    for p in out["phases"].as_array().into_iter().flatten() {
        eprintln!(
            "{:<10} {:>9} {:>8} {:>8} {:>9} {:>9}  main={}",
            p["phase"].as_str().unwrap_or("?"),
            mb(&p["peakAllocated"]),
            mb(&p["allocated"]),
            mb(&p["pooled"]),
            mb(&p["stageCacheGpu"]),
            mb(&p["tiles"]),
            p["main"],
        );
    }
}

/// The phone viewer's GPU memory follows the screen, not the photo: opening a photo, preparing its neighbours, a
/// move to the next photo and the return to Fit each peak at no more than [`K_FIT`] screens' worth of float RGBA pixels in the
/// renderer's pool, and a zoom to 1:1 at no more than [`K_ZOOM`] of them besides the photo's full-size upload, which
/// the zoomed view's windows are cut from.
///
/// Opt-in: the bounds were measured on one GPU and a CI runner's driver can peak above them.
#[test]
#[ignore = "GPU-dependent bounds: run with `cargo test -p lcc-ui-egui --lib -- --ignored tests_phone_viewer_memory`"]
fn the_phone_viewer_holds_gpu_memory_in_proportion_to_the_screen() {
    let out = std::process::Command::new(std::env::current_exe().expect("the test binary"))
        .args(["--exact", "tests_phone_viewer_memory::measure_phone_viewer", "--ignored", "--nocapture", "--test-threads=1"])
        .env(CHILD, "1")
        .output()
        .expect("the child test run");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "the measurement failed: {:?}\n{stdout}\n{}", out.status, String::from_utf8_lossy(&out.stderr));
    // (the harness may have written the test's name on the same line)
    let line = stdout.lines().find_map(|l| l.split_once(RESULT).map(|(_, r)| r)).expect("the child's result");
    let result: Value = serde_json::from_str(line).expect("its JSON");
    if result.is_null() {
        lcc_testkit::skip!(Gpu, "no GPU adapter");
        return;
    }
    print_table(&result);
    // float RGBA: one screen-sized buffer of the pipeline's widest kind
    let screen = (SCREEN_PX[0] * SCREEN_PX[1]) as u64 * 16;
    for p in result["phases"].as_array().into_iter().flatten() {
        let peak = p["peakAllocated"].as_u64().unwrap_or(u64::MAX);
        let (k, extra) = if p["phase"] == "zoom 1:1" { (K_ZOOM, result["fullSourceBytes"].as_u64().unwrap_or(0)) } else { (K_FIT, 0) };
        let limit = k * screen + extra;
        assert!(peak <= limit, "{}: the pool peaked at {} MB, over {k} screens' worth ({} MB): {p}", p["phase"], peak >> 20, limit >> 20);
    }
}

/// Screens' worth of float RGBA a view at Fit may peak at: a render of the drawn size (its stages, the colour noise
/// reduction's bands), the 2560 px preview it samples from and a neighbour's render beside it. Measured: 3.6-5.2
/// (the 2560 px whole-frame renders before held up to 17.7 at a swipe).
const K_FIT: u64 = 6;
/// Screens' worth a zoom to 1:1 may peak at besides the full-size upload: its tiles (each the screen's size and more,
/// with the margin the wide stages need) rendering side by side. Measured: 15 on the machine the test was written on
/// (32 before), 19.4 to 20.4 on Windows (the 26.50.1 batch's full run, two contributors' machines),
/// (why it differs there is not known yet): 22 holds both and still catches the 32 of before.
const K_ZOOM: u64 = 22;
