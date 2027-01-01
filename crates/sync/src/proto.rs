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
/// The largest thumbnail sent: a 512 px smart preview (its tail's decoder facts and mattes included) is
/// a small fraction of this, so a bigger one is not a thumbnail (a hostile size is refused like
/// [`MAX_BLOB`]'s, before any byte is read or any space is reserved).
pub const MAX_THUMB: u64 = 32 << 20;

/// The largest file sent at `depth`: [`MAX_THUMB`] for a thumbnail, else [`MAX_BLOB`].
pub fn max_blob(depth: Depth) -> u64 {
    match depth {
        Depth::Thumb => MAX_THUMB,
        Depth::None | Depth::Preview | Depth::Full => MAX_BLOB,
    }
}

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
    /// The asker takes an original whose bytes are no longer those `key` names, checked against [`Msg::Blob`]'s
    /// `sha1`, and waits for as long as it is told to ([`Msg::Wait`]). Absent from an older build, which could only take
    /// such a file for a damaged one: it is not sent one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restated: bool,
}

pub const MAX_GETS: usize = 64;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "t")]
pub enum Msg {
    Hello(Hello),
    Batch(Batch),
    Gets {
        wants: Vec<Get>,
    },
    Blob {
        key: String,
        depth: Depth,
        size: u64,
        offset: u64,
        /// The SHA-1 (hex) of the whole file as it is sent, when it is not the file `key` names: metadata was written
        /// into the original since. The key stays the photo's. Only for a [`Get`] that is `restated`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sha1: Option<String>,
    },
    /// The next file asked for is still being read through before it is sent (a slow drive): its answer comes after
    /// this. Any number of them, and only for a [`Get`] that is `restated`.
    Wait,
    NotHere {
        key: String,
        depth: Depth,
        later: bool,
    },
    Turn,
    Bye {
        reason: String,
    },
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
        let gets = Msg::Gets { wants: vec![Get { key: "sha1:ab".into(), depth: Depth::Thumb, offset: 0, restated: false }] };
        let text = serde_json::to_string(&gets).unwrap();
        assert!(text.contains(r#""depth":"thumb""#), "{text}");
        assert_eq!(serde_json::from_str::<Msg>(&text).unwrap(), gets);
        let blob = Msg::Blob { key: "sha1:ab".into(), depth: Depth::Thumb, size: 10, offset: 0, sha1: None };
        assert_eq!(serde_json::from_str::<Msg>(&serde_json::to_string(&blob).unwrap()).unwrap(), blob);
    }

    /// The checksum of a rewritten original is an addition both ways: a message without it reads as before (from an
    /// older build of the same release), one that doesn't need it is written as before, and a field this build does
    /// not know is passed over, as the older build passes over these.
    #[test]
    fn a_rewritten_originals_checksum_is_optional_on_both_sides() {
        let old = r#"{"t":"gets","wants":[{"key":"sha1:ab","depth":"full","offset":0}]}"#;
        let Msg::Gets { wants } = serde_json::from_str::<Msg>(old).unwrap() else { panic!("{old}") };
        assert!(!wants[0].restated, "an older build is never taken to understand it");
        assert_eq!(serde_json::to_string(&Msg::Gets { wants }).unwrap(), old);
        let old = r#"{"t":"blob","key":"sha1:ab","depth":"full","size":10,"offset":0}"#;
        let blob = serde_json::from_str::<Msg>(old).unwrap();
        assert!(matches!(&blob, Msg::Blob { sha1: None, .. }));
        assert_eq!(serde_json::to_string(&blob).unwrap(), old);
        for new in [
            Msg::Gets { wants: vec![Get { key: "sha1:ab".into(), depth: Depth::Full, offset: 0, restated: true }] },
            Msg::Blob { key: "sha1:ab".into(), depth: Depth::Full, size: 10, offset: 0, sha1: Some("cd".into()) },
            Msg::Wait,
        ] {
            assert_eq!(serde_json::from_str::<Msg>(&serde_json::to_string(&new).unwrap()).unwrap(), new);
        }
        let newer = r#"{"t":"gets","wants":[{"key":"sha1:ab","depth":"full","offset":0,"unknown":{"a":1}}]}"#;
        assert!(serde_json::from_str::<Msg>(newer).is_ok());
        let newer = r#"{"t":"blob","key":"sha1:ab","depth":"full","size":10,"offset":0,"unknown":true}"#;
        assert!(serde_json::from_str::<Msg>(newer).is_ok());
        for bad in [
            r#"{"t":"gets","wants":[{"key":"k","depth":"full","restated":"yes"}]}"#,
            r#"{"t":"blob","key":"k","depth":"full","size":1,"offset":0,"sha1":7}"#,
        ] {
            assert!(serde_json::from_str::<Msg>(bad).is_err(), "{bad}");
        }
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

    /// The thumbnail level adds a depth name to `Get`, `Blob` and `NotHere`, and a size cap of its own:
    /// a wrong depth, a cut-off or garbage message is an error (never a panic), and a thumbnail is
    /// held to [`MAX_THUMB`] where any other file is held to [`MAX_BLOB`].
    #[test]
    fn hostile_thumbnail_messages_are_errors_not_panics() {
        for bad in [
            r#"{"t":"gets","wants":[{"key":"k","depth":"thumbs"}]}"#,
            r#"{"t":"gets","wants":[{"key":"k","depth":"Thumb"}]}"#,
            r#"{"t":"gets","wants":[{"key":"k","depth":"THUMB"}]}"#,
            r#"{"t":"gets","wants":[{"key":"k","depth":1}]}"#,
            r#"{"t":"gets","wants":[{"key":"k","depth":null}]}"#,
            r#"{"t":"gets","wants":[{"key":"k"}]}"#,
            r#"{"t":"gets","wants":[{"key":"k","depth":"thumb","offset":-1}]}"#,
            r#"{"t":"gets","wants":[{"key":"k","depth":"thumb","offset":18446744073709551616}]}"#,
            r#"{"t":"gets","wants":[{"key":"k","depth":["thumb"]}]}"#,
            r#"{"t":"blob","key":"k","depth":"tiny","size":1,"offset":0}"#,
            r#"{"t":"blob","key":"k","depth":"thumb","size":-5,"offset":0}"#,
            r#"{"t":"blob","key":"k","depth":"thumb","size":1e99,"offset":0}"#,
            r#"{"t":"blob","key":"k","depth":"thumb","size":"big","offset":0}"#,
            r#"{"t":"notHere","key":"k","depth":"thumbnail","later":false}"#,
        ] {
            assert!(serde_json::from_str::<Msg>(bad).is_err(), "{bad}");
        }
        // every prefix of a good message, and bytes that aren't text, are errors or messages, never a panic
        let good = serde_json::to_string(&Msg::Gets { wants: vec![Get { key: "sha1:ab".into(), depth: Depth::Thumb, offset: 7, restated: false }] })
            .unwrap();
        for n in 0..good.len() {
            assert!(serde_json::from_str::<Msg>(&good[..n]).is_err(), "{n} bytes of {good}");
        }
        for garbage in [&[0xFFu8, 0xFE, 0x00][..], b"\0\0\0", b"{\"t\":\"gets\",\"wants\":[{\"key\":\"\xFF\"}]}", &[b'['; 10_000]] {
            assert!(serde_json::from_slice::<Msg>(garbage).is_err());
        }
        // a thumbnail's size is capped well below the largest file; the other depths keep the old cap
        assert_eq!(max_blob(Depth::Thumb), MAX_THUMB);
        const { assert!(MAX_THUMB < MAX_BLOB) };
        for d in [Depth::None, Depth::Preview, Depth::Full] {
            assert_eq!(max_blob(d), MAX_BLOB);
        }
        // a hostile thumbnail's size is read as a number and then refused by the cap, not allocated
        let huge = format!(r#"{{"t":"blob","key":"k","depth":"thumb","size":{},"offset":0}}"#, u64::MAX);
        let Ok(Msg::Blob { size, depth, .. }) = serde_json::from_str::<Msg>(&huge) else { panic!("{huge}") };
        assert!(size > max_blob(depth));
    }
}
