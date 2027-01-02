//! The source scan behind the translation checks: which texts the app looks up in its catalogs. Two builds compile
//! this file: the UI's tests (`i18n_scan.rs`) and `cargo xtask i18n --check`, which must not build the UI, so it uses
//! the standard library alone.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub struct Source {
    pub file: String,
    pub code: String,
}

/// The UI's own sources, each file named by its path in `crates/ui-egui/src`. `repo` is the workspace folder.
pub fn ui_sources(repo: &Path) -> Result<Vec<Source>, String> {
    sources_in(&repo.join("crates/ui-egui/src"))
}

/// The sources of every other crate, each file named `<crate>/<path in its src>`: they translate nothing themselves,
/// but hand the UI texts that it does.
pub fn other_crates(repo: &Path) -> Result<Vec<Source>, String> {
    let mut out = Vec::new();
    for (dir, is_dir) in entries(&repo.join("crates"))? {
        let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
        // the test kits' own rows are never on a person's screen
        if is_dir && name != "ui-egui" && name != "testkit" && name != "fuzzkit" && dir.join("src").is_dir() {
            out.extend(sources_in(&dir.join("src"))?.into_iter().map(|s| Source { file: format!("{name}/{}", s.file), code: s.code }));
        }
    }
    // the app's own launcher also hands the UI notices to show
    out.extend(sources_in(&repo.join("apps/app/src"))?.into_iter().map(|s| Source { file: format!("app/{}", s.file), code: s.code }));
    Ok(out)
}

/// The entries of `dir` and whether each is a folder. A link to a folder is not one, so a loop of links ends.
fn entries(dir: &Path) -> Result<Vec<(PathBuf, bool)>, String> {
    let failed = |e: std::io::Error| format!("{}: {e}", dir.display());
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        out.push((entry.path(), entry.file_type().map_err(failed)?.is_dir()));
    }
    out.sort();
    Ok(out)
}

fn sources_in(root: &Path) -> Result<Vec<Source>, String> {
    let mut files: Vec<PathBuf> = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for (path, is_dir) in entries(&dir)? {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
            if is_dir {
                if name != "tests" {
                    dirs.push(path);
                }
            } else if name.ends_with(".rs")
                && !name.starts_with("tests_")
                && !matches!(name.as_str(), "tests.rs" | "i18n_scan.rs" | "i18n_scan_core.rs")
            {
                files.push(path);
            }
        }
    }
    files.sort();
    files
        .into_iter()
        .map(|path| {
            let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?.replace("\r\n", "\n");
            let code = text.split("#[cfg(test)]\nmod tests {").next().unwrap_or_default().to_string();
            let file = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
            Ok(Source { file, code })
        })
        .collect()
}

pub fn literal(s: &str) -> Option<(String, usize)> {
    let mut out = String::new();
    let mut chars = s.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some((out, i + 1)),
            '\\' => match chars.next()?.1 {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '\'' => out.push('\''),
                'u' => {
                    let rest = &s[i + 2..];
                    let end = rest.find('}')?;
                    let code = u32::from_str_radix(rest.get(1..end)?, 16).ok()?;
                    out.push(char::from_u32(code)?);
                    for _ in 0..=end {
                        chars.next();
                    }
                }
                '\n' => {
                    while chars.clone().next().is_some_and(|(_, c)| c.is_whitespace()) {
                        chars.next();
                    }
                }
                _ => return None,
            },
            c => out.push(c),
        }
    }
    None
}

pub fn args(s: &str) -> Vec<&str> {
    let bytes = s.as_bytes();
    let (mut depth, mut start, mut i) = (0usize, 0usize, 0usize);
    let mut out = Vec::new();
    while i < bytes.len() {
        match bytes[i] {
            b'"' => match literal(&s[i + 1..]) {
                Some((_, len)) => i += len,
                None => {
                    let mut j = i + 1;
                    while j < bytes.len() && bytes[j] != b'"' {
                        j += if bytes[j] == b'\\' { 2 } else { 1 };
                    }
                    i = j;
                }
            },

            b'\'' if bytes.get(i + 2) == Some(&b'\'') => i += 2,
            b'\'' if bytes.get(i + 1) == Some(&b'\\') => {
                while i + 1 < bytes.len() && bytes[i + 1] != b'\'' {
                    i += 1;
                }
                i += 1;
            }
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' if depth == 0 => {
                out.push(&s[start..i]);
                return out;
            }
            b')' | b']' | b'}' => depth -= 1,
            b',' if depth == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out
}

pub fn literal_arg(arg: &str) -> Option<String> {
    let arg = arg.trim();
    let arg = arg.strip_prefix("Some(").and_then(|a| a.strip_suffix(')')).unwrap_or(arg).trim();
    let arg = arg.strip_prefix('&').unwrap_or(arg);
    let (text, len) = literal(arg.strip_prefix('"')?)?;
    (len + 1 == arg.len()).then_some(text)
}

pub fn literal_args(arg: &str) -> Vec<String> {
    if let Some(text) = literal_arg(arg) {
        return vec![text];
    }
    if !arg.trim_start().starts_with("if ") {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (at, _) in arg.match_indices('{') {
        // a branch that is one literal, which may hold braces of its own ("{n} photos")
        let rest = arg[at + 1..].trim_start();
        if let Some(body) = rest.strip_prefix('"')
            && let Some((text, len)) = literal(body)
            && body.get(len..).is_some_and(|after| after.trim_start().starts_with('}'))
        {
            out.push(text);
        }
    }
    out
}

#[derive(Clone, Debug)]
struct Helper {
    name: String,
    file: String,
    public: bool,

    arg: usize,
    method: bool,
}

fn helpers(sources: &[Source]) -> Vec<Helper> {
    let mut out = macro_helpers(sources);
    for source in sources {
        let code = &source.code;
        let mut rest = 0;
        while let Some(at) = code[rest..].find("fn ") {
            let at = rest + at;
            rest = at + 3;

            if code[..at].chars().last().is_some_and(|c| c.is_alphanumeric() || c == '_') {
                continue;
            }
            let after = &code[at + 3..];
            let name: String = after.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
            let Some(open) = after.find('(') else { continue };
            if name.is_empty() || after[name.len()..open].contains(['{', ';']) {
                continue;
            }
            let params = args(&after[open + 1..]);
            let public = code[..at].rsplit('\n').next().is_some_and(|line| line.trim_start().starts_with("pub"));
            let method = params.first().is_some_and(|p| p.contains("self"));

            let body_start = at + 3 + open;
            let body = code.get(body_start..(body_start + 4000).min(code.len())).unwrap_or_default();
            let body = body
                .get(1..)
                .and_then(|b| b.find("\nfn ").or_else(|| b.find("\n    fn ")).or_else(|| b.find("\npub")).map(|end| &b[..end]))
                .unwrap_or(body);
            for (i, param) in params.iter().enumerate() {
                let Some((pname, ty)) = param.split_once(':') else { continue };
                let (pname, ty) = (pname.trim().trim_start_matches("mut ").trim(), ty.trim());
                if !(ty.ends_with("str") || ty.starts_with("Option<&") || ty.starts_with("impl Into<String>")) {
                    continue;
                }
                let calls_tr = body.match_indices("tr(").any(|(j, _)| {
                    let before_ok = !body[..j].chars().last().is_some_and(|c| c.is_alphanumeric() || c == '_');

                    let arg = body[j + 3..].trim_start().trim_start_matches('&');
                    before_ok && arg.starts_with(pname) && !arg[pname.len()..].starts_with(|c: char| c.is_alphanumeric() || c == '_')
                });
                if calls_tr {
                    let arg = if method { i.saturating_sub(1) } else { i };
                    out.push(Helper { name: name.clone(), file: source.file.clone(), public, arg, method });
                }
            }
        }
    }
    out
}

fn macro_helpers(sources: &[Source]) -> Vec<Helper> {
    let mut out = Vec::new();
    for source in sources {
        let code = &source.code;
        for (at, _) in code.match_indices("macro_rules!") {
            let after = code[at + "macro_rules!".len()..].trim_start();
            let name: String = after.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();

            let Some(open) = after.find('(') else { continue };
            let matcher = args(&after[open + 1..]).join(",");
            let rest = &after[open + 1 + matcher.len()..];
            let Some(arrow) = rest.find("=>") else { continue };
            let Some(body_open) = rest[arrow..].find(['{', '(', '[']) else { continue };
            let body = args(&rest[arrow + body_open + 1..]).join(",");

            let mut fragments = Vec::new();
            let mut depth = 0usize;
            for (i, c) in matcher.char_indices() {
                match c {
                    '(' | '[' | '{' => depth += 1,
                    ')' | ']' | '}' => depth = depth.saturating_sub(1),
                    '$' if depth == 0 => {
                        let fragment: String = matcher[i + 1..].chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                        if !fragment.is_empty() {
                            fragments.push(fragment);
                        }
                    }
                    _ => {}
                }
            }
            for (arg, fragment) in fragments.iter().enumerate() {
                let calls_tr = body.match_indices("tr(").any(|(j, _)| {
                    let before_ok = !body[..j].chars().last().is_some_and(|c| c.is_alphanumeric() || c == '_');
                    let passed = body[j + 3..].trim_start().trim_start_matches('&');
                    before_ok
                        && passed
                            .strip_prefix('$')
                            .and_then(|p| p.strip_prefix(fragment.as_str()))
                            .is_some_and(|tail| !tail.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
                });
                if !name.is_empty() && calls_tr {
                    out.push(Helper { name: format!("{name}!"), file: source.file.clone(), public: false, arg, method: false });
                }
            }
        }
    }
    out
}

pub fn module_of(file: &str) -> Vec<String> {
    let mut parts: Vec<String> = file.trim_end_matches(".rs").split('/').map(str::to_string).collect();
    if matches!(parts.last().map(String::as_str), Some("mod" | "lib")) {
        parts.pop();
    }
    parts
}

fn resolve<'h>(helpers: &'h [Helper], source: &Source, name: &str, at: usize) -> Vec<&'h Helper> {
    let before = &source.code[..at];
    let named = helpers.iter().filter(|h| h.name == name && (h.public || h.file == source.file));
    if before.ends_with('.') {
        return named.filter(|h| h.method).collect();
    }
    if before.ends_with("::") {
        let path: Vec<&str> = before
            .trim_end_matches("::")
            .rsplit(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':'))
            .next()
            .unwrap_or_default()
            .split("::")
            .collect();
        let mut module = module_of(&source.file);
        let mut segments = path.iter();
        let target: Vec<String> = match path.first().copied() {
            Some("crate") => {
                segments.next();
                segments.map(|s| s.to_string()).collect()
            }
            Some("super") | Some("self") => {
                for s in segments.by_ref() {
                    match *s {
                        "super" => {
                            module.pop();
                        }
                        "self" => {}
                        other => module.push(other.to_string()),
                    }
                }
                module
            }

            _ => return named.filter(|h| !h.method && module_of(&h.file).last().map(String::as_str) == path.last().copied()).collect(),
        };
        return named.filter(|h| !h.method && module_of(&h.file) == target).collect();
    }
    named
        .filter(|h| {
            !h.method
                && (h.file == source.file
                    || source.code.lines().any(|line| {
                        line.trim_start().starts_with("use ")
                            && line.contains(name)
                            && module_of(&h.file).last().is_some_and(|m| line.contains(m.as_str()))
                    }))
        })
        .collect()
}

/// Whether a literal given to a message helper is an id, a path or a file name (`view.photoGrid`, `a/b`, `x:y`) rather
/// than a word shown to people. One word with a closing colon or full stop ("WB:", "Done.") is a label, not an id.
pub fn looks_like_an_id(text: &str) -> bool {
    !text.contains(char::is_whitespace) && text.trim_end_matches([':', '.']).contains(['.', '/', ':'])
}

/// Every text `ui` hands to `tr` or a helper that translates, and every one `ui` and `others` keep for later, with
/// the files it is in.
pub fn translated_texts(ui: &[Source], others: &[Source]) -> BTreeMap<String, BTreeSet<String>> {
    let helpers = helpers(ui);
    let mut found: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut add = |arg: &str, file: &str| {
        for text in literal_args(arg) {
            let sample = looks_like_an_id(&text);
            if text.chars().any(char::is_alphabetic) && !sample {
                found.entry(text).or_default().insert(file.to_string());
            }
        }
    };
    for (text, file) in kept_texts(ui).into_iter().chain(kept_texts(others)) {
        add(&format!("{text:?}"), &file);
    }
    // the app's launcher is the one other place that calls `tr` itself
    let app = others.iter().filter(|source| source.file.starts_with("app/"));
    for source in app {
        for (at, _) in source.code.match_indices('(') {
            let before = &source.code[..at];
            if (ends_with_call(before, "tr") || before.ends_with("tr_format!"))
                && let Some(arg) = args(&source.code[at + 1..]).first()
            {
                add(arg, &source.file);
            }
        }
    }
    for source in ui {
        let code = &source.code;
        for (at, _) in code.match_indices('(') {
            let before = &code[..at];
            let name: String = {
                let rev: String = before.chars().rev().take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '!').collect();
                rev.chars().rev().collect()
            };
            if name.is_empty() {
                continue;
            }
            let head = &before[..before.len() - name.len()];
            if head.ends_with("fn ") {
                continue;
            }
            let call_args = || args(&code[at + 1..]);
            match name.as_str() {
                "tr" | "tr_format!" => {
                    if let Some(arg) = call_args().first() {
                        add(arg, &source.file);
                    }
                }

                "new" if head.ends_with("Button::") && !head.ends_with("egui::Button::") => {
                    if let Some(arg) = call_args().first() {
                        add(arg, &source.file);
                    }
                }
                "tip" if head.ends_with('.') => {
                    if let Some(arg) = call_args().first() {
                        add(arg, &source.file);
                    }
                }
                _ => {
                    let helpers = resolve(&helpers, source, &name, at - name.len());
                    if !helpers.is_empty() {
                        let call_args = call_args();
                        for h in helpers {
                            if let Some(arg) = call_args.get(h.arg) {
                                add(arg, &source.file);
                            }
                        }
                    }
                }
            }
        }
    }
    found
}

/// Names that are the same in every language.
const NAMES: &[&str] = &["GeoNames", "lensfun"];

/// Whether `code` ends with a call of `name` itself, not of a longer name that ends the same way.
fn ends_with_call(code: &str, name: &str) -> bool {
    code.strip_suffix(name).is_some_and(|head| !head.ends_with(|c: char| c.is_alphanumeric() || c == '_'))
}

/// Whether `text` has letters outside its `{…}` values: `"{name}: {why}"` only joins them.
fn has_words(text: &str) -> bool {
    let mut depth = 0usize;
    text.chars().any(|c| {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            _ => return depth == 0 && c.is_alphabetic(),
        }
        false
    })
}

/// The texts `sources` keep for the UI to translate, with their files: what is marked with `lcc_brand::msgid`, and the
/// literal labels and detail lines of activity rows.
pub fn kept_texts(sources: &[Source]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for source in sources {
        let code = &source.code;
        for (at, _) in code.match_indices('(') {
            let before = &code[..at];
            // (`which_argument`: the label of a row is after its kind, and a child's after its parent too)
            let which = if before.ends_with("msgid") || before.ends_with(".detail") {
                0
            } else if before.ends_with("activity.start") || before.ends_with("activity.start_batch") || before.ends_with(".child") {
                1
            } else if before.ends_with(".start_child") {
                2
            } else if before.ends_with("said::message") {
                // (the template, whether or not it is marked too)
                0
            } else {
                continue;
            };
            if before.ends_with("fn msgid") {
                continue;
            }
            if let Some(arg) = args(&code[at + 1..]).get(which) {
                let texts = literal_args(arg).into_iter().filter(|t| !NAMES.contains(&t.as_str()) && !looks_like_an_id(t) && has_words(t));
                out.extend(texts.map(|t| (t, source.file.clone())));
            }
        }
    }
    out
}

/// The first argument of each `tr_format!` call in `source`, when it is a string literal.
pub fn tr_format_messages(source: &str) -> Vec<String> {
    // built from parts, so this file's own source holds no call to find
    let call = concat!("tr_format", "!(");
    let mut messages = Vec::new();
    for (at, _) in source.match_indices(call) {
        let Some(body) = source[at + call.len()..].trim_start().strip_prefix('"') else { continue };
        let mut message = String::new();
        let mut chars = body.chars();
        while let Some(ch) = chars.next() {
            match ch {
                '"' => break,
                '\\' => match chars.next() {
                    Some('n') => message.push('\n'),
                    Some('t') => message.push('\t'),
                    Some('u') => {
                        let hex: String = chars.by_ref().skip(1).take_while(|ch| *ch != '}').collect();
                        message.extend(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32));
                    }
                    Some(other) => message.push(other),
                    None => break,
                },
                _ => message.push(ch),
            }
        }
        messages.push(message);
    }
    messages
}
