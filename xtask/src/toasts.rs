//! `cargo xtask toasts` (a step of `ci`): every place the app raises an on-screen message is on the list in
//! `crates/ui-egui/toasts.json`, every entry still has its place, and no text that came from an error reaches the
//! screen through a plain toast. It reads the source only (`crates` and `apps`), outside test code.
//!
//! A site is a call of one of the entry points in [`CALLS`] or a `Toast::new` / `Toast::sticky`. Its key is the file,
//! the function, the entry point and the message's first string literal (numbered when the same one repeats), so an
//! edit above a site doesn't change its entry. `tools/toast_sites.py` writes the list and shares this key scheme:
//! `python3 tools/toast_sites.py` adds new sites and drops gone ones, keeping the classes written by hand.
//!
//! Not seen: a `Toast { … }` struct literal (the only ones are in test modules) and an error that reaches a plain toast
//! through a function parameter; the check follows names inside one function.
//!
//! Own design.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const LIST: &str = "crates/ui-egui/toasts.json";
const SCAN: [&str; 2] = ["crates", "apps"];
const SKIP_DIRS: [&str; 3] = ["target", "node_modules", ".git"];

/// Entry point -> (index of the text argument, class it fixes). Arguments are counted after the receiver.
const CALLS: [(&str, usize, Option<&str>); 7] = [
    ("toast", 1, None),
    ("toast_error", 1, Some("failure")),
    ("toast_as", 2, None),
    ("toast_with_action", 1, Some("button")),
    ("report", 1, Some("failure")),
    ("show_toast", 0, None),
    ("clear_toast", 0, Some("clear")),
];

/// One place that raises a message.
#[derive(Debug, Clone, PartialEq)]
pub struct Site {
    pub file: String,
    pub line: usize,
    pub function: String,
    pub call: String,
    pub text: String,
    /// The class the entry point fixes by itself.
    pub auto: Option<String>,
    /// Set when the message is plain but its text came from an error: the name it was kept in.
    pub leak: Option<String>,
    pub key: String,
}

pub fn run(root: &Path, args: &[&str]) -> Result<(), String> {
    match args {
        [] | ["--check"] => check(root),
        ["--list"] => {
            let sites = survey(root)?;
            for s in &sites {
                println!("{}:{}\t{}\t{}\t{}", s.file, s.line, s.call, s.auto.as_deref().unwrap_or("-"), s.text);
            }
            println!("{} site(s)", sites.len());
            Ok(())
        }
        _ => Err("usage: cargo xtask toasts [--check | --list]".into()),
    }
}

pub fn check(root: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(root.join(LIST)).map_err(|e| format!("toasts: can't read {LIST}: {e}"))?;
    let list = parse_list(&text)?;
    let sites = survey(root)?;
    let problems = problems(&sites, &list);
    if problems.is_empty() {
        println!("toasts: OK ({} sites, each listed in {LIST})", sites.len());
        return Ok(());
    }
    for p in &problems {
        eprintln!("{p}");
    }
    Err(format!(
        "toasts: {} problem(s). Every on-screen message the app raises is listed in {LIST} with its class: run \
         `python3 tools/toast_sites.py` to add a new site and drop a gone one, then give the new entry its class by hand \
         (the classes are in the file). A failure is said with `toast_error`, `report` or a sticky message, never a plain `toast`",
        problems.len()
    ))
}

/// One entry of the list.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub class: String,
    /// Why a plain toast here may carry text that came from an error (`"mixed"`): the text is a failure on one path
    /// and a result on another, and the failure path says it with `toast_error`. The check follows names, not paths.
    pub mixed: Option<String>,
}

/// The list: key -> entry.
pub fn parse_list(text: &str) -> Result<BTreeMap<String, Entry>, String> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("toasts: {LIST} isn't valid JSON: {e}"))?;
    let sites = v.get("sites").and_then(serde_json::Value::as_array).ok_or_else(|| format!("toasts: {LIST} has no \"sites\" array"))?;
    let mut out = BTreeMap::new();
    for (i, s) in sites.iter().enumerate() {
        let get = |k: &str| s.get(k).and_then(serde_json::Value::as_str).map(str::trim).filter(|x| !x.is_empty());
        let key = get("key").ok_or_else(|| format!("toasts: {LIST}: entry {} has no key", i + 1))?;
        let class = get("class").ok_or_else(|| format!("toasts: {LIST}: \"{key}\" has no class"))?;
        let mixed = get("mixed").map(str::to_string);
        if out.insert(key.to_string(), Entry { class: class.to_string(), mixed }).is_some() {
            return Err(format!("toasts: {LIST}: \"{key}\" is listed twice"));
        }
    }
    Ok(out)
}

/// What is wrong: sites not on the list, entries with no site, entries with no class or the wrong one for an entry
/// point that fixes it, and plain messages that carry an error.
pub fn problems(sites: &[Site], list: &BTreeMap<String, Entry>) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for s in sites {
        seen.insert(s.key.as_str());
        match list.get(&s.key) {
            None => out.push(format!(
                "{}:{}: `{}` in `{}` isn't on the list in {LIST} (key \"{}\"): add it with its class",
                s.file, s.line, s.call, s.function, s.key
            )),
            Some(e) if e.class == "unclassified" => out.push(format!("{LIST}: \"{}\" has no class yet: read the site and give it one", s.key)),
            Some(Entry { class, .. }) => {
                if let Some(auto) = s.auto.as_ref().filter(|a| *a != class) {
                    out.push(format!("{}:{}: `{}` is a \"{auto}\" by itself but {LIST} lists \"{}\" as \"{class}\"", s.file, s.line, s.call, s.key));
                }
            }
        }
        if let Some(name) = s.leak.as_ref().filter(|_| list.get(&s.key).is_none_or(|e| e.mixed.is_none())) {
            out.push(format!(
                "{}:{}: `{}` shows text that came from an error (`{name}`): say a failure with `toast_error`, `report` or a sticky \
                 message, so it stays the error time instead of vanishing (or, when the text is a failure on one path only and the \
                 failure path does say it so, give the entry in {LIST} a \"mixed\" reason)",
                s.file, s.line, s.call
            ));
        }
    }
    for key in list.keys() {
        if !seen.contains(key.as_str()) {
            out.push(format!("{LIST}: \"{key}\" has no site in the source any more: remove the entry"));
        }
    }
    out
}

/// Every site under `crates` and `apps`, in file and line order, with keys.
pub fn survey(root: &Path) -> Result<Vec<Site>, String> {
    let mut found = Vec::new();
    for top in SCAN {
        for path in rust_files(&root.join(top))? {
            let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
            if is_test_file(&rel) {
                continue;
            }
            let text = std::fs::read_to_string(&path).map_err(|e| format!("toasts: can't read {}: {e}", path.display()))?;
            found.extend(sites_in(&rel, &text));
        }
    }
    found.sort_by(|a, b| (&a.file, a.line).cmp(&(&b.file, b.line)));
    number_keys(&mut found);
    Ok(found)
}

fn number_keys(found: &mut [Site]) {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for s in found {
        let k = format!("{}::{}::{}::{}", s.file, s.function, s.call, s.text);
        let n = seen.entry(k.clone()).or_insert(0);
        *n += 1;
        s.key = if *n == 1 { k } else { format!("{k}#{n}") };
    }
}

fn is_test_file(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    (name.starts_with("tests_") && name.ends_with(".rs")) || name == "tests.rs" || name == "headless.rs" || format!("/{rel}").contains("/tests/")
}

fn rust_files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let read = std::fs::read_dir(&d).map_err(|e| format!("toasts: can't read {}: {e}", d.display()))?;
        for entry in read {
            let path = entry.map_err(|e| format!("toasts: can't read {}: {e}", d.display()))?.path();
            if path.is_dir() {
                if !path.file_name().is_some_and(|n| SKIP_DIRS.iter().any(|s| n == *s)) {
                    stack.push(path);
                }
            } else if path.extension().is_some_and(|x| x == "rs") {
                out.push(path);
            }
        }
    }
    out.sort();
    Ok(out)
}

// ---- reading one file ----

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Same length as `src`, with comments blanked and string contents replaced by `x`, so a paren or a keyword inside a
/// string or comment is never taken for code. Strings keep their quotes; their text is read from `src`.
fn mask(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = b.to_vec();
    let n = b.len();
    let blank = |out: &mut [u8], from: usize, to: usize, fill: u8| {
        for k in from..to.min(out.len()) {
            if let Some(slot) = out.get_mut(k).filter(|c| **c != b'\n') {
                *slot = fill;
            }
        }
    };
    let mut i = 0;
    while i < n {
        let c = b.get(i).copied().unwrap_or(0);
        let next = b.get(i + 1).copied().unwrap_or(0);
        if c == b'/' && next == b'/' {
            let j = b.get(i..).and_then(|s| s.iter().position(|&x| x == b'\n')).map_or(n, |p| i + p);
            blank(&mut out, i, j, b' ');
            i = j;
        } else if c == b'/' && next == b'*' {
            let (mut depth, mut j) = (1, i + 2);
            while j < n && depth > 0 {
                match (b.get(j).copied(), b.get(j + 1).copied()) {
                    (Some(b'/'), Some(b'*')) => {
                        depth += 1;
                        j += 2;
                    }
                    (Some(b'*'), Some(b'/')) => {
                        depth -= 1;
                        j += 2;
                    }
                    _ => j += 1,
                }
            }
            blank(&mut out, i, j, b' ');
            i = j;
        } else if c == b'r'
            && (i == 0
                || !b.get(i - 1).is_some_and(|&p| is_ident(p))
                || (b.get(i - 1) == Some(&b'b') && (i == 1 || !b.get(i - 2).is_some_and(|&p| is_ident(p)))))
            && raw_hashes(b, i).is_some()
        {
            let hashes = raw_hashes(b, i).unwrap_or(0);
            let start = i + 1 + hashes + 1;
            let close: Vec<u8> = std::iter::once(b'"').chain(std::iter::repeat_n(b'#', hashes)).collect();
            let end = b.get(start..).and_then(|s| s.windows(close.len()).position(|w| w == close.as_slice())).map_or(n, |p| start + p);
            blank(&mut out, start, end, b'x');
            i = end + 1 + hashes;
        } else if c == b'"' {
            let mut j = i + 1;
            while j < n && b.get(j) != Some(&b'"') {
                j += if b.get(j) == Some(&b'\\') { 2 } else { 1 };
            }
            blank(&mut out, i + 1, j.min(n), b'x');
            i = j + 1;
        } else if c == b'\'' {
            match char_literal_len(src, i) {
                Some(len) => {
                    blank(&mut out, i + 1, i + len - 1, b'x');
                    i += len;
                }
                None => i += 1,
            }
        } else {
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `r"`, `r#"`, …: the number of hashes, or None when `b[i]` doesn't start a raw string.
fn raw_hashes(b: &[u8], i: usize) -> Option<usize> {
    let mut j = i + 1;
    while b.get(j) == Some(&b'#') {
        j += 1;
    }
    (b.get(j) == Some(&b'"')).then_some(j - i - 1)
}

/// The length in bytes of the char literal starting at the quote at `i`, or None for a lifetime.
fn char_literal_len(src: &str, i: usize) -> Option<usize> {
    let rest = src.get(i + 1..)?;
    let mut chars = rest.chars();
    let first = chars.next()?;
    if first == '\\' {
        let esc = chars.next().filter(|c| *c != '\n')?;
        let mut len = 1 + 1 + esc.len_utf8();
        for c in chars.take(9) {
            if c == '\'' {
                return Some(len + 1);
            }
            if c == '\n' {
                return None;
            }
            len += c.len_utf8();
        }
        None
    } else if first != '\'' && chars.next() == Some('\'') {
        Some(1 + first.len_utf8() + 1)
    } else {
        None
    }
}

/// `start` is just past the opening paren. Returns the argument spans and the index past the closing paren.
fn split_args(m: &[u8], start: usize) -> (Vec<(usize, usize)>, usize) {
    let (mut depth, mut i, mut a, mut spans) = (1, start, start, Vec::new());
    while i < m.len() && depth > 0 {
        match m.get(i).copied().unwrap_or(0) {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth -= 1;
                if depth == 0 {
                    if !is_blank(m, a, i) {
                        spans.push((a, i));
                    }
                    break;
                }
            }
            b',' if depth == 1 => {
                spans.push((a, i));
                a = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    (spans, i + 1)
}

fn is_blank(m: &[u8], a: usize, b: usize) -> bool {
    m.get(a..b).is_none_or(|s| s.iter().all(u8::is_ascii_whitespace))
}

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The first string literal in `src[a..b]`, its whitespace collapsed.
fn first_literal(src: &str, a: usize, b: usize) -> Option<String> {
    let s = src.get(a..b)?;
    let open = s.find('"')?;
    let bytes = s.as_bytes();
    let mut j = open + 1;
    while j < bytes.len() && bytes.get(j) != Some(&b'"') {
        j += if bytes.get(j) == Some(&b'\\') { 2 } else { 1 };
    }
    (j < bytes.len()).then(|| collapse(s.get(open + 1..j).unwrap_or_default()))
}

fn expr_label(src: &str, a: usize, b: usize) -> String {
    let c = collapse(src.get(a..b).unwrap_or_default());
    format!("<{}>", c.chars().take(60).collect::<String>())
}

/// Where a trailing `#[cfg(test)] mod` begins: the rest of the file is test code.
fn test_cut(src: &str) -> usize {
    let mut from = 0;
    while let Some(p) = src.get(from..).and_then(|s| s.find("#[cfg(test)]")) {
        let at = from + p;
        let mut rest = src.get(at + "#[cfg(test)]".len()..).unwrap_or_default().trim_start();
        while rest.starts_with("#[") {
            let Some(close) = rest.find(']') else { break };
            rest = rest.get(close + 1..).unwrap_or_default().trim_start();
        }
        let rest = rest.strip_prefix("pub").map_or(rest, str::trim_start);
        if rest.strip_prefix("mod").is_some_and(|r| r.starts_with(char::is_whitespace)) {
            return at;
        }
        from = at + 1;
    }
    src.len()
}

/// Each `fn name` (position of the `fn`, the name).
fn functions(m: &str) -> Vec<(usize, String)> {
    let b = m.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(p) = m.get(i..).and_then(|s| s.find("fn")) {
        let at = i + p;
        i = at + 2;
        if at > 0 && b.get(at - 1).is_some_and(|&c| is_ident(c)) {
            continue;
        }
        let after = m.get(at + 2..).unwrap_or_default();
        let trimmed = after.trim_start();
        if trimmed.len() == after.len() {
            continue;
        }
        let len = trimmed.bytes().take_while(|&c| is_ident(c)).count();
        let name = trimmed.get(..len).unwrap_or_default();
        if name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
            out.push((at, name.to_string()));
        }
    }
    out
}

fn mentions(arg: &str, words: &[&str]) -> bool {
    words.iter().any(|w| words_of(arg).any(|x| x == *w))
}

fn words_of(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).filter(|w| !w.is_empty())
}

/// The sites in one file (`rel` is its path from the repo root).
pub fn sites_in(rel: &str, full: &str) -> Vec<Site> {
    let src = full.get(..test_cut(full)).unwrap_or(full);
    let masked = mask(src);
    let m = masked.as_bytes();
    let fns = functions(&masked);
    let enclosing = |pos: usize| fns.iter().take_while(|(p, _)| *p <= pos).last();
    let line = |pos: usize| src.as_bytes().iter().take(pos).filter(|&&c| c == b'\n').count() + 1;
    let slice = |a: usize, b: usize| masked.get(a..b).unwrap_or_default();
    let mut out: Vec<(usize, Site)> = Vec::new();
    let mut push = |pos: usize, call: &str, text: String, auto: Option<String>, leak: Option<String>| {
        let function = enclosing(pos).map_or("<module>".to_string(), |(_, n)| n.clone());
        out.push((pos, Site { file: rel.to_string(), line: line(pos), function, call: call.to_string(), text, auto, leak, key: String::new() }));
    };
    // what leaks: the text argument of a plain message names something that came from an error
    let leak_in = |pos: usize, span: Option<&(usize, usize)>| -> Option<String> {
        let (a, b) = *span?;
        let from = enclosing(pos).map_or(0, |(p, _)| *p);
        let spans = error_spans(src, &masked, from, pos);
        let arg = slice(a, b);
        if arg.contains("unwrap_err") || arg.contains(".err()") {
            return Some("unwrap_err".to_string());
        }
        words_of(arg)
            .map(str::to_string)
            .chain(inline_captures(src.get(a..b).unwrap_or_default()))
            .find(|w| matches!(w.as_str(), "e" | "err" | "error") || tainted_at(&spans, w, pos))
    };

    // Toast::new / Toast::sticky
    let mut i = 0;
    while let Some(p) = masked.get(i..).and_then(|s| s.find("Toast")) {
        let at = i + p;
        i = at + 5;
        if at > 0 && m.get(at - 1).is_some_and(|&c| is_ident(c)) {
            continue;
        }
        let Some((kind, open)) = ctor_at(&masked, at + 5) else { continue };
        let (spans, _) = split_args(m, open);
        let (call, mut auto) = if kind == "sticky" { ("Toast::sticky", Some("sticky".to_string())) } else { ("Toast::new", None) };
        let kind_arg = spans.first().map(|&(a, b)| slice(a, b)).unwrap_or_default();
        if kind == "new" && kind_arg.contains("Error") {
            auto = Some("failure".to_string());
        }
        let text_span = spans.get(1);
        let text = match text_span {
            Some(&(a, b)) => first_literal(src, a, b).unwrap_or_else(|| expr_label(src, a, b)),
            None => "<?>".to_string(),
        };
        let plain = kind == "new" && auto.is_none() && mentions(kind_arg, &["Message"]);
        let leak = if plain { leak_in(at, text_span) } else { None };
        push(at, call, text, auto, leak);
    }

    // the context-taking entry points
    let mut i = 0;
    while i < m.len() {
        if !m.get(i).is_some_and(|&c| c.is_ascii_alphabetic() || c == b'_') || (i > 0 && m.get(i - 1).is_some_and(|&c| is_ident(c))) {
            i += 1;
            continue;
        }
        let len = m.get(i..).map_or(0, |s| s.iter().take_while(|&&c| is_ident(c)).count());
        let name = slice(i, i + len);
        let start = i;
        i += len;
        let Some(&(_, idx, fixed)) = CALLS.iter().find(|(n, _, _)| *n == name) else { continue };
        let mut open = i;
        while m.get(open).is_some_and(u8::is_ascii_whitespace) {
            open += 1;
        }
        if m.get(open) != Some(&b'(') {
            continue;
        }
        // a definition, not a call
        let before = slice(0, start).trim_end();
        if before.ends_with("fn") && !before.get(..before.len() - 2).and_then(|s| s.bytes().next_back()).is_some_and(is_ident) {
            continue;
        }
        let (spans, _) = split_args(m, open + 1);
        let first = spans.first().map(|&(a, b)| slice(a, b).trim()).unwrap_or_default();
        // the entry points take the egui context first; `report(key)` on the eye strip and the like are not ours
        if name != "show_toast" && name != "clear_toast" && !(mentions(first, &["ctx", "context", "c"]) || first.contains("egui_ctx")) {
            continue;
        }
        if name == "show_toast" && first.contains("Toast") && ctor_at(first, first.find("Toast").map_or(0, |p| p + 5)).is_some() {
            continue; // counted at its constructor
        }
        let mut auto = fixed.map(str::to_string);
        let kind_arg = spans.get(1).map(|&(a, b)| slice(a, b)).unwrap_or_default();
        if name == "toast_as" && kind_arg.contains("Error") {
            auto = Some("failure".to_string());
        }
        let text_span = spans.get(idx);
        let text = match text_span {
            Some(&(a, b)) if name == "report" => expr_label(src, a, b),
            Some(&(a, b)) => first_literal(src, a, b).unwrap_or_else(|| expr_label(src, a, b)),
            None => "<?>".to_string(),
        };
        let plain = name == "toast"
            || name == "show_toast"
            || name == "toast_with_action"
            || (name == "toast_as" && auto.is_none() && mentions(kind_arg, &["Message"]));
        let leak = if plain && name != "show_toast" { leak_in(start, text_span) } else { None };
        push(start, name, text, auto, leak);
    }
    out.sort_by_key(|(p, _)| *p);
    out.into_iter().map(|(_, s)| s).collect()
}

/// `::new(` / `::sticky(` after `Toast` (whitespace allowed): the constructor and the index just past its paren.
fn ctor_at(m: &str, from: usize) -> Option<(&'static str, usize)> {
    let rest = m.get(from..)?;
    let r = rest.trim_start().strip_prefix("::")?.trim_start();
    let kind = if r.starts_with("new") {
        "new"
    } else if r.starts_with("sticky") {
        "sticky"
    } else {
        return None;
    };
    let r = r.get(kind.len()..)?;
    let open = r.trim_start().strip_prefix('(')?;
    Some((kind, m.len() - open.len()))
}

/// `{name}` and `{name:…}` in a format string: the names it reads.
fn inline_captures(lit: &str) -> Vec<String> {
    let b = lit.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b.get(i) == Some(&b'{') {
            if b.get(i + 1) == Some(&b'{') {
                i += 2;
                continue;
            }
            let len = b.get(i + 1..).map_or(0, |s| s.iter().take_while(|&&c| is_ident(c)).count());
            if len > 0 && matches!(b.get(i + 1 + len), Some(b'}' | b':')) {
                out.push(lit.get(i + 1..i + 1 + len).unwrap_or_default().to_string());
            }
        }
        i += 1;
    }
    out
}

/// Where a name holds something that came from an error (or, `false`, is a fresh value again): from `start` to `end`.
struct Span {
    name: String,
    start: usize,
    end: usize,
    tainted: bool,
    /// Whether a `let` built on this binding carries the error in its value (an arm that returns or breaks doesn't).
    value: bool,
}

/// Whether `name` holds something that came from an error at `pos`: the innermost (latest) binding in sight decides.
fn tainted_at(spans: &[Span], name: &str, pos: usize) -> bool {
    spans.iter().filter(|s| s.name == name && s.start <= pos && pos < s.end).max_by_key(|s| s.start).is_some_and(|s| s.tainted)
}

/// The end of the block that contains `pos` (the unmatched closing brace), or the end of the text.
fn block_end(m: &[u8], pos: usize) -> usize {
    let mut depth = 0i32;
    for (k, &c) in m.iter().enumerate().skip(pos) {
        match c {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth < 0 {
                    return k;
                }
            }
            _ => {}
        }
    }
    m.len()
}

/// What holds an error in `masked[from..to]`, whatever it is called: what `Err(x)` or a `map_err(|x| …)` closure
/// binds (for as long as the binding is in scope), and each `let` that builds on one of them
/// (`let msg = format!("…{x}")`). A later `let` of the same name from something else makes it fresh again.
fn error_spans(src: &str, masked: &str, from: usize, to: usize) -> Vec<Span> {
    let m = masked.as_bytes();
    let region = masked.get(..to).unwrap_or(masked);
    let single = |s: &str| {
        let s = s.trim().trim_start_matches('&').trim();
        let s = s.strip_prefix("ref ").map_or(s, str::trim).strip_prefix("mut ").map_or(s, str::trim);
        (!s.is_empty() && s != "_" && s.bytes().all(is_ident) && s.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')).then(|| s.to_string())
    };
    let mut spans = Vec::new();
    // Err(x)
    let mut i = from;
    while let Some(p) = region.get(i..).and_then(|s| s.find("Err")) {
        let at = i + p;
        i = at + 3;
        if at > 0 && m.get(at - 1).is_some_and(|&c| is_ident(c)) {
            continue;
        }
        let Some(open) = region.get(at + 3..).and_then(|r| r.trim_start().strip_prefix('(')).map(|r| region.len() - r.len()) else { continue };
        let (args, close) = split_args(m, open);
        if let [(a, b)] = args.as_slice()
            && let Some(name) = single(region.get(*a..*b).unwrap_or_default())
        {
            // `Err(x) => arm`: x lives in the arm; otherwise (`if let Err(x) = r {`) in the enclosing block
            let after = region.get(close..).unwrap_or_default();
            let (end, value) = match after.trim_start().strip_prefix("=>") {
                Some(arm) => {
                    let body = region.len() - arm.len();
                    let end = arm_end(m, body).min(block_end(m, at));
                    let arm = region.get(body..end).unwrap_or_default();
                    let diverges = words_of(arm).any(|w| matches!(w, "return" | "continue" | "break"));
                    (end, !diverges)
                }
                None => (block_end(m, at), true),
            };
            spans.push(Span { name, start: close, end, tainted: true, value });
        }
    }
    // map_err(|x| …) and the like: x is the error inside the call
    for opener in ["map_err", "unwrap_or_else", "or_else", "inspect_err"] {
        let mut i = from;
        while let Some(p) = region.get(i..).and_then(|s| s.find(opener)) {
            let at = i + p;
            i = at + opener.len();
            let rest = region.get(at + opener.len()..).unwrap_or_default().trim_start();
            let Some(rest) = rest.strip_prefix('(') else { continue };
            let open = region.len() - rest.len();
            let rest = rest.trim_start();
            let rest = rest.strip_prefix("move").map_or(rest, str::trim_start);
            let Some(rest) = rest.strip_prefix('|') else { continue };
            if let Some(name) = rest.find('|').and_then(|c| single(rest.get(..c).unwrap_or_default())) {
                let (_, close) = split_args(m, open);
                spans.push(Span { name, start: region.len() - rest.len(), end: close, tainted: true, value: true });
            }
        }
    }
    // let x = …tainted…;  (in source order, so one built on another is seen)
    let mut i = from;
    while let Some(p) = region.get(i..).and_then(|s| s.find("let")) {
        let at = i + p;
        i = at + 3;
        if (at > 0 && m.get(at - 1).is_some_and(|&c| is_ident(c))) || !m.get(at + 3).is_some_and(u8::is_ascii_whitespace) {
            continue;
        }
        let rest = region.get(at + 3..).unwrap_or_default().trim_start();
        let rest = rest.strip_prefix("mut ").map_or(rest, str::trim_start);
        let len = rest.bytes().take_while(|&c| is_ident(c)).count();
        let name = rest.get(..len).unwrap_or_default();
        let after = rest.get(len..).unwrap_or_default().trim_start();
        let Some(eq) = after.find('=').filter(|_| (after.starts_with('=') && !after.starts_with("==")) || after.starts_with(':')) else { continue };
        let Some(name) = single(name) else { continue };
        let rhs_start = region.len() - after.len() + eq + 1;
        let rhs_end = statement_end(m, rhs_start).min(region.len());
        let rhs = region.get(rhs_start..rhs_end).unwrap_or_default();
        let lits = src.get(rhs_start..rhs_end).unwrap_or_default();
        let hit = words_of(rhs).map(str::to_string).chain(inline_captures(lits)).any(|w| {
            // bound by the statement itself (a `map_err` closure) or already holding an error
            w != name
                && (tainted_at(&spans, &w, at) || spans.iter().any(|b| b.tainted && b.value && b.name == w && b.start >= at && b.start < rhs_end))
        }) || rhs.contains("unwrap_err")
            || rhs.contains(".err()");
        // `…?` hands the error on and keeps the value
        let hit = hit && !rhs.trim_end().ends_with('?');
        spans.push(Span { name, start: rhs_end, end: block_end(m, at), tainted: hit, value: true });
    }
    spans
}

/// The end of the match arm whose body starts at `from`: its block's close, else the `,` or `;` after it.
fn arm_end(b: &[u8], from: usize) -> usize {
    let start = from + b.get(from..).map_or(0, |s| s.iter().take_while(|c| c.is_ascii_whitespace()).count());
    let mut depth = 0i32;
    for (k, &c) in b.iter().enumerate().skip(start) {
        match c {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth -= 1;
                if depth < 0 {
                    return k;
                }
                if depth == 0 && c == b'}' && b.get(start) == Some(&b'{') {
                    return k + 1;
                }
            }
            b',' | b';' if depth == 0 => return k,
            _ => {}
        }
    }
    b.len()
}

/// The `;` that ends the statement starting at `from` (at depth 0), or the end.
fn statement_end(b: &[u8], from: usize) -> usize {
    let mut depth = 0i32;
    for (k, &c) in b.iter().enumerate().skip(from) {
        match c {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth -= 1;
                if depth < 0 {
                    return k;
                }
            }
            b';' if depth == 0 => return k,
            _ => {}
        }
    }
    b.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "crates/ui-egui/src/a.rs";

    fn list(sites: &[Site], class: &str) -> BTreeMap<String, Entry> {
        let mut sites = sites.to_vec();
        number_keys(&mut sites);
        sites.iter().map(|s| (s.key.clone(), Entry { class: s.auto.clone().unwrap_or_else(|| class.to_string()), mixed: None })).collect()
    }

    fn found(src: &str) -> Vec<Site> {
        let mut s = sites_in(FILE, src);
        number_keys(&mut s);
        s
    }

    #[test]
    fn a_listed_site_passes() {
        let sites = found("fn save(app: &mut A, ctx: &Context) {\n    app.toast(ctx, \"Saved\");\n    app.toast_error(ctx, \"Couldn't save\");\n}\n");
        assert_eq!(sites.len(), 2, "{sites:?}");
        assert_eq!(sites[0].key, "crates/ui-egui/src/a.rs::save::toast::Saved");
        assert_eq!((sites[1].auto.as_deref(), sites[1].line), (Some("failure"), 3));
        assert!(problems(&sites, &list(&sites, "result")).is_empty());
    }

    #[test]
    fn an_unlisted_site_is_named_by_file_and_line() {
        let sites = found("fn save(app: &mut A, ctx: &Context) {\n\n    app.toast(ctx, \"Saved\");\n}\n");
        let p = problems(&sites, &BTreeMap::new());
        assert!(p.len() == 1 && p[0].starts_with("crates/ui-egui/src/a.rs:3:") && p[0].contains("isn't on the list"), "{p:?}");
    }

    #[test]
    fn a_stale_entry_is_a_problem() {
        let sites = found("fn save(app: &mut A, ctx: &Context) { app.toast(ctx, \"Saved\"); }\n");
        let mut l = list(&sites, "result");
        l.insert("crates/ui-egui/src/a.rs::gone::toast::Gone".into(), Entry { class: "result".into(), mixed: None });
        let p = problems(&sites, &l);
        assert!(p.len() == 1 && p[0].contains("::gone::toast::Gone") && p[0].contains("remove the entry"), "{p:?}");
    }

    #[test]
    fn an_unclassified_entry_and_a_wrong_auto_class_are_problems() {
        let sites = found("fn f(app: &mut A, ctx: &Context) { app.toast(ctx, \"Hi\"); app.toast_error(ctx, \"Bad\"); }\n");
        let mut l = list(&sites, "unclassified");
        l.insert("crates/ui-egui/src/a.rs::f::toast_error::Bad".into(), Entry { class: "result".into(), mixed: None });
        let p = problems(&sites, &l);
        assert!(p.iter().any(|x| x.contains("no class yet")) && p.iter().any(|x| x.contains("is a \"failure\" by itself")), "{p:?}");
    }

    #[test]
    fn a_failure_in_a_plain_toast_is_found_whatever_its_variable_is_called() {
        let src = "fn go(app: &mut A, ctx: &Context, r: Result<(), String>) {\n    if let Err(problem) = r {\n        app.toast(ctx, format!(\"Failed: {problem}\"));\n    }\n}\n";
        let sites = found(src);
        assert_eq!(sites[0].leak.as_deref(), Some("problem"), "{sites:?}");
        let p = problems(&sites, &list(&sites, "result"));
        assert!(p.len() == 1 && p[0].contains("a.rs:3:") && p[0].contains("`problem`") && p[0].contains("toast_error"), "{p:?}");
    }

    #[test]
    fn a_failure_built_into_a_message_toast_directly_is_found() {
        let src = "fn go(ctx: &Context, run: R) {\n    let text = run().map_err(|why| format!(\"No: {why}\"));\n    let shown = text.unwrap_or_default();\n    let msg = format!(\"{}\", shown);\n    show_toast(Toast::new(ToastKind::Message, msg));\n}\n";
        let sites = found(src);
        assert_eq!(sites.len(), 1, "{sites:?}");
        assert_eq!((sites[0].call.as_str(), sites[0].leak.as_deref()), ("Toast::new", Some("msg")), "{sites:?}");
    }

    #[test]
    fn a_listed_reason_lets_a_mixed_message_through_and_a_question_mark_keeps_the_value() {
        let src = "fn go(app: &mut A, ctx: &Context, r: Result<String, String>, failed: bool) {\n    let ok = run().map_err(|why| why.to_string())?;\n    app.toast(ctx, ok);\n    let msg = match r { Ok(m) => m, Err(e) => e };\n    if failed { app.toast_error(ctx, msg.clone()); } else { app.toast(ctx, msg); }\n}\n";
        let sites = found(src);
        let leaks: Vec<_> = sites.iter().map(|s| (s.line, s.leak.clone())).collect();
        assert_eq!(leaks, vec![(3, None), (5, None), (5, Some("msg".to_string()))], "{sites:?}");
        let mut l = list(&sites, "result");
        assert_eq!(problems(&sites, &l).len(), 1);
        let key = sites[2].key.clone();
        l.insert(key, Entry { class: "result".into(), mixed: Some("failed is said with toast_error".into()) });
        assert!(problems(&sites, &l).is_empty());
    }

    #[test]
    fn an_error_taken_in_the_argument_or_shown_with_a_button_is_found() {
        let src = "fn go(app: &mut A, ctx: &Context, r: Result<u8, String>) {\n    app.toast(ctx, r.clone().unwrap_err());\n    if let Err(why) = r { app.toast_with_action(ctx, why, \"Undo\", \"edit.undo\", json!({})); }\n    let raw = br\"\\\"; app.toast(ctx, \"after\");\n}\n";
        let sites = found(src);
        let leaks: Vec<_> = sites.iter().map(|s| (s.line, s.leak.clone())).collect();
        assert_eq!(leaks, vec![(2, Some("unwrap_err".to_string())), (3, Some("why".to_string())), (4, None)], "{sites:?}");
    }

    #[test]
    fn errors_said_the_right_way_and_plain_text_are_not_flagged() {
        let src = "fn go(app: &mut A, ctx: &Context, r: Result<u8, String>) {\n    match r {\n        Ok(n) => app.toast(ctx, format!(\"{n} done\")),\n        Err(problem) => app.toast_error(ctx, problem),\n    }\n    show_toast(Toast::new(ToastKind::Error, \"x\"));\n    show_toast(Toast::sticky(ToastKind::Error, \"y\"));\n}\n";
        let sites = found(src);
        assert_eq!(sites.len(), 4, "{sites:?}");
        assert!(sites.iter().all(|s| s.leak.is_none()), "{sites:?}");
    }

    #[test]
    fn test_code_comments_and_strings_are_not_sites() {
        let src = "// app.toast(ctx, \"in a comment\");\nfn f() { let s = \"app.toast(ctx, 1)\"; let c = '\"'; }\n#[cfg(test)]\nmod tests { fn t(app: A, ctx: C) { app.toast(ctx, \"t\"); } }\n";
        assert!(found(src).is_empty());
        assert!(is_test_file("crates/ui-egui/src/tests_osd.rs") && is_test_file("crates/x/tests/it.rs") && !is_test_file("crates/x/src/menus.rs"));
    }

    #[test]
    fn a_same_text_repeats_with_a_number() {
        let sites = found("fn f(a: A, ctx: C) { a.toast(ctx, \"Hi\"); a.toast(ctx, \"Hi\"); }\n");
        assert_eq!(sites[1].key, format!("{}#2", sites[0].key));
    }

    #[test]
    fn a_bad_list_is_an_error_not_a_panic() {
        for (text, says) in [
            ("not json", "isn't valid JSON"),
            ("{}", "no \"sites\" array"),
            (r#"{"sites": [{"class": "result"}]}"#, "has no key"),
            (r#"{"sites": [{"key": "k"}]}"#, "has no class"),
            (r#"{"sites": [{"key": "k", "class": "a"}, {"key": "k", "class": "b"}]}"#, "listed twice"),
        ] {
            let e = parse_list(text).expect_err(text);
            assert!(e.contains(says), "{text}: {e}");
        }
    }

    /// The list in the repo matches the source (what the `ci` step checks).
    #[test]
    fn the_repos_list_matches_the_source() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        check(&root).unwrap();
    }
}
