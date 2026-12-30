//! The filter ABI end to end with WAT fixtures: well-behaved filters (invert, a neighbourhood filter
//! needing overlap, a position-dependent gradient) and hostile modules (traps, infinite loops, memory
//! bombs, imports, bad manifests, NaN output), which must fail with an error, quickly, leaving the
//! image untouched.

use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use lcc_filters::manifest::{MAX_MANIFEST_BYTES, Manifest};
use lcc_filters::{Error, Filter, FrameInfo, ImageSource, Limits, MAX_MERGE, MAX_MERGE_BYTES, Registry, is_filter_module};
use serde_json::{Value, json};

const PAGE: usize = 65_536;

/// A module implementing the ABI: `manifest` JSON, `version`, `filter` body (params
/// `$buf $len $w $h $ch $fmt $pp $pl`, result i32) and extra module items.
fn module(manifest: &str, version: i32, filter: &str, extra: &str) -> Vec<u8> {
    let escaped = manifest.replace('\\', "\\\\").replace('"', "\\\"");
    let src = format!(
        r#"(module
  {extra}
  (memory (export "memory") {pages})
  (data (i32.const 16) "{escaped}")
  (func (export "pc_abi_version") (result i32) (i32.const {version}))
  (func (export "pc_manifest") (result i64)
    (i64.or (i64.shl (i64.const {len}) (i64.const 32)) (i64.const 16)))
  (func (export "pc_alloc") (param $n i32) (result i32) (local $old i32)
    (local.set $old (memory.grow (i32.shr_u (i32.add (local.get $n) (i32.const 65535)) (i32.const 16))))
    (if (result i32) (i32.eq (local.get $old) (i32.const -1))
      (then (i32.const 0)) (else (i32.mul (local.get $old) (i32.const 65536)))))
  ;; The integer after `"K":` in the params JSON (K one ASCII char), or 0.
  (func $num (param $pp i32) (param $pl i32) (param $k i32) (result i32)
    (local $i i32) (local $end i32) (local $v i32) (local $neg i32) (local $c i32)
    (local.set $end (i32.add (local.get $pp) (i32.sub (local.get $pl) (i32.const 4))))
    (local.set $i (local.get $pp))
    (block $found (loop $scan
      (br_if $found (i32.and (i32.and
        (i32.eq (i32.load8_u (local.get $i)) (i32.const 34))
        (i32.eq (i32.load8_u offset=1 (local.get $i)) (local.get $k)))
        (i32.and (i32.eq (i32.load8_u offset=2 (local.get $i)) (i32.const 34))
                 (i32.eq (i32.load8_u offset=3 (local.get $i)) (i32.const 58)))))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $scan (i32.lt_u (local.get $i) (local.get $end)))
      (return (i32.const 0))))
    (local.set $i (i32.add (local.get $i) (i32.const 4)))
    (if (i32.eq (i32.load8_u (local.get $i)) (i32.const 45))
      (then (local.set $neg (i32.const 1)) (local.set $i (i32.add (local.get $i) (i32.const 1)))))
    (block $done (loop $digits
      (local.set $c (i32.sub (i32.load8_u (local.get $i)) (i32.const 48)))
      (br_if $done (i32.gt_u (local.get $c) (i32.const 9)))
      (local.set $v (i32.add (i32.mul (local.get $v) (i32.const 10)) (local.get $c)))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br $digits)))
    (if (result i32) (local.get $neg) (then (i32.sub (i32.const 0) (local.get $v))) (else (local.get $v))))
  (func (export "pc_filter") (param $buf i32) (param $len i32) (param $w i32) (param $h i32)
    (param $ch i32) (param $fmt i32) (param $pp i32) (param $pl i32) (result i32)
    (local $i i32) (local $x i32) (local $y i32) (local $p i32)
    {filter})
)"#,
        len = manifest.len(),
        // room for the manifest itself
        pages = (16 + manifest.len()) / PAGE + 1,
    );
    wat::parse_str(&src).unwrap_or_else(|e| panic!("bad test WAT: {e}\n{src}"))
}

fn manifest(extra: &str) -> String {
    format!(r#"{{"id":"test.filter","name":"Test","version":"1","kind":"filter"{extra}}}"#)
}

fn ok_module(filter: &str) -> Vec<u8> {
    module(&manifest(""), 1, filter, "")
}

/// 1 - v for every sample.
const INVERT: &str = r#"
    (block $d (loop $l
      (br_if $d (i32.ge_u (local.get $i) (local.get $len)))
      (local.set $p (i32.add (local.get $buf) (local.get $i)))
      (f32.store (local.get $p) (f32.sub (f32.const 1) (f32.load (local.get $p))))
      (local.set $i (i32.add (local.get $i) (i32.const 4)))
      (br $l)))
    (i32.const 0)"#;

/// Every sample takes the value of the pixel to its left (needs one pixel of overlap).
const SHIFT_RIGHT: &str = r#"
    (local.set $y (i32.const 0))
    (block $dy (loop $ly
      (br_if $dy (i32.ge_u (local.get $y) (local.get $h)))
      (local.set $x (i32.sub (local.get $w) (i32.const 1)))
      (block $dx (loop $lx
        (br_if $dx (i32.lt_s (local.get $x) (i32.const 1)))
        (local.set $p (i32.add (local.get $buf)
          (i32.mul (i32.const 12) (i32.add (i32.mul (local.get $y) (local.get $w)) (local.get $x)))))
        (f32.store (local.get $p) (f32.load (i32.sub (local.get $p) (i32.const 12))))
        (f32.store offset=4 (local.get $p) (f32.load offset=4 (i32.sub (local.get $p) (i32.const 12))))
        (f32.store offset=8 (local.get $p) (f32.load offset=8 (i32.sub (local.get $p) (i32.const 12))))
        (local.set $x (i32.sub (local.get $x) (i32.const 1)))
        (br $lx)))
      (local.set $y (i32.add (local.get $y) (i32.const 1)))
      (br $ly)))
    (i32.const 0)"#;

/// R = absolute column, G = absolute row in the full image (from `_image.x`/`_image.y`), B = 0.5.
const GRADIENT: &str = r#"
    (local $ox i32) (local $oy i32)
    (local.set $ox (call $num (local.get $pp) (local.get $pl) (i32.const 120)))
    (local.set $oy (call $num (local.get $pp) (local.get $pl) (i32.const 121)))
    (block $dy (loop $ly
      (br_if $dy (i32.ge_u (local.get $y) (local.get $h)))
      (local.set $x (i32.const 0))
      (block $dx (loop $lx
        (br_if $dx (i32.ge_u (local.get $x) (local.get $w)))
        (local.set $p (i32.add (local.get $buf)
          (i32.mul (i32.const 12) (i32.add (i32.mul (local.get $y) (local.get $w)) (local.get $x)))))
        (f32.store (local.get $p) (f32.convert_i32_s (i32.add (local.get $ox) (local.get $x))))
        (f32.store offset=4 (local.get $p) (f32.convert_i32_s (i32.add (local.get $oy) (local.get $y))))
        (f32.store offset=8 (local.get $p) (f32.const 0.5))
        (local.set $x (i32.add (local.get $x) (i32.const 1)))
        (br $lx)))
      (local.set $y (i32.add (local.get $y) (i32.const 1)))
      (br $ly)))
    (i32.const 0)"#;

const NAN_OUT: &str = r#"
    (block $d (loop $l
      (br_if $d (i32.ge_u (local.get $i) (local.get $len)))
      (f32.store (i32.add (local.get $buf) (local.get $i)) (f32.const nan))
      (local.set $i (i32.add (local.get $i) (i32.const 4)))
      (br $l)))
    (i32.const 0)"#;

fn image(w: usize, h: usize) -> Vec<f32> {
    (0..w * h * 3).map(|i| ((i * 37) % 101) as f32 / 100.0).collect()
}

fn small_bands() -> Limits {
    // about 40 px per band, so even small test images are cut into many bands
    Limits { band_bytes: 40 * 12, ..Limits::default() }
}

fn run(f: &Filter, img: &mut [f32], w: u32, h: u32, frame: FrameInfo) -> lcc_filters::Result<()> {
    f.apply_rgb(img, w, h, frame, &json!({}), &AtomicBool::new(false))
}

#[test]
fn invert_inverts_every_sample() {
    let f = Filter::load(&ok_module(INVERT), small_bands()).unwrap();
    assert_eq!(f.id(), "test.filter");
    assert_eq!(f.module_hash().len(), 64);
    let (w, h) = (23, 17);
    let orig = image(w, h);
    let mut img = orig.clone();
    run(&f, &mut img, w as u32, h as u32, FrameInfo::whole(w as u32, h as u32)).unwrap();
    for (a, b) in img.iter().zip(&orig) {
        assert!((a - (1.0 - b)).abs() < 1e-6);
    }
}

#[test]
fn module_hash_tells_builds_apart() {
    let a = Filter::load(&ok_module(INVERT), Limits::default()).unwrap();
    let b = Filter::load(&ok_module(NAN_OUT), Limits::default()).unwrap();
    let a2 = Filter::load(&ok_module(INVERT), Limits::default()).unwrap();
    assert_ne!(a.module_hash(), b.module_hash());
    assert_eq!(a.module_hash(), a2.module_hash());
}

#[test]
fn overlap_makes_neighbourhood_filters_seamless_across_bands() {
    let bytes = module(&manifest(r#","overlap":1"#), 1, SHIFT_RIGHT, "");
    let (w, h) = (31, 19);
    let orig = image(w, h);
    // each pixel takes its left neighbour; the first column repeats itself (edge)
    let mut want = orig.clone();
    for y in 0..h {
        for x in 1..w {
            for c in 0..3 {
                want[(y * w + x) * 3 + c] = orig[(y * w + x - 1) * 3 + c];
            }
        }
    }
    for limits in [Limits::default(), small_bands()] {
        let f = Filter::load(&bytes, limits).unwrap();
        let mut img = orig.clone();
        run(&f, &mut img, w as u32, h as u32, FrameInfo::whole(w as u32, h as u32)).unwrap();
        assert_eq!(img, want);
    }
}

#[test]
fn position_dependent_filters_line_up_across_bands_and_tiles() {
    let f = Filter::load(&ok_module(GRADIENT), small_bands()).unwrap();
    let (w, h) = (29, 13);
    let frame = FrameInfo { x: 100, y: 40, full_w: 400, full_h: 300, ..FrameInfo::default() };
    let mut img = image(w, h);
    run(&f, &mut img, w as u32, h as u32, frame).unwrap();
    for y in 0..h {
        for x in 0..w {
            let px = &img[(y * w + x) * 3..][..3];
            assert_eq!(px, [(100 + x) as f32, (40 + y) as f32, 0.5], "pixel {x},{y}");
        }
    }
}

#[test]
fn non_finite_output_keeps_the_original() {
    let f = Filter::load(&ok_module(NAN_OUT), Limits::default()).unwrap();
    let orig = image(8, 8);
    let mut img = orig.clone();
    run(&f, &mut img, 8, 8, FrameInfo::whole(8, 8)).unwrap();
    assert_eq!(img, orig);
}

#[test]
fn params_are_resolved_against_the_manifest() {
    let bytes = module(&manifest(r#","params":{"amount":{"type":"number","min":0,"max":1,"default":0.5}}"#), 1, INVERT, "");
    let f = Filter::load(&bytes, Limits::default()).unwrap();
    let mut img = image(4, 4);
    let no = AtomicBool::new(false);
    assert!(matches!(f.apply_rgb(&mut img, 4, 4, FrameInfo::whole(4, 4), &json!({"amount": "lots"}), &no), Err(Error::Params(_))));
    assert!(f.apply_rgb(&mut img, 4, 4, FrameInfo::whole(4, 4), &json!({"amount": 9}), &no).is_ok());
}

#[test]
fn cancellation_stops_the_run_and_keeps_the_image() {
    let f = Filter::load(&ok_module(INVERT), small_bands()).unwrap();
    let orig = image(20, 20);
    let mut img = orig.clone();
    let r = f.apply_rgb(&mut img, 20, 20, FrameInfo::whole(20, 20), &json!({}), &AtomicBool::new(true));
    assert_eq!(r, Err(Error::Cancelled));
    assert_eq!(img, orig);
}

#[test]
fn wrong_buffer_size_is_an_error() {
    let f = Filter::load(&ok_module(INVERT), Limits::default()).unwrap();
    let mut img = image(4, 4);
    assert!(run(&f, &mut img, 5, 4, FrameInfo::whole(5, 4)).is_err());
    assert!(run(&f, &mut img, u32::MAX, u32::MAX, FrameInfo::whole(1, 1)).is_err());
    let mut empty: Vec<f32> = Vec::new();
    assert!(run(&f, &mut empty, 0, 0, FrameInfo::default()).is_ok());
}

/// Hostile modules: loading or running each must fail with an error (not a panic or a hang),
/// leaving the image untouched.
#[test]
fn hostile_modules_fail_cleanly() {
    let limits = Limits { fuel_base: 2_000_000, fuel_per_sample: 1_000, wall_time_ms: 5_000, ..Limits::default() };
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("empty", Vec::new()),
        ("garbage", b"definitely not wasm".to_vec()),
        ("truncated", ok_module(INVERT)[..20].to_vec()),
        ("trap", ok_module("(unreachable)")),
        ("infinite loop", ok_module("(loop $l (br $l)) (i32.const 0)")),
        ("infinite loop in manifest", module(&manifest(""), 1, INVERT, "(func $spin (loop $l (br $l))) (start $spin)")),
        ("out of bounds", ok_module("(i32.store (i32.const -4) (i32.const 1)) (i32.const 0)")),
        ("error code", ok_module("(i32.const 7)")),
        ("imports", module(&manifest(""), 1, INVERT, r#"(import "wasi_snapshot_preview1" "fd_write" (func (param i32 i32 i32 i32) (result i32)))"#)),
        ("wrong abi version", module(&manifest(""), 2, INVERT, "")),
        ("bad manifest json", module("not json", 1, INVERT, "")),
        ("manifest bad id", module(r#"{"id":"a b","name":"x","kind":"filter"}"#, 1, INVERT, "")),
        ("manifest huge overlap", module(&manifest(r#","overlap":100000"#), 1, INVERT, "")),
        ("deep recursion", module(&manifest(""), 1, "(call $rec) (i32.const 0)", "(func $rec (call $rec))")),
    ];
    for (name, bytes) in cases {
        let t = Instant::now();
        let orig = image(32, 24);
        let mut img = orig.clone();
        let r = Filter::load(&bytes, limits.clone()).and_then(|f| run(&f, &mut img, 32, 24, FrameInfo::whole(32, 24)));
        assert!(r.is_err(), "{name}: hostile module must fail");
        assert_eq!(img, orig, "{name}: image must be untouched");
        assert!(t.elapsed() < Duration::from_secs(20), "{name}: took {:?}", t.elapsed());
    }
}

#[test]
fn infinite_loop_hits_the_instruction_budget() {
    let limits = Limits { fuel_base: 1_000_000, fuel_per_sample: 10, ..Limits::default() };
    let f = Filter::load(&ok_module("(loop $l (br $l)) (i32.const 0)"), limits).unwrap();
    let mut img = image(4, 4);
    assert!(matches!(run(&f, &mut img, 4, 4, FrameInfo::whole(4, 4)), Err(Error::Limit(_))));
}

#[test]
fn a_filters_memory_is_capped() {
    // little fuel: growing past a broken cap must run out of it long before the machine's memory
    let limits = Limits { max_memory_bytes: 16 * PAGE, fuel_base: 5_000_000, fuel_per_sample: 0, ..Limits::default() };
    // a valid filter whose memory is declared `pages` long
    let declaring = |pages: usize| {
        let extra = format!(r#"(data (i32.const {}) "x")"#, 2 * PAGE);
        let src = wat::parse_str(format!(
            r#"(module (memory (export "memory") {pages}) {extra}
  (data (i32.const 16) "{m}")
  (func (export "pc_abi_version") (result i32) (i32.const 1))
  (func (export "pc_manifest") (result i64) (i64.or (i64.shl (i64.const {len}) (i64.const 32)) (i64.const 16)))
  (func (export "pc_alloc") (param i32) (result i32) (i32.const 1024))
  (func (export "pc_filter") (param i32 i32 i32 i32 i32 i32 i32 i32) (result i32) (i32.const 0)))"#,
            m = manifest("").replace('"', "\\\""),
            len = manifest("").len(),
        ))
        .unwrap();
        Filter::load(&src, limits.clone())
    };
    declaring(16).expect("memory at the cap loads");
    let over = declaring(17).expect_err("one page over the cap");
    assert!(matches!(&over, Error::Limit(m) if m.contains("memory")), "{over:?}");

    // growing stops at the cap (`memory.grow` gives -1): the filter reports the size it reached
    let grow = r#"
    (block $d (loop $l (br_if $d (i32.eq (memory.grow (i32.const 1)) (i32.const -1))) (br $l)))
    (f32.store (local.get $buf) (f32.convert_i32_u (memory.size)))
    (i32.const 0)"#;
    let f = Filter::load(&ok_module(grow), limits.clone()).unwrap();
    let mut img = image(4, 4);
    run(&f, &mut img, 4, 4, FrameInfo::whole(4, 4)).unwrap();
    assert_eq!(img[0], 16.0, "pages");
}

#[test]
fn a_filter_that_outlasts_its_time_budget_is_stopped() {
    // far more fuel than the time budget lets it use, so it is the clock that stops it
    let limits = Limits { fuel_base: 2_000_000_000, fuel_per_sample: 0, wall_time_ms: 300, ..Limits::default() };
    let f = Filter::load(&ok_module("(loop $l (br $l)) (i32.const 0)"), limits).unwrap();
    let orig = image(4, 4);
    let mut img = orig.clone();
    assert_eq!(run(&f, &mut img, 4, 4, FrameInfo::whole(4, 4)), Err(Error::Limit("time budget".into())));
    assert_eq!(img, orig);
}

#[test]
fn a_module_and_its_manifest_are_held_to_their_size_caps() {
    let bytes = ok_module(INVERT);
    let limit = |max_module_bytes| Limits { max_module_bytes, ..Limits::default() };
    Filter::load(&bytes, limit(bytes.len())).expect("a module at the cap loads");
    let over = Filter::load(&bytes, limit(bytes.len() - 1)).expect_err("one byte over");
    assert!(matches!(&over, Error::Module(m) if m.contains("limit")), "{over:?}");

    let padded = |len: usize| {
        let text = manifest("");
        format!("{text}{}", " ".repeat(len - text.len()))
    };
    let at = padded(MAX_MANIFEST_BYTES);
    Manifest::parse(at.as_bytes()).expect("a manifest at the cap parses");
    Filter::load(&module(&at, 1, INVERT, ""), Limits::default()).expect("and loads");
    let over = padded(MAX_MANIFEST_BYTES + 1);
    let e = Manifest::parse(over.as_bytes()).expect_err("one byte over");
    assert!(matches!(&e, Error::Manifest(m) if m.contains("limit")), "{e:?}");
    let e = Filter::load(&module(&over, 1, INVERT, ""), Limits::default()).expect_err("nor loads");
    assert!(matches!(&e, Error::Manifest(m) if m.contains("limit")), "{e:?}");
}

#[test]
fn only_abi_version_one_loads() {
    Filter::load(&module(&manifest(""), 1, INVERT, ""), Limits::default()).expect("version 1");
    for version in [0, 2, -1, i32::MIN, i32::MAX] {
        let e = Filter::load(&module(&manifest(""), version, INVERT, ""), Limits::default()).expect_err("not this host's version");
        assert!(matches!(&e, Error::Abi(m) if m.contains("pc_abi_version")), "{version}: {e:?}");
    }
}

/// What the sniff looks for and what a load requires are the same four exports.
#[test]
fn every_export_the_sniff_looks_for_is_one_a_load_requires() {
    let whole = ok_module(INVERT);
    assert!(is_filter_module(&whole) && Filter::load(&whole, Limits::default()).is_ok());
    for name in ["pc_abi_version", "pc_manifest", "pc_alloc", "pc_filter"] {
        // the same module with that one export under another name
        let at = whole.windows(name.len()).position(|w| w == name.as_bytes()).unwrap_or_else(|| panic!("{name}"));
        let mut without = whole.clone();
        without[at] = b'x';
        assert!(!is_filter_module(&without), "{name}");
        assert!(Filter::load(&without, Limits::default()).is_err(), "{name}");
    }
}

#[test]
fn sniff_recognises_filter_modules() {
    assert!(is_filter_module(&ok_module(INVERT)));
    assert!(!is_filter_module(&wat::parse_str(r#"(module (func (export "run")))"#).unwrap()));
    assert!(!is_filter_module(b"\0asm"));
}

#[test]
fn registry_installs_lists_and_reports_bad_files() {
    let reg = Registry::new(Limits::default());
    let f = reg.install_bytes(&ok_module(INVERT)).unwrap();
    assert_eq!(reg.get("test.filter").map(|g| g.module_hash().to_string()), Some(f.module_hash().to_string()));
    assert_eq!(reg.list().len(), 1);
    assert!(reg.install_bytes(b"junk").is_err());
    assert!(reg.remove("test.filter"));
    assert!(!reg.remove("test.filter"));
    assert!(reg.get("test.filter").is_none());

    let dir = std::env::temp_dir().join(format!("lcc-filters-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("good.wasm"), ok_module(INVERT)).unwrap();
    std::fs::write(dir.join("bad.wasm"), b"nope").unwrap();
    std::fs::write(dir.join("readme.txt"), b"ignored").unwrap();
    let report = reg.load_folder(&dir).unwrap();
    assert_eq!(report.loaded, ["test.filter"]);
    assert_eq!(report.failed.len(), 1);
    assert!(reg.get("test.filter").and_then(|f| f.source().map(str::to_owned)).is_some());
    assert!(reg.install_path(&dir).is_err());
    assert!(reg.load_folder(&dir.join("missing")).is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn pc_analyze_is_optional_and_returns_json() {
    let plain = Filter::load(&ok_module(INVERT), Limits::default()).unwrap();
    assert!(!plain.has_analyze());
    let img = vec![0.5f32; 4 * 4 * 3];
    assert!(plain.analyze_rgb(&img, 4, 4, &json!({}), &AtomicBool::new(false)).is_err());

    let json = r#"{"base_r":200}"#;
    let extra = format!(
        r#"(data (i32.const 4096) "{}")
  (func (export "pc_analyze") (param i32 i32 i32 i32 i32 i32 i32 i32) (result i64)
    (i64.or (i64.shl (i64.const {}) (i64.const 32)) (i64.const 4096)))"#,
        json.replace('"', "\\\""),
        json.len()
    );
    let f = Filter::load(&module(&manifest(""), 1, INVERT, &extra), Limits::default()).unwrap();
    assert!(f.has_analyze());
    let r = f.analyze_rgb(&img, 4, 4, &json!({"encoding": "linear"}), &AtomicBool::new(false)).unwrap();
    assert_eq!(r, Some(json!({"base_r": 200})));
    // hostile input: wrong buffer size is an error, not a panic
    assert!(f.analyze_rgb(&img, 5, 5, &json!({}), &AtomicBool::new(false)).is_err());

    // a pc_analyze pointing outside memory errors
    let bad = r#"(func (export "pc_analyze") (param i32 i32 i32 i32 i32 i32 i32 i32) (result i64)
    (i64.or (i64.shl (i64.const 100) (i64.const 32)) (i64.const 0x7ffffff0)))"#;
    let f = Filter::load(&module(&manifest(""), 1, INVERT, bad), Limits::default()).unwrap();
    assert!(f.analyze_rgb(&img, 4, 4, &json!({}), &AtomicBool::new(false)).is_err());
}

#[test]
fn pc_merge_is_optional_and_combines_measurements() {
    let plain = Filter::load(&ok_module(INVERT), Limits::default()).unwrap();
    assert!(!plain.has_merge());
    let one = json!({"base_r": 200});
    assert!(plain.merge_analyses(std::slice::from_ref(&one), &json!({}), &AtomicBool::new(false)).is_err());

    let json = r#"{"base_r":150,"roll":true}"#;
    let extra = format!(
        r#"(data (i32.const 4096) "{}")
  (func (export "pc_merge") (param i32 i32 i32 i32 i32 i32 i32 i32) (result i64)
    (i64.or (i64.shl (i64.const {}) (i64.const 32)) (i64.const 4096)))"#,
        json.replace('"', "\\\""),
        json.len()
    );
    let f = Filter::load(&module(&manifest(""), 1, INVERT, &extra), Limits::default()).unwrap();
    assert!(f.has_merge() && !f.has_analyze());
    let r = f.merge_analyses(&[one.clone(), json!({"base_r": 100})], &json!({"encoding": "linear"}), &AtomicBool::new(false)).unwrap();
    assert_eq!(r, Some(json!({"base_r": 150, "roll": true})));
    // hostile input: no measurements, or too many, is an error, not a panic
    assert!(f.merge_analyses(&[], &json!({}), &AtomicBool::new(false)).is_err());
    let many: Vec<Value> = (0..=MAX_MERGE).map(|_| one.clone()).collect();
    assert!(f.merge_analyses(&many, &json!({}), &AtomicBool::new(false)).is_err());

    // a pc_merge pointing outside memory errors
    let bad = r#"(func (export "pc_merge") (param i32 i32 i32 i32 i32 i32 i32 i32) (result i64)
    (i64.or (i64.shl (i64.const 100) (i64.const 32)) (i64.const 0x7ffffff0)))"#;
    let f = Filter::load(&module(&manifest(""), 1, INVERT, bad), Limits::default()).unwrap();
    assert!(f.merge_analyses(&[one], &json!({}), &AtomicBool::new(false)).is_err());
}

#[test]
fn pc_merge_takes_measurements_up_to_its_count_and_size_limits() {
    let extra = r#"(func (export "pc_merge") (param i32 i32 i32 i32 i32 i32 i32 i32) (result i64) (i64.const 0))"#;
    let f = Filter::load(&module(&manifest(""), 1, INVERT, extra), Limits::default()).unwrap();
    let merge = |list: &[Value]| f.merge_analyses(list, &json!({}), &AtomicBool::new(false));
    let one = json!({"a": 1});
    assert_eq!(merge(&vec![one.clone(); MAX_MERGE]), Ok(None), "at the count limit");
    let e = merge(&vec![one; MAX_MERGE + 1]).expect_err("one more");
    assert!(matches!(&e, Error::Params(m) if m.contains("measurements")), "{e:?}");

    // `[{"a":"xx…"}]`: 10 bytes around the text
    let sized = |bytes: usize| vec![json!({"a": "x".repeat(bytes - 10)})];
    assert_eq!(serde_json::to_vec(&sized(MAX_MERGE_BYTES)).unwrap().len(), MAX_MERGE_BYTES);
    assert_eq!(merge(&sized(MAX_MERGE_BYTES)), Ok(None), "at the size limit");
    let e = merge(&sized(MAX_MERGE_BYTES + 1)).expect_err("one byte over");
    assert!(matches!(&e, Error::Params(m) if m.contains("limit")), "{e:?}");
}

/// Filter that dumps `params` JSON bytes into `$buf` (length in `[0]`, bytes as `f32` in `[1..]`)
/// and echoes `params` directly from `pc_analyze`.
fn echo_params_filter() -> Filter {
    let filter = r#"
    (local $cap i32) (local $n i32)
    (local.set $cap (i32.sub (i32.div_u (local.get $len) (i32.const 4)) (i32.const 1)))
    (local.set $n (select (local.get $pl) (local.get $cap) (i32.le_u (local.get $pl) (local.get $cap))))
    (f32.store (local.get $buf) (f32.convert_i32_u (local.get $pl)))
    (local.set $i (i32.const 0))
    (block $d (loop $l
      (br_if $d (i32.ge_u (local.get $i) (local.get $n)))
      (f32.store
        (i32.add (local.get $buf) (i32.mul (i32.add (local.get $i) (i32.const 1)) (i32.const 4)))
        (f32.convert_i32_u (i32.load8_u (i32.add (local.get $pp) (local.get $i)))))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br $l)))
    (i32.const 0)"#;
    let extra = r#"(func (export "pc_analyze") (param i32 i32 i32 i32 i32 i32) (param $pp i32) (param $pl i32) (result i64)
    (i64.or (i64.shl (i64.extend_i32_u (local.get $pl)) (i64.const 32)) (i64.extend_i32_u (local.get $pp))))"#;
    Filter::load(&module(&manifest(""), 1, filter, extra), Limits::default()).unwrap()
}

fn decode_echoed_params(img: &[f32]) -> Value {
    let len = img[0] as usize;
    let bytes: Vec<u8> = img[1..=len].iter().map(|&v| v as u8).collect();
    serde_json::from_slice(&bytes).unwrap()
}

#[test]
fn image_metadata_reports_draft_and_source() {
    let f = echo_params_filter();
    let no = AtomicBool::new(false);
    let (w, h) = (64u32, 64u32);

    // normal run: draft is false, draftScale/nativeCanvas*/source are omitted
    let mut img = image(w as usize, h as usize);
    f.apply_rgb(&mut img, w, h, FrameInfo::whole(w, h), &json!({}), &no).unwrap();
    let params = decode_echoed_params(&img);
    let im = &params["_image"];
    assert_eq!(im["draft"], false);
    assert!(im.get("draftScale").is_none());
    assert!(im.get("nativeCanvasWidth").is_none());
    assert!(im.get("nativeCanvasHeight").is_none());
    assert!(im.get("source").is_none());

    // draft run with an untagged 16-bit integer source: every draft and source field, no float
    let mut img = image(w as usize, h as usize);
    let draft_frame = FrameInfo {
        x: 10,
        y: 20,
        full_w: 2000,
        full_h: 1500,
        draft: true,
        draft_scale: Some(0.5),
        native_canvas_w: Some(4000),
        native_canvas_h: Some(3000),
        source: Some(ImageSource { origin: "untagged".into(), bits_per_sample: 16, float: false }),
    };
    f.apply_rgb(&mut img, w, h, draft_frame, &json!({}), &no).unwrap();
    let params = decode_echoed_params(&img);
    let im = &params["_image"];
    assert_eq!(im["draft"], true);
    assert!((im["draftScale"].as_f64().unwrap() - 0.5).abs() < 1e-6);
    assert_eq!(im["nativeCanvasWidth"], 4000);
    assert_eq!(im["nativeCanvasHeight"], 3000);
    assert_eq!(im["source"], json!({"origin": "untagged", "bitsPerSample": 16}));

    // float source adds `float`
    let mut img = image(w as usize, h as usize);
    let float_frame =
        FrameInfo { source: Some(ImageSource { origin: "container".into(), bits_per_sample: 32, float: true }), ..FrameInfo::whole(w, h) };
    f.apply_rgb(&mut img, w, h, float_frame, &json!({}), &no).unwrap();
    let params = decode_echoed_params(&img);
    assert_eq!(params["_image"]["draft"], false);
    assert_eq!(params["_image"]["source"], json!({"origin": "container", "bitsPerSample": 32, "float": true}));

    // pc_analyze also gets draft: false and optional source provenance
    let small = vec![0.5f32; 4 * 4 * 3];
    let analyzed_plain = f.analyze_rgb(&small, 4, 4, &json!({}), &no).unwrap().unwrap();
    assert_eq!(analyzed_plain["_image"]["draft"], false);
    assert!(analyzed_plain["_image"].get("source").is_none());

    let src = ImageSource { origin: "untagged".into(), bits_per_sample: 16, float: false };
    let analyzed_src = f.analyze_rgb_with_source(&small, 4, 4, Some(&src), &json!({}), &no).unwrap().unwrap();
    assert_eq!(analyzed_src["_image"]["draft"], false);
    assert_eq!(analyzed_src["_image"]["source"], json!({"origin": "untagged", "bitsPerSample": 16}));
}

#[test]
fn hostile_frame_metadata_never_panics() {
    let f = echo_params_filter();
    let no = AtomicBool::new(false);
    let (w, h) = (64u32, 64u32);

    // non-finite or non-positive draft_scale is omitted, never null or a panic
    for bad_scale in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, -0.5] {
        let mut img = image(w as usize, h as usize);
        let frame = FrameInfo {
            draft: true,
            draft_scale: Some(bad_scale),
            native_canvas_w: Some(0),
            native_canvas_h: Some(u32::MAX),
            ..FrameInfo::whole(w, h)
        };
        f.apply_rgb(&mut img, w, h, frame, &json!({}), &no).unwrap();
        let params = decode_echoed_params(&img);
        assert_eq!(params["_image"]["draft"], true);
        assert!(params["_image"].get("draftScale").is_none(), "non-finite/non-positive scale {bad_scale} omitted");
    }

    // extreme origin strings (empty, control chars, quotes, large) serialize without panics
    let big_origin = "x".repeat(32_000);
    let huge_origin = "y".repeat(100_000);
    let small = vec![0.25f32; 4 * 4 * 3];
    for origin in ["", "\"\\\n\t\x00", "Üñîçødé", big_origin.as_str(), huge_origin.as_str()] {
        let src = ImageSource { origin: origin.to_string(), bits_per_sample: u8::MAX, float: true };
        let mut img = image(w as usize, h as usize);
        let frame = FrameInfo { draft: true, draft_scale: Some(f32::MAX), source: Some(src.clone()), ..FrameInfo::whole(w, h) };
        f.apply_rgb(&mut img, w, h, frame, &json!({}), &no).unwrap();
        let res = f.analyze_rgb_with_source(&small, 4, 4, Some(&src), &json!({}), &no);
        if origin.len() <= 32_000 {
            let analyzed = res.unwrap().unwrap();
            assert_eq!(analyzed["_image"]["source"]["origin"], origin);
            assert_eq!(analyzed["_image"]["source"]["bitsPerSample"], u8::MAX);
        } else {
            assert!(res.is_err(), "oversized echoed analysis returns an error, never panics");
        }
    }
}

/// A module with the four required exports, each part replaceable.
struct Parts {
    /// Items before the rest.
    extra: &'static str,
    memory: &'static str,
    alloc: &'static str,
    filter: &'static str,
}

impl Parts {
    fn new() -> Self {
        Self {
            extra: "",
            memory: r#"(memory (export "memory") 1)"#,
            alloc: r#"(func (export "pc_alloc") (param i32) (result i32) (i32.const 1024))"#,
            filter: r#"(func (export "pc_filter") (param i32 i32 i32 i32 i32 i32 i32 i32) (result i32) (i32.const 0))"#,
        }
    }

    fn load(&self) -> lcc_filters::Result<Filter> {
        let m = manifest("");
        let memory = if self.memory.is_empty() { "(memory 1)" } else { self.memory };
        let src = format!(
            r#"(module {extra} {memory}
  (data (i32.const 16) "{escaped}")
  (func (export "pc_abi_version") (result i32) (i32.const 1))
  (func (export "pc_manifest") (result i64) (i64.or (i64.shl (i64.const {len}) (i64.const 32)) (i64.const 16)))
  {alloc} {filter})"#,
            extra = self.extra,
            escaped = m.replace('"', "\\\""),
            len = m.len(),
            alloc = self.alloc,
            filter = self.filter,
        );
        Filter::load(&wat::parse_str(&src).unwrap_or_else(|e| panic!("bad test WAT: {e}\n{src}")), Limits::default())
    }
}

#[test]
fn a_filter_may_have_four_tables_of_a_hundred_thousand_elements() {
    let tables = |extra: &'static str| Parts { extra, ..Parts::new() }.load();
    tables("(table 1 funcref) (table 1 funcref) (table 1 funcref) (table 1 funcref)").expect("four tables");
    let e = tables("(table 1 funcref) (table 1 funcref) (table 1 funcref) (table 1 funcref) (table 1 funcref)").expect_err("five");
    assert!(e.to_string().contains("tables"), "{e}");
    tables("(table 100000 funcref)").expect("100000 elements");
    assert!(tables("(table 100001 funcref)").is_err(), "100001 elements");

    // growing: the last element still fits, one more gives -1
    let extra = "(table $t 99999 funcref)";
    let grow = r#"
    (f32.store (local.get $buf) (f32.convert_i32_s (table.grow $t (ref.null func) (i32.const 1))))
    (f32.store offset=4 (local.get $buf) (f32.convert_i32_s (table.grow $t (ref.null func) (i32.const 1))))
    (i32.const 0)"#;
    let f = Filter::load(&module(&manifest(""), 1, grow, extra), Limits::default()).unwrap();
    let mut img = image(2, 2);
    run(&f, &mut img, 2, 2, FrameInfo::whole(2, 2)).unwrap();
    assert_eq!(img[..2], [99999.0, -1.0]);
}

#[test]
fn a_module_without_its_memory_or_with_a_wrongly_typed_export_is_refused() {
    Parts::new().load().expect("the well-formed one loads");
    let refused = |parts: Parts, what: &str| {
        let e = parts.load().expect_err(what);
        assert!(matches!(&e, Error::Abi(m) if m.contains(what)), "{what}: {e:?}");
    };
    refused(Parts { memory: "", ..Parts::new() }, "memory");
    refused(Parts { alloc: r#"(func (export "pc_alloc") (param i64) (result i32) (i32.const 1024))"#, ..Parts::new() }, "pc_alloc");
    refused(Parts { filter: r#"(func (export "pc_filter") (param i32) (result i32) (i32.const 0))"#, ..Parts::new() }, "pc_filter");
    refused(Parts { extra: r#"(func (export "pc_analyze") (param i32) (result i64) (i64.const 0))"#, ..Parts::new() }, "pc_analyze");
    refused(Parts { extra: r#"(global (export "pc_merge") i32 (i32.const 0))"#, ..Parts::new() }, "pc_merge");
}

#[test]
fn a_filter_whose_allocator_fails_or_lies_leaves_the_image() {
    let run_with = |alloc: &'static str| {
        let f = Parts { alloc, ..Parts::new() }.load().unwrap();
        let orig = image(4, 4);
        let mut img = orig.clone();
        let out = run(&f, &mut img, 4, 4, FrameInfo::whole(4, 4));
        assert_eq!(img, orig);
        out
    };
    let null = run_with(r#"(func (export "pc_alloc") (param i32) (result i32) (i32.const 0))"#);
    assert!(matches!(&null, Err(Error::Failed(m)) if m.contains("returned 0")), "{null:?}");
    // one page of memory: a block that starts inside and ends outside, one wholly outside, and a
    // "negative" (huge) address
    for alloc in [
        r#"(func (export "pc_alloc") (param i32) (result i32) (i32.const 65535))"#,
        r#"(func (export "pc_alloc") (param i32) (result i32) (i32.const 1000000))"#,
        r#"(func (export "pc_alloc") (param i32) (result i32) (i32.const -1))"#,
        // only the image's block (the first asked for) is outside, then only the parameters' (the second)
        r#"(global $n (mut i32) (i32.const 0)) (func (export "pc_alloc") (param i32) (result i32)
          (global.set $n (i32.add (global.get $n) (i32.const 1)))
          (select (i32.const 65535) (i32.const 1024) (i32.eq (global.get $n) (i32.const 1))))"#,
        r#"(global $n (mut i32) (i32.const 0)) (func (export "pc_alloc") (param i32) (result i32)
          (global.set $n (i32.add (global.get $n) (i32.const 1)))
          (select (i32.const 65535) (i32.const 1024) (i32.eq (global.get $n) (i32.const 2))))"#,
    ] {
        let out = run_with(alloc);
        assert!(matches!(&out, Err(Error::Abi(m)) if m.contains("outside memory")), "{alloc}: {out:?}");
    }
}

#[test]
fn an_analysis_result_must_be_a_json_object() {
    for (text, ok) in [(r#"{"a":1}"#, true), ("[1]", false), ("1", false), ("null", false), (r#""x""#, false), ("{", false)] {
        let extra = format!(
            r#"(data (i32.const 40000) "{}")
  (func (export "pc_analyze") (param i32 i32 i32 i32 i32 i32 i32 i32) (result i64)
    (i64.or (i64.shl (i64.const {}) (i64.const 32)) (i64.const 40000)))"#,
            text.replace('"', "\\\""),
            text.len()
        );
        let f = Filter::load(&module(&manifest(""), 1, INVERT, &extra), Limits::default()).unwrap();
        let img = image(2, 2);
        let out = f.analyze_rgb(&img, 2, 2, &json!({}), &AtomicBool::new(false));
        match &out {
            Ok(Some(v)) => assert!(ok && v.is_object(), "{text}: {v}"),
            Err(Error::Failed(_)) => assert!(!ok, "{text}: {out:?}"),
            _ => panic!("{text}: {out:?}"),
        }
    }
}
