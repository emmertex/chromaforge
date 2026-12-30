//! What the command-line tool's commands do to files: each runs the binary on a temporary folder and looks at what is
//! on disk afterwards, including what must be left alone when a command is refused.

use std::io::BufRead;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::Value;

#[path = "support/flat_field.rs"]
mod flat_field;
use flat_field::diffuser_dng;

const BIN: &str = env!("CARGO_BIN_EXE_app-cli");

/// A scratch folder that goes when the test ends.
fn scratch(name: &str) -> lcc_testkit::TempDir {
    lcc_testkit::TempDir::new(&format!("lcc-cli-commands-{name}"))
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// The binary with its own home, so nothing of the user's is read or written.
fn cli(home: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(BIN);
    c.args(args).env("HOME", home).env(lcc_brand::env_var("NO_PREFS"), "1").env(lcc_brand::env_var("GPU"), "0").stdin(Stdio::null());
    c
}

/// Run → (succeeded, stdout, stderr).
fn run(home: &Path, args: &[&str]) -> (bool, String, String) {
    let o = cli(home, args).output().unwrap();
    (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned())
}

#[track_caller]
fn succeeds(home: &Path, args: &[&str]) -> String {
    let (ok, out, err) = run(home, args);
    assert!(ok, "{args:?}: {out}{err}");
    out
}

/// Refused with a message, not a panic → the message.
#[track_caller]
fn refused(home: &Path, args: &[&str]) -> String {
    let (ok, out, err) = run(home, args);
    assert!(!ok, "{args:?} should fail: {out}{err}");
    assert!(!err.trim().is_empty() && !err.contains("panicked"), "{args:?}: {err}");
    err
}

/// A 120 × 80 picture; `seed` makes it another photo.
fn png(path: &Path, seed: u8) {
    let img = lcc_raster::Rgba8::from_fn(120, 80, |x, y| [(x * 2) as u8, (y * 3) as u8, seed, 255]);
    std::fs::write(path, lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &Default::default()).unwrap()).unwrap();
}

/// The mean grey of the picture's four 1/8 corners.
fn corner_mean(path: &Path) -> f64 {
    let img = lcc_codecs::decode(&std::fs::read(path).unwrap(), Default::default()).unwrap().to_srgb8();
    let (w, h) = (img.width, img.height);
    let (mut sum, mut n) = (0.0, 0.0);
    for (i, p) in img.data.iter().enumerate() {
        let (x, y) = (i % w, i / w);
        if (x < w / 8 || x >= w - w / 8) && (y < h / 8 || y >= h - h / 8) {
            sum += f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2]);
            n += 3.0;
        }
    }
    sum / n
}

// ---- outputs never replace a photo that is read ----------------------------------------------------------------------

#[test]
fn a_calibration_is_never_written_over_a_raw_it_reads() {
    let d = scratch("vc-over");
    let (a, b) = (d.join("a.dng"), d.join("b.dng"));
    std::fs::write(&a, diffuser_dng(0.7, 1)).unwrap();
    std::fs::write(&b, diffuser_dng(0.5, 2)).unwrap();
    let before = (std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap());
    let link = d.join("same-as-a.json");
    std::fs::hard_link(&a, &link).unwrap();
    let twice = d.join("twice.json");
    for args in [
        vec!["vignetting-calibration", s(&a), "--save", s(&a)],
        vec!["vignetting-calibration", s(&a), "--save-settings", s(&a)],
        vec!["vignetting-calibration", s(&a), "--save", s(&link)],
        vec!["vignetting-calibration", s(&a), "--check", s(&b), "--save", s(&b)],
        vec!["vignetting-calibration", s(&a), "--check", s(&b), "--save-settings", s(&b)],
        // two outputs to one file: the second would replace the first
        vec!["vignetting-calibration", s(&a), "--save", s(&twice), "--save-settings", s(&twice)],
    ] {
        let err = refused(&d, &args);
        assert!(err.contains("would replace") || err.contains("same file"), "{args:?}: {err}");
        assert_eq!((std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap()), before, "{args:?} changed a raw");
    }
    assert!(!twice.exists(), "nothing is written when a run is refused");
}

#[test]
fn a_difference_picture_is_never_written_over_a_picture_compared() {
    let d = scratch("diff-over");
    let (a, b) = (d.join("a.png"), d.join("b.png"));
    png(&a, 10);
    png(&b, 200);
    let before = (std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap());
    for out in [&a, &b] {
        let err = refused(&d, &["compare", s(&a), s(&b), "--diff", s(out)]);
        assert!(err.contains("would replace"), "{err}");
        assert_eq!((std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap()), before, "a picture was changed");
    }
    let diff = d.join("diff.png");
    succeeds(&d, &["compare", s(&a), s(&b), "--diff", s(&diff)]);
    assert!(diff.is_file());
}

// ---- the bench commands ----------------------------------------------------------------------------------------------

#[test]
fn a_bench_never_clears_a_folder_it_did_not_make() {
    let d = scratch("bench-work");
    let photos = d.join("photos");
    std::fs::create_dir_all(&photos).unwrap();
    png(&photos.join("a.png"), 10);
    let (work, out) = (d.join("work"), d.join("out"));
    let kept: Vec<_> = [work.join("lib"), work.join("lib-browse"), work.join("lib-add"), work.join("lib-copy"), out.join("work/lib")]
        .into_iter()
        .map(|folder| {
            std::fs::create_dir_all(&folder).unwrap();
            let file = folder.join("keep.txt");
            std::fs::write(&file, "mine").unwrap();
            file
        })
        .collect();
    let there = |args: &[&str]| {
        for f in &kept {
            assert_eq!(std::fs::read_to_string(f).unwrap_or_default(), "mine", "{args:?} removed {f:?}");
        }
    };
    for args in [
        vec!["bench-tiers", s(&photos), "--work", s(&work), "--out", s(&d.join("out2"))],
        vec!["bench-tiers", s(&photos), "--out", s(&out)],
        vec!["bench-cull", s(&photos), "--work", s(&work)],
    ] {
        let err = refused(&d, &args);
        assert!(err.contains("not made by a bench"), "{args:?}: {err}");
        there(&args);
    }
    // each of bench-cull's folders in turn
    for name in ["lib-add", "lib-copy"] {
        let w = d.join(format!("work-{name}"));
        std::fs::create_dir_all(w.join(name)).unwrap();
        std::fs::write(w.join(name).join("keep.txt"), "mine").unwrap();
        refused(&d, &["bench-cull", s(&photos), "--work", s(&w)]);
        assert_eq!(std::fs::read_to_string(w.join(name).join("keep.txt")).unwrap_or_default(), "mine", "{name}");
    }
    // a folder a bench made is cleared and used again
    let own = d.join("own");
    succeeds(&d, &["bench-cull", s(&photos), "--work", s(&own)]);
    succeeds(&d, &["bench-cull", s(&photos), "--work", s(&own)]);
}

#[test]
fn a_bench_times_only_what_loaded_on_as_many_threads_as_the_app_has() {
    // (a PNG has no camera preview, so it is one that did not load)
    let d = scratch("bench-counts");
    let photos = d.join("photos");
    std::fs::create_dir_all(&photos).unwrap();
    png(&photos.join("a.png"), 10);
    std::fs::write(photos.join("broken.jpg"), b"\xff\xd8not a picture").unwrap();
    let json_out = d.join("bench.json");
    succeeds(&d, &["bench-cull", s(&photos), "--n", "0", "--work", s(&d.join("work")), "--json", s(&json_out)]);
    let v: Value = serde_json::from_slice(&std::fs::read(&json_out).unwrap()).unwrap();
    assert_eq!(v["threads"], lcc_ui_egui::render::default_worker_threads(), "as many as the app renders with: {v}");
    let (count, missing) = (v["thumbs"]["count"].as_u64().unwrap(), v["thumbs"]["missing"].as_u64().unwrap());
    assert_eq!(count + missing, v["browse"]["photos"].as_u64().unwrap(), "{v}");
    assert!(missing >= 1, "the broken file was timed as a thumbnail: {v}");
    // the result is never written over one of the photos
    let before = std::fs::read(photos.join("a.png")).unwrap();
    let err = refused(&d, &["bench-cull", s(&photos), "--n", "0", "--work", s(&d.join("work")), "--json", s(&photos.join("a.png"))]);
    assert!(err.contains("would replace"), "{err}");
    assert_eq!(std::fs::read(photos.join("a.png")).unwrap(), before);
}

// ---- each command once, on disk --------------------------------------------------------------------------------------

#[test]
fn a_saved_calibration_brightens_the_corners_when_rendered_with() {
    let d = scratch("vc");
    let (a, b, map, settings) = (d.join("a.dng"), d.join("b.dng"), d.join("map.json"), d.join("settings.json"));
    std::fs::write(&a, diffuser_dng(0.7, 1)).unwrap();
    std::fs::write(&b, diffuser_dng(0.5, 2)).unwrap();
    let out = succeeds(&d, &["vignetting-calibration", s(&a), "--check", s(&b), "--save", s(&map), "--save-settings", s(&settings), "--json"]);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert!(v["falloff"].is_object() && v["check"].is_object(), "{v}");
    let map: Value = serde_json::from_slice(&std::fs::read(&map).unwrap()).unwrap();
    assert!(map["grid"].is_array(), "{map}");
    // the command line and the app's Create measure one reference alike
    let measured = lcc_engine::cmd::vignetting_calibration::measure(s(&a), "a.dng", None).unwrap();
    let partial: Value = serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
    assert_eq!(partial["optics"]["vignetting_calibration_map"], serde_json::to_value(&measured.map).unwrap());
    let (plain, corrected) = (d.join("plain.png"), d.join("corrected.png"));
    succeeds(&d, &["render", s(&b), "-o", s(&plain)]);
    succeeds(&d, &["render", s(&b), "-o", s(&corrected), "--settings", s(&settings)]);
    let (plain, corrected) = (corner_mean(&plain), corner_mean(&corrected));
    assert!(corrected > plain + 10.0, "the saved settings did not correct the corners: {plain:.1} → {corrected:.1}");
}

#[test]
fn a_calibration_refuses_what_it_cannot_use() {
    let d = scratch("vc-bad");
    let (a, junk, out) = (d.join("a.dng"), d.join("junk.dng"), d.join("map.json"));
    std::fs::write(&a, diffuser_dng(0.7, 1)).unwrap();
    std::fs::write(&junk, b"II*\0not a raw").unwrap();
    // a picture of something, not a flat field: brightness falls across the frame, as no lens does
    let scene = d.join("scene.dng");
    std::fs::write(&scene, gradient_dng()).unwrap();
    for args in [
        vec!["vignetting-calibration"],
        vec!["vignetting-calibration", s(&a), s(&a)],
        vec!["vignetting-calibration", s(&junk), "--save", s(&out)],
        vec!["vignetting-calibration", "no-such.dng", "--save", s(&out)],
        vec!["vignetting-calibration", s(&a), "--grid"],
        vec!["vignetting-calibration", s(&a), "--grid", "-1"],
        vec!["vignetting-calibration", s(&a), "--smooth", "nan", "--save", s(&out)],
        vec!["vignetting-calibration", s(&a), "--smooth", "inf", "--save", s(&out)],
        vec!["vignetting-calibration", s(&a), "--frobnicate"],
    ] {
        refused(&d, &args);
        assert!(!out.exists(), "{args:?} wrote a map");
    }
    let err = refused(&d, &["vignetting-calibration", s(&scene), "--save", s(&out)]);
    assert!(err.contains("flat"), "{err}");
    assert!(!out.exists(), "a photo of a scene was saved as a calibration");
}

/// A raw whose brightness falls from one side of the frame to the other: not a flat field.
fn gradient_dng() -> Vec<u8> {
    use lcc_raw::{BlackLevel, Cfa, ColorData, DngWriteOptions, OpcodeLists, RawData, RawFormat, RawImage, Rect};
    let (w, h) = (960usize, 640usize);
    let data = (0..w * h).map(|i| (64.0 + 3000.0 * (1.0 - 0.95 * (i % w) as f64 / w as f64)) as u16).collect();
    let raw = RawImage {
        format: RawFormat::Dng,
        width: w,
        height: h,
        cpp: 1,
        data: RawData::U16(data),
        cfa: Cfa::bayer("RGGB"),
        bits: 12,
        black: BlackLevel::uniform(64.0),
        white: vec![4095.0],
        active_area: Rect::new(0, 0, w, h),
        crop: Rect::new(0, 0, w, h),
        orientation: lcc_geom::Orientation::Normal,
        color: ColorData {
            illuminant: [21, 0],
            color_matrix: [Some(lcc_color::Mat3::IDENTITY), None],
            as_shot_neutral: Some([1.0, 1.0, 1.0]),
            ..Default::default()
        },
        wb_multipliers: None,
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: OpcodeLists::default(),
        metadata: lcc_meta::Metadata { make: Some("Test".into()), model: Some("Flat Cam".into()), ..Default::default() },
        lens_metadata: Default::default(),
    };
    lcc_raw::write_dng(&raw, &DngWriteOptions::default()).unwrap()
}

#[test]
fn bench_tiers_writes_its_numbers_and_renders() {
    let d = scratch("tiers");
    let photos = d.join("photos");
    std::fs::create_dir_all(&photos).unwrap();
    png(&photos.join("a.png"), 10);
    png(&photos.join("b.png"), 200);
    // a photo whose numbers cannot be written (a folder is where its picture goes): it fails, the others are kept
    png(&photos.join("c.png"), 90);
    let out = d.join("out");
    std::fs::create_dir_all(out.join("c-t1.ppm")).unwrap();
    // twice: the second run clears the library the first made
    for _ in 0..2 {
        succeeds(&d, &["bench-tiers", s(&photos), "--out", s(&out)]);
        let v: Value = serde_json::from_slice(&std::fs::read(out.join("tiers.json")).unwrap()).unwrap();
        assert_eq!((v["summary"]["photos"].as_u64(), v["summary"]["failed"].as_u64()), (Some(2), Some(1)), "{v}");
        assert_eq!(v["failed"][0]["photo"], "c", "{v}");
        assert!(out.join("a-t1.ppm").is_file() && out.join("b-t3.ppm").is_file());
    }
    for args in [vec!["bench-tiers"], vec!["bench-tiers", s(&photos)], vec!["bench-tiers", "/no/such/folder", "--out", s(&out)]] {
        refused(&d, &args);
    }
    refused(&d, &["bench-tiers", s(&photos), "--out", s(&out), "--files", "x"]);
}

#[test]
fn synthetic_frames_are_written_and_merge() {
    let d = scratch("merge");
    let (frames, merged) = (d.join("frames"), d.join("merged"));
    let listed = succeeds(&d, &["synth-merge", "hdr", "-o", s(&frames)]);
    let files: Vec<&str> = listed.lines().collect();
    assert_eq!(files.len(), 3, "{listed}");
    assert!(files.iter().all(|f| Path::new(f).is_file()), "{listed}");
    std::fs::create_dir_all(&merged).unwrap();
    let out = succeeds(&d, &["merge", "hdr", files[0], files[1], files[2], "--output-dir", s(&merged)]);
    let v: Value = serde_json::from_str(&out).unwrap();
    let written: Vec<_> = std::fs::read_dir(&merged).unwrap().map(|e| e.unwrap().path()).collect();
    assert!(written.iter().any(|p| p.extension().is_some_and(|x| x == "dng")), "{v}: {written:?}");
    for args in [
        vec!["synth-merge"],
        vec!["synth-merge", "hdr"],
        vec!["synth-merge", "nothing", "-o", s(&frames)],
        vec!["synth-merge", "hdr", "-o"],
        vec!["merge"],
        vec!["merge", "hdr"],
        vec!["merge", "nothing"],
        vec!["merge", "hdr", "no-such.dng"],
        vec!["merge", "panorama", files[0], files[1], "--boundary-warp", "nan"],
        vec!["merge", "hdr", files[0], files[1], "--bracket", "x"],
    ] {
        refused(&d, &args);
    }
    let err = refused(&d, &["merge", "panorama", files[0], files[1], "--boundary-warp", "inf"]);
    assert!(err.contains("--boundary-warp"), "{err}");
}

#[test]
fn the_generative_fill_stand_in_listens_where_it_says() {
    let d = scratch("mock");
    let mut child = cli(&d, &["genfill-mock", "--port", "0", "--fill", "mean"]).stderr(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    std::io::BufReader::new(child.stderr.take().unwrap()).read_line(&mut line).unwrap();
    let addr = line.split("http://").nth(1).and_then(|r| r.split_whitespace().next()).map(str::to_string);
    // it serves until it is stopped
    std::thread::sleep(std::time::Duration::from_millis(500));
    let ended = child.try_wait().unwrap();
    assert!(ended.is_none(), "{ended:?}: {line}");
    let connected = addr.as_deref().map(std::net::TcpStream::connect);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(matches!(connected, Some(Ok(_))), "{line}");
    for args in [
        vec!["genfill-mock", "--port"],
        vec!["genfill-mock", "--port", "70000"],
        vec!["genfill-mock", "--fill", "magic"],
        vec!["genfill-mock", "--key"],
        vec!["genfill-mock", "--frobnicate"],
    ] {
        refused(&d, &args);
    }
}

#[test]
fn cull_analyzes_the_folder_it_is_given_and_badges_only_that() {
    let d = scratch("cull");
    // (the shell's working folder is the resolved one, so the photos are imported by that spelling too)
    let root = d.canonicalize().unwrap();
    let (one, two, lib) = (root.join("one"), root.join("two"), root.join("lib"));
    std::fs::create_dir_all(&one).unwrap();
    std::fs::create_dir_all(&two).unwrap();
    png(&one.join("a.png"), 10);
    png(&two.join("b.png"), 200);
    succeeds(&d, &["run", "--library", s(&lib), "--import", s(&one), "--import", s(&two), "library.info"]);
    // the folder typed as a relative path, as at a shell
    let o = cli(&d, &["cull", "--library", s(&lib), "one"]).current_dir(&root).output().unwrap();
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success(), "{out}{}", String::from_utf8_lossy(&o.stderr));
    let line: Value = serde_json::from_str(out.lines().last().unwrap()).unwrap();
    assert_eq!(line["result"]["measured"], 1, "{out}");
    // a badge goes on the photos named, whatever is selected when the library opens
    let changed = |args: &[&str]| -> u64 {
        let out = succeeds(&d, args);
        let line: Value = serde_json::from_str(out.lines().last().unwrap()).unwrap();
        line["result"]["changed"].as_u64().unwrap_or_else(|| panic!("{out}"))
    };
    assert_eq!(changed(&["cull", "--library", s(&lib), s(&one), "--set-badge", "reject"]), 1);
    assert_eq!(changed(&["cull", "--library", s(&lib), "--scope", "catalog", "--set-badge", "select"]), 2);
}

#[test]
fn a_command_that_would_keep_nothing_is_refused() {
    let d = scratch("nowhere");
    let photos = d.join("photos");
    std::fs::create_dir_all(&photos).unwrap();
    png(&photos.join("a.png"), 10);
    // without a library the session is in memory: nothing is catalogued to work on, and nothing is kept
    let link = lcc_engine::link::sync_link(s(&photos));
    for args in [
        vec!["cull", s(&photos)],
        vec!["quality-scan", s(&photos)],
        vec!["quality-scan"],
        vec!["sync-folder", s(&photos)],
        vec!["sync-folder", s(&photos), "--import", s(&photos)],
        vec!["open-url", &link],
    ] {
        let err = refused(&d, &args);
        assert!(err.contains("--library"), "{args:?}: {err}");
    }
}

#[test]
fn settings_that_are_two_presets_are_refused() {
    let d = scratch("two-presets");
    let (input, out, preset) = (d.join("in.png"), d.join("out.png"), d.join("two.lcpreset"));
    png(&input, 10);
    succeeds(
        &d,
        &[
            "run",
            "--import",
            s(&input),
            "develop.set",
            "control=light.exposure",
            "value=1",
            "preset.create",
            "name=One",
            "preset.export",
            &format!("path={}", preset.display()),
        ],
    );
    let mut file: Value = serde_json::from_slice(&std::fs::read(&preset).unwrap()).unwrap();
    let first = file["presets"][0].clone();
    file["presets"].as_array_mut().unwrap().push(first);
    std::fs::write(&preset, serde_json::to_vec(&file).unwrap()).unwrap();
    let err = refused(&d, &["render", s(&input), "-o", s(&out), "--settings", s(&preset)]);
    assert!(err.contains("2 presets"), "{err}");
    assert!(!out.exists(), "nothing is written when the settings can't be used");
}

#[test]
fn headless_options_are_refused_with_connect_before_anything_is_reached() {
    let d = scratch("connect-headless");
    let lib = d.join("lib");
    // (nothing listens on port 1: a run that went on would say the app is not reachable)
    for extra in [vec!["--library", s(&lib)], vec!["--demo"], vec!["--import", s(&lib)], vec!["--shared-settings"]] {
        let mut args = vec!["run", "--connect", "127.0.0.1:1"];
        args.extend(extra);
        args.push("library.info");
        let err = refused(&d, &args);
        assert!(err.contains("headless mode only"), "{args:?}: {err}");
    }
    assert!(!lib.exists());
}

#[test]
fn run_and_mcp_refuse_an_empty_address() {
    let d = scratch("empty-address");
    for args in [
        vec!["run", "--connect", "", "library.info"],
        vec!["run", "--connect=", "library.info"],
        vec!["mcp", "--connect", ""],
        vec!["mcp", "--connect="],
    ] {
        let err = refused(&d, &args);
        assert!(err.contains("address is empty"), "{args:?}: {err}");
    }
    // a bare port is that port on this computer (nothing listens on port 1)
    let err = refused(&d, &["run", "--connect", "1", "library.info"]);
    assert!(err.contains("127.0.0.1:1"), "{err}");
}

/// `calibrate --max`: 0 takes every raw, a limit that the folder reaches or passes takes them all too, and a smaller
/// one takes files spread over the whole list, not the first ones. (The files are not really raws: only which are
/// taken is looked at.)
#[test]
fn calibrate_takes_at_most_max_raws_spread_over_the_folder() {
    let d = scratch("calibrate-max");
    let raws = d.join("raws");
    std::fs::create_dir_all(&raws).unwrap();
    for k in 0..6 {
        std::fs::write(raws.join(format!("shot{k}.nef")), b"not a raw").unwrap();
    }
    let out = d.join("profiles");
    let all: &[usize] = &[0, 1, 2, 3, 4, 5];
    for (max, taken) in [("0", all), ("6", all), ("7", all), ("5", &[0, 1, 2, 3, 4][..]), ("3", &[0, 2, 4]), ("2", &[0, 3]), ("1", &[0])] {
        let log = refused(&d, &["calibrate", "--max", max, "--out", s(&out), s(&raws)]);
        assert!(log.contains(&format!("calibrate: {} of 6 raw files", taken.len())), "--max {max}: {log}");
        let read: Vec<usize> = all.iter().copied().filter(|k| log.contains(&format!("shot{k}.nef"))).collect();
        assert_eq!(read, taken, "--max {max}: {log}");
    }
    for bad in ["-1", "many", ""] {
        assert!(refused(&d, &["calibrate", "--max", bad, s(&raws)]).contains("--max needs a number"), "{bad:?}");
    }
}

/// A library with a restore that stopped between setting the old file aside and moving the backup's file in.
fn interrupted_restore(d: &Path) -> std::path::PathBuf {
    use lcc_engine::catalog::restore_journal::{self as rj, Direction, FORMAT, Kind, RestoreJournal, Restored, Target};
    let lib = d.join("lib");
    succeeds(d, &["run", "--library", s(&lib), "library.info"]);
    let stamp = "2026-12-15 120000";
    let (aside, staged) = (rj::aside_dir(&lib, stamp), rj::staged_dir(&lib, stamp));
    std::fs::create_dir_all(&aside).unwrap();
    std::fs::create_dir_all(&staged).unwrap();
    let _ = std::fs::remove_file(lib.join("people.json"));
    std::fs::write(aside.join("people.json"), "old").unwrap();
    std::fs::write(staged.join("people.json"), "new").unwrap();
    let journal = RestoreJournal {
        format: FORMAT,
        stamp: stamp.to_string(),
        backup: "a backup".to_string(),
        direction: Direction::Forward,
        targets: vec![Target { path: "people.json".into(), kind: Kind::Replace, original: true, folder: false, bytes: 3, files: 1 }],
        installing: false,
        restored: Some(Restored::default()),
    };
    rj::write(&lib, &journal).unwrap();
    lib
}

#[test]
fn finish_completes_an_interrupted_restore_and_rollback_puts_it_back() {
    for (flag, holds, says) in [("--finish", "new", "finished"), ("--rollback", "old", "rolled back")] {
        let d = scratch(&format!("restore{flag}"));
        let lib = interrupted_restore(&d);
        let (ok, out, err) = run(&d, &["restore", "--library", s(&lib), flag, "--no-open"]);
        assert!(ok, "{flag}: {out}{err}");
        assert!(err.contains(says), "{flag}: {err}");
        assert_eq!(std::fs::read_to_string(lib.join("people.json")).unwrap(), holds, "{flag}");
    }
}

#[test]
fn restore_refuses_what_it_would_ignore() {
    let d = scratch("restore-ignored");
    let lib = interrupted_restore(&d);
    let l = s(&lib);
    for args in [
        vec!["restore", "--library", l, "--finish", "--confirm"],
        vec!["restore", "--library", l, "--finish", "--connect"],
        vec!["restore", "--library", l, "--finish", "--connect", "1"],
        vec!["restore", "--library", l, "--rollback", "--connect=127.0.0.1:1"],
        vec!["restore", "--library", l, "--rollback", "--backup", "x"],
        vec!["restore", "--library", l, "--rollback", "--stamp", "x"],
        vec!["restore", "--library", l, "--finish", "--expect", "ab"],
        vec!["restore", "--library", l, "--finish", "--caches", "keep"],
        vec!["restore", "--library", l, "--list", "--confirm"],
        vec!["restore", "--library", l, "--list", "--caches", "keep"],
        vec!["restore", "--library", l, "--undo", "--confirm"],
        vec!["restore", "--library", l, "--undo", "--backup", "x"],
        vec!["restore", "--library", l, "--list", "--stamp", "x"],
        vec!["restore", "--library", l, "--stamp", "x"],
        vec!["restore", "--library", l, "--list", "--no-open"],
        vec!["restore", "--finish"],
        vec!["restore", "--library", l, "--finish", "--rollback"],
        vec!["restore", "--library"],
        vec!["restore", "--caches", "all"],
    ] {
        refused(&d, &args);
        assert!(!lib.join("people.json").exists(), "{args:?} carried the restore on");
    }
}
