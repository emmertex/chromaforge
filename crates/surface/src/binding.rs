use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::devices::PageGroup;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Modifier {
    Fine,
    Coarse,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Binding {
    Value {
        target: String,
    },
    Command {
        command: String,
        #[serde(default, skip_serializing_if = "Value::is_null")]
        params: Value,
    },
    Modifier {
        modifier: Modifier,
    },
    PageNext {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        group: Option<PageGroup>,
    },
    PagePrevious {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        group: Option<PageGroup>,
    },
    Page {
        page: String,
    },
    Profile {
        profile: String,
    },
    ProfileNext,
    Reset,
    ApplyToSelected,
    FollowContext,
}

impl Binding {
    pub fn value(target: &str) -> Binding {
        Binding::Value { target: target.to_string() }
    }

    pub fn command(command: &str) -> Binding {
        Binding::Command { command: command.to_string(), params: Value::Null }
    }

    pub fn command_with(command: &str, params: Value) -> Binding {
        Binding::Command { command: command.to_string(), params }
    }

    pub fn target(&self) -> Option<&str> {
        match self {
            Binding::Value { target } => Some(target),
            _ => None,
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Binding::Value { target } => crate::targets::target_spec(target).map_or_else(|| target.clone(), |t| t.label.to_string()),
            Binding::Command { command, params } => crate::icons::command_label(command, params),
            Binding::Modifier { modifier: Modifier::Fine } => "Fine".into(),
            Binding::Modifier { modifier: Modifier::Coarse } => "Coarse".into(),
            Binding::PageNext { group: Some(PageGroup::Keys) } => "Next Key Page".into(),
            Binding::PageNext { group: Some(PageGroup::Dials) } => "Next Dial Page".into(),
            Binding::PageNext { group: None } => "Next Page".into(),
            Binding::PagePrevious { group: Some(PageGroup::Keys) } => "Previous Key Page".into(),
            Binding::PagePrevious { group: Some(PageGroup::Dials) } => "Previous Dial Page".into(),
            Binding::PagePrevious { group: None } => "Previous Page".into(),
            Binding::Page { page } => page.clone(),
            Binding::Profile { profile } => profile.clone(),
            Binding::ProfileNext => "Next Profile".into(),
            Binding::Reset => "Reset Dial Value".into(),
            Binding::ApplyToSelected => "Apply to Selected".into(),
            Binding::FollowContext => "Follow Context".into(),
        }
    }
}
