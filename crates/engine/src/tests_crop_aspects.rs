//! Crop tool's own aspect ratios (issue #1854): named, reorderable, deletable, built-ins hideable, kept in library
//! preferences.

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::Session;
use crate::cmd::crop_aspects::{CropAspects, CustomAspect, DropReason, MAX_CUSTOM_ASPECTS, MAX_NAME_CHARS};

/// In-memory prefs.json store whose writes can be made to fail (full-disk stand-in); shared with the curve-preset
/// tests (same contract).
#[derive(Clone, Default)]
pub(crate) struct FailingPrefs {
    files: lcc_catalog::MemStore,
    pub(crate) fail: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl lcc_catalog::Store for FailingPrefs {
    fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.files.read(name)
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        if self.fail.load(std::sync::atomic::Ordering::Relaxed) && name == "prefs.json" {
            return Err(std::io::Error::other("disk full"));
        }
        self.files.write_atomic(name, data)
    }
    fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.files.append(name, data)
    }
    fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
        self.files.truncate(name, len)
    }
    fn describe(&self) -> String {
        "failing".into()
    }
}

/// Session over a library with a [`FailingPrefs`] store (`demo`: with demo photos).
pub(crate) fn session_with_failing_prefs(demo: bool) -> (Session, FailingPrefs) {
    let files = FailingPrefs::default();
    let mut s = Session::new();
    let stores = crate::library::LibraryStores {
        dir: "failing".into(),
        catalog: Box::new(lcc_catalog::MemStore::new()),
        files: Box::new(files.clone()),
        on_disk: false,
    };
    s.open_library_in(stores, demo).unwrap();
    (s, files)
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-crop-aspects-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// `crop.aspects` as (name, hidden) pairs in menu order.
fn listed(s: &mut Session) -> Vec<(String, bool)> {
    let r = s.execute("crop.aspects", &json!({})).unwrap();
    r["aspects"].as_array().unwrap().iter().map(|a| (a["name"].as_str().unwrap().to_string(), a["hidden"] == true)).collect()
}

fn custom_names(s: &Session) -> Vec<String> {
    s.crop_aspects.custom.iter().map(|a| a.name.clone()).collect()
}

#[test]
fn saving_adds_named_ratios_without_a_limit_and_replaces_one_by_name() {
    let mut s = Session::with_demo();
    for i in 1..=12 {
        s.execute("crop.saveAspect", &json!({"name": format!("Format {i}"), "aspect": [i, 7]})).unwrap();
    }
    assert_eq!(s.crop_aspects.custom.len(), 12, "more than Lightroom's five");
    let r = s.execute("crop.saveAspect", &json!({"name": "Instagram Portrait", "aspect": [4, 5]})).unwrap();
    assert!(r["aspects"].as_array().unwrap().iter().any(|a| a["name"] == "Instagram Portrait" && a["aspect"] == json!([4.0, 5.0])));
    // same name (any case) replaces in place, keeping position
    s.execute("crop.saveAspect", &json!({"name": "format 3", "aspect": "1080x1350"})).unwrap();
    assert_eq!(s.crop_aspects.custom.len(), 13);
    assert_eq!(s.crop_aspects.custom[2].name, "format 3");
    assert_eq!(s.crop_aspects.custom[2].aspect, [1080.0, 1350.0]);
    // saved ratios list after the built-ins
    let names: Vec<String> = listed(&mut s).into_iter().map(|(n, _)| n).collect();
    assert_eq!(names.get(10).map(String::as_str), Some("Format 1"));
    assert_eq!(names.last().map(String::as_str), Some("Instagram Portrait"));
}

/// A ratio whose numbers round to zero hundredths (`crop.aspect`'s precision) is refused on save and dropped on load,
/// not left as an unusable menu entry (#1856 review).
#[test]
fn bad_tiny_and_rounded_ratios_names_and_hidden_flags_are_refused_and_change_nothing() {
    let mut s = Session::with_demo();
    for tiny in [[0.001, 0.001], [0.0049, 0.0049], [3.0, 0.004]] {
        let applied = s.execute("crop.aspect", &json!({"aspect": tiny}));
        assert!(applied.is_err(), "crop.aspect refuses {tiny:?}");
        assert!(!crate::cmd::crop_aspects::valid_ratio(tiny[0], tiny[1]), "{tiny:?}");
        assert!(s.execute("crop.saveAspect", &json!({"name": "Tiny", "aspect": tiny})).is_err(), "saving {tiny:?}");
    }
    assert!(s.crop_aspects.custom.is_empty());
    for small in [[0.005, 0.005], [0.01, 0.01], [3.0, 2.0]] {
        s.execute("crop.saveAspect", &json!({"name": "Small", "aspect": small})).unwrap();
        s.execute("crop.aspect", &json!({"aspect": small})).unwrap();
    }
    let loaded = crate::cmd::crop_aspects::CropAspects {
        custom: vec![
            crate::cmd::crop_aspects::CustomAspect { name: "Tiny".into(), aspect: [0.001, 0.001] },
            crate::cmd::crop_aspects::CustomAspect { name: "Small".into(), aspect: [0.005, 0.005] },
        ],
        hidden: Vec::new(),
        ..Default::default()
    }
    .sanitize()
    .0;
    assert_eq!(loaded.custom.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["Small"]);

    // #3762 review: a ratio over 20:1 once rounded to hundredths is refused (`crop.aspect` stores the rounded pair);
    // `hidden` must be a boolean when given.
    assert!(s.execute("crop.aspect", &json!({"aspect": [1, 0.044]})).is_err(), "22.7:1 once rounded");
    assert!(s.execute("crop.saveAspect", &json!({"name": "Thin", "aspect": [1, 0.044]})).is_err());
    s.execute("crop.aspect", &json!({"aspect": [1, 0.05]})).unwrap();
    for bad in [json!("yes"), json!(1), json!([true])] {
        let e = s.execute("crop.hideAspect", &json!({"aspect": "4x5", "hidden": bad})).unwrap_err().to_string();
        assert!(e.contains("true or false"), "{bad}: {e}");
    }
    assert!(s.crop_aspects.hidden.is_empty());
    s.execute("crop.hideAspect", &json!({"aspect": "4x5", "hidden": null})).unwrap();
    assert_eq!(s.crop_aspects.hidden, ["4x5"]);

    // bad ratios/names are refused, change nothing
    s.execute("crop.saveAspect", &json!({"name": "Print", "aspect": [7, 5]})).unwrap();
    let before = s.crop_aspects.clone();
    for p in [
        json!({"name": "", "aspect": [3, 2]}),
        json!({"name": "   ", "aspect": [3, 2]}),
        json!({"aspect": [3, 2]}),
        json!({"name": "No ratio"}),
        json!({"name": "Zero", "aspect": [0, 2]}),
        json!({"name": "Negative", "aspect": [-3, 2]}),
        json!({"name": "Too wide", "aspect": [1000, 1]}),
        json!({"name": "One number", "aspect": [3]}),
        json!({"name": "Text", "aspect": "wide"}),
        json!({"name": "Free", "aspect": [3, 2]}),
        json!({"name": "original", "aspect": [3, 2]}),
        json!({"name": "x".repeat(200), "aspect": [3, 2]}),
    ] {
        assert!(s.execute("crop.saveAspect", &p).is_err(), "refused: {p}");
    }
    assert_eq!(s.crop_aspects, before);
}

#[test]
fn saved_ratios_move_and_delete() {
    let mut s = Session::with_demo();
    for (name, w, h) in [("A4", 210, 297), ("Print", 7, 5), ("Banner", 3, 1)] {
        s.execute("crop.saveAspect", &json!({"name": name, "aspect": [w, h]})).unwrap();
    }
    s.execute("crop.moveAspect", &json!({"name": "banner", "to": 0})).unwrap();
    assert_eq!(custom_names(&s), ["Banner", "A4", "Print"]);
    // last position = highest `to`; the ratio ends there
    s.execute("crop.moveAspect", &json!({"name": "Banner", "to": 2})).unwrap();
    assert_eq!(custom_names(&s), ["A4", "Print", "Banner"]);
    s.execute("crop.moveAspect", &json!({"name": "Print", "to": 0})).unwrap();
    assert_eq!(custom_names(&s), ["Print", "A4", "Banner"]);
    assert!(s.execute("crop.moveAspect", &json!({"name": "Nope", "to": 0})).is_err());
    assert!(s.execute("crop.moveAspect", &json!({"name": "A4"})).is_err(), "needs `to`");
    s.execute("crop.deleteAspect", &json!({"name": "a4"})).unwrap();
    assert_eq!(custom_names(&s), ["Print", "Banner"]);
    assert!(s.execute("crop.deleteAspect", &json!({"name": "A4"})).is_err(), "already gone");
    assert!(s.execute("crop.deleteAspect", &json!({"name": "Original"})).is_err(), "built-ins can't be deleted");
}

#[test]
fn built_in_ratios_hide_and_show_but_free_and_original_stay() {
    let mut s = Session::with_demo();
    s.execute("crop.hideAspect", &json!({"aspect": "8.5x11"})).unwrap();
    s.execute("crop.hideAspect", &json!({"aspect": "16x10", "hidden": true})).unwrap();
    s.execute("crop.hideAspect", &json!({"aspect": "16x10"})).unwrap();
    assert_eq!(s.crop_aspects.hidden, ["8.5x11", "16x10"], "hiding twice is one entry");
    let hidden: Vec<String> = listed(&mut s).into_iter().filter(|(_, h)| *h).map(|(n, _)| n).collect();
    assert_eq!(hidden, ["8.5 × 11", "16 × 10"]);
    s.execute("crop.hideAspect", &json!({"aspect": "8.5x11", "hidden": false})).unwrap();
    assert_eq!(s.crop_aspects.hidden, ["16x10"]);
    for key in ["free", "original", "7x5", "nonsense"] {
        assert!(s.execute("crop.hideAspect", &json!({"aspect": key})).is_err(), "{key}");
    }
    // a hidden ratio still applies by value (only the menu omits it); a preset takes the crop's orientation (#2253), so
    // 16 × 10 may come out portrait
    s.execute("crop.aspect", &json!({"aspect": "16x10"})).unwrap();
    let id = s.active().unwrap();
    let (w, h) = s.develop_of(id).unwrap().crop.aspect.unwrap();
    assert_eq!((w.max(h), w.min(h)), (1600, 1000));
}

#[test]
fn saved_and_hidden_ratios_persist_with_the_library() {
    let lib = temp_dir("persist");
    {
        let mut s = Session::new().with_fs();
        s.open_library(&lib, true).unwrap();
        s.execute("crop.saveAspect", &json!({"name": "Instagram Portrait", "aspect": [4, 5]})).unwrap();
        s.execute("crop.saveAspect", &json!({"name": "Cinema", "aspect": [2.39, 1]})).unwrap();
        s.execute("crop.moveAspect", &json!({"name": "Cinema", "to": 0})).unwrap();
        s.execute("crop.hideAspect", &json!({"aspect": "5x7"})).unwrap();
        s.close_library().unwrap();
    }
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(custom_names(&s), ["Cinema", "Instagram Portrait"]);
    assert_eq!(s.crop_aspects.custom[0].aspect, [2.39, 1.0]);
    assert_eq!(s.crop_aspects.hidden, ["5x7"]);
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&lib);
}

/// A hand-edited prefs.json can't add a ratio `crop.aspect` would refuse, an empty/duplicate name, or hide
/// Free / Original: those entries are dropped on load.
#[test]
fn a_hand_edited_prefs_file_loads_only_valid_ratios() {
    let lib = temp_dir("hand-edited");
    {
        let mut s = Session::new().with_fs();
        s.open_library(&lib, true).unwrap();
        s.execute("crop.saveAspect", &json!({"name": "Keep", "aspect": [3, 2]})).unwrap();
        s.close_library().unwrap();
    }
    let prefs = lib.join("prefs.json");
    let mut v: Value = serde_json::from_slice(&std::fs::read(&prefs).unwrap()).unwrap();
    v["cropAspects"] = json!({
        "custom": [
            {"name": "Keep", "aspect": [3, 2]},
            {"name": "keep", "aspect": [5, 4]},
            {"name": "", "aspect": [5, 4]},
            {"name": "Flat", "aspect": [0, 4]},
            {"name": "Wild", "aspect": [1e9, 1]},
            {"name": "Free", "aspect": [1, 1]},
            {"name": "Fine", "aspect": [5, 4]}
        ],
        "hidden": ["free", "original", "4x3", "4x3", "bogus"]
    });
    std::fs::write(&prefs, serde_json::to_vec(&v).unwrap()).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(custom_names(&s), ["Keep", "Fine"]);
    assert_eq!(s.crop_aspects.hidden, ["4x3"]);
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&lib);

    // an unreadable ratio is dropped; other ratios and the rest of the preferences still load
    let read: crate::cmd::crop_aspects::CropAspects = serde_json::from_value(json!({
        "custom": [{"name": "Pano", "aspect": [3, 1]}, {"name": "Broken", "aspect": "3x1"}, {"name": "Story", "aspect": [9, 16]}],
        "hidden": ["4x5", 7],
    }))
    .unwrap();
    let names: Vec<&str> = read.custom.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["Pano", "Story"]);
    assert_eq!(read.hidden, ["4x5"]);
    let not_lists: crate::cmd::crop_aspects::CropAspects = serde_json::from_value(json!({"custom": 3, "hidden": "4x5"})).unwrap();
    assert!(not_lists.custom.is_empty() && not_lists.hidden.is_empty());
    // ... but reported when sanitized (the next save would overwrite them)
    let (_, dropped) = not_lists.sanitize();
    assert_eq!(dropped.iter().map(|d| (d.list, d.reason)).collect::<Vec<_>>(), [("custom", DropReason::NotAList), ("hidden", DropReason::NotAList)]);
}

/// A ratio change prefs.json can't take isn't kept in the session: the command fails; the menu still lists what is
/// on disk.
#[test]
fn a_ratio_change_that_cant_be_saved_is_not_kept() {
    use std::sync::atomic::Ordering;
    let (mut s, files) = session_with_failing_prefs(false);
    s.execute("crop.saveAspect", &json!({"name": "Pano", "aspect": [3, 1]})).unwrap();
    s.execute("crop.saveAspect", &json!({"name": "Story", "aspect": [9, 16]})).unwrap();
    let kept = s.crop_aspects.clone();
    files.fail.store(true, Ordering::Relaxed);
    for (command, params) in [
        ("crop.saveAspect", json!({"name": "Wide", "aspect": [21, 9]})),
        ("crop.deleteAspect", json!({"name": "Pano"})),
        ("crop.moveAspect", json!({"name": "Story", "to": 0})),
        ("crop.hideAspect", json!({"aspect": "4x5"})),
    ] {
        let e = s.execute(command, &params).unwrap_err().to_string();
        assert!(e.contains("disk full"), "{command}: {e}");
        assert_eq!(s.crop_aspects, kept, "{command} kept a change prefs.json doesn't hold");
    }
    files.fail.store(false, Ordering::Relaxed);
    s.execute("crop.deleteAspect", &json!({"name": "Pano"})).unwrap();
    assert_eq!(s.crop_aspects.custom.len(), 1);
}

fn save_err(s: &mut Session, name: &str, aspect: Value) -> String {
    s.execute("crop.saveAspect", &json!({"name": name, "aspect": aspect})).unwrap_err().to_string()
}

/// Name limit counts characters, not bytes, and is `>`: 64 ok, 65 not (same check on hand-edited entries at load).
/// A control character in a name is refused (it would be drawn into the menu).
#[test]
fn a_name_may_be_64_characters_not_65_and_holds_no_control_characters() {
    let mut s = Session::with_demo();
    for name in ["a".repeat(MAX_NAME_CHARS), "é".repeat(MAX_NAME_CHARS), "日".repeat(MAX_NAME_CHARS)] {
        s.execute("crop.saveAspect", &json!({"name": name, "aspect": [3, 2]})).unwrap();
        assert!(s.crop_aspects.custom.iter().any(|a| a.name == name), "{} characters are accepted", name.chars().count());
    }
    for name in ["a".repeat(MAX_NAME_CHARS + 1), "é".repeat(MAX_NAME_CHARS + 1)] {
        let e = save_err(&mut s, &name, json!([3, 2]));
        assert!(e.contains("longer than 64"), "{e}");
    }
    assert_eq!(s.crop_aspects.custom.len(), 3);
    for name in ["two\nlines", "tab\there", "bell\u{7}", "nul\u{0}x"] {
        let e = save_err(&mut s, name, json!([3, 2]));
        assert!(e.contains("control characters"), "{name:?}: {e}");
    }
    // same limits on load; each dropped entry reported with its reason
    let long = CustomAspect { name: "a".repeat(MAX_NAME_CHARS + 1), aspect: [3.0, 2.0] };
    let ok = CustomAspect { name: "a".repeat(MAX_NAME_CHARS), aspect: [3.0, 2.0] };
    let ctrl = CustomAspect { name: "x\ny".into(), aspect: [3.0, 2.0] };
    let (kept, dropped) = CropAspects { custom: vec![long, ok, ctrl], ..Default::default() }.sanitize();
    assert_eq!(kept.custom.len(), 1);
    assert_eq!(dropped.iter().map(|d| d.reason).collect::<Vec<_>>(), [DropReason::NameTooLong, DropReason::NameHasControlCharacters]);
}

/// `crop.saveAspect`'s `aspect` as text: `W x H`, `W X H` or `W:H`, spaces allowed; refused: text that isn't two
/// numbers, two numbers `crop.aspect` would refuse (NaN/inf parse as numbers), an array that isn't two numbers.
#[test]
fn an_aspect_given_as_text_is_read_and_checked_like_one_given_as_numbers() {
    let mut s = Session::with_demo();
    for (text, want) in [
        ("1080x1350", [1080.0, 1350.0]),
        ("4:5", [4.0, 5.0]),
        ("4X5", [4.0, 5.0]),
        (" 4 x 5 ", [4.0, 5.0]),
        ("8.5x11", [8.5, 11.0]),
        ("2.39:1", [2.39, 1.0]),
    ] {
        s.execute("crop.saveAspect", &json!({"name": "T", "aspect": text})).unwrap();
        assert_eq!(s.crop_aspects.custom.last().map(|a| a.aspect), Some(want), "{text:?}");
    }
    let before = s.crop_aspects.clone();
    for text in ["4x5x6", "NaNxNaN", "infx1", "1xinf", "-4x5", "0x5", "4x0", "100x1", "1x100", "4", "", "x", "4x", "x5", "wide", "4;5", "4 5"] {
        let e = save_err(&mut s, "T", json!(text));
        assert!(e.contains("crop.saveAspect"), "{text:?}: {e}");
    }
    // the ratio rule's own message comes through, not a copy
    assert!(save_err(&mut s, "T", json!("100x1")).contains("between 1:20 and 20:1"));
    assert!(save_err(&mut s, "T", json!("0.001x0.001")).contains("out of range"));
    for aspect in [json!([3, 2, 1]), json!([]), json!(["a", 2]), json!([3, null]), json!(5), json!(null), json!({"w": 3, "h": 2}), json!(true)] {
        let e = save_err(&mut s, "T", aspect.clone());
        assert!(e.contains("use [w, h]"), "{aspect}: {e}");
    }
    assert_eq!(s.crop_aspects, before);
}

/// Saved = applied: the pair rounded to hundredths (`4.004:5` is `4:5`), so the menu lists the resulting ratio.
#[test]
fn a_saved_ratio_is_the_rounded_pair_crop_aspect_applies() {
    let mut s = Session::with_demo();
    s.execute("crop.saveAspect", &json!({"name": "Close", "aspect": [4.004, 5.0]})).unwrap();
    s.execute("crop.saveAspect", &json!({"name": "Text", "aspect": "4.004:5"})).unwrap();
    s.execute("crop.saveAspect", &json!({"name": "Round up", "aspect": [4.006, 5.0]})).unwrap();
    assert_eq!(s.crop_aspects.custom[0].aspect, [4.0, 5.0]);
    assert_eq!(s.crop_aspects.custom[1].aspect, [4.0, 5.0]);
    assert_eq!(s.crop_aspects.custom[2].aspect, [4.01, 5.0]);
    for a in s.crop_aspects.custom.clone() {
        s.execute("crop.aspect", &json!({"aspect": a.aspect})).unwrap();
        let id = s.active().unwrap();
        let (w, h) = s.develop_of(id).unwrap().crop.aspect.unwrap();
        // the crop may be turned, but it is the stored pair, in hundredths
        let (x, y) = (f64::from(w.max(h)) / 100.0, f64::from(w.min(h)) / 100.0);
        assert_eq!((x, y), (a.aspect[0].max(a.aspect[1]), a.aspect[0].min(a.aspect[1])), "{}", a.name);
    }
}

/// `crop.moveAspect`: `to` is the final position. Out-of-range, negative, fractional, non-numbers refused with a
/// message naming `to`; moving a ratio to where it is writes nothing (can't fail on a full disk).
#[test]
fn move_aspect_takes_a_position_in_range_and_a_no_op_writes_nothing() {
    let mut s = Session::with_demo();
    for name in ["A", "B", "C", "D"] {
        s.execute("crop.saveAspect", &json!({"name": name, "aspect": [3, 2]})).unwrap();
    }
    // down to middle, up to middle, to last
    s.execute("crop.moveAspect", &json!({"name": "A", "to": 2})).unwrap();
    assert_eq!(custom_names(&s), ["B", "C", "A", "D"]);
    s.execute("crop.moveAspect", &json!({"name": "D", "to": 1})).unwrap();
    assert_eq!(custom_names(&s), ["B", "D", "C", "A"]);
    s.execute("crop.moveAspect", &json!({"name": "B", "to": 3})).unwrap();
    assert_eq!(custom_names(&s), ["D", "C", "A", "B"]);
    s.execute("crop.moveAspect", &json!({"name": "B", "to": 2.0})).unwrap();
    assert_eq!(custom_names(&s), ["D", "C", "B", "A"], "2.0 is a whole number");
    let before = s.crop_aspects.clone();
    let e = s.execute("crop.moveAspect", &json!({"name": "A", "to": 4})).unwrap_err().to_string();
    assert!(e.contains("`to` is 4") && e.contains("last position is 3"), "{e}");
    assert!(s.execute("crop.moveAspect", &json!({"name": "A", "to": u64::MAX})).is_err());
    for to in [json!(-1), json!(0.9), json!("1"), json!(true), json!([1]), json!(1e30)] {
        let e = s.execute("crop.moveAspect", &json!({"name": "A", "to": to})).unwrap_err().to_string();
        assert!(e.contains("`to` must be a non-negative integer"), "{to}: {e}");
    }
    for p in [json!({"name": "A"}), json!({"name": "A", "to": null})] {
        let e = s.execute("crop.moveAspect", &p).unwrap_err().to_string();
        assert!(e.contains("missing number `to`"), "{p}: {e}");
    }
    assert_eq!(s.crop_aspects, before, "refused moves change nothing");

    let (mut s, files) = session_with_failing_prefs(false);
    for name in ["A", "B"] {
        s.execute("crop.saveAspect", &json!({"name": name, "aspect": [3, 2]})).unwrap();
    }
    files.fail.store(true, std::sync::atomic::Ordering::Relaxed);
    s.execute("crop.moveAspect", &json!({"name": "a", "to": 0})).unwrap();
    assert!(s.execute("crop.moveAspect", &json!({"name": "a", "to": 1})).is_err(), "a real move needs the write");
}

/// Names differing only in case (Unicode rules, `É` / `é`) are one name; a saved name can't equal a built-in's label
/// or key in any case. Built-in keys are exact (`crop.aspect` values).
#[test]
fn names_fold_case_by_unicode_and_built_in_keys_are_exact() {
    let mut s = Session::with_demo();
    s.execute("crop.saveAspect", &json!({"name": "École", "aspect": [3, 2]})).unwrap();
    s.execute("crop.saveAspect", &json!({"name": "école", "aspect": [4, 3]})).unwrap();
    assert_eq!(custom_names(&s), ["école"], "É and é are one name: the second replaces the first");
    assert_eq!(s.crop_aspects.custom[0].aspect, [4.0, 3.0]);
    s.execute("crop.moveAspect", &json!({"name": "ÉCOLE", "to": 0})).unwrap();
    s.execute("crop.deleteAspect", &json!({"name": "ÉCOLE"})).unwrap();
    assert!(s.crop_aspects.custom.is_empty());
    for builtin in ["16 × 9", "16 × 9".to_uppercase().as_str(), "4x5", "4X5", "8.5X11", "4 × 5 / 8 × 10", "FREE", "ORIGINAL", "1X1"] {
        let e = save_err(&mut s, builtin, json!([3, 2]));
        assert!(e.contains("built-in"), "{builtin}: {e}");
    }
    // a key to hide is the exact `crop.aspect` value
    assert!(s.execute("crop.hideAspect", &json!({"aspect": "4X5"})).is_err());
    s.execute("crop.hideAspect", &json!({"aspect": "4x5"})).unwrap();
    // ... on load a hand-edited "4X5" is dropped with its reason
    let (kept, dropped) = CropAspects { hidden: vec!["4X5".into(), "4x3".into(), "4x3".into(), "free".into()], ..Default::default() }.sanitize();
    assert_eq!(kept.hidden, ["4x3"]);
    assert_eq!(
        dropped.iter().map(|d| (d.what.as_str(), d.reason)).collect::<Vec<_>>(),
        [("4X5", DropReason::NotHideable), ("4x3", DropReason::DuplicateKey), ("free", DropReason::NotHideable)]
    );
}

/// Entries of a hand-edited/newer prefs.json this build doesn't keep are returned with a reason, once each, in file
/// order: nothing leaves the menu uncounted.
#[test]
fn every_entry_left_out_on_load_comes_back_with_its_reason() {
    let read: CropAspects = serde_json::from_value(json!({
        "custom": [
            {"name": "Keep", "aspect": [3, 2]},
            "not an object",
            {"name": "Broken", "aspect": "3x1"},
            {"name": "keep", "aspect": [5, 4]},
            {"name": "", "aspect": [5, 4]},
            {"name": "Flat", "aspect": [0, 4]},
            {"name": "Free", "aspect": [1, 1]},
            {"name": "Fine", "aspect": [5, 4]}
        ],
        "hidden": ["4x3", 7, "bogus"]
    }))
    .unwrap();
    let (kept, dropped) = read.sanitize();
    assert_eq!(kept.custom.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["Keep", "Fine"]);
    assert_eq!(kept.hidden, ["4x3"]);
    assert!(kept.unread.is_empty(), "handed over once, not kept");
    let got: Vec<(&str, DropReason)> = dropped.iter().map(|d| (d.list, d.reason)).collect();
    assert_eq!(
        got,
        [
            ("custom", DropReason::NotReadable),
            ("custom", DropReason::NotReadable),
            ("hidden", DropReason::NotReadable),
            ("custom", DropReason::DuplicateName),
            ("custom", DropReason::EmptyName),
            ("custom", DropReason::InvalidRatio),
            ("custom", DropReason::BuiltinName),
            ("hidden", DropReason::NotHideable),
        ]
    );
    assert!(dropped.iter().all(|d| !d.reason.describe().is_empty()));
    // a non-object cropAspects doesn't fail the surrounding preferences
    for v in [json!("4x5"), json!(3), json!([1, 2]), json!(true)] {
        let read: CropAspects = serde_json::from_value(v.clone()).unwrap();
        let (kept, dropped) = read.sanitize();
        assert_eq!(kept, CropAspects::default(), "{v}");
        assert_eq!(dropped.iter().map(|d| (d.list, d.reason)).collect::<Vec<_>>(), [("cropAspects", DropReason::NotAnObject)], "{v}");
    }
    let (kept, dropped) = serde_json::from_value::<CropAspects>(json!(null)).unwrap().sanitize();
    assert!(kept == CropAspects::default() && dropped.is_empty());
}

/// Saved-ratio cap: a new name past it is refused (replacing still works); a prefs.json with more keeps the first
/// and reports the rest.
#[test]
fn saved_ratios_are_capped_and_the_overflow_is_reported() {
    let mut s = Session::with_demo();
    s.crop_aspects.custom = (0..MAX_CUSTOM_ASPECTS).map(|i| CustomAspect { name: format!("R{i}"), aspect: [3.0, 2.0] }).collect();
    let e = save_err(&mut s, "One more", json!([3, 2]));
    assert!(e.contains("at most 500"), "{e}");
    s.execute("crop.saveAspect", &json!({"name": "r7", "aspect": [5, 4]})).unwrap();
    assert_eq!(s.crop_aspects.custom.len(), MAX_CUSTOM_ASPECTS);
    assert_eq!(s.crop_aspects.custom[7].aspect, [5.0, 4.0]);
    s.execute("crop.deleteAspect", &json!({"name": "R0"})).unwrap();
    s.execute("crop.saveAspect", &json!({"name": "One more", "aspect": [3, 2]})).unwrap();

    let many: Vec<CustomAspect> = (0..=MAX_CUSTOM_ASPECTS).map(|i| CustomAspect { name: format!("R{i}"), aspect: [3.0, 2.0] }).collect();
    let (kept, dropped) = CropAspects { custom: many, ..Default::default() }.sanitize();
    assert_eq!(kept.custom.len(), MAX_CUSTOM_ASPECTS);
    assert_eq!(dropped.len(), 1);
    assert_eq!((dropped[0].what.as_str(), dropped[0].reason), ("R500", DropReason::TooMany));
}

/// A prefs.json list holds only what the commands could have saved: ratios are the pair `crop.aspect` applies
/// (hundredths, as `crop.saveAspect` stores), not the file's raw values.
#[test]
fn a_ratio_loaded_from_prefs_is_the_rounded_pair_the_command_would_have_saved() {
    let mut s = Session::with_demo();
    s.execute("crop.saveAspect", &json!({"name": "Saved", "aspect": [4.004, 5.0]})).unwrap();
    s.execute("crop.saveAspect", &json!({"name": "Up", "aspect": [4.006, 5.0]})).unwrap();
    let loaded = CropAspects {
        custom: vec![
            CustomAspect { name: "Saved".into(), aspect: [4.004, 5.0] },
            CustomAspect { name: "Up".into(), aspect: [4.006, 5.0] },
            CustomAspect { name: "Exact".into(), aspect: [3.0, 2.0] },
        ],
        ..Default::default()
    };
    let (kept, dropped) = loaded.sanitize();
    assert!(dropped.is_empty(), "{dropped:?}");
    assert_eq!(kept.custom[..2], s.crop_aspects.custom[..], "load and command agree on the stored pair");
    assert_eq!(kept.custom[2].aspect, [3.0, 2.0], "an exact pair is untouched");
    assert_eq!(kept.clone().sanitize().0, kept, "rounding is idempotent");
}

/// Crop ratios and point-curve presets share one name rule: same name (Unicode case folding after trimming), same
/// refusals (blank, control characters), same answer for non-text names.
#[test]
fn crop_ratios_and_curve_presets_share_one_name_rule() {
    use crate::cmd::{name_fault, same_name};
    let pairs =
        [("Éclat", "éclat", true), ("É", "é", true), ("Look", "LOOK", true), ("ß", "ss", false), ("a", "b", false), ("Look", "Look 2", false)];
    for (a, b, same) in pairs {
        assert_eq!(same_name(a, b), same, "{a} / {b}");
        let mut s = Session::with_demo();
        s.execute("develop.curve", &json!({"channel": "red", "points": [[0.0, 0.1], [1.0, 0.9]]})).unwrap();
        for name in [a, b] {
            s.execute("crop.saveAspect", &json!({"name": name, "aspect": [3, 2]})).unwrap();
            s.execute("curve.savePreset", &json!({"name": name})).unwrap();
        }
        let (ratios, presets) = (s.crop_aspects.custom.len(), s.curve_presets.len());
        assert_eq!((ratios, presets), if same { (1, 1) } else { (2, 2) }, "{a} / {b}: both lists agree");
    }
    // same refusals and wording for a non-text name
    let mut s = Session::with_demo();
    s.execute("develop.curve", &json!({"channel": "red", "points": [[0.0, 0.1], [1.0, 0.9]]})).unwrap();
    for name in [json!("a\nb"), json!("a\tb"), json!("a\u{7f}b"), json!(""), json!("  "), json!(null)] {
        let ratio = s.execute("crop.saveAspect", &json!({"name": name, "aspect": [3, 2]})).is_err();
        let preset = s.execute("curve.savePreset", &json!({"name": name})).is_err();
        assert!(ratio && preset, "{name}: ratio refused {ratio}, preset refused {preset}");
    }
    for name in [json!(5), json!(true), json!(["a"])] {
        let a = s.execute("crop.saveAspect", &json!({"name": name, "aspect": [3, 2]})).unwrap_err().to_string();
        let b = s.execute("curve.savePreset", &json!({"name": name})).unwrap_err().to_string();
        assert!(a.contains("`name` must be text") && b.contains("`name` must be text"), "{name}: {a} / {b}");
    }
    assert!(s.crop_aspects.custom.is_empty() && s.curve_presets.is_empty());
    // the rule: length limit counts characters, per list; blank name and control character are faults
    assert_eq!(name_fault(&"é".repeat(64), 64), None);
    assert!(name_fault(&"é".repeat(65), 64).is_some());
    assert!(name_fault("", 64).is_some() && name_fault("a\nb", 64).is_some());
    // one cap for every named list
    assert_eq!(MAX_CUSTOM_ASPECTS, crate::cmd::curves::MAX_USER_PRESETS);
}

/// What the menus of the user's saved lists hold, to compare before and after a refused change.
fn saved_lists(s: &Session) -> Value {
    json!([
        s.filter_presets,
        s.mask_effects,
        s.mask_tool_effects,
        s.metadata_presets,
        s.export_presets,
        s.export_groups,
        s.import_presets,
        s.naming_presets,
        s.label_sets,
        s.keyword_sets,
        s.keyword_set,
        s.hold_view,
        s.lut_profiles.iter().map(|p| &p.id).collect::<Vec<_>>(),
    ])
}

/// Every saved list fails like the ratio list: a change prefs.json can't take is not kept in the session.
#[test]
fn a_change_to_any_saved_list_that_cant_be_saved_is_not_kept() {
    use std::sync::atomic::Ordering;
    let (mut s, files) = session_with_failing_prefs(true);
    let dir = temp_dir("saved-lists");
    let cube = |title: &str| {
        let f = dir.join(format!("{title}.cube"));
        std::fs::write(&f, format!("TITLE \"{title}\"\nLUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n")).unwrap();
        f.to_string_lossy().into_owned()
    };
    for (command, params) in [
        ("profile.import", json!({"paths": [cube("first")]})),
        ("library.filter", json!({"rating": 4})),
        ("filter.savePreset", json!({"name": "Best"})),
        ("mask.add", json!({"kind": "radial"})),
        ("mask.saveEffect", json!({"name": "Glow"})),
        ("mask.toolEffect", json!({"tool": "radial", "name": "Glow"})),
        ("metadata.savePreset", json!({"name": "Mine", "fields": {"creator": "Me"}})),
        ("export.savePreset", json!({"name": "Web", "params": {"quality": 80}})),
        ("export.addGroup", json!({"name": "Clients"})),
        ("import.savePreset", json!({"name": "Card", "settings": {}})),
        ("naming.savePreset", json!({"name": "Studio", "template": "{name}"})),
        ("label.saveSet", json!({"name": "Proofing"})),
        ("keyword.saveSet", json!({"name": "Trip", "keywords": ["sea"]})),
    ] {
        s.execute(command, &params).unwrap_or_else(|e| panic!("{command}: {e}"));
    }
    let kept = saved_lists(&s);
    files.fail.store(true, Ordering::Relaxed);
    for (command, params) in [
        ("filter.savePreset", json!({"name": "Second"})),
        ("filter.deletePreset", json!({"name": "Best"})),
        ("mask.saveEffect", json!({"name": "Second"})),
        ("mask.updateEffect", json!({"name": "Glow", "amount": true})),
        ("mask.renameEffect", json!({"name": "Glow", "to": "Shine"})),
        ("mask.duplicateEffect", json!({"name": "Glow"})),
        ("mask.deleteEffect", json!({"name": "Glow"})),
        ("mask.favoriteEffect", json!({"name": "Glow"})),
        ("mask.setEffectGroup", json!({"name": "Glow", "group": "Light"})),
        ("mask.toolEffect", json!({"tool": "radial"})),
        ("metadata.savePreset", json!({"name": "Second", "fields": {"creator": "You"}})),
        ("metadata.renamePreset", json!({"name": "Mine", "newName": "Theirs"})),
        ("metadata.deletePreset", json!({"name": "Mine"})),
        ("export.savePreset", json!({"name": "Second", "params": {"quality": 60}})),
        ("export.renamePreset", json!({"name": "Web", "newName": "Print"})),
        ("export.deletePreset", json!({"name": "Web"})),
        ("export.addGroup", json!({"name": "Family"})),
        ("export.renameGroup", json!({"name": "Clients", "newName": "Friends"})),
        ("export.movePreset", json!({"name": "Web", "group": "Clients"})),
        ("export.deleteGroup", json!({"name": "Clients"})),
        ("import.savePreset", json!({"name": "Second", "settings": {}})),
        ("import.deletePreset", json!({"name": "Card"})),
        ("naming.savePreset", json!({"name": "Second", "template": "{name}"})),
        ("naming.deletePreset", json!({"name": "Studio"})),
        ("label.saveSet", json!({"name": "Second"})),
        ("label.deleteSet", json!({"name": "Proofing"})),
        ("keyword.saveSet", json!({"name": "Second", "keywords": ["sky"]})),
        ("keyword.deleteSet", json!({"name": "Trip"})),
        ("library.holdView", json!({"on": true})),
        ("profile.import", json!({"paths": [cube("second")]})),
        ("profile.deleteImported", json!({"id": s.lut_profiles[0].id})),
        ("mask.styleBrush", json!({"name": "Glow"})),
    ] {
        let e = s.execute(command, &params).expect_err(command).to_string();
        assert!(e.contains("disk full"), "{command}: {e}");
        assert_eq!(saved_lists(&s), kept, "{command} kept a change prefs.json doesn't hold");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// An imported profile whose list entry can't be saved leaves neither its copy nor its registration behind.
#[test]
fn a_profile_import_that_cant_be_saved_leaves_nothing_behind() {
    let dir = temp_dir("unsaved-profile");
    let lib = dir.join("lib");
    let mut s = Session::new();
    s.open_library(&lib, false).unwrap();
    drop(s);
    // a prefs.json that can't be read (a folder here) is never overwritten, so every save of it fails
    let _ = std::fs::remove_file(lib.join("prefs.json"));
    std::fs::create_dir(lib.join("prefs.json")).unwrap();
    let mut s = Session::new();
    s.open_library(&lib, false).unwrap();
    let cube = dir.join("Unsaved.cube");
    std::fs::write(&cube, "TITLE \"lc unsaved profile\"\nLUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n").unwrap();
    s.execute("profile.import", &json!({"paths": [cube.to_string_lossy()]})).expect_err("prefs.json can't be written");
    assert!(s.lut_profiles.is_empty());
    assert!(lcc_pipeline::lut::get("lut:imported-lc-unsaved-profile").is_none());
    let left: Vec<_> = std::fs::read_dir(lib.join("Profiles")).unwrap().flatten().map(|e| e.file_name()).collect();
    assert!(left.is_empty(), "{left:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
