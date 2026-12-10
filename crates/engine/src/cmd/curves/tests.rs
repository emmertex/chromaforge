//! Point-curve commands and presets: `normalize` thresholds, channel vocabulary, preset files via the bounded reader
//! (reported), and the failed-write contract shared with the crop aspect list.

use std::sync::atomic::Ordering;

use super::*;
use crate::tests_crop_aspects::session_with_failing_prefs;

fn temp(tag: &str) -> lcc_testkit::TempDir {
    lcc_testkit::TempDir::new(&format!("lc-curves-{tag}"))
}

fn write(dir: &std::path::Path, name: &str, text: &str) -> String {
    let p = dir.join(name);
    std::fs::write(&p, text).unwrap();
    p.to_string_lossy().into_owned()
}

fn names(s: &Session) -> Vec<String> {
    s.curve_presets.iter().map(|p| p.name.clone()).collect()
}

/// Shapes the active photo's red curve, so there is something to save.
fn shape(s: &mut Session) {
    s.execute("develop.curve", &json!({"channel": "red", "points": [[0.0, 0.1], [1.0, 0.9]]})).unwrap();
}

fn err(s: &mut Session, command: &str, params: Value) -> String {
    s.execute(command, &params).unwrap_err().to_string()
}

fn lift(name: &str, y: f64) -> Value {
    json!({"name": name, "master": [[0.0, y], [1.0, 1.0]]})
}

fn preset(name: &str, y: f64) -> CurvePreset {
    CurvePreset { name: name.into(), master: vec![[0.0, y], [1.0, 1.0]], ..Default::default() }
}

// ---------------------------------------------------------------- normalize

/// `normalize` decides which points survive and whether the curve is linear (`savePreset` refuses; `matching` says
/// "Linear"). Each threshold at, just below and just above.
#[test]
fn normalize_thresholds_are_pinned_at_below_and_above() {
    // x within < 1e-6 of the previous: same point; exactly 1e-6 (from 0.0, exact) or more: two points
    assert_eq!(normalize(&[[0.0, 0.2], [0.9e-6, 0.5], [1.0, 1.0]]), vec![[0.0, 0.2], [1.0, 1.0]], "below: merged, the earlier stays");
    assert_eq!(normalize(&[[0.0, 0.2], [1e-6, 0.5], [1.0, 1.0]]).len(), 3, "at the threshold: kept");
    assert_eq!(normalize(&[[0.0, 0.2], [2e-6, 0.5], [1.0, 1.0]]).len(), 3, "above: kept");
    // same x twice: the first in the input stays
    assert_eq!(normalize(&[[0.0, 0.2], [0.5, 0.3], [0.5, 0.7], [1.0, 1.0]]), vec![[0.0, 0.2], [0.5, 0.3], [1.0, 1.0]]);
    assert_eq!(normalize(&[[0.0, 0.2], [0.5, 0.7], [0.5, 0.3], [1.0, 1.0]]), vec![[0.0, 0.2], [0.5, 0.7], [1.0, 1.0]]);

    // all points within < 1e-9 of the diagonal: linear (cleared); at 1e-9 and above: a curve
    assert!(normalize(&[[0.0, 0.9e-9], [1.0, 1.0]]).is_empty(), "below: linear");
    assert_eq!(normalize(&[[0.0, 1e-9], [1.0, 1.0]]).len(), 2, "at the threshold: a curve");
    assert_eq!(normalize(&[[0.0, 2e-9], [1.0, 1.0]]).len(), 2, "above: a curve");
    assert_eq!(normalize(&[[0.0, 0.0], [0.5, 0.5001], [1.0, 1.0]]).len(), 3, "a deliberate 1e-4 tweak is not erased");
    assert!(normalize(&[[0.0, 0.0], [1.0, 1.0]]).is_empty(), "the identity");

    // < 2 points is no curve
    assert!(normalize(&[]).is_empty());
    assert!(normalize(&[[0.3, 0.9]]).is_empty(), "one point");
    assert_eq!(normalize(&[[0.0, 0.2], [1.0, 1.0]]).len(), 2, "two points");
    assert!(normalize(&[[0.5, 0.1], [0.5, 0.9]]).is_empty(), "two points that are one");
}

#[test]
fn normalize_clamps_sorts_and_drops_what_is_not_a_number() {
    // clamped to 0..1 (a value on the edge is no change)
    let (v, n) = normalize_counted(&[[-0.5, 0.2], [1.7, -0.3], [0.5, 0.4]]);
    assert_eq!(v, vec![[0.0, 0.2], [0.5, 0.4], [1.0, 0.0]]);
    assert_eq!(n, Normalized { clamped: 2, ..Default::default() });
    assert_eq!(normalize_counted(&[[0.0, 0.2], [0.5, 0.4], [1.0, 1.0]]).1, Normalized::default(), "0 and 1 are in range");
    // clamping can merge two points
    let (v, n) = normalize_counted(&[[1.2, 0.3], [1.5, 0.9], [0.0, 0.2]]);
    assert_eq!(v, vec![[0.0, 0.2], [1.0, 0.3]]);
    assert_eq!((n.clamped, n.merged), (2, 1));
    // sorted by x
    assert_eq!(normalize(&[[0.9, 0.6], [0.1, 0.3], [0.5, 0.2]]), vec![[0.1, 0.3], [0.5, 0.2], [0.9, 0.6]]);
    // NaN/inf in either coordinate: point dropped, not clamped
    let (v, n) = normalize_counted(&[[f64::NAN, 0.5], [0.5, f64::INFINITY], [0.2, f64::NEG_INFINITY], [f64::INFINITY, 0.1], [0.1, 0.3], [0.9, 0.6]]);
    assert_eq!(v, vec![[0.1, 0.3], [0.9, 0.6]]);
    assert_eq!(n.non_finite, 4);
    // one usable point left: cleared and counted; empty is no adjustment
    assert_eq!(normalize_counted(&[[f64::NAN, 0.5], [0.4, 0.8]]), (vec![], Normalized { non_finite: 1, cleared: 1, ..Default::default() }));
    assert_eq!(normalize_counted(&[]).1, Normalized::default());
    // normalizing again changes nothing
    for v in [vec![[1.7, -0.3], [0.5, 0.4]], vec![[0.2, 0.2], [0.8, 0.8]], vec![[0.5, 0.3], [0.5, 0.7], [0.0, 0.1]]] {
        let once = normalize(&v);
        assert_eq!(normalize(&once), once);
    }
}

// ---------------------------------------------------------------- a failed write

/// A preset change prefs.json can't take isn't kept in the session either (same contract as the crop aspect list): the
/// command fails, the menu lists what is on disk, a later save doesn't write the lost change.
#[test]
fn a_preset_change_that_cant_be_saved_is_not_kept() {
    let dir = temp("rollback");
    let file = write(dir.path(), "in.lccurve", &lift("From File", 0.1).to_string());
    let (mut s, files) = session_with_failing_prefs(true);
    shape(&mut s);
    s.execute("curve.savePreset", &json!({"name": "Faded Red"})).unwrap();
    let kept = s.curve_presets.clone();
    files.fail.store(true, Ordering::Relaxed);
    for (command, params) in [
        ("curve.savePreset", json!({"name": "Second"})),
        ("curve.savePreset", json!({"name": "faded red"})),
        ("curve.deletePreset", json!({"name": "Faded Red"})),
        ("curve.importPresets", json!({"path": file})),
    ] {
        let e = err(&mut s, command, params);
        assert!(e.contains("disk full"), "{command}: {e}");
        assert_eq!(s.curve_presets, kept, "{command} kept a change prefs.json doesn't hold");
        let listed = s.execute("curve.presets", &json!({})).unwrap();
        assert_eq!(listed["presets"].as_array().map(Vec::len), Some(builtin_presets().len() + kept.len()), "{command}");
    }
    files.fail.store(false, Ordering::Relaxed);
    let r = s.execute("curve.importPresets", &json!({"path": file})).unwrap();
    assert_eq!(r["imported"], json!(["From File"]));
    assert_eq!(names(&s), ["Faded Red", "From File"]);
}

// ---------------------------------------------------------------- the channel vocabulary

/// One `curve.reset` vocabulary: photo Tone Curve and mask Curve take the same channel names (mask: no `parametric`);
/// a non-text name is refused, not read as `all`; the error lists what is accepted.
#[test]
fn curve_reset_takes_one_channel_vocabulary_and_refuses_what_is_not_a_name() {
    let mut s = Session::with_demo();
    let s_curve = json!([[0.0, 0.0], [0.25, 0.15], [0.75, 0.85], [1.0, 1.0]]);
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    let mask = s.develop_of(s.active().unwrap()).unwrap().masks[0].id;
    let set_all = |s: &mut Session| {
        for ch in ["master", "red", "green", "blue"] {
            s.execute("develop.curve", &json!({"channel": ch, "points": s_curve})).unwrap();
            s.execute("develop.curve", &json!({"channel": ch, "points": s_curve, "mask": mask})).unwrap();
        }
    };
    let photo = |s: &Session| s.develop_of(s.active().unwrap()).unwrap().curve.clone();
    let masked = |s: &Session| s.develop_of(s.active().unwrap()).unwrap().masks[0].curve.clone();
    // every master spelling resets it (photo and mask), and only it
    for alias in ["master", "rgb", "luma"] {
        set_all(&mut s);
        s.execute("curve.reset", &json!({"channel": alias})).unwrap();
        s.execute("curve.reset", &json!({"channel": alias, "mask": mask})).unwrap();
        let (c, m) = (photo(&s), masked(&s));
        assert!(c.master.is_empty() && m.master.is_empty(), "{alias}");
        assert!(c.red.len() == 4 && m.red.len() == 4 && c.green.len() == 4 && m.blue.len() == 4, "{alias} leaves the colour channels");
    }
    // unknown channel text: error listing luma and rgb; the mask's list has no `parametric`
    let e = err(&mut s, "curve.reset", json!({"channel": "alpha"}));
    for word in ["alpha", "all", "point", "parametric", "master", "rgb", "luma", "red", "green", "blue"] {
        assert!(e.contains(word), "{word}: {e}");
    }
    let e = err(&mut s, "curve.reset", json!({"channel": "alpha", "mask": mask}));
    assert!(e.contains("luma") && e.contains("rgb") && !e.contains("parametric"), "{e}");
    assert!(s.execute("curve.reset", &json!({"channel": "parametric", "mask": mask})).is_err());
    assert_eq!(reset_channels(true), ["all", "point", "master", "rgb", "luma", "red", "green", "blue"]);
    assert_eq!(reset_channels(false).len(), reset_channels(true).len() + 1);
    // every listed name is accepted (the list is the vocabulary, not a copy)
    for name in reset_channels(false) {
        assert!(s.execute("curve.reset", &json!({"channel": name})).is_ok(), "{name}");
    }
    for name in reset_channels(true) {
        assert!(s.execute("curve.reset", &json!({"channel": name, "mask": mask})).is_ok(), "{name} on a mask");
    }
    // non-text: refused, nothing reset (absent/null = default, all)
    set_all(&mut s);
    let before = s.develop_of(s.active().unwrap()).unwrap();
    for channel in [json!(3), json!(true), json!(["red"]), json!({"red": 1})] {
        let e = err(&mut s, "curve.reset", json!({"channel": channel}));
        assert!(e.contains("`channel` must be a channel name"), "{channel}: {e}");
        assert!(s.execute("curve.reset", &json!({"channel": channel, "mask": mask})).is_err());
    }
    assert_eq!(s.develop_of(s.active().unwrap()).unwrap(), before);
    s.execute("curve.reset", &json!({"channel": null})).unwrap();
    assert!(photo(&s).master.is_empty() && photo(&s).red.is_empty());
}

/// `develop.curve` and `curve.reset` share one channel-name list: every name `curve.reset` accepts (`luma` included)
/// sets the same channel via `develop.curve`, on photo and mask; a non-text name is refused, not master;
/// `PointCurves::channel_mut` agrees with both.
#[test]
fn develop_curve_takes_the_same_channel_names_as_curve_reset() {
    let mut s = Session::with_demo();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    let mask = s.develop_of(s.active().unwrap()).unwrap().masks[0].id;
    let pts = json!([[0.0, 0.1], [1.0, 0.9]]);
    let wanted = |name: &str| match name {
        "master" | "rgb" | "luma" => PointChannel::Master,
        "red" => PointChannel::Red,
        "green" => PointChannel::Green,
        "blue" => PointChannel::Blue,
        other => panic!("not a point channel: {other}"),
    };
    let point_names: Vec<&str> = reset_channels(true).into_iter().filter(|n| !matches!(*n, "all" | "point")).collect();
    assert_eq!(point_names, PointChannel::names().collect::<Vec<_>>(), "curve.reset lists the shared vocabulary");
    for name in point_names {
        s.execute("curve.reset", &json!({})).unwrap();
        s.execute("curve.reset", &json!({"mask": mask})).unwrap();
        s.execute("develop.curve", &json!({"channel": name, "points": pts})).unwrap_or_else(|e| panic!("{name}: {e}"));
        s.execute("develop.curve", &json!({"channel": name, "points": pts, "mask": mask})).unwrap_or_else(|e| panic!("{name} on a mask: {e}"));
        let d = s.develop_of(s.active().unwrap()).unwrap();
        let (photo, masked) = (d.curve.points(), d.masks[0].curve.clone());
        for ch in [PointChannel::Master, PointChannel::Red, PointChannel::Green, PointChannel::Blue] {
            let set = ch == wanted(name);
            assert_eq!(!photo.points_of(ch).is_empty(), set, "{name}: photo {ch:?}");
            assert_eq!(!masked.points_of(ch).is_empty(), set, "{name}: mask {ch:?}");
        }
        let mut c = PointCurves::default();
        assert!(c.channel_mut(name).is_some() && c.channel(name).is_some(), "{name}: PointCurves");
        // the same name resets what it set
        s.execute("curve.reset", &json!({"channel": name})).unwrap();
        s.execute("curve.reset", &json!({"channel": name, "mask": mask})).unwrap();
        let d = s.develop_of(s.active().unwrap()).unwrap();
        assert!(d.curve.points().is_empty() && d.masks[0].curve.is_empty(), "{name} reset");
    }
    // non-text: refused (was master), nothing set
    let before = s.develop_of(s.active().unwrap()).unwrap();
    for channel in [json!(5), json!(true), json!(["red"]), json!({"red": 1})] {
        let e = err(&mut s, "develop.curve", json!({"channel": channel, "points": pts}));
        assert!(e.contains("`channel` must be a channel name"), "{channel}: {e}");
        assert!(s.execute("develop.curve", &json!({"channel": channel, "points": pts, "mask": mask})).is_err());
    }
    // unknown channel text; any case but lower is one
    for name in ["alpha", "", "Red", "RGB"] {
        let e = err(&mut s, "develop.curve", json!({"channel": name, "points": pts}));
        assert!(e.contains("unknown channel") && e.contains("luma"), "{name}: {e}");
        assert!(PointCurves::default().channel(name).is_none(), "{name}");
    }
    assert_eq!(s.develop_of(s.active().unwrap()).unwrap(), before);
    // absent/null = master
    for p in [json!({"points": pts}), json!({"channel": null, "points": pts})] {
        s.execute("develop.curve", &p).unwrap();
        assert!(!s.develop_of(s.active().unwrap()).unwrap().curve.master.is_empty());
        s.execute("curve.reset", &json!({})).unwrap();
    }
}

/// `mask` is a mask id: text, fraction, negative or > `u32` is refused by every point-curve command; an id no mask has
/// is an error, not the photo's curve.
#[test]
fn the_mask_parameter_of_the_curve_commands_is_checked() {
    let mut s = Session::with_demo();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    shape(&mut s);
    let before = s.develop_of(s.active().unwrap()).unwrap();
    let presets_before = s.curve_presets.clone();
    for mask in [json!("first"), json!(5_000_000_000_u64), json!(-1), json!(1.5), json!(true), json!(u64::from(u32::MAX) + 1), json!(99)] {
        for (command, extra) in [
            ("curve.reset", json!({})),
            ("curve.presets", json!({})),
            ("curve.applyPreset", json!({"name": "Strong Contrast"})),
            ("curve.savePreset", json!({"name": "X"})),
        ] {
            let mut params = extra;
            params["mask"] = mask.clone();
            assert!(s.execute(command, &params).is_err(), "{command} with mask {mask}");
        }
    }
    assert_eq!(s.develop_of(s.active().unwrap()).unwrap(), before);
    assert_eq!(s.curve_presets, presets_before);
    // null is "no mask"
    assert!(s.execute("curve.presets", &json!({"mask": null})).is_ok());
}

/// `curve.presets` and the list a save/delete returns say which preset the curves match; with `mask`, the mask's curve.
#[test]
fn saving_a_preset_from_a_mask_reports_the_mask_curve_as_current() {
    let mut s = Session::with_demo();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    let mask = s.develop_of(s.active().unwrap()).unwrap().masks[0].id;
    s.execute("develop.curve", &json!({"channel": "red", "points": [[0.0, 0.1], [1.0, 0.9]], "mask": mask})).unwrap();
    let r = s.execute("curve.savePreset", &json!({"name": "Mask Look", "mask": mask})).unwrap();
    assert_eq!(r["current"], "Mask Look", "the saved mask curve is the current one");
    assert_eq!(s.execute("curve.presets", &json!({})).unwrap()["current"], "Linear", "the photo's curve is untouched");
    assert_eq!(s.execute("curve.presets", &json!({"mask": mask})).unwrap()["current"], "Mask Look");
    // a delete lists for the photo
    let r = s.execute("curve.deletePreset", &json!({"name": "mask look"})).unwrap();
    assert_eq!(r["current"], "Linear");
    // no photo: photo's list has no current; a mask's has nothing to read
    let mut none = Session::new();
    assert_eq!(none.execute("curve.presets", &json!({})).unwrap()["current"], Value::Null);
    assert!(none.execute("curve.presets", &json!({"mask": 1})).is_err());
}

// ---------------------------------------------------------------- save / delete

#[test]
fn saving_a_preset_refuses_a_linear_curve_and_replaces_by_name_in_any_case() {
    let mut s = Session::with_demo();
    let e = err(&mut s, "curve.savePreset", json!({"name": "Flat"}));
    assert!(e.contains("the point curve is linear: shape it first"), "{e}");
    assert!(s.curve_presets.is_empty());
    shape(&mut s);
    s.execute("curve.savePreset", &json!({"name": "Look"})).unwrap();
    s.execute("develop.curve", &json!({"channel": "red", "points": [[0.0, 0.3], [1.0, 0.8]]})).unwrap();
    s.execute("curve.savePreset", &json!({"name": " LOOK "})).unwrap();
    assert_eq!(names(&s), ["LOOK"], "one preset, under the new spelling");
    assert_eq!(s.curve_presets[0].red, vec![[0.0, 0.3], [1.0, 0.8]]);
    // built-in names, any case
    for name in ["Linear", "LINEAR", "strong contrast"] {
        assert!(err(&mut s, "curve.savePreset", json!({"name": name})).contains("built-in"), "{name}");
    }
    // names: 120 chars fine, 121 not (chars, not bytes)
    let long = "é".repeat(MAX_PRESET_NAME_CHARS);
    s.execute("curve.savePreset", &json!({"name": long})).unwrap();
    assert!(err(&mut s, "curve.savePreset", json!({"name": format!("{long}x")})).contains("longer than 120"));
    assert_eq!(s.curve_presets.len(), 2);
    // list capped: a new name past it is refused; replacing still works
    s.curve_presets = (0..MAX_USER_PRESETS).map(|i| preset(&format!("P{i}"), 0.1)).collect();
    assert!(err(&mut s, "curve.savePreset", json!({"name": "One more"})).contains("at most 500"));
    s.execute("curve.savePreset", &json!({"name": "p3"})).unwrap();
    assert_eq!(s.curve_presets.len(), MAX_USER_PRESETS);
}

// ---------------------------------------------------------------- reading preset files

fn kinds(r: &Value) -> Vec<String> {
    r["dropped"].as_array().unwrap().iter().map(|d| d["kind"].as_str().unwrap().to_string()).collect()
}

/// A named file goes through the bounded reader: a folder, over-size or missing file is a `failed` entry with reason;
/// all files failing is an error (naming each), not an empty success.
#[test]
fn import_reads_regular_files_of_bounded_size_and_fails_when_every_file_did() {
    let dir = temp("import-bounded");
    let mut s = Session::with_demo();
    let big = dir.path().join("big.lccurve");
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&big).unwrap();
        f.write_all(&vec![b' '; usize::try_from(MAX_FILE_BYTES).unwrap() + 1]).unwrap();
    }
    let folder = dir.path().join("folder.lccurve");
    std::fs::create_dir(&folder).unwrap();
    let missing = dir.path().join("missing.lccurve");
    let good = write(dir.path(), "good.lccurve", &lift("Good", 0.1).to_string());
    let bad_paths: Vec<String> = [&big, &folder, &missing].iter().map(|p| p.to_string_lossy().into_owned()).collect();
    // some files fail: the rest imports; each failure listed with its file
    let mut paths = bad_paths.clone();
    paths.push(good);
    let r = s.execute("curve.importPresets", &json!({"paths": paths})).unwrap();
    assert_eq!(r["imported"], json!(["Good"]));
    let failed = r["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 3);
    assert!(failed[0][1].as_str().unwrap().contains("too large"), "{failed:?}");
    assert!(failed[1][1].as_str().unwrap().contains("not a regular file"), "{failed:?}");
    assert!(!failed[2][1].as_str().unwrap().is_empty(), "{failed:?}");
    // every file fails: error naming all
    let before = s.curve_presets.clone();
    let e = err(&mut s, "curve.importPresets", json!({"paths": bad_paths}));
    assert!(e.contains("no presets imported"), "{e}");
    for p in &bad_paths {
        assert!(e.contains(p.as_str()), "{p} in {e}");
    }
    assert_eq!(s.curve_presets, before);
    let e = err(&mut s, "curve.importPresets", json!({"path": write(dir.path(), "junk.lccurve", "not json")}));
    assert!(e.contains("not a curve preset file"), "{e}");
    // wrong-typed `path`/`paths` refused, not skipped
    for p in [json!({"paths": "a"}), json!({"paths": [1]}), json!({"path": 3}), json!({"paths": ["a", null]}), json!({})] {
        assert!(s.execute("curve.importPresets", &p).is_err(), "{p}");
    }
}

/// A FIFO named as a preset file reports 0 bytes and open waits for a writer: import must refuse, not read it (a
/// waiting writer holds a valid preset: reading would import).
#[cfg(unix)]
#[test]
fn a_fifo_named_as_a_curve_preset_file_is_refused_without_being_opened() {
    let dir = temp("import-fifo");
    let fifo = dir.path().join("pipe.lccurve");
    assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
    let writer = {
        let fifo = fifo.clone();
        std::thread::spawn(move || {
            let _ = std::fs::write(&fifo, lift("From Pipe", 0.1).to_string());
        })
    };
    let mut s = Session::with_demo();
    let e = err(&mut s, "curve.importPresets", json!({"path": fifo.to_string_lossy()}));
    assert!(e.contains("not a regular file"), "{e}");
    assert!(s.curve_presets.is_empty());
    // let the writer's open complete so the thread ends
    let _ = std::fs::File::open(&fifo);
    let _ = writer.join();
}

/// File shapes: wrapper, bare array, single preset. Not a curve-preset file: other `format`, newer `version`,
/// `presets` not a list or empty, a value that is no object/array.
#[test]
fn import_accepts_three_shapes_and_refuses_files_that_are_not_curve_presets() {
    let good = lift("A", 0.1);
    let ok = |text: String| parse_file(text.as_bytes()).map(|f| f.presets.len());
    assert_eq!(ok(json!({"format": FILE_FORMAT, "version": 1, "presets": [good]}).to_string()), Ok(1));
    assert_eq!(ok(json!({"presets": [good, lift("B", 0.2)]}).to_string()), Ok(2), "no format tag: accepted");
    assert_eq!(ok(json!([good, lift("B", 0.2), lift("C", 0.3)]).to_string()), Ok(3));
    assert_eq!(ok(good.to_string()), Ok(1));
    assert_eq!(ok(json!({"format": FILE_FORMAT, "version": 0, "presets": [good]}).to_string()), Ok(1));

    let refused = |text: String, why: &str| {
        let e = parse_file(text.as_bytes()).unwrap_err();
        assert!(e.contains(why), "{text}: {e}");
    };
    refused(json!({"format": "something.else", "version": 1, "presets": [good]}).to_string(), "format");
    refused(json!({"format": 3, "presets": [good]}).to_string(), "format");
    refused(json!({"format": FILE_FORMAT, "version": 2, "presets": [good]}).to_string(), "newer version");
    refused(json!({"format": FILE_FORMAT, "version": u64::MAX, "presets": [good]}).to_string(), "newer version");
    refused(json!({"format": FILE_FORMAT, "version": "1", "presets": [good]}).to_string(), "version");
    refused(json!({"format": FILE_FORMAT, "version": -1, "presets": [good]}).to_string(), "version");
    refused(json!({"version": 9, "name": "A", "master": [[0, 0.1], [1, 1]]}).to_string(), "newer version");
    refused(json!({"presets": []}).to_string(), "no curve presets in the file");
    refused("[]".into(), "no curve presets in the file");
    refused(json!({"presets": 5}).to_string(), "`presets` is not a list");
    refused(json!({"presets": null}).to_string(), "`presets` is not a list");
    refused(json!({"presets": {"name": "A"}}).to_string(), "`presets` is not a list");
    for text in ["5", "\"A\"", "null", "true", ""] {
        refused(text.into(), "not a curve preset file");
    }
    // a name alone is no preset (it'd be linear; `curve.savePreset` refuses too)
    let e = parse_file(br#"{"name": "x"}"#).unwrap_err();
    assert!(e.contains("could be used") && e.contains("linear"), "{e}");
    // a blank name is left out, not imported under ""
    let f = parse_file(json!([lift("  ", 0.1), lift("Kept", 0.1)]).to_string().as_bytes()).unwrap();
    assert_eq!(f.presets.iter().map(|(i, p)| (*i, p.name.as_str())).collect::<Vec<_>>(), [(1, "Kept")]);
    assert_eq!(f.dropped, [DroppedPreset { index: 0, name: String::new(), reason: PresetDrop::EmptyName }]);
}

/// An unreadable preset doesn't cost the others in its file; each omitted one is reported with position and reason;
/// normalizing changes in kept ones are counted. A misspelled channel is reported; a preset of only a misspelled
/// channel is not imported as linear.
#[test]
fn import_keeps_the_good_presets_of_a_file_and_reports_what_it_left_out_or_changed() {
    let dir = temp("import-report");
    let mut s = Session::with_demo();
    let text = json!([
        lift("Good", 0.1),
        {"name": "Bad point", "master": [1, 2]},
        {"name": "Short point", "master": [[0.0]]},
        {"name": "Text channel", "red": "steep"},
        {"name": "", "master": [[0, 0.1], [1, 1]]},
        7,
        {"name": ["x"], "master": [[0, 0.1], [1, 1]]},
        {"name": "Linear one", "master": [[0, 0], [1, 1]]},
        {"name": "OnlyReds", "reds": [[0, 0.2], [1, 1]]},
        {"name": "Typo", "reds": [[0, 0.2], [1, 1]], "master": [[0, 0.3], [1, 1]]},
        lift("Last", 0.2)
    ]);
    let file = write(dir.path(), "mixed.lccurve", &text.to_string());
    let r = s.execute("curve.importPresets", &json!({"path": file})).unwrap();
    assert_eq!(r["imported"], json!(["Good", "Typo", "Last"]));
    assert_eq!(names(&s), ["Good", "Typo", "Last"]);
    assert_eq!(kinds(&r), ["malformed", "malformed", "malformed", "emptyName", "notAnObject", "malformed", "linear", "linear"], "{}", r["dropped"]);
    let dropped = r["dropped"].as_array().unwrap();
    assert_eq!(dropped.iter().map(|d| d["index"].as_u64().unwrap()).collect::<Vec<_>>(), [1, 2, 3, 4, 5, 6, 7, 8]);
    assert!(dropped.iter().all(|d| d["file"] == json!(file) && !d["reason"].as_str().unwrap().is_empty()));
    assert_eq!(dropped[0]["name"], "Bad point");
    assert!(dropped[0]["reason"].as_str().unwrap().contains("`master`: point 0"), "{}", dropped[0]);
    assert_eq!(r["ignoredKeys"], json!([[file, "reds"]]), "the misspelled channel of a preset that was kept is named, once");
    assert_eq!(r["adjusted"], json!({"pointsClamped": 0, "pointsMerged": 0, "pointsNonFinite": 0, "curvesCleared": 0}));
    assert_eq!(r["failed"], json!([]));
    assert_eq!(r["replaced"], json!([]));

    // normalizing is reported (clamped, merged, cleared points); the stored curve is the normalized one
    let adjusted = json!({
        "name": "Adjusted",
        "master": [[-0.2, 0.1], [0.5, 0.3], [0.5, 0.4], [1.5, 1.0]],
        "red": [[0.5, 0.2]],
        "green": [[1.7, -0.3], [0.2, 0.9]]
    });
    let file = write(dir.path(), "adjusted.lccurve", &adjusted.to_string());
    let r = s.execute("curve.importPresets", &json!({"path": file})).unwrap();
    assert_eq!(r["adjusted"], json!({"pointsClamped": 3, "pointsMerged": 1, "pointsNonFinite": 0, "curvesCleared": 1}));
    let p = s.curve_presets.iter().find(|p| p.name == "Adjusted").unwrap();
    assert_eq!(p.master, vec![[0.0, 0.1], [0.5, 0.3], [1.0, 1.0]]);
    assert!(p.red.is_empty());
    assert_eq!(p.green, vec![[0.2, 0.9], [1.0, 0.0]], "a point outside 0..1 is clamped before it reaches a curve");
    // all presets unusable: fails with the first omitted one's reason
    let file = write(dir.path(), "none.lccurve", &json!([{"name": "OnlyReds", "reds": []}]).to_string());
    let e = err(&mut s, "curve.importPresets", json!({"path": file}));
    assert!(e.contains("no presets imported") && e.contains("could be used") && e.contains("linear"), "{e}");
}

/// A name twice in the files is one stored preset (later wins), reported once under `imported`; `replaced` names only
/// presets the library held before the call; name lookup is `upsert`'s.
#[test]
fn import_reports_replaced_presets_and_follows_upserts_name_matching() {
    let dir = temp("import-replace");
    let mut s = Session::with_demo();
    s.curve_presets = vec![preset("Mine", 0.1)];
    let text = json!([lift("New", 0.2), lift("new", 0.3), lift("NEW", 0.4), lift("mine", 0.5), lift("Other", 0.6)]);
    let file = write(dir.path(), "dup.lccurve", &text.to_string());
    let r = s.execute("curve.importPresets", &json!({"path": file})).unwrap();
    assert_eq!(r["imported"], json!(["NEW", "mine", "Other"]), "each stored preset once, under its last spelling");
    assert_eq!(r["replaced"], json!(["mine"]), "`New` was new: three spellings of it are one new preset, not a replaced one");
    assert_eq!(names(&s), ["mine", "NEW", "Other"]);
    assert_eq!(s.curve_presets[1].master[0][1], 0.4, "the last of the three");

    // two held presets differing only in case: the first is replaced, as `upsert` (curve.savePreset) finds it
    let mut by_import = Session::new();
    by_import.curve_presets = vec![preset("X", 0.1), preset("x", 0.2)];
    let mut by_upsert = Session::new();
    by_upsert.curve_presets = by_import.curve_presets.clone();
    let file = write(dir.path(), "x.lccurve", &lift("X", 0.9).to_string());
    by_import.execute("curve.importPresets", &json!({"path": file})).unwrap();
    assert_eq!(upsert(&mut by_upsert, preset("X", 0.9)), Ok(true));
    assert_eq!(by_import.curve_presets, by_upsert.curve_presets);

    // a built-in name is kept apart
    let file = write(dir.path(), "lin.lccurve", &lift("LINEAR", 0.1).to_string());
    let r = s.execute("curve.importPresets", &json!({"path": file})).unwrap();
    assert_eq!(r["imported"], json!(["LINEAR (imported)"]));
}

/// Import limits: 500 presets, 256 points a curve, 120 characters a name (each limit itself is fine). Excess is
/// reported, not silently cut.
#[test]
fn import_limits_presets_points_and_name_length_and_reports_the_overflow() {
    let dir = temp("import-limits");
    let mut s = Session::with_demo();
    let curve = |n: usize| -> Vec<[f64; 2]> {
        (0..n)
            .map(|i| {
                let x = i as f64 / (n - 1) as f64;
                [x, x * x]
            })
            .collect()
    };
    let items = json!([
        {"name": "256 points", "master": curve(MAX_POINTS_PER_CURVE)},
        {"name": "257 points", "master": curve(MAX_POINTS_PER_CURVE + 1)},
        {"name": "a".repeat(MAX_PRESET_NAME_CHARS), "master": curve(3)},
        {"name": "é".repeat(MAX_PRESET_NAME_CHARS + 1), "master": curve(3)},
    ]);
    let r = s.execute("curve.importPresets", &json!({"path": write(dir.path(), "limits.lccurve", &items.to_string())})).unwrap();
    assert_eq!(r["imported"].as_array().unwrap().len(), 2);
    assert_eq!(s.curve_presets[0].master.len(), MAX_POINTS_PER_CURVE);
    assert_eq!(kinds(&r), ["tooManyPoints", "nameTooLong"]);
    assert!(r["dropped"][0]["reason"].as_str().unwrap().contains("256"), "{}", r["dropped"][0]);

    // 503 presets in one file: 500 read; the 3 past it are one `overCap` entry counting them
    let many: Vec<Value> = (0..MAX_USER_PRESETS + 3).map(|i| lift(&format!("P{i}"), 0.1)).collect();
    let parsed = parse_file(json!(many).to_string().as_bytes()).unwrap();
    assert_eq!(parsed.presets.len(), MAX_USER_PRESETS);
    assert_eq!(parsed.dropped, [DroppedPreset { index: MAX_USER_PRESETS, name: String::new(), reason: PresetDrop::OverCap(3) }]);
    // ... and past the library's 500: presets that don't fit are reported by name
    let mut s = Session::with_demo();
    s.curve_presets = (0..MAX_USER_PRESETS - 1).map(|i| preset(&format!("Old{i}"), 0.1)).collect();
    let file = write(dir.path(), "three.lccurve", &json!([lift("A", 0.1), lift("B", 0.1), lift("old1", 0.5)]).to_string());
    let r = s.execute("curve.importPresets", &json!({"path": file})).unwrap();
    assert_eq!(r["imported"], json!(["A", "old1"]), "a replacement needs no room");
    assert_eq!(s.curve_presets.len(), MAX_USER_PRESETS);
    assert_eq!(kinds(&r), ["overCap"]);
    assert_eq!(r["dropped"][0]["name"], "B");
}

/// Rising curve of `n` points as `[x, y]` (a real curve: every point off the diagonal but the ends).
fn curve_of(n: usize) -> Vec<[f64; 2]> {
    (0..n)
        .map(|i| {
            let x = i as f64 / (n - 1) as f64;
            [x, x * x]
        })
        .collect()
}

/// The 256-points-per-channel limit is enforced at import and at stored-list read (prefs.json); both must agree: 255
/// and 256 kept, 257 left out, in every channel; what a load keeps, export writes and import reads back.
#[test]
fn the_point_limit_is_the_same_at_import_load_and_export() {
    for channel in ["master", "red", "green", "blue"] {
        for n in [MAX_POINTS_PER_CURVE - 1, MAX_POINTS_PER_CURVE, MAX_POINTS_PER_CURVE + 1] {
            let keep = n <= MAX_POINTS_PER_CURVE;
            let mut stored = CurvePreset { name: "P".into(), ..Default::default() };
            match channel {
                "master" => stored.master = curve_of(n),
                "red" => stored.red = curve_of(n),
                "green" => stored.green = curve_of(n),
                _ => stored.blue = curve_of(n),
            }
            let loaded = sanitize_presets(vec![stored.clone()]);
            let file = json!({"name": "P", channel: curve_of(n)}).to_string();
            let imported = parse_file(file.as_bytes());
            assert_eq!(loaded.presets.len() == 1, keep, "{channel} {n}: load");
            assert_eq!(imported.is_ok(), keep, "{channel} {n}: import");
            if keep {
                let written = to_file(&loaded.presets).unwrap();
                assert_eq!(parse_file(written.as_bytes()).unwrap().presets.len(), 1, "{channel} {n}: what a load keeps reads back");
            } else {
                assert!(matches!(&loaded.dropped[0].reason, PresetDrop::TooManyPoints(k) if *k == channel), "{:?}", loaded.dropped);
            }
        }
    }
}

/// A file at the size limit (8 MB exactly) is read, one byte more refused: the boundary is `MAX_FILE_BYTES` exactly.
#[test]
fn a_preset_file_of_exactly_the_size_limit_is_imported() {
    let dir = temp("import-at-limit");
    let mut text = lift("At the limit", 0.1).to_string();
    text.push_str(&" ".repeat(usize::try_from(MAX_FILE_BYTES).unwrap() - text.len()));
    assert_eq!(text.len() as u64, MAX_FILE_BYTES);
    let at = write(dir.path(), "at.lccurve", &text);
    text.push(' ');
    let over = write(dir.path(), "over.lccurve", &text);
    let mut s = Session::with_demo();
    let r = s.execute("curve.importPresets", &json!({"paths": [at, over.clone()]})).unwrap();
    assert_eq!(r["imported"], json!(["At the limit"]));
    let failed = r["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(failed[0][0], json!(over));
    assert!(failed[0][1].as_str().unwrap().contains("too large"), "{failed:?}");
}

/// The 500 cap per file counts presets kept, not positions passed: early unusable entries don't use it up; the excess
/// is one `overCap` entry.
#[test]
fn the_per_file_cap_counts_presets_kept_not_positions() {
    let unusable = || json!({"name": "", "master": [[0, 0.1], [1, 1]]});
    let mut items: Vec<Value> = (0..100).map(|_| unusable()).collect();
    items.extend((0..MAX_USER_PRESETS).map(|i| lift(&format!("P{i}"), 0.1)));
    let parsed = parse_file(json!(items).to_string().as_bytes()).unwrap();
    assert_eq!(parsed.presets.len(), MAX_USER_PRESETS, "all 500 usable ones are kept");
    assert_eq!(parsed.dropped.len(), 100);
    assert!(parsed.dropped.iter().all(|d| d.reason == PresetDrop::EmptyName), "no `overCap` for presets that fit");
    // one usable preset too many: that one is over
    items.push(lift("One too many", 0.1));
    let parsed = parse_file(json!(items).to_string().as_bytes()).unwrap();
    assert_eq!(parsed.presets.len(), MAX_USER_PRESETS);
    assert_eq!(parsed.dropped.last().map(|d| (d.index, d.reason.clone())), Some((100 + MAX_USER_PRESETS, PresetDrop::OverCap(1))));
    assert!(parsed.presets.iter().all(|(_, p)| p.name != "One too many"));
}

/// Export writes only what import accepts: a stored preset the importer would refuse (legacy linear, over-long or
/// control-character name; `sanitize_presets` keeps them on load) is omitted and reported, not written to be dropped
/// on another machine. Requested names matching nothing are reported too.
#[test]
fn export_leaves_out_what_import_would_refuse_and_names_what_matched_nothing() {
    let dir = temp("export-roundtrip");
    let mut s = Session::with_demo();
    let linear = CurvePreset { master: vec![[0.0, 0.0], [1.0, 1.0]], ..preset("Legacy linear", 0.1) };
    let long = preset(&"x".repeat(MAX_PRESET_NAME_CHARS + 1), 0.2);
    let ctl = preset("two\nlines", 0.3);
    let stored = vec![preset("Good", 0.1), linear, long, ctl];
    // load keeps them all (older versions stored them) ...
    let loaded = sanitize_presets(stored);
    assert_eq!(loaded.presets.len(), 4, "{:?}", loaded.dropped);
    s.curve_presets = loaded.presets;
    // ... export writes only the one import takes
    let path = dir.path().join("out.lccurve").to_string_lossy().into_owned();
    let r = s.execute("curve.exportPresets", &json!({"path": path})).unwrap();
    assert_eq!(r["count"], 1);
    let skipped: Vec<(&str, &str)> =
        r["skipped"].as_array().unwrap().iter().map(|d| (d["name"].as_str().unwrap(), d["kind"].as_str().unwrap())).collect();
    assert_eq!(skipped, [("Legacy linear", "linear"), (s.curve_presets[2].name.as_str(), "nameTooLong"), ("two\nlines", "nameHasControlCharacters")]);
    let back = parse_file(&std::fs::read(r["path"].as_str().unwrap()).unwrap()).unwrap();
    assert!(back.dropped.is_empty(), "everything the file holds reads back: {:?}", back.dropped);
    assert_eq!(back.presets.iter().map(|(_, p)| p.name.as_str()).collect::<Vec<_>>(), ["Good"]);
    // nothing exportable: error with reason, no file
    s.curve_presets.remove(0);
    let none = dir.path().join("none.lccurve");
    let e = err(&mut s, "curve.exportPresets", json!({"path": none.to_string_lossy()}));
    assert!(e.contains("none of the presets can be exported") && e.contains("Legacy linear"), "{e}");
    assert!(!none.exists());
    // names matched trimmed; a non-match is reported
    s.curve_presets = vec![preset("Warm", 0.1), preset("Cool", 0.2)];
    let r = s.execute("curve.exportPresets", &json!({"path": path, "names": [" warm ", "Typo", "COOL"]})).unwrap();
    assert_eq!((r["count"].as_u64(), &r["unmatched"], &r["skipped"]), (Some(2), &json!(["Typo"]), &json!([])));
    let r = s.execute("curve.exportPresets", &json!({"path": path, "names": ["Warm"]})).unwrap();
    assert_eq!(r["unmatched"], json!([]));
    // a built-in asked by name is exported as asked (not a stored user preset), Linear included
    let r = s.execute("curve.exportPresets", &json!({"path": path, "names": ["Linear", "Warm"]})).unwrap();
    assert_eq!((r["count"].as_u64(), &r["skipped"]), (Some(2), &json!([])));
    let e = err(&mut s, "curve.exportPresets", json!({"path": path, "names": ["Only a typo"]}));
    assert!(e.contains("no curve presets to export"), "{e}");
}

/// Two files with the same new name store one preset that replaced nothing (`replaced` = presets already held).
#[test]
fn replaced_is_only_what_the_library_held_before_the_call() {
    let dir = temp("import-two-files");
    let mut s = Session::with_demo();
    let (a, b) = (write(dir.path(), "a.lccurve", &lift("Foo", 0.1).to_string()), write(dir.path(), "b.lccurve", &lift("foo", 0.2).to_string()));
    let r = s.execute("curve.importPresets", &json!({"paths": [a.clone(), b.clone()]})).unwrap();
    assert_eq!((&r["imported"], &r["replaced"]), (&json!(["foo"]), &json!([])));
    assert_eq!(s.curve_presets.len(), 1);
    // again: now it replaces the held one (once, however many files name it)
    let r = s.execute("curve.importPresets", &json!({"paths": [a, b]})).unwrap();
    assert_eq!((&r["imported"], &r["replaced"]), (&json!(["foo"]), &json!(["foo"])));
}

/// Allowed preset-file keys derive from `CurvePreset`, so the importer knows every field it reads; an unknown key of a
/// kept preset is reported (not the envelope's, nor `builtin`).
#[test]
fn the_known_keys_are_the_fields_of_a_preset() {
    // (literal with every field: a new `CurvePreset` field breaks compilation until the reader learns it)
    let full = CurvePreset {
        name: "All".into(),
        master: vec![[0.0, 0.1], [1.0, 1.0]],
        red: vec![[0.0, 0.2], [1.0, 1.0]],
        green: vec![[0.0, 0.3], [1.0, 1.0]],
        blue: vec![[0.0, 0.4], [1.0, 1.0]],
        builtin: true,
    };
    let Value::Object(o) = serde_json::to_value(&full).unwrap() else { panic!("a preset is an object") };
    assert!(o.keys().all(|k| known_keys().contains(k)), "{:?}", o.keys().collect::<Vec<_>>());
    for k in ["format", "version"] {
        assert!(known_keys().iter().any(|x| x == k), "{k}");
    }
    let (read, _, ignored) = read_preset(&Value::Object(o.clone())).unwrap();
    assert_eq!(read, CurvePreset { builtin: false, ..full }, "every channel is read; the flag is not stored");
    assert!(ignored.is_empty(), "{ignored:?}");
    let mut with_extra = o;
    with_extra.insert("description".into(), json!("a newer field"));
    assert_eq!(read_preset(&Value::Object(with_extra)).unwrap().2, ["description"]);
}

// ---------------------------------------------------------------- load-time sanitising

#[test]
fn sanitize_presets_keeps_what_the_commands_could_have_made_and_reports_the_rest() {
    let long = "é".repeat(MAX_PRESET_NAME_CHARS + 30);
    let stored = vec![
        preset("  Keep  ", 0.1),
        CurvePreset { name: "".into(), ..preset("x", 0.1) },
        preset("   ", 0.1),
        preset("keep", 0.3),
        preset("LINEAR", 0.2),
        preset("Medium Contrast", 0.2),
        CurvePreset { builtin: true, ..preset("Hand built-in", 0.2) },
        CurvePreset { master: vec![[1.7, -0.3], [0.5, 0.5], [0.5, 0.9], [0.0, 0.1]], ..preset("Untidy", 0.2) },
        CurvePreset { red: (0..=MAX_POINTS_PER_CURVE).map(|i| [i as f64 / 300.0, 0.5]).collect(), ..preset("Many points", 0.2) },
        preset(&long, 0.2),
        CurvePreset { master: Vec::new(), ..preset("Linear but kept", 0.2) },
        preset("Fine", 0.4),
    ];
    let out = sanitize_presets(stored);
    assert_eq!(
        out.presets.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
        ["Keep", "Hand built-in", "Untidy", long.as_str(), "Linear but kept", "Fine"]
    );
    assert_eq!(
        out.dropped.iter().map(|d| (d.index, d.reason.kind())).collect::<Vec<_>>(),
        [(1, "emptyName"), (2, "emptyName"), (3, "duplicateName"), (4, "builtinName"), (5, "builtinName"), (8, "tooManyPoints")]
    );
    assert!(out.presets.iter().all(|p| !p.builtin), "a hand-set builtin flag is cleared");
    let untidy = out.presets.iter().find(|p| p.name == "Untidy").unwrap();
    assert_eq!(untidy.master, vec![[0.0, 0.1], [0.5, 0.5], [1.0, 0.0]]);
    assert_eq!(out.adjusted, 3, "the trimmed name, the flag and the points; a preset that was fine is not counted");
    // an already-normal list comes back unchanged
    let clean = vec![preset("A", 0.1), preset("B", 0.2)];
    let out = sanitize_presets(clean.clone());
    assert_eq!((out.presets, out.dropped, out.adjusted), (clean, vec![], 0));
    assert_eq!(sanitize_presets(Vec::new()), Sanitized::default());
}

#[test]
fn sanitize_presets_caps_an_unbounded_list_and_counts_what_is_past_the_cap() {
    let list: Vec<CurvePreset> = (0..MAX_USER_PRESETS + 5).map(|i| preset(&format!("P{i}"), 0.1)).collect();
    let out = sanitize_presets(list);
    assert_eq!(out.presets.len(), MAX_USER_PRESETS);
    assert_eq!(out.dropped, [DroppedPreset { index: MAX_USER_PRESETS, name: format!("P{MAX_USER_PRESETS}"), reason: PresetDrop::OverCap(5) }]);
    // exactly the cap: nothing dropped
    let out = sanitize_presets((0..MAX_USER_PRESETS).map(|i| preset(&format!("P{i}"), 0.1)).collect());
    assert_eq!((out.presets.len(), out.dropped.len()), (MAX_USER_PRESETS, 0));
}

// ---------------------------------------------------------------- export

#[test]
fn export_writes_a_file_that_reads_back_and_refuses_a_names_list_that_is_not_one() {
    let dir = temp("export");
    let mut s = Session::with_demo();
    shape(&mut s);
    s.execute("curve.savePreset", &json!({"name": "Faded Red"})).unwrap();
    let path = dir.path().join("out").to_string_lossy().into_owned();
    let r = s.execute("curve.exportPresets", &json!({"path": path, "names": ["faded red", "Strong Contrast"]})).unwrap();
    assert_eq!(r["count"], 2);
    let text = std::fs::read_to_string(r["path"].as_str().unwrap()).unwrap();
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!((v["format"].as_str(), v["version"].as_u64()), (Some(FILE_FORMAT), Some(FILE_VERSION)));
    assert!(!text.contains("builtin"), "the flag is never written");
    // written = what `parse_file` reads (built-in Strong Contrast comes back as a user preset)
    let back = parse_file(text.as_bytes()).unwrap();
    assert_eq!(back.presets.iter().map(|(_, p)| p.name.as_str()).collect::<Vec<_>>(), ["Strong Contrast", "Faded Red"]);
    assert_eq!(back.adjusted, Normalized::default());
    // `names` that isn't a list of texts is an error, not "every preset"
    for names in [json!("Faded Red"), json!(5), json!({"a": 1}), json!(["Faded Red", 3]), json!([null])] {
        let e = err(&mut s, "curve.exportPresets", json!({"path": path, "names": names}));
        assert!(e.contains("`names` must be a list of texts"), "{names}: {e}");
    }
    let r = s.execute("curve.exportPresets", &json!({"path": path, "names": null})).unwrap();
    assert_eq!(r["count"], 1, "null is absent: every user preset");
}

/// `to_file` writes normalized points, never an empty string: a stored NaN (JSON `null`, which no reader accepts as a
/// point) is dropped; the result is non-empty JSON that reads back.
#[test]
fn to_file_returns_readable_json_with_normalized_points() {
    let p = CurvePreset { name: "Odd".into(), master: vec![[f64::NAN, 0.5], [0.0, 0.2], [1.5, f64::INFINITY], [1.0, 1.0]], ..Default::default() };
    let text = to_file(&[p]).unwrap();
    assert!(!text.is_empty() && !text.contains("null"), "{text}");
    let back = parse_file(text.as_bytes()).unwrap();
    assert_eq!(back.presets[0].1.master, vec![[0.0, 0.2], [1.0, 1.0]]);
    assert_eq!(to_file(&[]).map(|t| t.contains("\"presets\": []")), Ok(true));
}
