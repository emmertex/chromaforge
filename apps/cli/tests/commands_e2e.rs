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

// ---- each command once, on disk --------------------------------------------------------------------------------------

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

