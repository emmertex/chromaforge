use serde::Serialize;

use crate::binding::Binding;
use crate::devices::{ControlKind, DeviceDef, PageGroup};
use crate::runtime::Runtime;
use crate::targets::target_spec;

pub trait Host {
    fn value(&self, target: &str) -> Option<f64>;
    fn label(&self, binding: &Binding) -> String;
    fn icon(&self, binding: &Binding) -> Option<&'static str> {
        crate::icons::icon_for(binding)
    }
    fn state(&self, binding: &Binding) -> Option<bool>;
    fn tr(&self, english: &str) -> String;
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyView {
    pub control: String,
    pub binding: Option<Binding>,
    pub label: String,
    pub icon: Option<&'static str>,
    pub value: Option<String>,
    pub active: bool,
    pub state: Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DialView {
    pub control: String,
    pub binding: Option<Binding>,
    pub label: String,
    pub icon: Option<&'static str>,
    pub value: Option<String>,
    pub position: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyPageView {
    pub name: String,
    pub keys: Vec<KeyView>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceLayout {
    pub device: &'static str,
    pub profile: String,
    pub context: String,
    pub key_page: Option<String>,
    pub dial_page: Option<String>,
    pub keys: Vec<KeyView>,
    pub key_pages: Vec<KeyPageView>,
    pub buttons: Vec<KeyView>,
    pub dials: Vec<DialView>,
    pub focus: Option<String>,
    pub apply_to_selected: bool,
    pub follow_context: bool,
    pub background: String,
    pub foreground: String,
    pub show_values: bool,
    pub haptics: bool,
}

pub const DEVICE_KEY_PAGES: usize = 3;

fn key_view(r: &Runtime, host: &dyn Host, control: &str, binding: Option<Binding>) -> KeyView {
    let show = r.settings().look.show_values;
    let (label, icon, value, state) = match &binding {
        None => (String::new(), None, None, None),
        Some(b) => {
            let value = match b {
                Binding::Value { target } if show => target_spec(target).and_then(|s| host.value(target).map(|v| s.format(v))),
                _ => None,
            };
            let state = match b {
                Binding::Value { target } => (r.focus() == Some(target.as_str())).then_some("focus"),
                Binding::Modifier { .. } => r.held_on(control).is_some().then_some("held"),
                Binding::Command { command, .. } if crate::runtime::MOMENTARY.contains(&command.as_str()) => {
                    r.momentary_on(control).then_some("held")
                }
                Binding::ApplyToSelected => r.settings().apply_to_selected.then_some("on"),
                Binding::FollowContext => r.settings().follow_context.then_some("on"),
                _ => host.state(b).unwrap_or(false).then_some("on"),
            };
            (host.label(b), host.icon(b), value, state)
        }
    };
    KeyView { control: control.to_string(), binding, label, icon, value, active: state.is_some(), state }
}

pub fn build(r: &Runtime, device: &DeviceDef, host: &dyn Host) -> DeviceLayout {
    let look = &r.settings().look;
    let mut keys = Vec::new();
    let mut buttons = Vec::new();
    let mut dials = Vec::new();
    let key_controls: Vec<&str> = device.controls.iter().filter(|c| c.kind == ControlKind::Key).map(|c| c.id).collect();
    for c in device.controls {
        let b = r.binding(c.id, None);
        match c.kind {
            ControlKind::Key => keys.push(key_view(r, host, c.id, b)),
            ControlKind::Button => buttons.push(key_view(r, host, c.id, b)),
            ControlKind::Encoder => {
                let (label, icon, value, position) = match &b {
                    Some(bound @ Binding::Value { target }) => {
                        let spec = target_spec(target);
                        let v = host.value(target);
                        let value = if look.show_values { spec.as_ref().zip(v).map(|(s, v)| s.format(v)) } else { None };
                        (host.label(bound), host.icon(bound), value, spec.zip(v).map(|(s, v)| s.position(v)))
                    }
                    Some(other) => (host.label(other), host.icon(other), None, None),
                    None => (String::new(), None, None, None),
                };
                dials.push(DialView { control: c.id.to_string(), binding: b, label, icon, value, position });
            }
        }
    }
    let key_pages = (1..=r.key_page_count().max(DEVICE_KEY_PAGES))
        .map(|n| {
            let page = r.device_key_page(n);
            KeyPageView {
                name: page.map(|p| p.name.clone()).unwrap_or_default(),
                keys: key_controls.iter().map(|c| key_view(r, host, c, r.binding(c, Some(n)))).collect(),
            }
        })
        .collect();
    DeviceLayout {
        device: device.id,
        profile: r.settings().profile.clone(),
        context: r.context().to_string(),
        key_page: r.pages().get(&PageGroup::Keys).cloned(),
        dial_page: r.pages().get(&PageGroup::Dials).cloned(),
        keys,
        key_pages,
        buttons,
        dials,
        focus: r.focus().map(str::to_string),
        apply_to_selected: r.settings().apply_to_selected,
        follow_context: r.settings().follow_context,
        background: look.background.clone(),
        foreground: look.foreground.clone(),
        show_values: look.show_values,
        haptics: look.haptics,
    }
}
