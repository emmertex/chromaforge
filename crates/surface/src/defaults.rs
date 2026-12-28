use serde_json::json;

const DEFAULT_PROFILES: &str = include_str!("../data/default-profiles.json");

use crate::binding::Binding;
use crate::profile::{Page, Profile};

fn cmd(c: &str) -> Binding {
    Binding::command(c)
}
fn cmdp(c: &str, p: serde_json::Value) -> Binding {
    Binding::command_with(c, p)
}
fn val(t: &str) -> Binding {
    Binding::value(t)
}

pub fn masks_page() -> Page {
    Page::new(
        MASKS,
        &[],
        [
            ("key.1", cmdp("tool.brush", json!({"new": true}))),
            ("key.2", cmd("tool.linear")),
            ("key.3", cmd("tool.radial")),
            ("key.4", val("mask.exposure")),
            ("key.5", val("mask.highlights")),
            ("key.6", val("mask.shadows")),
            ("key.7", cmd("view.maskOverlay")),
            ("key.8", cmd("surface.maskNext")),
            ("key.9", cmd("tool.done")),
            ("dial", val("mask.exposure")),
            ("roller", val("mask.amount")),
        ],
    )
}

pub const MASKS: &str = "Masks";

fn old_mask_pages() -> (Page, Page) {
    let masking = Page::new(
        "Masking",
        &[],
        [
            ("key.1", cmdp("tool.brush", json!({"new": true}))),
            ("key.2", cmd("tool.linear")),
            ("key.3", cmd("tool.radial")),
            ("key.4", cmdp("mask.add", json!({"kind": "subject"}))),
            ("key.5", cmdp("mask.add", json!({"kind": "sky"}))),
            ("key.6", cmdp("mask.add", json!({"kind": "luminanceRange"}))),
            ("key.7", cmd("view.maskOverlay")),
            ("key.8", cmd("edit.undo")),
            ("key.9", cmd("tool.done")),
            ("dial", val("ui.zoom")),
        ],
    );
    let mask = Page::new(
        "Mask",
        &[],
        [
            ("key.1", val("mask.exposure")),
            ("key.2", val("mask.contrast")),
            ("key.3", val("mask.highlights")),
            ("key.4", val("mask.shadows")),
            ("key.5", val("mask.temp")),
            ("key.6", val("mask.saturation")),
            ("key.7", cmd("mask.invert")),
            ("key.8", cmd("surface.maskPrevious")),
            ("key.9", cmd("surface.maskNext")),
            ("dial", val("mask.exposure")),
            ("roller", val("mask.amount")),
        ],
    );
    (masking, mask)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MaskPagesMerged {
    pub profile: String,
    pub kept: Vec<String>,
}

pub fn merge_mask_pages(p: &mut Profile) -> Option<MaskPagesMerged> {
    let first = |p: &Profile, k: &str| p.contexts.get(k).and_then(|l| l.first()).cloned();
    let masking = first(p, "masking");
    let mask = first(p, "masking.mask").or_else(|| first(p, "masking.mask.gradient"));
    if mask.is_none() && masking.as_deref().is_none_or(|n| n == MASKS) {
        return None;
    }
    let (old_masking, old_mask) = old_mask_pages();
    let own = |name: &Option<String>| name.as_deref().is_some_and(|n| n != old_masking.name && n != old_mask.name && n != MASKS);
    let mut kept = Vec::new();
    // the built-in pages whose changes went into the merged page
    let mut carried: Vec<String> = Vec::new();
    let chosen = if own(&mask) {
        mask.clone()
    } else if own(&masking) {
        masking.clone()
    } else {
        let mut merged = p.page(MASKS).cloned().unwrap_or_else(|| Page { auto: true, ..masks_page() });
        let pm = masking.as_deref().filter(|n| *n == old_masking.name).and_then(|n| p.page(n)).cloned();
        let pk = mask.as_deref().filter(|n| *n == old_mask.name).and_then(|n| p.page(n)).cloned();
        carried.extend(pm.iter().chain(&pk).map(|pg| pg.name.clone()));
        let mut controls: std::collections::BTreeSet<String> = merged.bindings.keys().cloned().collect();
        for pg in [&pm, &pk].into_iter().flatten() {
            controls.extend(pg.bindings.keys().cloned());
        }
        for c in controls {
            let changed = |pg: &Option<Page>, old: &Page| {
                pg.as_ref().filter(|pg| pg.bindings.get(&c) != old.bindings.get(&c)).map(|pg| pg.bindings.get(&c).cloned())
            };
            let take = changed(&pk, &old_mask).or_else(|| changed(&pm, &old_masking));
            if let Some(b) = take {
                kept.push(c.clone());
                match b {
                    Some(b) => {
                        merged.bindings.insert(c, b);
                    }
                    None => {
                        merged.bindings.remove(&c);
                    }
                }
            }
        }
        match p.pages.iter_mut().find(|pg| pg.name == MASKS) {
            Some(pg) => *pg = merged,
            None => p.pages.push(merged),
        }
        Some(MASKS.to_string())
    };
    p.contexts.remove("masking.mask");
    p.contexts.remove("masking.mask.gradient");
    if let Some(name) = chosen {
        let mut pages = vec![name];
        // a page of their own on each of the two: both stay mapped
        if own(&mask)
            && own(&masking)
            && let Some(other) = masking.filter(|m| !pages.contains(m))
        {
            pages.push(other);
        }
        p.contexts.insert("masking".into(), pages);
    }
    // an old built-in page goes once nothing shows it, unless it holds changes that are nowhere else
    for old in [&old_masking, &old_mask] {
        let used = p.contexts.values().any(|l| l.contains(&old.name));
        if !used {
            let carried = carried.contains(&old.name);
            p.pages.retain(|pg| !(pg.auto && pg.name == old.name && (carried || pg.bindings == old.bindings)));
        }
    }
    p.sanitize();
    Some(MaskPagesMerged { profile: p.name.clone(), kept })
}

pub fn ring() -> Vec<(String, Binding)> {
    [
        cmd("edit.undo"),
        cmd("edit.redo"),
        cmd("photo.pick"),
        cmd("photo.reject"),
        cmd("library.previous"),
        cmd("library.next"),
        cmd("view.beforeAfter"),
        cmd("view.zoomFit"),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, b)| (format!("ring.{}", i + 1), b))
    .collect()
}

/// The built-in profiles (`data/default-profiles.json`; the tests below read it, so a build has them).
pub fn profiles() -> Vec<Profile> {
    let mut ps: Vec<Profile> = serde_json::from_str(DEFAULT_PROFILES).unwrap_or_default();
    for p in &mut ps {
        p.sanitize();
    }
    ps
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::devices::PageGroup;

    #[test]
    fn six_profiles_every_key_page_full_every_binding_known() {
        let ps = profiles();
        let names: Vec<_> = ps.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Default", "Wedding", "Portrait", "Fashion", "Landscape", "Real Estate"]);
        for p in &ps {
            for page in p.pages.iter().filter(|pg| pg.groups == [PageGroup::Keys] && !pg.auto) {
                let want = if (p.name.as_str(), page.name.as_str()) == ("Wedding", "Edit") { 8 } else { 9 };
                assert_eq!(page.bindings.len(), want, "{} / {}: every key is mapped", p.name, page.name);
            }
            for b in p.pages.iter().flat_map(|pg| pg.bindings.values()).chain(p.base.values()) {
                if let Binding::Value { target } = b {
                    assert!(crate::targets::target_spec(target).is_some(), "{} → {target}", p.name);
                }
                if let Binding::Command { params, .. } = b {
                    let id = params.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    assert!(!id.starts_with("user."), "{}: no key applies someone's own preset ({id})", p.name);
                }
            }
            let slots = |prefix: &str| p.base.keys().filter(|k| k.starts_with(prefix)).count();
            assert_eq!((slots("pad."), slots("ring.")), (4, 8), "{}: four Dialpad buttons, eight Actions Ring slots", p.name);
            assert!(slots("ld.") > 100, "{}: a Loupedeck+ layout", p.name);
            assert!(p.contexts.contains_key("default") && p.contexts.contains_key("crop") && p.contexts.contains_key("masking.mask.brush"));
            let mut clone = p.clone();
            clone.sanitize();
            assert_eq!(&clone, p, "built-ins are already clean");
        }
        let re = &ps[5];
        assert_eq!(re.page("Correct").unwrap().bindings["key.3"], Binding::command("tool.guidedUpright"));
    }

    pub(crate) fn format_3(name: &str) -> Profile {
        let mut p = profiles().into_iter().find(|p| p.name == name).unwrap();
        p.pages.retain(|pg| pg.name != MASKS);
        let (masking, mask) = old_mask_pages();
        p.pages.push(Page { auto: true, ..masking });
        p.pages.push(Page { auto: true, ..mask });
        p.contexts.insert("masking".into(), vec!["Masking".into()]);
        p.contexts.insert("masking.mask".into(), vec!["Mask".into()]);
        p.contexts.insert("masking.mask.gradient".into(), vec!["Mask".into()]);
        p
    }

    #[test]
    fn masks_page_key_7_is_the_overlay_and_a_saved_layout_keeps_its_own() {
        assert_eq!(masks_page().bindings.get("key.7"), Some(&cmd("view.maskOverlay")));
        let p = profiles().into_iter().next().expect("a built-in profile");
        assert_eq!(p.page(MASKS).and_then(|pg| pg.bindings.get("key.7")), Some(&cmd("view.maskOverlay")));
        let mut saved = crate::settings::SurfaceSettings::default();
        for p in &mut saved.profiles {
            if let Some(pg) = p.pages.iter_mut().find(|pg| pg.name == MASKS) {
                pg.bindings.insert("key.7".into(), val("mask.temp"));
            }
        }
        let back = crate::settings::SurfaceSettings::from_json(&saved.to_json()).unwrap();
        let back = back.profiles.first().expect("a profile");
        assert_eq!(back.page(MASKS).and_then(|pg| pg.bindings.get("key.7")), Some(&val("mask.temp")));
    }

    #[test]
    fn the_masks_panel_has_one_page_and_old_pairs_merge_keeping_the_users_changes() {
        for p in profiles() {
            assert_eq!(p.contexts.get("masking"), Some(&vec![MASKS.to_string()]), "{}", p.name);
            assert!(!p.contexts.contains_key("masking.mask") && !p.contexts.contains_key("masking.mask.gradient"), "{}", p.name);
            assert!(p.page("Masking").is_none() && p.page("Mask").is_none(), "{}", p.name);
            assert_eq!(p.contexts.get("masking.mask.brush"), Some(&vec!["Brush".to_string()]));
        }
        let mut p = format_3("Wedding");
        let pg = p.pages.iter_mut().find(|pg| pg.name == "Masking").unwrap();
        pg.bindings.insert("dial".into(), Binding::value("mask.temp"));
        pg.bindings.insert("roller".into(), Binding::value("mask.exposure"));
        let merged = merge_mask_pages(&mut p).expect("merged");
        assert_eq!(merged.kept, ["dial", "roller"]);
        let masks = p.page(MASKS).expect("a Masks page");
        assert_eq!(masks.bindings.get("dial"), Some(&Binding::value("mask.temp")));
        assert_eq!(masks.bindings.get("roller"), Some(&Binding::value("mask.exposure")));
        assert_eq!(masks.bindings.get("key.1"), masks_page().bindings.get("key.1"), "the rest as built in");
        assert!(masks.auto);
        assert_eq!(p.contexts.get("masking"), Some(&vec![MASKS.to_string()]));
        assert!(!p.contexts.contains_key("masking.mask") && !p.contexts.contains_key("masking.mask.gradient"));
        assert!(p.page("Masking").is_none() && p.page("Mask").is_none(), "the old pages go");
        let mut p = format_3("Default");
        for (page, b) in [("Masking", "mask.temp"), ("Mask", "mask.tint")] {
            p.pages.iter_mut().find(|pg| pg.name == page).unwrap().bindings.insert("dial".into(), Binding::value(b));
        }
        merge_mask_pages(&mut p).unwrap();
        assert_eq!(p.page(MASKS).unwrap().bindings.get("dial"), Some(&Binding::value("mask.tint")));
        let mut p = format_3("Portrait");
        assert_eq!(merge_mask_pages(&mut p).unwrap().kept, Vec::<String>::new());
        assert_eq!(p.page(MASKS).unwrap().bindings, masks_page().bindings);
        assert_eq!(merge_mask_pages(&mut p), None);
        let mut p = format_3("Landscape");
        p.pages.push(Page::new("My Mask", &[], [("dial", Binding::value("mask.clarity"))]));
        p.contexts.insert("masking.mask".into(), vec!["My Mask".into()]);
        merge_mask_pages(&mut p).unwrap();
        assert_eq!(p.contexts.get("masking"), Some(&vec!["My Mask".to_string()]));
        assert!(p.page("My Mask").is_some());
    }

    #[test]
    fn merging_the_mask_pages_loses_no_page_the_user_changed() {
        // their own page on the Mask context, and changes on the built-in Masking page
        let mut p = format_3("Landscape");
        p.pages.iter_mut().find(|pg| pg.name == "Masking").unwrap().bindings.insert("key.8".into(), val("mask.temp"));
        p.pages.push(Page::new("My Mask", &[], [("dial", Binding::value("mask.clarity"))]));
        p.contexts.insert("masking.mask".into(), vec!["My Mask".into()]);
        merge_mask_pages(&mut p).unwrap();
        assert_eq!(p.page("Masking").and_then(|pg| pg.bindings.get("key.8")), Some(&val("mask.temp")));
        assert!(p.page("Mask").is_none(), "an unchanged built-in page still goes");
        // two pages of their own: both stay mapped to the Masks panel
        let mut p = format_3("Landscape");
        for (name, context) in [("My Masking", "masking"), ("My Mask", "masking.mask")] {
            p.pages.push(Page::new(name, &[], [("dial", Binding::value("mask.clarity"))]));
            p.contexts.insert(context.into(), vec![name.into()]);
        }
        merge_mask_pages(&mut p).unwrap();
        assert_eq!(p.contexts["masking"], ["My Mask", "My Masking"]);
    }
}
