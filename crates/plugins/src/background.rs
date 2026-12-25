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
    /// bad id, a relative path, bad patterns or an interval out of range are dropped, as are
    /// repeated ids and those past the most a plug-in may have. Each one dropped is logged.
    ///
    /// A path with `..` in it is kept (it is absolute, and a started watch is stored resolved, so
    /// it has none) but never runs: [`lexically_granted`] and [`Permissions::check_path`] both
    /// refuse it, so `plugin.list` shows it as `notGranted`.
    pub fn sanitized(self) -> Background {
        let (out, notes) = self.sanitize_noting();
        for n in &notes {
            log::warn!("plugins.json: {n}");
        }
        out
    }

    /// [`Background::sanitized`] with what it dropped and why, one line each.
    fn sanitize_noting(self) -> (Background, Vec<String>) {
        let mut out = Background::default();
        let mut notes = Vec::new();
        for w in self.watches {
            let why = if !crate::manifest::valid_id(&w.id) {
                Some("its id is not 1-64 characters of A-Z a-z 0-9 . _ -")
            } else if !Path::new(&w.path).is_absolute() {
                Some("its folder is not an absolute path")
            } else if check_patterns(&w.patterns).is_err() {
                Some("its patterns are not valid")
            } else if out.watches.iter().any(|o| o.id == w.id) {
                Some("an earlier watch has the same id")
            } else if out.watches.len() >= MAX_WATCHES {
                Some("the plug-in already has the most watches it may have")
            } else {
                None
            };
            match why {
                None => out.watches.push(w),
                Some(why) => notes.push(format!("a stored watch {:?} is dropped: {why}", shown_id(&w.id))),
            }
        }
        for t in self.timers {
            let why = if !crate::manifest::valid_id(&t.id) {
                Some("its id is not 1-64 characters of A-Z a-z 0-9 . _ -".to_string())
            } else if !(MIN_TIMER_SECONDS..=MAX_TIMER_SECONDS).contains(&t.every_seconds) {
                Some(format!("its interval of {} seconds is outside {MIN_TIMER_SECONDS}..={MAX_TIMER_SECONDS}", t.every_seconds))
            } else if out.timers.iter().any(|o| o.id == t.id) {
                Some("an earlier timer has the same id".to_string())
            } else if out.timers.len() >= MAX_TIMERS {
                Some("the plug-in already has the most timers it may have".to_string())
            } else {
                None
            };
            match why {
                None => out.timers.push(t),
                Some(why) => notes.push(format!("a stored timer {:?} is dropped: {why}", shown_id(&t.id))),
            }
        }
        (out, notes)
    }

    /// `watch.list`'s answer: the same shape as `watch.start`'s reply, `patterns` always there
    /// (`plugins.json` leaves it out when empty, so this is not the stored form).
    pub fn list(&self) -> Value {
        let watches: Vec<Value> =
            self.watches.iter().map(|w| json!({"id": w.id, "path": w.path, "recursive": w.recursive, "patterns": w.patterns})).collect();
        json!({"watches": watches, "timers": self.timers})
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
/// path that isn't text) is dropped, and logged, instead of making all of `plugins.json`
/// unreadable. Checked further by [`Background::sanitized`].
pub(crate) fn lenient<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Background, D::Error> {
    let v = Value::deserialize(d)?;
    let (b, notes) = read_noting(&v);
    for n in &notes {
        log::warn!("plugins.json: {n}");
    }
    Ok(b)
}

/// [`lenient`] on `v`, with what it couldn't read, one line each.
fn read_noting(v: &Value) -> (Background, Vec<String>) {
    let mut notes = Vec::new();
    if !matches!(v, Value::Object(_) | Value::Null) {
        notes.push("the stored background work is not an object; all of it is dropped".to_string());
    }
    let b = Background { watches: read_list(v, "watches", "watch", &mut notes), timers: read_list(v, "timers", "timer", &mut notes) };
    (b, notes)
}

/// The entries of `v[key]` that read as `T`; each one that doesn't (and a `key` that isn't a list)
/// is noted.
fn read_list<T: serde::de::DeserializeOwned>(v: &Value, key: &str, what: &str, notes: &mut Vec<String>) -> Vec<T> {
    let items = match v.get(key) {
        None | Some(Value::Null) => return Vec::new(),
        Some(Value::Array(a)) => a,
        Some(_) => {
            notes.push(format!("the stored {key} are not a list; all of them are dropped"));
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    for item in items {
        match T::deserialize(item) {
            Ok(t) => out.push(t),
            Err(e) => notes.push(format!("a stored {what} can't be read and is dropped: {e}")),
        }
    }
    out
}

/// An id from a stored entry as a log line shows it (it may be anything, and long).
fn shown_id(id: &str) -> String {
    id.chars().take(40).collect()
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
/// aside, letters in either case there), without looking at the filesystem. A path with `..` in it
/// is never granted this way. A link inside a folder that now leads elsewhere still
/// counts here (so a drive that is away keeps its watch); what a hook may read is checked where
/// the folder leads when it is called ([`crate::Manager::watch_call`]), so only what
/// `plugin.list` shows and what the service plans can be off until then.
pub fn lexically_granted(perms: &Permissions, path: &str) -> bool {
    let p = plain(path);
    let p = Path::new(&p);
    if !p.is_absolute() || has_parent_refs(p) {
        return false;
    }
    // (a root with `..` in it can't hold `p`, which has none: `starts_with` compares whole components)
    perms.fs.iter().any(|r| {
        let r = plain(&r.path);
        let r = Path::new(&r);
        r.is_absolute() && p.starts_with(r)
    })
}

fn has_parent_refs(p: &Path) -> bool {
    p.components().any(|c| matches!(c, Component::ParentDir))
}

/// `path` without Windows' verbatim prefix where that names the same file ([`crate::paths::plain`],
/// the one rule for that), lower-cased on Windows (its file names ignore case); as it is elsewhere.
pub fn plain(path: &str) -> String {
    let p = crate::paths::shown(path);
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

/// `c` in lower case, one character for one: a letter whose lower case is longer (`İ` becomes `i`
/// and a combining dot) stays as it is, so `?` still stands for that one letter.
fn fold(c: char) -> char {
    let mut lower = c.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(l), None) => l,
        _ => c,
    }
}

/// `name` against one pattern, by the usual greedy match with one backtrack point (linear in
/// practice, never recursive).
fn glob(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().map(fold).collect();
    let s: Vec<char> = name.chars().map(fold).collect();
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
    }

    #[test]
    fn a_letter_with_a_longer_lower_case_is_still_one_character() {
        let p = |s: &str| vec![s.to_string()];
        assert!(matches(&p("?.jpg"), "\u{130}.jpg"), "`?` stands for the one letter İ (its lower case is two characters)");
        assert!(!matches(&p("?.jpg"), "\u{130}\u{130}.jpg"));
        assert!(matches(&p("\u{130}*"), "\u{130}x"), "and the letter itself still matches itself");
        assert!(matches(&p("I*"), "i.jpg"));
    }

    #[test]
    fn a_pathological_pattern_is_checked_in_time() {
        // the worst a stored pattern can do: many `*`s that each backtrack against a long name
        let name_len = 4096;
        let pat = format!("{}b", "*a".repeat(MAX_PATTERN_CHARS / 2 - 1));
        assert_eq!(pat.chars().count(), MAX_PATTERN_CHARS - 1);
        let start = std::time::Instant::now();
        assert!(!matches(std::slice::from_ref(&pat), &"a".repeat(name_len)), "no `b` in the name");
        assert!(matches(std::slice::from_ref(&pat), &format!("{}b", "a".repeat(name_len))), "and one `b` at the end matches");
        assert!(start.elapsed() < std::time::Duration::from_secs(5), "took {:?}", start.elapsed());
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

    fn w(id: &str, path: &str) -> WatchSpec {
        WatchSpec { id: id.into(), path: path.into(), recursive: false, patterns: Vec::new() }
    }

    fn t(id: &str, every_seconds: u64) -> TimerSpec {
        TimerSpec { id: id.into(), every_seconds }
    }

    fn granting(root: &Path) -> Permissions {
        Permissions { fs: vec![crate::permissions::FsRoot { path: root.display().to_string(), write: false }], ..Permissions::default() }
    }

    /// A folder that exists, and a sibling of it that is not under it.
    fn root_and_outside() -> (std::path::PathBuf, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!("lcc-bg-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let outside = std::env::temp_dir().join(format!("lcc-bg-outside-{}", std::process::id()));
        (root, outside)
    }

    #[test]
    fn a_path_with_dot_dot_is_never_granted() {
        let (root, outside) = root_and_outside();
        let perms = granting(&root);
        let inside = root.join("sub").display().to_string();
        assert!(lexically_granted(&perms, &inside), "a path under the root is");
        assert!(lexically_granted(&perms, &root.display().to_string()), "so is the root itself");
        // `..` climbs out of the root while still starting with it as written
        let climbs = root.join("..").join(outside.file_name().unwrap()).display().to_string();
        assert!(!lexically_granted(&perms, &climbs));
        assert!(!may_watch(&perms, &climbs), "the filesystem check refuses it too");
        let climbs_back_in = root.join("sub").join("..").join("x").display().to_string();
        assert!(!lexically_granted(&perms, &climbs_back_in), "even one that stays inside: it is not as written");
        assert!(!lexically_granted(&perms, "relative/dir"));
        assert!(!lexically_granted(&perms, ""));
        // a granted root that has `..` in it grants nothing this way
        let odd = granting(&root.join("..").join(root.file_name().unwrap()));
        assert!(!lexically_granted(&odd, &inside));
    }

    #[test]
    fn a_stored_watch_with_dot_dot_is_kept_but_never_runs() {
        let (root, outside) = root_and_outside();
        let climbs = root.join("..").join(outside.file_name().unwrap()).display().to_string();
        let s = Background { watches: vec![w("up", &climbs)], timers: Vec::new() }.sanitized();
        assert_eq!(s.watches.len(), 1, "it is absolute: sanitizing keeps it");
        let perms = granting(&root);
        assert!(!may_watch(&perms, &s.watches[0].path));
        assert_eq!(shown_state("lcc-bg-test-dotdot", &perms, &s.watches[0]), "notGranted");
    }

    #[test]
    fn a_plan_keeps_the_watches_the_plugin_may_read() {
        let (root, outside) = root_and_outside();
        let inside = root.join("in").display().to_string();
        let out = outside.display().to_string();
        let planned = Planned {
            plugin: "lcc-bg-test-plan".into(),
            plugin_name: "Plan".into(),
            watches: vec![w("in", &inside), w("out", &out)],
            timers: vec![t("tick", 60)],
        };
        let c = Candidate { planned: planned.clone(), perms: granting(&root) };
        let kept = c.checked().expect("a watch and a timer");
        assert_eq!(kept.watches.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), ["in"]);
        assert_eq!(kept.timers.len(), 1);
        let perms = granting(&root);
        assert_eq!(shown_state("lcc-bg-test-plan", &perms, &w("in", &inside)), "active");
        assert_eq!(shown_state("lcc-bg-test-plan", &perms, &w("out", &out)), "notGranted");
        // nothing granted and no timers: nothing to run
        let none = Planned { timers: Vec::new(), watches: vec![w("out", &out)], ..planned };
        assert!(Candidate { planned: none, perms: granting(&root) }.checked().is_none());
    }

    #[test]
    fn a_stored_timer_interval_is_kept_between_its_bounds() {
        let timers = vec![
            t("below", MIN_TIMER_SECONDS - 1),
            t("floor", MIN_TIMER_SECONDS),
            t("ceiling", MAX_TIMER_SECONDS),
            t("above", MAX_TIMER_SECONDS + 1),
            t("zero", 0),
        ];
        let s = Background { watches: Vec::new(), timers }.sanitized();
        assert_eq!(s.timers.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), ["floor", "ceiling"]);
    }

    #[test]
    fn a_stored_list_keeps_at_most_the_most_a_plugin_may_have() {
        let abs = std::env::temp_dir().display().to_string();
        let watches: Vec<_> = (0..=MAX_WATCHES).map(|i| w(&format!("w{i}"), &abs)).collect();
        let timers: Vec<_> = (0..=MAX_TIMERS).map(|i| t(&format!("t{i}"), 60)).collect();
        let (s, notes) = Background { watches, timers }.sanitize_noting();
        assert_eq!(s.watches.len(), MAX_WATCHES);
        assert_eq!(s.timers.len(), MAX_TIMERS);
        assert_eq!(s.watches.last().map(|x| x.id.as_str()), Some("w15"), "the first ones stay");
        assert_eq!(notes.len(), 2, "and each one past the most is noted: {notes:?}");
    }

    #[test]
    fn what_a_stored_list_loses_is_noted() {
        let abs = std::env::temp_dir().display().to_string();
        let b = Background {
            watches: vec![w("ok", &abs), w("ok", &abs), w("bad id!", &abs), w("rel", "relative/x"), w("empty", "")],
            timers: vec![t("ok", 60), t("fast", 1), t("slow", u64::MAX)],
        };
        let (s, notes) = b.sanitize_noting();
        assert_eq!((s.watches.len(), s.timers.len()), (1, 1));
        assert_eq!(notes.len(), 6, "{notes:?}");
        assert!(notes.iter().any(|n| n.contains("bad id!")), "an entry is named: {notes:?}");
        // what is kept is not noted
        let (_, quiet) = Background { watches: vec![w("ok", &abs)], timers: vec![t("ok", 60)] }.sanitize_noting();
        assert!(quiet.is_empty());
    }

    #[test]
    fn a_stored_entry_that_cant_be_read_is_dropped_and_noted() {
        let v = json!({
            "watches": [{"id": "a", "path": "/x"}, {"id": 7, "path": "/x"}, {"id": "b"}],
            "timers": [{"id": "t", "everySeconds": 60}, {"id": "neg", "everySeconds": -5}],
        });
        let (b, notes) = read_noting(&v);
        assert_eq!(b.watches.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), ["a"]);
        assert_eq!(b.timers.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), ["t"]);
        assert_eq!(notes.len(), 3, "{notes:?}");
        // what is not a list, or not an object, loses everything and says so
        let (b, notes) = read_noting(&json!({"watches": "/x", "timers": 3}));
        assert!(b.is_empty());
        assert_eq!(notes.len(), 2, "{notes:?}");
        let (b, notes) = read_noting(&json!([1, 2]));
        assert!(b.is_empty());
        assert_eq!(notes.len(), 1, "{notes:?}");
        // nothing stored, or `null`, is not a loss
        for quiet in [json!({}), json!(null), json!({"watches": null})] {
            let (b, notes) = read_noting(&quiet);
            assert!(b.is_empty() && notes.is_empty(), "{quiet}: {notes:?}");
        }
    }

    #[test]
    fn watch_list_has_the_shape_watch_start_answers_with() {
        let mut b = Background::default();
        b.start_watch(w("plain", "/x")).unwrap();
        b.start_watch(WatchSpec { patterns: vec!["*.nef".into()], recursive: true, ..w("some", "/y") }).unwrap();
        b.start_timer(t("tick", 60)).unwrap();
        let l = b.list();
        let watches = l["watches"].as_array().unwrap();
        assert_eq!(watches[0], json!({"id": "plain", "path": "/x", "recursive": false, "patterns": []}), "patterns is there when it is empty");
        assert_eq!(watches[1], json!({"id": "some", "path": "/y", "recursive": true, "patterns": ["*.nef"]}));
        assert_eq!(l["timers"], json!([{"id": "tick", "everySeconds": 60}]));
        // the stored form still leaves an empty list out
        assert!(serde_json::to_value(&b).unwrap()["watches"][0].get("patterns").is_none());
    }

    #[test]
    fn starting_a_watch_replaces_by_id_and_caps() {
        let mut b = Background::default();
        let before = generation();
        for i in 0..MAX_WATCHES {
            b.start_watch(w(&format!("w{i}"), "/x")).unwrap();
        }
        assert!(generation() > before);
        assert!(b.start_watch(w("more", "/x")).is_err(), "one past the most is refused");
        assert_eq!(b.watches.len(), MAX_WATCHES);
        b.start_watch(w("w0", "/changed")).expect("an id it has is replaced, not counted again");
        assert_eq!(b.watches.len(), MAX_WATCHES);
        assert_eq!(b.watches[0].path, "/changed");
        assert!(b.stop(false, "w0"));
        b.start_watch(w("more", "/x")).expect("room again after a stop");
        assert!(!b.stop(true, "w1"), "a watch isn't a timer");
    }

    #[test]
    fn pattern_limits_are_at_the_documented_numbers() {
        let ok = |v: Vec<String>| check_patterns(&v).is_ok();
        let n = |c: char, k: usize| c.to_string().repeat(k);
        assert!(ok(Vec::new()));
        assert!(ok(vec!["*".into(); MAX_PATTERNS]), "32 patterns");
        assert!(!ok(vec!["*".into(); MAX_PATTERNS + 1]), "33 patterns");
        assert!(ok(vec![n('a', MAX_PATTERN_CHARS)]), "128 characters");
        assert!(!ok(vec![n('a', MAX_PATTERN_CHARS + 1)]), "129 characters");
        assert!(ok(vec![n('\u{e9}', MAX_PATTERN_CHARS)]), "counted in characters, not bytes");
        assert!(!ok(vec![n('\u{e9}', MAX_PATTERN_CHARS + 1)]));
        assert!(!ok(vec![String::new()]), "an empty pattern");
        for bad in ["a/b", "a\\b", "a\nb", "a\u{7f}b", "a\0b"] {
            assert!(!ok(vec![bad.into()]), "{bad:?}");
        }
        assert!(ok(vec!["IMG_????.*".into(), "a b".into()]));
    }
}
