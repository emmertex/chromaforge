//! Export preset groups and order, and what the naming boxes held when last used.
//!
//! The Export popup lists presets in groups: the user's own (My presets for presets without one),
//! then the built-in groups. A preset's group is stored on the preset; the groups' order, empty
//! groups included, in [`Session::export_groups`]. Files written before groups existed have
//! neither and load into My presets.

use serde_json::{Value, json};

use super::manage::NamingMemory;
use super::{CommandSpec, always, bad, cmd, str_param};
use crate::export::BUILTIN_GROUPS;
use crate::{Result, Session};

/// Most groups a library keeps.
pub const MAX_GROUPS: usize = 100;

/// The name the group of a preset without one goes by in lists (the UI translates it).
pub const MY_PRESETS: &str = "My presets";

fn same(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// A group name as stored: trimmed; `My presets` is the empty group.
fn stored(name: &str) -> String {
    let n = name.trim();
    if n.eq_ignore_ascii_case(MY_PRESETS) { String::new() } else { n.chars().take(80).collect() }
}

impl Session {
    /// The user's groups in the order shown: the saved order, then any a preset names that the
    /// order lacks. My presets (the empty name) is not in it.
    pub fn user_export_groups(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let candidates = self.export_groups.iter().map(String::as_str).chain(self.export_presets.iter().map(|p| p.group.as_str()));
        for g in candidates {
            let g = g.trim();
            if !g.is_empty() && !out.iter().any(|x| same(x, g)) {
                out.push(g.to_string());
            }
        }
        out
    }

    /// Writes [`Session::user_export_groups`] back as the saved order.
    fn settle_export_groups(&mut self) {
        self.export_groups = self.user_export_groups();
    }
}

/// `export.groups`: every group in the order shown, with the presets in it.
pub fn groups_json(s: &Session) -> Value {
    let all = s.all_export_presets();
    let mut out = Vec::new();
    let mine: Vec<&str> = all.iter().filter(|(p, b)| !*b && p.group.trim().is_empty()).map(|(p, _)| p.name.as_str()).collect();
    if !mine.is_empty() {
        out.push(json!({"name": "", "label": MY_PRESETS, "builtin": false, "presets": mine}));
    }
    for g in s.user_export_groups() {
        let names: Vec<&str> = all.iter().filter(|(p, b)| !*b && same(&p.group, &g)).map(|(p, _)| p.name.as_str()).collect();
        out.push(json!({"name": g, "label": g, "builtin": false, "presets": names}));
    }
    for g in BUILTIN_GROUPS {
        let names: Vec<&str> = all.iter().filter(|(p, b)| *b && crate::export::builtin_group(&p.name) == g).map(|(p, _)| p.name.as_str()).collect();
        out.push(json!({"name": g, "label": g, "builtin": true, "presets": names}));
    }
    Value::Array(out)
}

fn add_group(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "export.addGroup";
    let name = stored(str_param(p, "name").ok_or_else(|| bad(ID, "missing `name`"))?);
    if name.is_empty() {
        return Err(bad(ID, "a group needs a name"));
    }
    if BUILTIN_GROUPS.iter().any(|b| same(b, &name)) || s.user_export_groups().iter().any(|g| same(g, &name)) {
        return Err(bad(ID, format!("a group `{name}` already exists")));
    }
    if s.user_export_groups().len() >= MAX_GROUPS {
        return Err(bad(ID, "too many groups"));
    }
    let before = (s.export_groups.clone(), s.export_presets.clone());
    s.settle_export_groups();
    s.export_groups.push(name);
    super::save_prefs_or_undo(s, |s| (s.export_groups, s.export_presets) = before)?;
    Ok(groups_json(s))
}

fn rename_group(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "export.renameGroup";
    let name = str_param(p, "name").map(str::trim).ok_or_else(|| bad(ID, "missing `name`"))?;
    let new = stored(str_param(p, "newName").ok_or_else(|| bad(ID, "missing `newName`"))?);
    if new.is_empty() {
        return Err(bad(ID, "a group needs a name"));
    }
    let before = (s.export_groups.clone(), s.export_presets.clone());
    s.settle_export_groups();
    let at = s.export_groups.iter().position(|g| same(g, name)).ok_or_else(|| bad(ID, format!("no group `{name}`")))?;
    let taken = BUILTIN_GROUPS.iter().any(|b| same(b, &new)) || s.export_groups.iter().enumerate().any(|(i, g)| i != at && same(g, &new));
    if taken {
        return Err(bad(ID, format!("a group `{new}` already exists")));
    }
    for x in s.export_presets.iter_mut().filter(|x| same(&x.group, name)) {
        x.group = new.clone();
    }
    if let Some(g) = s.export_groups.get_mut(at) {
        *g = new;
    }
    super::save_prefs_or_undo(s, |s| (s.export_groups, s.export_presets) = before)?;
    Ok(groups_json(s))
}

/// Deleting a group moves its presets to My presets; none are lost.
fn delete_group(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "export.deleteGroup";
    let name = str_param(p, "name").map(str::trim).ok_or_else(|| bad(ID, "missing `name`"))?;
    let before = (s.export_groups.clone(), s.export_presets.clone());
    s.settle_export_groups();
    let count = s.export_groups.len();
    s.export_groups.retain(|g| !same(g, name));
    if s.export_groups.len() == count {
        return Err(bad(ID, format!("no group `{name}`")));
    }
    for x in s.export_presets.iter_mut().filter(|x| same(&x.group, name)) {
        x.group.clear();
    }
    super::save_prefs_or_undo(s, |s| (s.export_groups, s.export_presets) = before)?;
    Ok(groups_json(s))
}

/// `export.movePreset {name, group?, before?}`: moves a user preset into `group` (My presets when
/// empty), in front of the preset `before`, or last in the group.
fn move_preset(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "export.movePreset";
    let name = str_param(p, "name").map(str::trim).ok_or_else(|| bad(ID, "missing `name`"))?;
    let at = s.export_presets.iter().position(|x| same(&x.name, name)).ok_or_else(|| bad(ID, format!("no user export preset `{name}`")))?;
    let before = str_param(p, "before").map(str::trim).filter(|b| !b.is_empty());
    let group = match (str_param(p, "group"), before) {
        (Some(g), _) => stored(g),
        (None, Some(b)) => s.export_presets.iter().find(|x| same(&x.name, b)).map(|x| x.group.clone()).unwrap_or_default(),
        (None, None) => s.export_presets.get(at).map(|x| x.group.clone()).unwrap_or_default(),
    };
    if !group.is_empty() && BUILTIN_GROUPS.iter().any(|b| same(b, &group)) {
        return Err(bad(ID, "the built-in groups hold only built-in presets"));
    }
    let saved = (s.export_groups.clone(), s.export_presets.clone());
    s.settle_export_groups();
    if !group.is_empty() && !s.export_groups.iter().any(|g| same(g, &group)) {
        s.export_groups.push(group.clone());
    }
    let mut x = s.export_presets.remove(at);
    x.group = group.clone();
    let to = match before {
        Some(b) if !same(b, name) => s.export_presets.iter().position(|y| same(&y.name, b)),
        _ => None,
    }
    .or_else(|| s.export_presets.iter().rposition(|y| same(&y.group, &group)).map(|i| i + 1))
    .unwrap_or(s.export_presets.len());
    s.export_presets.insert(to.min(s.export_presets.len()), x);
    super::save_prefs_or_undo(s, |s| (s.export_groups, s.export_presets) = saved)?;
    Ok(groups_json(s))
}

/// `export.moveGroup {name, before?}`: a group in front of another, or last. Groups never nest.
fn move_group(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "export.moveGroup";
    let name = str_param(p, "name").map(str::trim).ok_or_else(|| bad(ID, "missing `name`"))?;
    let before = (s.export_groups.clone(), s.export_presets.clone());
    s.settle_export_groups();
    let at = s.export_groups.iter().position(|g| same(g, name)).ok_or_else(|| bad(ID, format!("no group `{name}`")))?;
    let g = s.export_groups.remove(at);
    let to = str_param(p, "before").and_then(|b| s.export_groups.iter().position(|x| same(x, b))).unwrap_or(s.export_groups.len());
    s.export_groups.insert(to, g);
    super::save_prefs_or_undo(s, |s| (s.export_groups, s.export_presets) = before)?;
    Ok(groups_json(s))
}

/// `naming.remember {scope, template, start, texts, preset?}`: what a naming box held, so it opens
/// the same next time.
fn remember(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "naming.remember";
    let scope = str_param(p, "scope").map(str::trim).filter(|x| !x.is_empty() && x.len() <= 40).ok_or_else(|| bad(ID, "missing `scope`"))?;
    let mut m: NamingMemory = serde_json::from_value(p.clone()).map_err(|e| bad(ID, e.to_string()))?;
    m.sanitize();
    if s.naming_memory.len() >= 20 && !s.naming_memory.contains_key(scope) {
        return Err(bad(ID, "too many naming boxes"));
    }
    if s.naming_memory.get(scope) != Some(&m) {
        s.naming_memory.insert(scope.to_string(), m);
        s.save_prefs()?;
    }
    Ok(Value::Null)
}

/// `naming.recall {scope}` → what the box held, or null.
fn recall(s: &mut Session, p: &Value) -> Result<Value> {
    let scope = str_param(p, "scope").map(str::trim).unwrap_or_default();
    Ok(s.naming_memory.get(scope).map_or(Value::Null, |m| json!(m)))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(query "export.groups", "Export Preset Groups", [], None, "{} → [{name, label, builtin, presets}] in the order shown; name \"\" is My presets", always, |s, _| Ok(groups_json(s))),
        cmd!("export.addGroup", "New Export Preset Group", [], None, "{name} → groups", always, add_group),
        cmd!("export.renameGroup", "Rename Export Preset Group", [], None, "{name, newName} → groups", always, rename_group),
        cmd!("export.deleteGroup", "Delete Export Preset Group", [], None, "{name}: its presets move to My presets → groups", always, delete_group),
        cmd!(
            "export.movePreset",
            "Move Export Preset",
            [],
            None,
            "{name, group?, before?}: a user preset into a group, in front of `before` → groups",
            always,
            move_preset
        ),
        cmd!(
            "export.moveGroup",
            "Move Export Preset Group",
            [],
            None,
            "{name, before?}: a group in front of another, or last → groups",
            always,
            move_group
        ),
        cmd!(query "naming.remember", "Remember File Naming", [], None, "{scope: rename|export, template, start, texts: {label: text}, preset?}: what a naming box holds, restored when it opens again", always, remember),
        cmd!(query "naming.recall", "Recall File Naming", [], None, "{scope} → {template, start, texts, preset} or null", always, recall),
    ]
}
