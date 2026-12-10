use serde::Serialize;
use serde_json::Value;

use crate::binding::{Binding, Modifier};
use crate::devices::PageGroup;
use crate::targets::{TargetKind, all_targets};

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub key: String,
    pub group: &'static str,
    pub label: String,
    pub icon: Option<&'static str>,
    pub value: bool,
    pub binding: Binding,
}

pub const COMMAND_GROUPS: &[&str] = &["Rating & Labels", "Browse & Select", "Edit", "Tools", "Masking", "View", "Photo", "Control Surface", "Other"];

pub fn command_group(b: &Binding) -> &'static str {
    let Binding::Command { command, .. } = b else { return "Control Surface" };
    let head = command.split('.').next().unwrap_or("");
    match command.as_str() {
        "photo.rate" | "photo.label" | "photo.flag" | "photo.pick" | "photo.reject" | "photo.unflag" => "Rating & Labels",
        "photo.rotateLeft" | "photo.rotateRight" => "Photo",
        "surface.maskPrevious" | "surface.maskNext" => "Masking",
        "surface.dialogConfirm" | "surface.dialogCancel" => "Other",
        _ => match head {
            "library" | "select" | "selection" => "Browse & Select",
            "edit" | "develop" | "settings" | "preset" => "Edit",
            "tool" | "crop" | "spot" | "remove" | "brush" => "Tools",
            "mask" => "Masking",
            "view" | "zoom" => "View",
            "photo" | "metadata" => "Photo",
            "surface" => "Control Surface",
            _ => "Other",
        },
    }
}

fn slug(v: &Value) -> String {
    let raw = match v {
        Value::Null => "none".to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    raw.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(32).collect()
}

pub fn key_of(b: &Binding) -> String {
    match b {
        Binding::Value { target } => format!("v.{target}"),
        Binding::Command { command, params } => {
            let mut k = format!("c.{command}");
            if let Value::Object(m) = params {
                let mut fields: Vec<_> = m.iter().collect();
                fields.sort_by(|a, b| a.0.cmp(b.0));
                for (name, v) in fields {
                    k.push('.');
                    k.extend(name.chars().filter(char::is_ascii_alphanumeric));
                    k.push('-');
                    k.push_str(&slug(v));
                }
            }
            k
        }
        Binding::Modifier { modifier: Modifier::Fine } => "s.fine".into(),
        Binding::Modifier { modifier: Modifier::Coarse } => "s.coarse".into(),
        Binding::PageNext { group } => format!("s.pageNext{}", group_suffix(*group)),
        Binding::PagePrevious { group } => format!("s.pagePrevious{}", group_suffix(*group)),
        Binding::Page { page } => format!("s.page.{}", slug(&Value::String(page.clone()))),
        Binding::Profile { profile } => format!("s.profile.{}", slug(&Value::String(profile.clone()))),
        Binding::ProfileNext => "s.profileNext".into(),
        Binding::Reset => "s.reset".into(),
        Binding::ApplyToSelected => "s.applyToSelected".into(),
        Binding::FollowContext => "s.followContext".into(),
    }
}

fn group_suffix(g: Option<PageGroup>) -> &'static str {
    match g {
        Some(PageGroup::Keys) => ".keys",
        Some(PageGroup::Dials) => ".dials",
        None => "",
    }
}

fn surface_actions() -> Vec<Binding> {
    vec![
        Binding::PageNext { group: Some(PageGroup::Keys) },
        Binding::PagePrevious { group: Some(PageGroup::Keys) },
        Binding::PageNext { group: Some(PageGroup::Dials) },
        Binding::PagePrevious { group: Some(PageGroup::Dials) },
        Binding::Modifier { modifier: Modifier::Fine },
        Binding::Modifier { modifier: Modifier::Coarse },
        Binding::Reset,
        Binding::ApplyToSelected,
        Binding::FollowContext,
        Binding::ProfileNext,
    ]
}

pub fn entries() -> Vec<Entry> {
    let mut out: Vec<Entry> = all_targets()
        .into_iter()
        .map(|t| {
            let b = Binding::value(&t.id);
            Entry {
                key: key_of(&b),
                group: match t.kind {
                    TargetKind::Develop => t.group,
                    TargetKind::Mask => "Mask",
                    TargetKind::Ui => t.group,
                },
                label: t.label.to_string(),
                icon: crate::icons::icon_for(&b),
                value: true,
                binding: b,
            }
        })
        .collect();
    let mut commands: Vec<Binding> = crate::tactilebridge::COMMANDS.iter().filter_map(|k| crate::tactilebridge::binding_of(k)).collect();
    for p in crate::defaults::profiles() {
        commands.extend(p.base.values().cloned());
        for pg in &p.pages {
            commands.extend(pg.bindings.values().cloned());
        }
    }
    commands.retain(|b| matches!(b, Binding::Command { .. }));
    commands.extend(surface_actions());
    let mut seen = std::collections::BTreeSet::new();
    for o in &out {
        seen.insert(o.key.clone());
    }
    let mut keyed: Vec<Entry> = Vec::new();
    for b in commands {
        let key = key_of(&b);
        if !seen.insert(key.clone()) {
            continue;
        }
        keyed.push(Entry { key, group: command_group(&b), label: b.describe(), icon: crate::icons::icon_for(&b), value: false, binding: b });
    }
    keyed.sort_by_key(|e| COMMAND_GROUPS.iter().position(|g| *g == e.group).unwrap_or(COMMAND_GROUPS.len()));
    out.extend(keyed);
    out
}

pub fn cached() -> &'static [Entry] {
    static ALL: std::sync::OnceLock<Vec<Entry>> = std::sync::OnceLock::new();
    ALL.get_or_init(entries)
}

pub fn find(key: &str) -> Option<Entry> {
    cached().iter().find(|e| e.key == key).cloned()
}

pub fn of(b: &Binding) -> Option<&'static Entry> {
    let key = key_of(b);
    cached().iter().find(|e| e.key == key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keys_are_unique_stable_and_safe() {
        let all = entries();
        assert!(all.len() > 150, "{}", all.len());
        let mut keys: Vec<_> = all.iter().map(|e| e.key.as_str()).collect();
        keys.sort_unstable();
        let n = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), n, "keys are unique");
        for k in &keys {
            assert!(!k.contains("___"), "{k}: Logi profiles split on ___");
            assert!(k.chars().all(|c| c.is_ascii_alphanumeric() || ".-".contains(c)), "{k}");
        }
        assert_eq!(key_of(&Binding::value("light.exposure")), "v.light.exposure");
        assert_eq!(key_of(&Binding::command_with("photo.rate", json!({"rating": 5}))), "c.photo.rate.rating-5");
        assert_eq!(key_of(&Binding::command_with("library.filter", json!({"label": null}))), "c.library.filter.label-none");
        assert_eq!(find("v.light.exposure").map(|e| e.value), Some(true));
        assert_eq!(find("c.edit.undo").map(|e| e.group), Some("Edit"));
        assert_eq!(find("s.applyToSelected").map(|e| e.group), Some("Control Surface"));
        assert!(find("nope").is_none());
    }
}
