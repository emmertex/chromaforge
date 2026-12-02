//! Background work a plug-in starts from a command (host features `watch` and `timers`): folders
//! the app watches for it and timers that call it, kept in `plugins.json` with the plug-in's entry
//! and resumed when the app starts, while the plug-in stays enabled (and, for a watch, the folder
//! granted).
//!
//! This crate keeps the list ([`Background`], one per installed plug-in, changed by the
//! `watch.*` / `timer.*` host calls and [`crate::Manager::stop_background`]) and builds the hook
//! calls ([`crate::Manager::watch_call`], [`crate::Manager::timer_call`]); the app runs the
//! watching and the clock ([`crate::Manager::background_plan`] says what should run now), and
//! [`generation`] tells it when the list changed.
//!
//! | call | params | answer |
//! |------|--------|--------|
//! | `watch.start` | `{id, path, recursive?, patterns?}` | `{id, path, recursive, patterns}` |
//! | `watch.stop`  | `{id}` | `{stopped}` |
//! | `watch.list`  | none | `{watches: [{id, path, recursive, patterns}], timers: [{id, everySeconds}]}` |
//! | `timer.start` | `{id, everySeconds}` | `{id, everySeconds}` |
//! | `timer.stop`  | `{id}` | `{stopped}` |
//!
//! Starting is for a command the user runs (not a hook, a job's queued work or a prepare step):
//! background work keeps going after the call, so it begins where the user chose it. Stopping and
//! listing work in any call but a prepare step (which only reads; listing works there too).

use std::collections::BTreeMap;
use std::path::{Component, Path};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::permissions::Permissions;

/// Shortest interval a timer runs at, in seconds: `everySeconds` below it is raised to it.
pub const MIN_TIMER_SECONDS: u64 = 5;
/// Longest interval a timer runs at, in seconds (a week).
pub const MAX_TIMER_SECONDS: u64 = 7 * 24 * 60 * 60;
/// Most folders one plug-in may watch at once.
pub const MAX_WATCHES: usize = 16;
/// Most timers one plug-in may run at once.
pub const MAX_TIMERS: usize = 16;
/// Most file-name patterns one watch takes.
pub const MAX_PATTERNS: usize = 32;
/// Longest file-name pattern, in characters.
pub const MAX_PATTERN_CHARS: usize = 128;
/// Most files one `watch` hook call is told about; the rest come in the next call.
pub const MAX_WATCH_FILES: usize = 1000;

/// One folder a plug-in watches (`watch.start`), as `plugins.json` keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchSpec {
    /// The plug-in's name for it (1-64 characters of `A-Z a-z 0-9 . _ -`).
    pub id: String,
    /// The folder, resolved (absolute, links followed) when it was started.
    pub path: String,
    /// Files in its subfolders too.
    #[serde(default)]
    pub recursive: bool,
    /// File-name patterns (`*` any run of characters, `?` one, case ignored); none: every file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub patterns: Vec<String>,
}

/// One timer a plug-in runs (`timer.start`), as `plugins.json` keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimerSpec {
    pub id: String,
    /// How often its hook is called, in seconds ([`MIN_TIMER_SECONDS`]..=[`MAX_TIMER_SECONDS`]).
    pub every_seconds: u64,
}

/// A plug-in's background work: what it asked for, whether it runs now or not.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Background {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub watches: Vec<WatchSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub timers: Vec<TimerSpec>,
}

impl Background {
    pub fn is_empty(&self) -> bool {
        self.watches.is_empty() && self.timers.is_empty()
    }

    /// What of a stored list holds up (`plugins.json` may have been edited by hand): entries with a
    /// bad id, an empty or relative path, bad patterns or an interval out of range are dropped, as
    /// are repeated ids and those past the most a plug-in may have.
    pub fn sanitized(self) -> Background {
        let mut out = Background::default();
        for w in self.watches {
            let ok = crate::manifest::valid_id(&w.id)
                && !w.path.is_empty()
                && Path::new(&w.path).is_absolute()
                && check_patterns(&w.patterns).is_ok()
                && !out.watches.iter().any(|o| o.id == w.id);
            if ok && out.watches.len() < MAX_WATCHES {
                out.watches.push(w);
            }
        }
        for t in self.timers {
            let ok = crate::manifest::valid_id(&t.id)
                && (MIN_TIMER_SECONDS..=MAX_TIMER_SECONDS).contains(&t.every_seconds)
                && !out.timers.iter().any(|o| o.id == t.id);
            if ok && out.timers.len() < MAX_TIMERS {
                out.timers.push(t);
            }
        }
        out
    }

    /// `watch.list`'s answer.
    pub fn list(&self) -> Value {
        json!({"watches": self.watches, "timers": self.timers})
    }

    /// Adds watch `w`, in place of one with its id. Past [`MAX_WATCHES`] (a new id): an error.
    pub(crate) fn start_watch(&mut self, w: WatchSpec) -> Result<(), String> {
        if let Some(have) = self.watches.iter_mut().find(|o| o.id == w.id) {
            *have = w;
        } else if self.watches.len() >= MAX_WATCHES {
            return Err(format!("{MAX_WATCHES} folders are watched already, the most a plug-in may watch; stop one first"));
        } else {
            self.watches.push(w);
        }
        bump();
        Ok(())
    }

    /// Adds timer `t`, in place of one with its id. Past [`MAX_TIMERS`] (a new id): an error.
    pub(crate) fn start_timer(&mut self, t: TimerSpec) -> Result<(), String> {
        if let Some(have) = self.timers.iter_mut().find(|o| o.id == t.id) {
            *have = t;
        } else if self.timers.len() >= MAX_TIMERS {
            return Err(format!("{MAX_TIMERS} timers run already, the most a plug-in may run; stop one first"));
        } else {
            self.timers.push(t);
        }
        bump();
        Ok(())
    }

    /// Stops watch (`timer`: timer) `id`: whether there was one.
    pub fn stop(&mut self, timer: bool, id: &str) -> bool {
        let before = self.watches.len() + self.timers.len();
        if timer {
            self.timers.retain(|t| t.id != id);
        } else {
            self.watches.retain(|w| w.id != id);
        }
        let stopped = self.watches.len() + self.timers.len() < before;
        if stopped {
            bump();
        }
        stopped
    }
}

/// Reads a stored [`Background`] entry by entry: one that can't be read (a negative interval, a
/// path that isn't text) is dropped instead of making all of `plugins.json` unreadable. Checked
/// further by [`Background::sanitized`].
pub(crate) fn lenient<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Background, D::Error> {
    let v = Value::deserialize(d)?;
    let each = |key: &str| v.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
    Ok(Background {
        watches: each("watches").into_iter().filter_map(|w| serde_json::from_value(w).ok()).collect(),
        timers: each("timers").into_iter().filter_map(|t| serde_json::from_value(t).ok()).collect(),
    })
}

/// What should run now for one plug-in ([`crate::Manager::background_plan`]): its watches whose
/// folder it may still read, and its timers, while it is enabled and declares the hook.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Planned {
    pub plugin: String,
    /// Its display name, for activity rows.
    pub plugin_name: String,
    pub watches: Vec<WatchSpec>,
    pub timers: Vec<TimerSpec>,
}

/// One plug-in's background work before its folders are checked ([`crate::Manager::background_candidates`]):
/// taken under the manager's lock without touching the filesystem, checked after it is released
/// ([`Candidate::checked`]), so a folder on a share that stopped answering holds nobody else up.
#[derive(Clone, Debug)]
pub struct Candidate {
    /// Its watches (the plug-in is enabled and declares the hook) and timers, unchecked.
    pub planned: Planned,
    /// What its calls may reach ([`crate::Installed::effective`]).
    pub perms: Permissions,
}

impl Candidate {
    /// [`Planned`] with only the watches whose folder the plug-in may read ([`may_watch`]); `None`
    /// when nothing is left to run. Each answer is kept for `plugin.list` ([`shown_state`]).
    pub fn checked(self) -> Option<Planned> {
        let Candidate { mut planned, perms } = self;
        let mut granted = Vec::new();
        planned.watches.retain(|w| {
            let ok = may_watch(&perms, &w.path);
            granted.push((w.id.clone(), w.path.clone(), ok));
            ok
        });
        {
            let mut g = SHOWN.lock().unwrap_or_else(PoisonError::into_inner);
            g.retain(|(p, _, _), _| *p != planned.plugin);
            for (id, path, ok) in granted {
                g.insert((planned.plugin.clone(), id, path), ok);
            }
        }
        (!planned.watches.is_empty() || !planned.timers.is_empty()).then_some(planned)
    }
}

/// The last answer of [`Candidate::checked`] per `(plugin, watch, path)`.
#[allow(clippy::type_complexity)]
static SHOWN: Mutex<BTreeMap<(String, String, String), bool>> = Mutex::new(BTreeMap::new());

/// Whether a plug-in with `perms` may watch folder `path`: inside one of its roots as written
/// ([`lexically_granted`], so a drive or share that is away for now keeps its watch: the service
/// tries it again), or where it leads now ([`Permissions::check_path`]). What a hook may read is
/// checked again where the folder leads when it is called ([`crate::Manager::watch_call`]).
pub fn may_watch(perms: &Permissions, path: &str) -> bool {
    lexically_granted(perms, path) || perms.check_path(path, false, &[]).is_ok()
}

/// Whether `path` is inside one of `perms`' folders as both are written (Windows' `\\?\` prefix
/// aside, letters in either case there), without looking at the filesystem.
pub fn lexically_granted(perms: &Permissions, path: &str) -> bool {
    let p = plain(path);
    let p = Path::new(&p);
    if !p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
    }
    perms.fs.iter().any(|r| {
        let r = plain(&r.path);
        let r = Path::new(&r);
        r.is_absolute() && !r.components().any(|c| matches!(c, Component::ParentDir)) && p.starts_with(r)
    })
}

/// `path` without Windows' verbatim prefix (`\\?\C:\x` → `C:\x`, `\\?\UNC\server\x` →
/// `\\server\x`), lower-cased on Windows (its file names ignore case); as it is elsewhere.
pub fn plain(path: &str) -> String {
    let p =
        if let Some(rest) = path.strip_prefix(r"\\?\UNC\") { format!(r"\\{rest}") } else { path.strip_prefix(r"\\?\").unwrap_or(path).to_string() };
    if cfg!(windows) { p.to_lowercase() } else { p }
}

/// How `plugin.list` shows watch `w` of plug-in `plugin`, given it may run otherwise: `active`
/// when the plug-in's folders hold it as written, else what the service found when it last
/// planned (no filesystem look here: `plugin.list` runs under the manager's lock).
pub(crate) fn shown_state(plugin: &str, perms: &Permissions, w: &WatchSpec) -> &'static str {
    if lexically_granted(perms, &w.path) {
        return "active";
    }
    let g = SHOWN.lock().unwrap_or_else(PoisonError::into_inner);
    if g.get(&(plugin.to_string(), w.id.clone(), w.path.clone())).copied().unwrap_or(false) { "active" } else { "notGranted" }
}

static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Changes with every change to any plug-in's background work, or to what may run (an enable, a
/// grant, an install or removal): the app plans again when it moves.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

/// Notes a change ([`generation`]).
pub(crate) fn bump() {
    GENERATION.fetch_add(1, Ordering::Relaxed);
}

/// `patterns` checked: at most [`MAX_PATTERNS`], each 1-[`MAX_PATTERN_CHARS`] characters of a file
/// name (no `/`, `\` or control characters).
pub(crate) fn check_patterns(patterns: &[String]) -> Result<(), String> {
    if patterns.len() > MAX_PATTERNS {
        return Err(format!("at most {MAX_PATTERNS} patterns"));
    }
    for p in patterns {
        let n = p.chars().count();
        if n == 0 || n > MAX_PATTERN_CHARS || p.chars().any(|c| c.is_control() || c == '/' || c == '\\') {
            return Err(format!(
                "pattern {:?} must be 1-{MAX_PATTERN_CHARS} characters of a file name (`*` and `?` as wildcards, no folders)",
                p.chars().take(40).collect::<String>()
            ));
        }
    }
    Ok(())
}

/// Whether file name `name` matches one of `patterns` (none: every name). `*` stands for any run of
/// characters, `?` for one; letters match either case.
pub fn matches(patterns: &[String], name: &str) -> bool {
    patterns.is_empty() || patterns.iter().any(|p| glob(p, name))
}

/// `name` against one pattern, by the usual greedy match with one backtrack point (linear in
/// practice, never recursive).
fn glob(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().flat_map(char::to_lowercase).collect();
    let s: Vec<char> = name.chars().flat_map(char::to_lowercase).collect();
    let (mut pi, mut si) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while si < s.len() {
        match p.get(pi) {
            Some('*') => {
                star = Some((pi, si));
                pi += 1;
            }
            Some(&c) if c == '?' || Some(&c) == s.get(si) => {
                pi += 1;
                si += 1;
            }
            _ => match star {
                Some((sp, ss)) => {
                    pi = sp + 1;
                    si = ss + 1;
                    star = Some((sp, ss + 1));
                }
                None => return false,
            },
        }
    }
    p.get(pi..).is_some_and(|rest| rest.iter().all(|c| *c == '*'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_match_file_names() {
        let p = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(matches(&[], "anything.cr3"));
        assert!(matches(&p(&["*.CR3", "*.nef"]), "IMG_0001.cr3"));
        assert!(matches(&p(&["*.nef"]), "a.NEF"));
        assert!(!matches(&p(&["*.nef"]), "a.nef.part"));
        assert!(matches(&p(&["IMG_????.*"]), "IMG_1234.jpg"));
        assert!(!matches(&p(&["IMG_????.*"]), "IMG_123.jpg"));
        assert!(matches(&p(&["*"]), ""));
        assert!(matches(&p(&["a*b*c"]), "aXXbYYc"));
        assert!(!matches(&p(&["a*b*c"]), "aXXbYY"));
        assert!(matches(&p(&["é*"]), "École.jpg"), "letters match either case beyond ASCII");
        // a pathological pattern stays quick
        let long = "*a".repeat(60);
        assert!(!matches(&[long], &"a".repeat(100).replace('a', "b")));
    }

    #[test]
    fn stored_lists_are_checked() {
        let w = |id: &str, path: &str| WatchSpec { id: id.into(), path: path.into(), recursive: false, patterns: Vec::new() };
        let abs = std::env::temp_dir().display().to_string();
        let mut b = Background {
            watches: vec![w("a", &abs), w("a", &abs), w("bad id!", &abs), w("rel", "relative/x"), w("empty", "")],
            timers: vec![
                TimerSpec { id: "t".into(), every_seconds: 60 },
                TimerSpec { id: "fast".into(), every_seconds: 1 },
                TimerSpec { id: "slow".into(), every_seconds: u64::MAX },
            ],
        };
        b.watches.push(WatchSpec { patterns: vec!["a/b".into()], ..w("slash", &abs) });
        let s = b.sanitized();
        assert_eq!(s.watches.iter().map(|w| w.id.as_str()).collect::<Vec<_>>(), ["a"]);
        assert_eq!(s.timers.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["t"]);
    }

    #[test]
    fn starting_replaces_and_caps() {
        let mut b = Background::default();
        let before = generation();
        for i in 0..MAX_TIMERS {
            b.start_timer(TimerSpec { id: format!("t{i}"), every_seconds: 10 }).unwrap();
        }
        assert!(generation() > before);
        assert!(b.start_timer(TimerSpec { id: "more".into(), every_seconds: 10 }).is_err());
        b.start_timer(TimerSpec { id: "t0".into(), every_seconds: 99 }).unwrap();
        assert_eq!(b.timers[0].every_seconds, 99);
        assert!(b.stop(true, "t0"));
        assert!(!b.stop(true, "t0"));
        assert!(!b.stop(false, "t1"), "a timer isn't a watch");
    }
}
