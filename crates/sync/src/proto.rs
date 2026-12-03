use serde::{Deserialize, Serialize};

use crate::clock::MAX_SKEW_MS;
use crate::model::Group;
use crate::pill::Depth;
use crate::replica::Item;

/// Version 3 adds thumbnails to depths and takes (`thumb`, `thumbnails`); version 2 devices can't read them.
pub const VERSION: u32 = 3;
pub const MAX_ITEMS: usize = 400;
pub const CHUNK: usize = 1 << 20;
pub const MAX_BLOB: u64 = 64 << 30;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hello {
    pub proto: u32,
    pub app: String,
    pub name: String,
    pub now_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default)]
    pub catalogue: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite: Option<Group>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Batch {
    #[serde(default)]
    pub items: Vec<Item>,
    #[serde(default)]
    pub upto: u64,
    #[serde(default)]
    pub more: bool,
    #[serde(default)]
    pub ack: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<SharedAccount>,
}

pub const MAX_SHARED: usize = 8;
pub const MAX_SHARED_FIELD: usize = 2048;

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedAccount {
    pub url: String,
    pub user_id: String,
    #[serde(default)]
    pub user_name: String,
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<String>,
}

impl SharedAccount {
    pub fn sane(&self) -> bool {
        let ok = |s: &str| s.len() <= MAX_SHARED_FIELD && !s.chars().any(char::is_control);
        !self.url.is_empty()
            && !self.user_id.is_empty()
            && self.user_id.len() <= 128
            && !self.key.is_empty()
            && ok(&self.url)
            && ok(&self.user_id)
            && ok(&self.user_name)
            && ok(&self.key)
            && self.pinned.as_deref().is_none_or(ok)
    }
}

impl std::fmt::Debug for SharedAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedAccount").field("url", &self.url).field("user_id", &self.user_id).field("key", &"<hidden>").finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Get {
    pub key: String,
    pub depth: Depth,
    #[serde(default)]
    pub offset: u64,
}

pub const MAX_GETS: usize = 64;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "t")]
pub enum Msg {
    Hello(Hello),
    Batch(Batch),
    Gets { wants: Vec<Get> },
    Blob { key: String, depth: Depth, size: u64, offset: u64 },
    NotHere { key: String, depth: Depth, later: bool },
    Turn,
    Bye { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    Protocol,
    Version(String),
    Clock(u64),
}

pub fn check(mine: &Hello, theirs: &Hello) -> Result<(), Refusal> {
    if theirs.proto != mine.proto {
        return Err(Refusal::Protocol);
    }
    if release_line(&theirs.app) != release_line(&mine.app) {
        return Err(Refusal::Version(theirs.app.chars().take(32).collect()));
    }
    let skew = mine.now_ms.abs_diff(theirs.now_ms);
    if skew > MAX_SKEW_MS {
        return Err(Refusal::Clock(skew / 60_000));
    }
    Ok(())
}

pub fn release_line(app: &str) -> &str {
    let mut dots = app.match_indices('.').map(|(i, _)| i);
    let _first = dots.next();
    match dots.next() {
        Some(second) => app.get(..second).unwrap_or(app),
        None => app,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello(app: &str, now_ms: u64) -> Hello {
        Hello { proto: VERSION, app: app.into(), name: "d".into(), now_ms, group: None, catalogue: String::new(), invite: None }
    }

    #[test]
    fn devices_with_other_versions_or_clocks_are_refused_with_the_reason() {
        let me = hello("26.47.0", 1_000_000_000);
        assert_eq!(check(&me, &hello("26.47.0", 1_000_060_000)), Ok(()));
        assert_eq!(check(&me, &hello("26.46.2", 1_000_000_000)), Err(Refusal::Version("26.46.2".into())));
        assert_eq!(check(&me, &hello("26.47.3", 1_000_000_000)), Ok(()));
        assert_eq!(check(&me, &hello("26.470.0", 1_000_000_000)), Err(Refusal::Version("26.470.0".into())));
        for odd in ["", ".", "..", "26", "26.", "é.é.é", "26.47"] {
            let _ = check(&me, &hello(odd, 1_000_000_000));
            assert!(odd.starts_with(release_line(odd)));
        }
        assert_eq!(check(&me, &hello("26.47.0", 1_000_000_000 + 3_600_000)), Err(Refusal::Clock(60)));
        assert_eq!(check(&me, &Hello { proto: 1, ..hello("26.47.0", 1_000_000_000) }), Err(Refusal::Protocol));
    }

    /// A device from before thumbnails (version 2) is refused at the hello, before any message
    /// naming a thumbnail could reach it; the messages carry thumbnails both ways.
    #[test]
    fn thumbnails_need_version_3_on_both_sides() {
        assert_eq!(VERSION, 3);
        let me = hello("26.49.0", 1_000_000_000);
        assert_eq!(check(&me, &Hello { proto: 2, ..hello("26.49.0", 1_000_000_000) }), Err(Refusal::Protocol));
        assert_eq!(check(&Hello { proto: 2, ..me.clone() }, &me), Err(Refusal::Protocol), "and the other way round");
        let gets = Msg::Gets { wants: vec![Get { key: "sha1:ab".into(), depth: Depth::Thumb, offset: 0 }] };
        let text = serde_json::to_string(&gets).unwrap();
        assert!(text.contains(r#""depth":"thumb""#), "{text}");
        assert_eq!(serde_json::from_str::<Msg>(&text).unwrap(), gets);
        let blob = Msg::Blob { key: "sha1:ab".into(), depth: Depth::Thumb, size: 10, offset: 0 };
        assert_eq!(serde_json::from_str::<Msg>(&serde_json::to_string(&blob).unwrap()).unwrap(), blob);
    }

    #[test]
    fn hostile_messages_are_errors_not_panics() {
        for bad in
            ["", "{}", "[]", r#"{"t":"gets"}"#, r#"{"t":"blob","key":1}"#, r#"{"t":"batch","items":[{"photo":{}}]}"#, r#"{"t":"hello","proto":"x"}"#]
        {
            assert!(serde_json::from_str::<Msg>(bad).is_err(), "{bad}");
        }
        assert!(serde_json::from_str::<Msg>(r#"{"t":"batch","items":[{"later":{}}]}"#).is_err());
        assert!(serde_json::from_str::<Msg>(r#"{"t":"batch"}"#).is_ok());
    }
}
