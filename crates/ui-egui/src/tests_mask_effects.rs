use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

fn detail() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 1100.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "panel.masking", json!({}));
    h
}

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) -> serde_json::Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    r["result"].clone()
}

fn req(h: &mut Headless, method: &str, params: serde_json::Value) {
    let r = h.request(method, params, T);
    assert_eq!(r["ok"], true, "{method}: {r}");
}

fn click(h: &mut Headless, id: &str) {
    req(h, "ui.clickWidget", json!({"id": id}));
}

fn mask(h: &Headless) -> lcc_develop::Mask {
    let id = h.app.session.active().expect("active photo");
    let d = h.app.session.develop_of(id).unwrap_or_default();
    d.masks.iter().find(|m| Some(m.id) == h.app.session.active_mask).cloned().expect("a selected mask")
}

fn setup() -> Headless {
    let mut h = detail();
    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    for (name, values, group) in [
        ("01 Dodge", json!({"exposure": 0.5}), ""),
        ("12 Sky", json!({"highlights": -60}), "Detail"),
        ("21 Skin", json!({"clarity": -40}), "Retouch"),
    ] {
        exec(&mut h, "mask.adjust", json!({"values": values}));
        exec(&mut h, "mask.saveEffect", json!({"name": name, "group": group}));
        let zero: serde_json::Map<String, serde_json::Value> =
            lcc_engine::cmd::mask_effects::FIELDS.iter().map(|k| (k.to_string(), json!(0))).collect();
        exec(&mut h, "mask.adjust", json!({"values": zero}));
    }
    exec(&mut h, "mask.favoriteEffect", json!({"name": "21 Skin"}));
    h.step();
    h
}

#[test]
fn effect_menu_groups_searches_and_applies_with_keys() {
    let mut h = setup();
    click(&mut h, "dropdown:maskEffect");
    h.step();
    let widgets = h.request("ui.widgets", json!({}), T);
    let ids: Vec<String> =
        widgets["result"].as_array().map(|a| a.iter().filter_map(|w| w["id"].as_str().map(str::to_string)).collect()).unwrap_or_default();
    for id in ["maskEffect:01 Dodge", "maskEffect:12 Sky", "maskEffect:21 Skin", "maskEffectFav:21 Skin", "maskEffectSearch", "maskEffectMenu:manage"]
    {
        assert!(ids.iter().any(|x| x == id), "{id} in {ids:?}");
    }

    req(&mut h, "ui.hoverWidget", json!({"id": "maskEffect:12 Sky"}));
    h.step();
    let preview = h.app.hover_preview.as_ref().expect("a hover preview");
    assert_eq!(preview.settings.masks.last().map(|m| m.adjust.highlights), Some(-60.0));
    assert_eq!(mask(&h).adjust.highlights, 0.0, "only previewed");

    req(&mut h, "ui.text", json!({"text": "skin"}));
    h.step();
    let widgets = h.request("ui.widgets", json!({}), T);
    let ids: Vec<String> =
        widgets["result"].as_array().map(|a| a.iter().filter_map(|w| w["id"].as_str().map(str::to_string)).collect()).unwrap_or_default();
    assert!(!ids.iter().any(|x| x == "maskEffect:12 Sky"), "filtered out: {ids:?}");
    req(&mut h, "ui.key", json!({"key": "ArrowDown"}));
    h.step();
    req(&mut h, "ui.key", json!({"key": "Enter"}));
    h.step();
    h.step();
    assert_eq!(mask(&h).adjust.clarity, -40.0);
    assert_eq!(exec(&mut h, "mask.effects", json!({}))["current"], "21 Skin");

    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    assert_eq!(mask(&h).adjust.clarity, 0.0);
}

#[test]
fn effect_menu_right_click_and_delete_asks_first() {
    let mut h = setup();
    click(&mut h, "dropdown:maskEffect");
    h.step();

    h.app.ui.dialog = Some(Dialog::DeleteEffects { names: vec!["01 Dodge".into()] });
    h.step();
    assert_eq!(h.app.session.mask_effects.len(), 3, "nothing deleted before confirming");
    click(&mut h, "button:dialogCancel");
    assert_eq!(h.app.session.mask_effects.len(), 3);
    h.app.ui.dialog = Some(Dialog::DeleteEffects { names: vec!["01 Dodge".into()] });
    h.step();
    req(&mut h, "ui.dialog.confirm", json!({}));
    assert_eq!(h.app.session.mask_effects.len(), 2);

    exec(&mut h, "mask.applyEffect", json!({"name": "12 Sky"}));
    h.step();
    click(&mut h, "dropdown:maskEffect");
    h.step();
    click(&mut h, "maskEffectMenu:reset");
    h.step();
    assert_eq!(mask(&h).adjust.highlights, 0.0);
    assert!(h.app.session.mask_tool_effects.is_empty());
}

#[test]
fn save_dialog_picks_sliders_amount_and_brush() {
    let mut h = setup();
    exec(&mut h, "mask.adjust", json!({"values": {"shadows": 30, "texture": 15, "amount": 70}}));
    h.step();
    click(&mut h, "dropdown:maskEffect");
    h.step();
    click(&mut h, "maskEffectMenu:save");
    h.step();
    assert!(matches!(h.app.ui.dialog, Some(Dialog::SaveEffect { .. })), "{:?}", h.app.ui.dialog);

    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], false, "{r}");
    click(&mut h, "effectInclude:changed");
    h.step();
    click(&mut h, "check:effectAmount");
    h.step();
    req(&mut h, "ui.clickWidget", json!({"id": "field:effectName"}));
    req(&mut h, "ui.text", json!({"text": "Lift"}));
    h.step();
    let Some(Dialog::SaveEffect { fields, amount, .. }) = &h.app.ui.dialog else { panic!("{:?}", h.app.ui.dialog) };
    assert_eq!((fields.clone(), *amount), (vec!["shadows".to_string(), "texture".into()], true));
    req(&mut h, "ui.dialog.confirm", json!({}));
    let e = h.app.session.mask_effects.iter().find(|e| e.name == "Lift").expect("saved");
    assert_eq!((e.fields.clone(), e.with_amount, e.adjust.amount), (vec!["shadows".to_string(), "texture".into()], true, 70.0));
    assert!(e.brush.is_none(), "not the brush tool");
}

#[test]
fn manage_window_renames_groups_stars_duplicates_and_deletes() {
    let mut h = setup();
    exec(&mut h, "dialog.manageMaskEffects", json!({}));
    h.step();
    assert!(matches!(h.app.ui.dialog, Some(Dialog::ManageEffects { .. })));

    click(&mut h, "effectRow:12 Sky");
    h.step();
    click(&mut h, "button:effectRename");
    h.step();
    req(&mut h, "ui.key", json!({"key": "A", "modifiers": {"command": true}}));
    req(&mut h, "ui.text", json!({"text": "12 Sky Darken"}));
    req(&mut h, "ui.key", json!({"key": "Enter"}));
    h.step();
    h.step();
    assert!(
        h.app.session.mask_effects.iter().any(|e| e.name == "12 Sky Darken"),
        "{:?}",
        h.app.session.mask_effects.iter().map(|e| &e.name).collect::<Vec<_>>()
    );

    click(&mut h, "button:effectDuplicate");
    h.step();
    let Some(Dialog::ManageEffects { selected, .. }) = &h.app.ui.dialog else { panic!() };
    assert_eq!(selected, &vec!["12 Sky Darken copy".to_string()]);
    click(&mut h, "effectStar:12 Sky Darken copy");
    h.step();
    assert!(h.app.session.mask_effects.iter().any(|e| e.name == "12 Sky Darken copy" && e.favorite));
    click(&mut h, "button:effectApply");
    h.step();
    assert_eq!(mask(&h).adjust.highlights, -60.0);

    req(&mut h, "ui.clickWidget", json!({"id": "field:effectSearch"}));
    req(&mut h, "ui.text", json!({"text": "retouch"}));
    h.step();
    click(&mut h, "effectGroup:Retouch");
    h.step();
    let Some(Dialog::ManageEffects { selected, .. }) = &h.app.ui.dialog else { panic!() };
    assert_eq!(selected, &vec!["21 Skin".to_string()]);

    click(&mut h, "button:effectDelete");
    h.step();
    assert_eq!(h.app.session.mask_effects.len(), 4);
    click(&mut h, "button:effectDeleteConfirm");
    h.step();
    assert_eq!(h.app.session.mask_effects.len(), 3);
    assert!(matches!(h.app.ui.dialog, Some(Dialog::ManageEffects { .. })), "stays open");
}

#[test]
fn style_brush_menu_starts_a_brush_mask() {
    let mut h = setup();
    exec(&mut h, "mask.adjust", json!({"values": {"highlights": -60}}));
    exec(
        &mut h,
        "mask.saveEffect",
        json!({"name": "12 Sky", "group": "Detail", "brush": {"size": 40, "feather": 70, "flow": 55, "density": 90, "auto_mask": true}}),
    );
    exec(&mut h, "mask.select", json!({"id": null}));
    let before = h.app.session.develop_of(h.app.session.active().unwrap()).unwrap().masks.len();
    h.step();
    click(&mut h, "maskStyleBrush");
    h.step();
    click(&mut h, "styleBrush:12 Sky");
    let m = mask(&h);
    assert!(matches!(m.components.first().map(|c| &c.shape), Some(lcc_develop::MaskShape::Brush { .. })));
    assert!(m.adjust.highlights < -1.0);
    assert_eq!(h.app.ui.tool, "brush");
    assert!(h.app.ui.brush_auto_mask);
    assert!((h.app.ui.brush_flow - 55.0).abs() < 1e-3);
    assert_eq!(h.app.session.develop_of(h.app.session.active().unwrap()).unwrap().masks.len(), before + 1);
}

#[test]
fn every_box_in_new_effect_preset_has_its_own_name() {
    for language in crate::i18n::Locale::ALL {
        let mut seen = std::collections::BTreeMap::new();
        for k in crate::panels::mask_effects::checklist() {
            let name = language.tr(crate::panels::mask_effects::field_label(k));
            assert!(!name.trim().is_empty(), "{}: the box for {k} has a name", language.code());
            let other = seen.insert(name.to_string(), k);
            assert_eq!(other, None, "{}: the boxes for {k} and {other:?} are both called {name}", language.code());
        }
    }
}

const RECOLOR: [&str; 8] = ["recolor", "recolor_r", "recolor_g", "recolor_b", "recolor_range", "recolor_from_r", "recolor_from_g", "recolor_from_b"];

fn open_save_window(h: &mut Headless, name: &str) {
    exec(h, "mask.adjust", json!({"values": {"lens_blur": 40, "recolor": 50, "recolor_r": 0.75, "recolor_from_b": 0.5}}));
    h.step();
    crate::panels::mask_effects::open_save(&mut h.app);
    h.step();
    click(h, "field:effectName");
    req(h, "ui.text", json!({"text": name}));
    h.step();
}

fn saved_fields(h: &mut Headless, name: &str) -> Vec<String> {
    req(h, "ui.dialog.confirm", json!({}));
    h.app.session.mask_effects.iter().find(|e| e.name == name).expect("saved").fields.clone()
}

#[test]
fn save_dialog_includes_lens_blur_and_recolor_as_one_box_each() {
    let mut h = setup();
    open_save_window(&mut h, "Changed");
    let widgets = h.request("ui.widgets", json!({}), T);
    let ids: Vec<&str> = widgets["result"].as_array().into_iter().flatten().filter_map(|w| w["id"].as_str()).collect();
    for id in ["effectInclude:lens_blur", "effectInclude:recolor"] {
        assert!(ids.contains(&id), "{id} in {ids:?}");
    }
    assert!(!ids.iter().any(|i| i.starts_with("effectInclude:recolor_")), "one box for all of Recolor: {ids:?}");

    click(&mut h, "effectInclude:changed");
    h.step();
    let fields = saved_fields(&mut h, "Changed");
    let want: Vec<&str> = std::iter::once("lens_blur").chain(RECOLOR).collect();
    assert_eq!(fields, want, "Changed Only takes Lens Blur and the whole of Recolor");

    open_save_window(&mut h, "Changed, then not Recolor");
    click(&mut h, "effectInclude:changed");
    h.step();
    click(&mut h, "effectInclude:recolor");
    h.step();
    assert_eq!(saved_fields(&mut h, "Changed, then not Recolor"), ["lens_blur"], "Changed Only ticks no part of Recolor on its own");

    open_save_window(&mut h, "Without");
    click(&mut h, "effectInclude:recolor");
    h.step();
    let fields = saved_fields(&mut h, "Without");
    assert!(fields.iter().any(|f| f == "lens_blur"), "{fields:?}");
    assert!(!fields.iter().any(|f| f.starts_with("recolor")), "an unticked Recolor leaves all of it out: {fields:?}");

    open_save_window(&mut h, "Only");
    click(&mut h, "effectInclude:none");
    h.step();
    click(&mut h, "effectInclude:recolor");
    h.step();
    assert_eq!(saved_fields(&mut h, "Only"), RECOLOR, "one tick takes all of Recolor");

    open_save_window(&mut h, "Everything");
    click(&mut h, "effectInclude:none");
    h.step();
    click(&mut h, "effectInclude:all");
    h.step();
    assert!(saved_fields(&mut h, "Everything").is_empty(), "every box ticked is the whole preset");
}

#[test]
fn preset_summary_names_lens_blur_and_recolor_once() {
    let mut h = setup();
    let values = json!({"lens_blur": 40, "recolor": 50, "recolor_r": 0.75, "recolor_from_b": 0.5});
    exec(&mut h, "mask.adjust", json!({"values": values}));
    exec(&mut h, "mask.saveEffect", json!({"name": "Both"}));
    // saved before Recolor was one box: only one of its colour channels
    exec(&mut h, "mask.saveEffect", json!({"name": "Part", "fields": ["recolor_r"]}));
    let summary = |h: &Headless, name: &str| {
        let e = h.app.session.mask_effects.iter().find(|e| e.name == name).expect("saved");
        crate::panels::mask_effects::summary(e)
    };
    assert_eq!(summary(&h, "Both"), "Lens Blur +40 · Recolor +50");
    assert_eq!(summary(&h, "Part"), "Recolor");

    exec(&mut h, "mask.adjust", json!({"values": {"lens_blur": 0, "recolor": 20, "recolor_r": 0, "recolor_from_b": 0}}));
    exec(&mut h, "mask.applyEffect", json!({"name": "Part"}));
    let a = mask(&h).adjust;
    assert_eq!((a.recolor, a.recolor_r, a.recolor_from_b), (20.0, 0.75, 0.0), "only the part the preset holds");
}
