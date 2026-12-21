use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn crop_panel() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 1000.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("engine.execute", json!({"command": "panel.crop"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h
}

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
}

fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
    h.step();
}

fn widgets(h: &mut Headless, filter: &str) -> Vec<String> {
    let r = h.request("ui.widgets", json!({"filter": filter}), T);
    r["result"].as_array().map(|a| a.iter().filter_map(|w| w["id"].as_str().map(str::to_string)).collect()).unwrap_or_default()
}

fn open_menu(h: &mut Headless) {
    click(h, "dropdown:cropAspect");
    assert!(!widgets(h, "cropAspectPreset:").is_empty(), "the aspect menu is open");
}

fn type_into(h: &mut Headless, field: &str, text: &str) {
    click(h, field);
    for key in ["a", "Backspace"] {
        let r = h.request("ui.key", json!({"key": key, "cmd": key == "a"}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    let r = h.request("ui.text", json!({"text": text}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
}

/// The newest toast: its kind and text.
fn toast(h: &Headless) -> (crate::toast::ToastKind, String) {
    let t = h.app.ui.toast().expect("a toast is showing");
    (t.kind, t.text.clone())
}

fn custom_names(h: &Headless) -> Vec<String> {
    h.app.session.crop_aspects.custom.iter().map(|a| a.name.clone()).collect()
}

#[test]
fn the_aspect_button_names_a_saved_ratio() {
    let custom = [lcc_engine::cmd::crop_aspects::CustomAspect { name: "Instagram Portrait".into(), aspect: [1080.0, 1350.0] }];
    let label = |a| crate::panels::right::aspect_label(a, Some(1.5), &custom);
    assert_eq!(label(Some((400, 500))), "Instagram Portrait", "the user's name, in either orientation");
    assert_eq!(label(Some((500, 400))), "Instagram Portrait");
    assert_eq!(label(Some((100, 100))), "1 × 1");
    assert_eq!(label(Some((300, 200))), "Original");
    assert_eq!(label(None), "Free");

    let custom = [
        lcc_engine::cmd::crop_aspects::CustomAspect { name: "Close".into(), aspect: [3.01, 2.0] },
        lcc_engine::cmd::crop_aspects::CustomAspect { name: "Exact".into(), aspect: [1.5, 1.0] },
    ];
    assert_eq!(crate::panels::right::aspect_label(Some((150, 100)), None, &custom), "Exact");
    assert_eq!(crate::panels::right::aspect_label(Some((100, 150)), None, &custom), "Exact", "either orientation");
}

#[test]
fn a_saved_ratio_is_in_the_menu_and_a_hidden_built_in_leaves_it() {
    let mut h = crop_panel();

    {
        exec(&mut h, "crop.saveAspect", json!({"name": "Instagram Portrait", "aspect": [4, 5]}));
        open_menu(&mut h);
        assert_eq!(widgets(&mut h, "cropAspectSaved:"), ["cropAspectSaved:0"]);
        click(&mut h, "cropAspectSaved:0");
        assert_eq!(h.app.crop_tool_aspect(), Some((400, 500)));
        assert!(widgets(&mut h, "cropAspectSaved:").is_empty(), "picking a ratio closes the menu");
    }

    {
        exec(&mut h, "crop.hideAspect", json!({"aspect": "16x9"}));
        open_menu(&mut h);
        let shown = widgets(&mut h, "cropAspectPreset:");
        assert!(shown.iter().any(|w| w == "cropAspectPreset:1x1"), "{shown:?}");
        assert!(shown.iter().any(|w| w == "cropAspectPreset:free"), "{shown:?}");
        assert!(!shown.iter().any(|w| w == "cropAspectPreset:16x9"), "{shown:?}");
    }
}

#[test]
fn the_custom_row_saves_a_named_ratio_and_uses_it() {
    let mut h = crop_panel();
    open_menu(&mut h);
    type_into(&mut h, "field:cropCustomW", "1080");
    type_into(&mut h, "field:cropCustomH", "1350");
    type_into(&mut h, "field:cropCustomName", "Instagram");
    click(&mut h, "button:cropCustomSave");
    h.settle(SETTLE);
    assert_eq!(custom_names(&h), ["Instagram"]);
    assert_eq!(h.app.session.crop_aspects.custom[0].aspect, [1080.0, 1350.0]);
    assert_eq!(h.app.crop_tool_aspect(), Some((108000, 135000)), "and the crop is locked to it");

    open_menu(&mut h);
    type_into(&mut h, "field:cropCustomName", "");
    click(&mut h, "button:cropCustomSave");
    assert_eq!(custom_names(&h), ["Instagram"]);
}

#[test]
fn a_custom_save_that_fails_says_why_and_keeps_the_menu_open() {
    let mut h = crop_panel();
    let before = h.app.crop_tool_aspect();
    open_menu(&mut h);
    type_into(&mut h, "field:cropCustomW", "0.001");
    type_into(&mut h, "field:cropCustomH", "0.001");
    type_into(&mut h, "field:cropCustomName", "Tiny");
    click(&mut h, "button:cropCustomSave");
    assert!(custom_names(&h).is_empty(), "nothing saved");
    assert_eq!(h.app.crop_tool_aspect(), before, "nor applied");
    assert_eq!(
        toast(&h),
        (crate::toast::ToastKind::Error, crate::i18n::tr("The aspect needs two positive numbers with a ratio between 1:20 and 20:1").to_string()),
        "the reason is shown, as an error"
    );
    assert!(!widgets(&mut h, "cropAspectPreset:").is_empty(), "the menu stays open");
    h.app.ui.toasts.clear();
    type_into(&mut h, "field:cropCustomW", "3");
    type_into(&mut h, "field:cropCustomH", "2");
    type_into(&mut h, "field:cropCustomName", "Free");
    click(&mut h, "button:cropCustomSave");
    assert!(custom_names(&h).is_empty());
    // the engine's own refusal, as the toast shows it (not a phrase of ours: the words are the engine's to change)
    let refusal = h.app.run("crop.saveAspect", json!({"name": "Free", "aspect": [3, 2]})).expect_err("a built-in's name is refused");
    assert_eq!(toast(&h), (crate::toast::ToastKind::Error, crate::state::plain_toast_text(refusal)), "the engine's reason is shown, as an error");
    assert!(!widgets(&mut h, "cropAspectPreset:").is_empty(), "the menu stays open");
}

#[test]
fn edit_list_reorders_deletes_and_hides_without_closing_the_menu() {
    let mut h = crop_panel();
    for (name, w, hgt) in [("A4", 210, 297), ("Print", 7, 5), ("Banner", 3, 1)] {
        exec(&mut h, "crop.saveAspect", json!({"name": name, "aspect": [w, hgt]}));
    }
    open_menu(&mut h);
    click(&mut h, "button:cropAspectEdit");
    click(&mut h, "button:cropAspectUp-1");
    assert_eq!(custom_names(&h), ["Print", "A4", "Banner"]);
    click(&mut h, "button:cropAspectDown-0");
    assert_eq!(custom_names(&h), ["A4", "Print", "Banner"]);
    click(&mut h, "button:cropAspectDelete-2");
    assert_eq!(custom_names(&h), ["A4", "Print"]);
    click(&mut h, "check:cropAspectShow:4x5");
    assert_eq!(h.app.session.crop_aspects.hidden, ["4x5"]);

    assert!(widgets(&mut h, "check:cropAspectShow:free").is_empty());
    assert!(widgets(&mut h, "check:cropAspectShow:original").is_empty());

    click(&mut h, "button:cropAspectEdit");
    let shown = widgets(&mut h, "cropAspectPreset:");
    assert!(!shown.iter().any(|w| w == "cropAspectPreset:4x5"), "{shown:?}");
    assert_eq!(widgets(&mut h, "cropAspectSaved:").len(), 2);
}

fn builtin_label(key: &str) -> &'static str {
    lcc_engine::cmd::crop_aspects::BUILTIN_ASPECTS
        .iter()
        .find(|(_, k)| *k == key)
        .map(|(label, _)| *label)
        .unwrap_or_else(|| panic!("{key} is built in"))
}

// #207: the aspect button says "Original" for a ratio within 0.4 % of the photo's own, either orientation, and not for one further off
#[test]
fn the_aspect_button_says_original_within_four_tenths_of_a_percent() {
    use crate::panels::right::aspect_label;
    let original = Some(1.5);
    // (the lock is width x 100 by height x 100; 1.505 is 0.33 % off, and 1.506 is 0.4 % off, which float arithmetic puts just over)
    for (lock, says_original) in [
        ((150_000, 100_000), true),
        ((150_500, 100_000), true),
        ((149_500, 100_000), true),
        ((150_600, 100_000), false),
        ((150_700, 100_000), false),
        ((149_400, 100_000), false),
        ((149_300, 100_000), false),
    ] {
        assert_eq!(aspect_label(Some(lock), original, &[]) == "Original", says_original, "{lock:?} against 1.5");
        // the same shape standing up
        assert_eq!(aspect_label(Some((lock.1, lock.0)), original, &[]) == "Original", says_original, "{lock:?} turned, against 1.5");
    }
    // a ratio off by more than that is told as its number
    assert_eq!(aspect_label(Some((150_700, 100_000)), original, &[]), "1.51 : 1");
    // the photo's own shape standing up matches a lock lying down
    assert_eq!(aspect_label(Some((150, 100)), Some(2.0 / 3.0), &[]), "Original");
}

// #207: an original that is no ratio is no "Original"
#[test]
fn an_original_that_is_no_ratio_names_nothing() {
    use crate::panels::right::aspect_label;
    let two_by_three = builtin_label("2x3");
    for bad in [Some(0.0), Some(-1.5), Some(f64::NAN), Some(f64::INFINITY), Some(f64::NEG_INFINITY), None] {
        assert_eq!(aspect_label(Some((150, 100)), bad, &[]), two_by_three, "original {bad:?}: the lock is named by the list");
    }
}

// #207: a lock typed in hundredths (178 x 100, 150 x 100) is the ratio's built-in name, and a saved ratio typed in hundredths is found first
#[test]
fn hundredth_rounded_ratios_are_named_and_a_saved_one_is_found_by_its_hundredths() {
    use crate::panels::right::aspect_label;
    use lcc_engine::cmd::crop_aspects::CustomAspect;
    assert_eq!(aspect_label(Some((178, 100)), None, &[]), builtin_label("16x9"), "1.78 is 16:9 (1.7778)");
    assert_eq!(aspect_label(Some((100, 178)), None, &[]), builtin_label("16x9"), "standing");
    assert_eq!(aspect_label(Some((150, 100)), None, &[]), builtin_label("2x3"), "1.50 is 3:2");
    assert_eq!(aspect_label(Some((160, 100)), None, &[]), builtin_label("16x10"));
    assert_eq!(aspect_label(Some((179, 100)), None, &[]), "1.79 : 1", "1.79 is 0.7 % off 16:9: no built-in name");
    // a saved 1.78 x 1 wins over the built-in it is close to, whichever way it is written
    let wide = [CustomAspect { name: "Wide".into(), aspect: [1.78, 1.0] }];
    assert_eq!(aspect_label(Some((178, 100)), None, &wide), "Wide");
    assert_eq!(aspect_label(Some((100, 178)), None, &wide), "Wide");
    assert_eq!(aspect_label(Some((1780, 1000)), None, &wide), "Wide", "by tolerance when not by hundredths");
    assert_eq!(aspect_label(Some((178, 100)), None, &[]), builtin_label("16x9"), "without it, the built-in");
    // the photo's own shape still comes first
    assert_eq!(aspect_label(Some((178, 100)), Some(1.78), &wide), "Original");
}

// #207: a saved ratio with a zero or no-number side names nothing and breaks nothing
#[test]
fn a_saved_ratio_with_a_zero_axis_is_never_the_answer() {
    use crate::panels::right::aspect_label;
    use lcc_engine::cmd::crop_aspects::CustomAspect;
    let odd = |a: [f64; 2]| [CustomAspect { name: "Odd".into(), aspect: a }];
    for aspect in [[0.0, 2.0], [2.0, 0.0], [0.0, 0.0], [f64::NAN, 1.0], [1.0, f64::NAN], [f64::INFINITY, 1.0], [-1.0, 2.0]] {
        assert_eq!(aspect_label(Some((100, 200)), None, &odd(aspect)), "2.00 : 1", "{aspect:?} is not a ratio to name 1:2 by");
        assert_eq!(aspect_label(Some((150, 100)), Some(1.5), &odd(aspect)), "Original", "{aspect:?}");
    }
    // a lock with a zero side is Free, whatever is saved
    assert_eq!(aspect_label(Some((0, 200)), None, &odd([0.0, 2.0])), "Free");
    assert_eq!(aspect_label(Some((200, 0)), None, &odd([2.0, 0.0])), "Free");
}

// #201: the Edit List has Up on every saved ratio but the first and Down on every one but the last, and none for a lone one
#[test]
fn edit_list_offers_up_and_down_only_where_the_ratio_can_move() {
    let mut h = crop_panel();
    exec(&mut h, "crop.saveAspect", json!({"name": "A4", "aspect": [210, 297]}));
    open_menu(&mut h);
    click(&mut h, "button:cropAspectEdit");
    let moves = |h: &mut Headless| {
        let mut v = widgets(h, "button:cropAspectUp-");
        v.extend(widgets(h, "button:cropAspectDown-"));
        v
    };
    assert!(moves(&mut h).is_empty(), "one saved ratio has nowhere to move: {:?}", moves(&mut h));
    assert!(!widgets(&mut h, "button:cropAspectDelete-0").is_empty(), "it can still be deleted");
    for (name, w, hgt) in [("Print", 7, 5), ("Banner", 3, 1)] {
        click(&mut h, "button:cropAspectEdit");
        exec(&mut h, "crop.saveAspect", json!({"name": name, "aspect": [w, hgt]}));
        click(&mut h, "button:cropAspectEdit");
    }
    let mut shown = moves(&mut h);
    shown.sort();
    assert_eq!(
        shown,
        ["button:cropAspectDown-0", "button:cropAspectDown-1", "button:cropAspectUp-1", "button:cropAspectUp-2"],
        "no Up on the first, no Down on the last"
    );
}
