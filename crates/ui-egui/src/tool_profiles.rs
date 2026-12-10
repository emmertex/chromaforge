use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::LccApp;
use crate::menus::UiCommand;

pub const DEFAULT: &str = "default";

pub const WITCHCRAFT: &str = "witchcraft";

pub const ALCHEMY: &str = "alchemy";

pub const CUSTOM: &str = "custom";

const MAX_PROFILES: usize = 100;

const MAX_CUSTOM: usize = 200;

const MAX_NAME: usize = 64;

pub const GROUPS: &[(&str, &str)] = &[
    ("light", "Basic"),
    ("primaries", "Primaries"),
    ("hsl", "HSL Curves"),
    ("levels", "Levels"),
    ("toneEq", "Tone Equalizer"),
    ("curve", "Tone Curve"),
    ("mixer", "Color Mixer"),
    ("grading", "Color Grading"),
    ("detail", "Detail"),
    ("retouch", "Retouch"),
    ("optics", "Lens Corrections"),
    ("geometry", "Transform"),
    ("effects", "Effects"),
    ("calibration", "Calibration"),
    ("pluginFilters", "Plug-in Filters"),
];

pub const OPTIONS: &[(&str, &str, &str)] = &[
    ("option:treatment", "light", "Auto · B&W · HDR"),
    ("option:wbSelector", "light", "White Balance Selector"),
    ("option:contrastMode", "light", "Contrast Mode"),
    ("option:baseCurve", "light", "Base curve"),
    ("option:aiDenoise", "detail", "AI Denoise"),
    ("option:hotPixels", "detail", "Remove Hot Pixels"),
    ("option:newPhotoDefault", "optics", "New photos start from"),
    ("option:vignetteStyle", "effects", "Vignette Style"),
    ("option:glowComposite", "effects", "Glow Composite"),
];

pub fn group_of(control: &str) -> Option<&'static str> {
    let prefix = control.split('.').next().unwrap_or_default();

    if control.ends_with("Person") {
        return None;
    }
    Some(match prefix {
        "profile" | "wb" | "light" | "hdr" | "color" | "effects" => "light",
        "levels" => "levels",
        "toneEq" => "toneEq",
        "curve" => "curve",
        "mixer" | "bw" => "mixer",
        "grading" => "grading",
        "primaries" => "primaries",
        "skin" | "retouch" => "retouch",
        "detail" | "enhance" => "detail",
        "optics" => "optics",
        "geometry" => "geometry",
        "vignette" | "glow" | "grain" => "effects",
        "calibration" => "calibration",
        _ => return None,
    })
}

pub fn sliders_of(group: &str) -> impl Iterator<Item = &'static lcc_develop::ControlSpec> + '_ {
    lcc_develop::controls::CONTROLS.iter().filter(move |c| group_of(c.id) == Some(group))
}

pub fn options_of(group: &str) -> impl Iterator<Item = (&'static str, &'static str)> + '_ {
    OPTIONS.iter().filter(move |(_, g, _)| *g == group).map(|(id, _, label)| (*id, *label))
}

pub fn is_group(id: &str) -> bool {
    GROUPS.iter().any(|(g, _)| *g == id)
}

pub fn is_item(id: &str) -> bool {
    OPTIONS.iter().any(|(o, _, _)| *o == id) || is_slider(id)
}

pub fn is_slider(id: &str) -> bool {
    lcc_develop::controls::CONTROLS.iter().any(|c| c.id == id) && group_of(id).is_some()
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolProfile {
    pub id: String,
    pub name: String,

    pub groups_off: Vec<String>,

    pub hidden: Vec<String>,

    pub custom: Vec<String>,

    pub witchcraft: bool,
}

impl ToolProfile {

    fn from_value(v: &Value) -> Option<Self> {
        let o = v.as_object()?;
        let text = |k: &str| o.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
        let list = |k: &str| -> Vec<String> {
            o.get(k).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
        };
        Some(ToolProfile {
            id: text("id"),
            name: text("name"),
            groups_off: list("groupsOff"),
            hidden: list("hidden"),
            custom: list("custom"),
            witchcraft: o.get("witchcraft").and_then(Value::as_bool).unwrap_or(false),
        })
    }

    pub fn builtin(&self) -> bool {
        is_builtin(&self.id)
    }

    pub fn shows_group(&self, group: &str) -> bool {
        !self.groups_off.iter().any(|g| g == group)
    }

    pub fn shows_item(&self, item: &str) -> bool {
        !self.hidden.iter().any(|h| h == item)
    }

    pub fn label(&self) -> String {
        if self.builtin() { crate::i18n::tr(&self.name).to_string() } else { self.name.clone() }
    }

    fn sanitize(&mut self) {
        let mut seen = std::collections::BTreeSet::new();
        self.groups_off.retain(|g| is_group(g) && seen.insert(g.clone()));
        let mut seen = std::collections::BTreeSet::new();
        self.hidden.retain(|h| is_item(h) && seen.insert(h.clone()));
        let mut seen = std::collections::BTreeSet::new();
        self.custom.retain(|c| is_slider(c) && seen.insert(c.clone()));
        self.custom.truncate(MAX_CUSTOM);
        self.name = clean_name(&self.name).unwrap_or_else(|| "Profile".into());
    }
}

static BUILTINS: LazyLock<[ToolProfile; 3]> = LazyLock::new(|| {
    let base_curve = || vec!["option:baseCurve".to_string()];
    [
        ToolProfile { id: DEFAULT.into(), name: "Default".into(), hidden: base_curve(), ..Default::default() },
        ToolProfile {
            id: WITCHCRAFT.into(),
            name: "Witchcraft".into(),
            groups_off: vec!["grading".into()],
            hidden: base_curve(),
            witchcraft: true,
            ..Default::default()
        },
        ToolProfile { id: ALCHEMY.into(), name: "Alchemy".into(), groups_off: vec!["toneEq".into()], ..Default::default() },
    ]
});

pub fn is_builtin(id: &str) -> bool {
    id == DEFAULT || id == WITCHCRAFT || id == ALCHEMY
}

fn clean_name(name: &str) -> Option<String> {
    let name: String = name.trim().chars().filter(|c| !c.is_control()).take(MAX_NAME).collect();
    let name = name.trim().to_string();
    (!name.is_empty()).then_some(name)
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolProfiles {

    pub active: String,

    pub user: Vec<ToolProfile>,
}

impl<'de> Deserialize<'de> for ToolProfiles {

    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = Value::deserialize(d)?;
        Ok(Self::from_value(&v))
    }
}

impl Default for ToolProfiles {

    fn default() -> Self {
        ToolProfiles { active: DEFAULT.into(), user: Vec::new() }
    }
}

impl ToolProfiles {
    pub fn from_value(v: &Value) -> Self {
        let user = v.get("user").and_then(Value::as_array).map(|a| a.iter().filter_map(ToolProfile::from_value).collect()).unwrap_or_default();
        let active = v.get("active").and_then(Value::as_str).unwrap_or_default().to_string();
        let mut out = ToolProfiles { active, user };
        out.sanitize();
        out
    }

    fn sanitize(&mut self) {
        let mut seen = std::collections::BTreeSet::new();
        self.user.retain(|p| !p.id.is_empty() && !is_builtin(&p.id) && seen.insert(p.id.clone()));
        self.user.truncate(MAX_PROFILES);
        for p in &mut self.user {
            p.sanitize();
        }
        if self.find(&self.active).is_none() {
            self.active = DEFAULT.into();
        }
    }

    pub fn active(&self) -> &ToolProfile {
        let [default, ..] = &*BUILTINS;
        self.find(&self.active).unwrap_or(default)
    }

    pub fn find(&self, id: &str) -> Option<&ToolProfile> {
        BUILTINS.iter().find(|p| p.id == id).or_else(|| self.user.iter().find(|p| p.id == id))
    }

    fn find_user(&mut self, id: &str) -> Result<&mut ToolProfile, String> {
        if is_builtin(id) {
            return Err(format!("the built-in tool profile `{id}` can't be changed: duplicate it to make your own"));
        }
        self.user.iter_mut().find(|p| p.id == id).ok_or_else(|| format!("no tool profile `{id}`"))
    }

    pub fn all(&self) -> impl Iterator<Item = &ToolProfile> {
        BUILTINS.iter().chain(self.user.iter())
    }

    fn new_id(&self) -> String {
        (1..).map(|n| format!("user-{n}")).find(|id| self.find(id).is_none()).unwrap_or_else(|| "user".into())
    }

    fn free_name(&self, base: &str) -> String {
        let taken = |n: &str| self.all().any(|p| p.name.eq_ignore_ascii_case(n) || p.label().eq_ignore_ascii_case(n));
        if !taken(base) {
            return base.to_string();
        }
        (2..).map(|n| format!("{base} {n}")).find(|n| !taken(n)).unwrap_or_else(|| base.to_string())
    }

    pub fn to_json(&self) -> Value {
        let profiles: Vec<Value> = self
            .all()
            .map(|p| {
                json!({"id": p.id, "name": p.label(), "builtin": p.builtin(), "groupsOff": p.groups_off, "hidden": p.hidden,
                       "custom": p.custom, "witchcraft": p.witchcraft})
            })
            .collect();
        json!({"active": self.active().id, "profiles": profiles})
    }
}

pub fn group_shown(app: &LccApp, group: &str) -> bool {
    let p = app.ui.settings.tool_profiles.active();
    if matches!(group, "primaries" | "hsl") && !(app.ui.settings.grading_mode == crate::state::GradingMode::Witchcraft || p.witchcraft) {
        return false;
    }
    p.shows_group(group)
}

pub fn witchcraft_shown(app: &LccApp) -> bool {
    app.ui.settings.grading_mode == crate::state::GradingMode::Witchcraft || app.ui.settings.tool_profiles.active().witchcraft
}

pub fn item_shown(app: &LccApp, item: &str) -> bool {
    let p = app.ui.settings.tool_profiles.active();

    p.shows_item(item) && !p.custom.iter().any(|c| c == item)
}

pub const COMMANDS: &[UiCommand] = &[
    ("view.toolProfile", "Tool Profile", None, ""),
    ("view.toolProfileEdit", "Edit Tool Profiles", None, ""),
    ("section.custom", "Custom", None, ""),
];

pub fn run(app: &mut LccApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    Some(match id {
        "view.toolProfile" => select(app, p),
        "view.toolProfileEdit" => edit(app, p),
        "section.custom" => {
            // in Library there is no Edit panel to open a section of
            if !crate::module::show_edit_for_section(app) {
                return Some(Ok(Value::Null));
            }
            if p.get("solo").and_then(Value::as_bool) == Some(true) {
                app.ui.solo_section(CUSTOM);
            } else {
                app.ui.toggle_section(CUSTOM);
            }
            Ok(Value::Null)
        }
        _ => return None,
    })
}

fn select(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    if let Some(v) = p.get("id").filter(|v| !v.is_null()) {
        let Some(id) = v.as_str() else { return Err("view.toolProfile: id must be a string".into()) };
        use_profile(app, id)?;
    }
    Ok(app.ui.settings.tool_profiles.to_json())
}

fn use_profile(app: &mut LccApp, id: &str) -> Result<(), String> {
    let profiles = &mut app.ui.settings.tool_profiles;
    let Some(profile) = profiles.find(id) else {
        let ids: Vec<String> = profiles.all().map(|p| p.id.clone()).collect();
        return Err(format!("view.toolProfile: no tool profile `{id}` ({})", ids.join("|")));
    };
    let custom = !profile.custom.is_empty();
    profiles.active = id.to_string();

    if custom && !app.ui.section_open(CUSTOM) {
        app.ui.open_sections.insert(0, CUSTOM.to_string());
    }
    Ok(())
}

fn str_param<'a>(p: &'a Value, key: &str) -> Result<&'a str, String> {
    p.get(key).and_then(Value::as_str).ok_or_else(|| format!("view.toolProfileEdit: `{key}` is required"))
}

fn bool_param(p: &Value, key: &str) -> Result<bool, String> {
    p.get(key).and_then(Value::as_bool).ok_or_else(|| format!("view.toolProfileEdit: `{key}` (true|false) is required"))
}

fn edit(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let op = str_param(p, "op")?;
    let profiles = &mut app.ui.settings.tool_profiles;
    let target = p.get("id").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| profiles.active().id.clone());
    match op {
        "new" | "duplicate" => {
            if profiles.user.len() >= MAX_PROFILES {
                return Err(format!("view.toolProfileEdit: at most {MAX_PROFILES} tool profiles"));
            }
            let mut profile = if op == "new" {
                ToolProfile::default()
            } else {
                profiles.find(&target).cloned().ok_or_else(|| format!("view.toolProfileEdit: no tool profile `{target}`"))?
            };
            let base = match p.get("name").and_then(Value::as_str).and_then(clean_name) {
                Some(n) => n,
                None if op == "new" => crate::i18n::tr("My Tools").to_string(),

                None => profile.label(),
            };
            profile.id = profiles.new_id();
            profile.name = clean_name(&profiles.free_name(&base)).unwrap_or(base);
            let id = profile.id.clone();
            profiles.user.push(profile);
            use_profile(app, &id)?;
        }
        "rename" => {
            let name = clean_name(str_param(p, "name")?).ok_or("view.toolProfileEdit: the name is empty")?;
            if profiles.all().any(|q| q.id != target && (q.name.eq_ignore_ascii_case(&name) || q.label().eq_ignore_ascii_case(&name))) {
                return Err(format!("view.toolProfileEdit: a tool profile is already called “{name}”"));
            }
            profiles.find_user(&target)?.name = name;
        }
        "delete" => {
            profiles.find_user(&target)?;
            profiles.user.retain(|q| q.id != target);
            if profiles.active == target {
                profiles.active = DEFAULT.into();
            }
        }
        "group" => {
            let group = str_param(p, "group")?;
            if !is_group(group) {
                let all: Vec<&str> = GROUPS.iter().map(|(g, _)| *g).collect();
                return Err(format!("view.toolProfileEdit: no group `{group}` ({})", all.join("|")));
            }
            let on = bool_param(p, "on")?;
            let profile = profiles.find_user(&target)?;
            profile.groups_off.retain(|g| g != group);
            if !on {
                profile.groups_off.push(group.to_string());
            }
        }
        "item" => {
            let item = str_param(p, "item")?;
            if !is_item(item) {
                return Err(format!("view.toolProfileEdit: no slider or option `{item}`"));
            }
            let on = bool_param(p, "on")?;
            let profile = profiles.find_user(&target)?;
            profile.hidden.retain(|h| h != item);
            if !on {
                profile.hidden.push(item.to_string());
            }
        }
        "custom" => {
            let profile = profiles.find_user(&target)?;
            let slider = |key: &str| -> Result<Option<String>, String> {
                match p.get(key).and_then(Value::as_str) {
                    None => Ok(None),
                    Some(s) if is_slider(s) => Ok(Some(s.to_string())),
                    Some(s) => Err(format!("view.toolProfileEdit: no slider `{s}`")),
                }
            };
            if let Some(items) = p.get("items") {
                let Some(items) = items.as_array() else { return Err("view.toolProfileEdit: items must be a list of slider ids".into()) };
                let mut list = Vec::new();
                for i in items {
                    match i.as_str() {
                        Some(s) if is_slider(s) => {
                            if !list.iter().any(|x: &String| x == s) {
                                list.push(s.to_string());
                            }
                        }
                        _ => return Err(format!("view.toolProfileEdit: no slider `{i}`")),
                    }
                }
                list.truncate(MAX_CUSTOM);
                profile.custom = list;
            } else if let Some(s) = slider("add")? {
                if profile.custom.len() >= MAX_CUSTOM {
                    return Err(format!("view.toolProfileEdit: at most {MAX_CUSTOM} sliders in the Custom group"));
                }
                if !profile.custom.contains(&s) {
                    profile.custom.push(s);
                }
            } else if let Some(s) = slider("remove")? {
                profile.custom.retain(|c| *c != s);
            } else if let Some((s, up)) = slider("up")?.map(|s| (s, true)).or(slider("down")?.map(|s| (s, false))) {
                let Some(i) = profile.custom.iter().position(|c| *c == s) else {
                    return Err(format!("view.toolProfileEdit: `{s}` isn't in the Custom group"));
                };
                let j = if up { i.checked_sub(1) } else { Some(i + 1).filter(|j| *j < profile.custom.len()) };
                if let Some(j) = j {
                    profile.custom.swap(i, j);
                }
            } else {
                return Err("view.toolProfileEdit: custom takes add, remove, up, down or items".into());
            }
            let custom = !profile.custom.is_empty();
            if custom && profiles.active == target && !app.ui.section_open(CUSTOM) {
                app.ui.open_sections.insert(0, CUSTOM.to_string());
            }
        }
        "witchcraft" => {
            let on = bool_param(p, "on")?;
            profiles.find_user(&target)?.witchcraft = on;
        }
        other => return Err(format!("view.toolProfileEdit: unknown op `{other}` (new|duplicate|rename|delete|group|item|custom|witchcraft)")),
    }
    Ok(app.ui.settings.tool_profiles.to_json())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_profiles_drop_what_this_build_does_not_know() {
        let v = json!({
            "active": "user-1",
            "user": [
                {"id": "user-1", "name": "  Mine  ", "groupsOff": ["grading", "nope", "grading"], "hidden": ["light.exposure", "gone.slider", "option:treatment", "option:nope"],
                 "custom": ["light.contrast", "removed.slider", "light.contrast", 7]},
                {"id": "default", "name": "Imposter"},
                {"id": "user-1", "name": "Twin"},
                "not a profile",
                {"id": "", "name": "No id"}
            ]
        });
        let p = ToolProfiles::from_value(&v);
        assert_eq!(p.user.len(), 1, "{p:?}");
        let mine = &p.user[0];
        assert_eq!(mine.name, "Mine");
        assert_eq!(mine.groups_off, ["grading"]);
        assert_eq!(mine.hidden, ["light.exposure", "option:treatment"]);
        assert_eq!(mine.custom, ["light.contrast"]);
        assert_eq!(p.active, "user-1");
        let p = ToolProfiles::from_value(&json!({"active": "missing", "user": 42}));
        assert_eq!(p.active().id, DEFAULT);
        let p = ToolProfiles::from_value(&json!("garbage"));
        assert_eq!(p.active().id, DEFAULT);
        let p: ToolProfiles = serde_json::from_str(r#"{"active":"witchcraft","user":[{"id":"u","custom":["light.exposure","x.y"]}]}"#).unwrap();
        assert_eq!(p.active().id, WITCHCRAFT);
        assert_eq!(p.user[0].custom, ["light.exposure"]);
    }

    #[test]
    fn every_group_has_its_sliders_and_every_option_a_group() {
        for (g, _) in GROUPS {
            if matches!(*g, "hsl" | "pluginFilters") {
                continue;
            }
            assert!(sliders_of(g).next().is_some() || options_of(g).next().is_some(), "{g} has nothing to hide");
        }
        for (_, g, _) in OPTIONS {
            assert!(is_group(g), "{g}");
        }
    }
}
