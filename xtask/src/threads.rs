//! `cargo xtask threads`: verify every thread started in non-test code of `crates/` and `apps/` is in
//! `crates/engine/threads.json`, sorted as holding its own activity row, covered by its caller's, scoped, or
//! infrastructure with a reason.
//!
//! Quit only knows about work with a row on the activity stack (`docs/background-tasks.md`); a raw thread spawn goes
//! around `tasks::spawn`, which asks for a row or a named reason. This is the check that a new one says which it is.
//! It reads source text only: nothing it scans is built or run, and a spawn made inside a macro is not seen.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::toasts::{first_literal, functions, is_ident, is_test_file, mask, rust_files, split_args};

const LIST: &str = "crates/engine/threads.json";
const SCAN: [&str; 2] = ["crates", "apps"];
const SORTS: [&str; 5] = ["row", "caller", "scoped", "infra", "test"];

/// One thread start in the source.
#[derive(Debug, Clone, PartialEq)]
pub struct Site {
    pub file: String,
    pub line: usize,
    /// The thread's name when it has one (`Builder::name("…")`), else `fn <enclosing function>`.
    pub thread: String,
    /// `thread` made unique within its file: the second of the same name is `thread#2`.
    pub key: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub file: String,
    /// The site's `key`.
    pub thread: String,
    pub sort: String,
    pub reason: String,
}

pub fn run(root: &Path, args: &[&str]) -> Result<(), String> {
    match args {
        [] | ["--check"] => check(root),
        ["--list"] => {
            for s in survey(root)? {
                println!("{}:{}  {}", s.file, s.line, s.key);
            }
            Ok(())
        }
        _ => Err("usage: cargo xtask threads [--check | --list]".into()),
    }
}

pub fn check(root: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(root.join(LIST)).map_err(|e| format!("threads: can't read {LIST}: {e}"))?;
    let entries = parse_list(&text)?;
    let sites = survey(root)?;
    let problems = problems(&sites, &entries);
    if problems.is_empty() {
        println!("threads: OK ({} thread starts, each listed in {LIST})", sites.len());
        return Ok(());
    }
    for p in &problems {
        eprintln!("{p}");
    }
    Err(format!(
        "threads: {} problem(s). Every thread started in `crates/` or `apps/` is listed in {LIST} by file and thread name, sorted \
         \"row\" (holds its own activity row), \"caller\" (its caller's row covers it), \"scoped\" (ends before its caller returns) or \
         \"infra\" (no row, with the reason) or \"test\" (only tests start it, with the reason). New work a person starts or waits for gets a row (`docs/background-tasks.md`), not an \
         \"infra\" entry",
        problems.len()
    ))
}

pub fn parse_list(text: &str) -> Result<Vec<Entry>, String> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("threads: {LIST} isn't valid JSON: {e}"))?;
    let list = v.get("threads").and_then(serde_json::Value::as_array).ok_or_else(|| format!("threads: {LIST} has no \"threads\" array"))?;
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for (i, t) in list.iter().enumerate() {
        let s = |k: &str| t.get(k).and_then(serde_json::Value::as_str).map(str::trim).filter(|s| !s.is_empty());
        let at = format!("{LIST}: entry {}", i + 1);
        let file = s("file").ok_or_else(|| format!("{at} has no file"))?;
        let thread = s("thread").ok_or_else(|| format!("{at} ({file}) has no thread"))?;
        let at = format!("{at} ({file}: {thread})");
        let sort = s("sort")
            .filter(|x| SORTS.contains(x))
            .ok_or_else(|| format!("{at}: \"sort\" is \"row\", \"caller\", \"scoped\", \"infra\" or \"test\""))?;
        let reason = s("reason").unwrap_or_default();
        if matches!(sort, "infra" | "caller" | "test") && reason.is_empty() {
            return Err(format!("{at}: a \"{sort}\" entry says why in \"reason\""));
        }
        if !seen.insert((file.to_string(), thread.to_string())) {
            return Err(format!("{at} is listed twice"));
        }
        out.push(Entry { file: file.to_string(), thread: thread.to_string(), sort: sort.to_string(), reason: reason.to_string() });
    }
    Ok(out)
}

/// Every thread start under `crates` and `apps`, in file and line order, with keys.
pub fn survey(root: &Path) -> Result<Vec<Site>, String> {
    let mut found = Vec::new();
    for top in SCAN {
        let dir = root.join(top);
        if !dir.is_dir() {
            continue;
        }
        for path in rust_files(&dir)? {
            let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
            if is_test_file(&rel) || is_bench(&rel) {
                continue;
            }
            let text = std::fs::read_to_string(&path).map_err(|e| format!("threads: can't read {}: {e}", path.display()))?;
            found.extend(sites_in(&rel, &text));
        }
    }
    found.sort_by(|a, b| (&a.file, a.line).cmp(&(&b.file, b.line)));
    number_keys(&mut found);
    Ok(found)
}

/// Benchmarks and examples are development programs, not the app.
fn is_bench(rel: &str) -> bool {
    let p = format!("/{rel}");
    p.contains("/benches/") || p.contains("/examples/")
}

/// Where the test code of a file begins: its first `#[cfg(test)]` module, whatever its visibility (`pub(crate) mod tests`).
fn test_cut(src: &str) -> usize {
    let mut from = 0;
    while let Some(p) = src.get(from..).and_then(|s| s.find("#[cfg(test)]")) {
        let at = from + p;
        let mut rest = src.get(at + "#[cfg(test)]".len()..).unwrap_or_default().trim_start();
        while rest.starts_with("#[") {
            let Some(close) = rest.find(']') else { break };
            rest = rest.get(close + 1..).unwrap_or_default().trim_start();
        }
        if let Some(r) = rest.strip_prefix("pub") {
            rest = r.trim_start();
            if rest.starts_with('(') {
                rest = rest.find(')').and_then(|c| rest.get(c + 1..)).unwrap_or_default().trim_start();
            }
        }
        if rest.strip_prefix("mod").is_some_and(|r| r.starts_with(char::is_whitespace)) {
            return at;
        }
        from = at + 1;
    }
    src.len()
}

fn number_keys(found: &mut [Site]) {
    let mut seen: BTreeMap<(String, String), usize> = BTreeMap::new();
    for s in found {
        let n = seen.entry((s.file.clone(), s.thread.clone())).or_insert(0);
        *n += 1;
        s.key = if *n == 1 { s.thread.clone() } else { format!("{}#{n}", s.thread) };
    }
}

/// The thread starts in one file (`rel` is its path from the repo root). A start is `thread::spawn(…)` or a
/// `.spawn(…)` / `.spawn_scoped(…)` method call with arguments (a bare `.spawn()` starts a process).
pub fn sites_in(rel: &str, full: &str) -> Vec<Site> {
    let src = full.get(..test_cut(full)).unwrap_or(full);
    let masked = mask(src);
    let m = masked.as_bytes();
    let fns = functions(&masked);
    let enclosing = |pos: usize| fns.iter().take_while(|(p, _)| *p <= pos).last();
    let line = |pos: usize| src.as_bytes().iter().take(pos).filter(|&&c| c == b'\n').count() + 1;
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(p) = masked.get(i..).and_then(|s| s.find("spawn")) {
        let at = i + p;
        i = at + 5;
        if at > 0 && m.get(at - 1).is_some_and(|&c| is_ident(c)) {
            continue;
        }
        let mut end = at + 5;
        if masked.get(end..).is_some_and(|s| s.starts_with("_scoped")) {
            end += "_scoped".len();
        }
        if m.get(end).is_some_and(|&c| is_ident(c)) {
            continue;
        }
        let mut open = end;
        while m.get(open).is_some_and(u8::is_ascii_whitespace) {
            open += 1;
        }
        if m.get(open) != Some(&b'(') {
            continue;
        }
        let before = masked.get(..at).unwrap_or_default().trim_end();
        let method = before.ends_with('.');
        let path_call = before.ends_with("thread::") && end == at + 5;
        if !(method || path_call) {
            continue;
        }
        let (args, _) = split_args(m, open + 1);
        if method && args.is_empty() {
            continue;
        }
        let fn_at = enclosing(at).map(|(p, _)| *p);
        if fn_at.is_some_and(|f| is_test_fn(&masked, f)) {
            continue;
        }
        if method && end == at + 5 {
            // a `.spawn(…)` starts a thread when it ends a `thread::Builder` chain or is called on a `thread::scope` handle;
            // any other receiver is a pool or helper whose own thread start is listed where it is made
            let head = statement_head(&masked, at);
            let receiver: String = before
                .trim_end_matches('.')
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let scoped = !receiver.is_empty() && scope_params(masked.get(fn_at.unwrap_or(0)..at).unwrap_or_default()).contains(&receiver);
            if !is_thread_builder(head) && !scoped {
                continue;
            }
        }
        let thread = thread_name(src, &masked, at).unwrap_or_else(|| format!("fn {}", enclosing(at).map_or("<module>", |(_, n)| n.as_str())));
        out.push(Site { file: rel.to_string(), line: line(at), thread, key: String::new() });
    }
    out
}

/// Whether a statement head builds a thread: `thread::Builder`, or a bare `Builder::new()` (after `use std::thread::Builder`).
/// Other builders (`ConfigBuilder`, tokio's `Builder::new_multi_thread()`) are not.
fn is_thread_builder(head: &str) -> bool {
    head.contains("thread::Builder")
        || head.match_indices("Builder::new()").any(|(i, _)| i == 0 || !head.as_bytes().get(i - 1).is_some_and(|&c| is_ident(c)))
}

/// The start of the statement a spawn at `at` ends (just past the last `;`, `{` or `}` before it).
fn statement_head_from(masked: &str, at: usize) -> usize {
    masked.get(..at).and_then(|s| s.rfind([';', '{', '}'])).map_or(0, |p| p + 1)
}

fn statement_head(masked: &str, at: usize) -> &str {
    masked.get(statement_head_from(masked, at)..at).unwrap_or_default()
}

/// The names `thread::scope(|s| …)` (or `scope(move |s| …)`) gives its handle in `body`.
fn scope_params(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(p) = rest.find("scope(") {
        rest = rest.get(p + "scope(".len()..).unwrap_or_default();
        let t = rest.trim_start();
        let t = t.strip_prefix("move").map_or(t, str::trim_start);
        if let Some(t) = t.strip_prefix('|') {
            let name: String = t.trim_start().chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
            if !name.is_empty() {
                out.push(name);
            }
        }
    }
    out
}

/// Whether the function whose `fn` is at `f` carries `#[test]`.
fn is_test_fn(masked: &str, f: usize) -> bool {
    let before = masked.get(..f).unwrap_or_default();
    before
        .lines()
        .rev()
        .map(str::trim)
        .take_while(|l| l.is_empty() || l.starts_with("#[") || l.starts_with("pub") || l.starts_with("async") || l.starts_with("unsafe"))
        .any(|l| l == "#[test]")
}

/// The name given to the thread: the last `.name("…")` in the statement the spawn ends.
fn thread_name(src: &str, masked: &str, at: usize) -> Option<String> {
    let head_from = statement_head_from(masked, at);
    let head = masked.get(head_from..at)?;
    let p = head.rfind(".name(")?;
    let open = head_from + p + ".name(".len();
    let (args, _) = split_args(masked.as_bytes(), open);
    let &(a, b) = args.first()?;
    first_literal(src, a, b)
}

pub fn problems(sites: &[Site], entries: &[Entry]) -> Vec<String> {
    let mut out = Vec::new();
    let listed: BTreeSet<(&str, &str)> = entries.iter().map(|e| (e.file.as_str(), e.thread.as_str())).collect();
    let mut seen = BTreeSet::new();
    for s in sites {
        seen.insert((s.file.as_str(), s.key.as_str()));
        if !listed.contains(&(s.file.as_str(), s.key.as_str())) {
            out.push(format!(
                "{}:{}: a thread started here (\"{}\") isn't in {LIST}. Work a person starts or waits for holds an activity row \
                 (`session.activity.start`, moved into the thread: `docs/background-tasks.md`) and is listed as \"row\"; otherwise add \
                 {{\"file\": \"{}\", \"thread\": \"{}\", \"sort\": \"infra\" (or \"caller\" or \"scoped\"), \"reason\": \"why it needs no row\"}}",
                s.file, s.line, s.key, s.file, s.key
            ));
        }
    }
    for e in entries {
        if !seen.contains(&(e.file.as_str(), e.thread.as_str())) {
            out.push(format!(
                "{LIST}: \"{}\" in {} starts no thread any more: remove the entry, or correct its file and thread name",
                e.thread, e.file
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site(file: &str, key: &str) -> Site {
        Site { file: file.into(), line: 1, thread: key.into(), key: key.into() }
    }

    fn entry(file: &str, thread: &str, sort: &str, reason: &str) -> Entry {
        Entry { file: file.into(), thread: thread.into(), sort: sort.into(), reason: reason.into() }
    }

    fn keys(rel: &str, src: &str) -> Vec<(usize, String)> {
        let mut found = sites_in(rel, src);
        number_keys(&mut found);
        found.into_iter().map(|s| (s.line, s.key)).collect()
    }

    #[test]
    fn every_way_to_start_a_thread_is_found_and_a_process_or_a_task_is_not() {
        let src = "fn a() {\n    std::thread::spawn(move || work());\n    let _ = std::thread::Builder::new().name(\"lc-writer\".into()).spawn(f);\n    std::thread::scope(|s| {\n        s.spawn(|| scoped());\n    });\n    let c = Command::new(\"x\").spawn().ok();\n    tasks::spawn(app, LABEL, row, work, done);\n    let _ = std::thread::Builder::new()\n        .name(\"two-lines\".into())\n        .spawn_scoped(scope, move || go());\n}\nfn spawn(x: u8) {}\nfn b() { spawn(1); }\n";
        assert_eq!(keys("crates/x/src/a.rs", src), vec![(2, "fn a".into()), (3, "lc-writer".into()), (5, "fn a#2".into()), (11, "two-lines".into())]);
    }

    #[test]
    fn a_thread_without_a_name_is_keyed_by_its_function_and_repeats_are_numbered() {
        let src = "fn start() {\n    std::thread::spawn(|| a());\n    std::thread::spawn(|| b());\n}\nfn other() { std::thread::spawn(|| c()); }\n";
        let k: Vec<_> = keys("f.rs", src).into_iter().map(|(_, k)| k).collect();
        assert_eq!(k, ["fn start", "fn start#2", "fn other"]);
    }

    #[test]
    fn comments_strings_and_test_modules_are_not_code() {
        let src = "// std::thread::spawn(|| x());\nfn f() { let s = \"std::thread::spawn(|| x())\"; }\n#[cfg(test)]\nmod tests { fn t() { std::thread::spawn(|| x()); } }\n";
        assert!(sites_in("f.rs", src).is_empty());
    }

    #[test]
    fn a_spawn_on_a_pool_or_another_builder_is_not_a_thread_start() {
        let src = "fn f() {\n    pool.spawn(job);\n    self.refresh.spawn(\"x\", move || a());\n    ConfigBuilder::new().spawn(|| b());\n    tokio::runtime::Builder::new_multi_thread().build().spawn(fut);\n}\n";
        assert!(sites_in("f.rs", src).is_empty(), "{:?}", sites_in("f.rs", src));
        let used = "use std::thread::Builder;\nfn g() { let _ = Builder::new().name(\"w\".into()).spawn(f); }\n";
        assert_eq!(keys("f.rs", used), vec![(2, "w".into())]);
    }

    #[test]
    fn a_test_function_and_a_pub_crate_test_module_are_test_code() {
        let src = "fn real() {}\n#[test]\nfn t() { std::thread::spawn(|| x()); }\n";
        assert!(sites_in("f.rs", src).is_empty());
        let module = "fn real() {}\n#[cfg(test)]\npub(crate) mod tests { fn t() { std::thread::spawn(|| x()); } }\n";
        assert!(sites_in("f.rs", module).is_empty());
        let after = "fn real() { std::thread::spawn(|| x()); }\n";
        assert_eq!(sites_in("f.rs", after).len(), 1);
    }

    #[test]
    fn a_name_that_is_built_is_read_as_its_pattern() {
        let src = "fn pool() {\n    std::thread::Builder::new().name(format!(\"lcc-worker-{i}\")).spawn(run).ok();\n}\n";
        assert_eq!(keys("f.rs", src), vec![(2, "lcc-worker-{i}".into())]);
    }

    #[test]
    fn a_new_start_and_a_stale_entry_are_both_problems() {
        let p = problems(&[site("crates/a/src/x.rs", "fresh")], &[entry("crates/a/src/x.rs", "gone", "infra", "r")]);
        assert_eq!(p.len(), 2, "{p:?}");
        assert!(p[0].contains("crates/a/src/x.rs:1") && p[0].contains("\"fresh\"") && p[0].contains("\"sort\""), "{}", p[0]);
        assert!(p[1].contains("\"gone\"") && p[1].contains("starts no thread any more"), "{}", p[1]);
        assert!(problems(&[site("f.rs", "ok")], &[entry("f.rs", "ok", "row", "")]).is_empty());
    }

    #[test]
    fn a_bad_list_is_an_error_not_a_panic() {
        let one = |body: &str| format!(r#"{{"threads": [{body}]}}"#);
        for (text, says) in [
            ("not json".to_string(), "isn't valid JSON"),
            ("{}".to_string(), "no \"threads\" array"),
            (one(r#"{"thread": "t", "sort": "row"}"#), "has no file"),
            (one(r#"{"file": "f", "sort": "row"}"#), "has no thread"),
            (one(r#"{"file": "f", "thread": "t", "sort": "todo"}"#), "\"sort\" is"),
            (one(r#"{"file": "f", "thread": "t", "sort": "infra"}"#), "says why"),
            (one(r#"{"file": "f", "thread": "t", "sort": "caller", "reason": "  "}"#), "says why"),
            (one(r#"{"file": "f", "thread": "t", "sort": "row"}, {"file": "f", "thread": "t", "sort": "scoped"}"#), "listed twice"),
        ] {
            let e = parse_list(&text).expect_err(&text);
            assert!(e.contains(says), "{text}: {e}");
        }
        let ok = parse_list(&one(r#"{"file": "f", "thread": "t", "sort": "infra", "reason": "a server"}"#)).unwrap();
        assert_eq!(ok, vec![entry("f", "t", "infra", "a server")]);
    }

    /// A throwaway repo: `files` are (path, text); the list is written to `crates/engine/threads.json`.
    fn tree(test: &str, files: &[(&str, &str)], list: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("xtask-threads-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (path, text) in files.iter().chain(&[(LIST, list)]) {
            let p = root.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        root
    }

    #[test]
    fn the_check_fails_on_an_unlisted_start_and_names_where_it_is() {
        let root = tree("unlisted", &[("crates/a/src/lib.rs", "fn go() {\n    std::thread::spawn(|| x());\n}\n")], r#"{"threads": []}"#);
        let e = check(&root).expect_err("an unlisted thread");
        assert!(e.contains("1 problem"), "{e}");
        let said = problems(&survey(&root).unwrap(), &[]);
        assert!(said[0].starts_with("crates/a/src/lib.rs:2:") && said[0].contains("\"thread\": \"fn go\""), "{said:?}");
        let listed = tree(
            "listed",
            &[("crates/a/src/lib.rs", "fn go() {\n    std::thread::spawn(|| x());\n}\n")],
            r#"{"threads": [{"file": "crates/a/src/lib.rs", "thread": "fn go", "sort": "infra", "reason": "a helper"}]}"#,
        );
        check(&listed).expect("listed");
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(listed);
    }

    #[test]
    fn threads_in_test_code_are_ignored() {
        let spawn = "fn t() { std::thread::spawn(|| x()); }\n";
        let inline = "fn real() {}\n#[cfg(test)]\nmod tests { fn t() { std::thread::spawn(|| x()); } }\n";
        let root = tree(
            "tests",
            &[
                ("crates/a/src/lib.rs", inline),
                ("crates/a/src/tests_mine.rs", spawn),
                ("crates/a/src/tests.rs", spawn),
                ("crates/a/tests/it.rs", spawn),
                ("crates/a/benches/b.rs", spawn),
                ("crates/a/examples/e.rs", spawn),
                ("crates/a/src/in_test_fn.rs", "#[test]\nfn t() { std::thread::spawn(|| x()); }\n"),
                ("crates/a/src/pub_crate.rs", "#[cfg(test)]\npub(crate) mod tests { fn t() { std::thread::spawn(|| x()); } }\n"),
            ],
            r#"{"threads": []}"#,
        );
        check(&root).expect("no thread outside test code");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_repos_list_matches_the_source() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        check(&root).unwrap();
    }
}
