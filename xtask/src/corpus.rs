//! `cargo xtask corpus`: the test corpus (`corpus/`, git-ignored). Download and check its pinned files, run the tests
//! that read it, and check that those tests can be found (`docs/ci.md` → *Corpus tests*).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::{ci_report, toasts};

/// The fast scope, the exemptions of [`lint`] and the tests that stop at their first failing file.
const LIST: &str = "ci/corpus-tests.toml";
/// Where the helper lives: the one place that spells the corpus paths.
const HELPER_DIR: &str = "crates/testkit/";
/// How a test's source names the helper.
const HELPER: &str = "lcc_testkit::corpus";
const USAGE: &str = "usage: cargo xtask corpus [--download | --check] | test [--scope full|fast] | lint";

pub fn run(root: &Path, args: &[&str]) -> Result<(), String> {
    match args {
        [] => {
            crate::describe_corpus(&dir(root));
            Ok(())
        }
        ["--download"] => {
            crate::describe_corpus(&dir(root));
            crate::download_corpus(&dir(root))
        }
        ["--check"] => check(&dir(root)),
        ["test"] => test(root, Scope::Full),
        ["test", "--scope", scope] => test(root, Scope::parse(scope)?),
        ["lint"] => lint(root),
        _ => Err(USAGE.into()),
    }
}

/// The corpus folder: `<PREFIX>_CORPUS`, as the tests read it, or `corpus/` in the checkout.
pub fn dir(root: &Path) -> PathBuf {
    std::env::var_os(crate::env_name("CORPUS")).filter(|d| !d.is_empty()).map(PathBuf::from).unwrap_or_else(|| root.join("corpus"))
}

/// A file of the corpus: its folder, name and sha256.
type Pinned<'a> = (&'a str, &'a str, &'a str);

/// The files of one pinned folder that differ from the pins.
#[derive(Debug, Default, PartialEq, Eq)]
struct Differences {
    missing: Vec<String>,
    extra: Vec<String>,
    changed: Vec<String>,
    unreadable: Vec<String>,
}

impl Differences {
    fn count(&self) -> usize {
        self.missing.len() + self.extra.len() + self.changed.len() + self.unreadable.len()
    }
}

/// Whether a file in a corpus folder is only a note or a hidden file, which no test reads.
fn is_note(name: &str) -> bool {
    let ext = Path::new(name).extension().map(|e| e.to_ascii_lowercase());
    name.starts_with('.') || ext.is_some_and(|e| e == "txt" || e == "md")
}

fn exists(path: &Path) -> bool {
    // (one that can't be looked at counts as there: reading it says why)
    !matches!(path.try_exists(), Ok(false))
}

/// Compares `corpus/<folder>` with its pins. Changes nothing on disk.
fn compare(corpus: &Path, folder: &str, pinned: &[Pinned]) -> Differences {
    let dir = corpus.join(folder);
    let mut d = Differences::default();
    let pins: BTreeMap<&str, &str> = pinned.iter().filter(|(f, ..)| *f == folder).map(|(_, name, sha256)| (*name, *sha256)).collect();
    for (name, sha256) in &pins {
        let path = dir.join(name);
        if !exists(&path) {
            d.missing.push((*name).to_owned());
            continue;
        }
        match crate::file_sha256(&path) {
            Ok(actual) if actual == *sha256 => {}
            Ok(actual) => d.changed.push(format!("{name}: sha256 is {actual}, expected {sha256}")),
            Err(why) => d.unreadable.push(why),
        }
    }
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return d,
        Err(e) => {
            d.unreadable.push(format!("list {}: {e}", dir.display()));
            return d;
        }
    };
    for entry in entries {
        match entry {
            Ok(entry) => {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !entry.path().is_dir() && !is_note(&name) && !pins.contains_key(name.as_str()) {
                    d.extra.push(name);
                }
            }
            Err(e) => d.unreadable.push(format!("list {}: {e}", dir.display())),
        }
    }
    d.extra.sort();
    d
}

/// `cargo xtask corpus --check`: every pinned folder against its pins; an error when anything differs.
fn check(corpus: &Path) -> Result<(), String> {
    let pinned = crate::pinned_corpus();
    let folders: BTreeSet<&str> = pinned.iter().map(|(folder, ..)| *folder).collect();
    println!("{}", corpus.display());
    let mut different = 0;
    for folder in &folders {
        let of = pinned.iter().filter(|(f, ..)| f == folder).count();
        let d = compare(corpus, folder, &pinned);
        println!(
            "  {folder}: {of} pinned, {} missing, {} extra, {} with another hash, {} unreadable",
            d.missing.len(),
            d.extra.len(),
            d.changed.len(),
            d.unreadable.len()
        );
        for (what, names) in [("missing", &d.missing), ("extra", &d.extra), ("another hash", &d.changed), ("unreadable", &d.unreadable)] {
            for name in names {
                println!("    {what}: {name}");
            }
        }
        different += d.count();
    }
    let mut others: Vec<String> = std::fs::read_dir(corpus)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !folders.contains(n.as_str()) && !n.starts_with('.'))
        .collect();
    others.sort();
    if !others.is_empty() {
        println!("  not pinned, not checked: {}", others.join(", "));
    }
    if different == 0 {
        println!("the pinned files are all there and as pinned");
        return Ok(());
    }
    Err(format!("{different} corpus file(s) differ from the pinned list (`cargo xtask corpus --download` fetches the missing ones)"))
}

/// Which files `corpus test` runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    /// Every file that is there.
    Full,
    /// The files [`LIST`] names.
    Fast,
}

impl Scope {
    fn parse(s: &str) -> Result<Self, String> {
        match s {
            "full" => Ok(Self::Full),
            "fast" => Ok(Self::Fast),
            other => Err(format!("corpus test: unknown scope `{other}` (full or fast)")),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Fast => "fast",
        }
    }
}

/// [`LIST`], parsed.
#[derive(Debug, Default)]
struct List {
    /// The files of the fast scope, `folder/name`.
    fast: Vec<String>,
    /// (path, text, reason) of a corpus path or variable a source may spell out.
    literal: Vec<(String, String)>,
    /// (path, test) of a test that stops at its first failing file.
    stops_at_first: Vec<(String, String)>,
}

fn parse_list(text: &str) -> Result<List, String> {
    let table: toml::Table = text.parse().map_err(|e| format!("{LIST}: {e}"))?;
    if let Some(other) = table.keys().find(|k| !matches!(k.as_str(), "fast" | "literal" | "stops_at_first")) {
        return Err(format!("{LIST}: unknown table `{other}`"));
    }
    let rows = |key: &str, fields: &[&str]| -> Result<Vec<Vec<String>>, String> {
        let Some(value) = table.get(key) else { return Ok(Vec::new()) };
        let rows = value.as_array().ok_or_else(|| format!("{LIST}: `{key}` must be a list of [[{key}]] tables"))?;
        rows.iter()
            .enumerate()
            .map(|(i, row)| {
                fields
                    .iter()
                    .map(|f| match row.get(f).and_then(toml::Value::as_str).map(str::trim) {
                        Some(s) if !s.is_empty() => Ok(s.to_owned()),
                        _ => Err(format!("{LIST}: [[{key}]] number {} needs `{f}`", i + 1)),
                    })
                    .collect()
            })
            .collect()
    };
    let two = |row: Vec<String>| -> Option<(String, String)> {
        let mut row = row.into_iter();
        Some((row.next()?, row.next()?))
    };
    Ok(List {
        fast: rows("fast", &["file", "covers"])?.into_iter().filter_map(|r| r.into_iter().next()).collect(),
        literal: rows("literal", &["path", "text", "reason"])?.into_iter().filter_map(two).collect(),
        stops_at_first: rows("stops_at_first", &["path", "test", "reason"])?.into_iter().filter_map(two).collect(),
    })
}

fn load_list(root: &Path) -> Result<List, String> {
    parse_list(&std::fs::read_to_string(root.join(LIST)).map_err(|e| format!("{LIST}: {e}"))?)
}

/// The Rust sources a test can be in, as (path relative to the root, text): `crates/` and `apps/`, without examples,
/// benches and the helper itself.
fn sources(root: &Path) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    for top in ["crates", "apps"] {
        let dir = root.join(top);
        if !dir.is_dir() {
            continue;
        }
        for path in toasts::rust_files(&dir)? {
            let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
            if rel.starts_with(HELPER_DIR) || rel.contains("/examples/") || rel.contains("/benches/") {
                continue;
            }
            let bytes = std::fs::read(&path).map_err(|e| format!("{rel}: {e}"))?;
            out.push((rel, String::from_utf8_lossy(&bytes).into_owned()));
        }
    }
    Ok(out)
}

/// The string literals of `src` outside comments, as (byte offset, contents).
fn literals(src: &str) -> Vec<(usize, &str)> {
    let masked = toasts::mask(src);
    let mut quotes = masked.bytes().enumerate().filter(|(_, b)| *b == b'"').map(|(i, _)| i);
    let mut out = Vec::new();
    while let (Some(a), Some(b)) = (quotes.next(), quotes.next()) {
        if let Some(text) = src.get(a + 1..b) {
            out.push((a, text));
        }
    }
    out
}

/// Whether a string is a path into the corpus or the name of a variable for it: not a sentence that mentions it.
fn names_the_corpus(text: &str) -> bool {
    let variable = text.contains("CORPUS") && text.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
    variable || text.split(['/', '\\']).any(|part| part == "corpus")
}

fn line_of(src: &str, at: usize) -> usize {
    src.bytes().take(at).filter(|b| *b == b'\n').count() + 1
}

/// Whether `src` declares a function `name`.
fn has_fn(src: &str, name: &str) -> bool {
    toasts::functions(&toasts::mask(src)).iter().any(|(_, f)| f == name)
}

/// What is wrong with the list and the sources: a test that reads the corpus where `corpus test` would not see it, and
/// entries of the list that no longer hold.
fn problems(list: &List, sources: &[(String, String)], pinned: &[Pinned]) -> Vec<String> {
    let mut out = Vec::new();
    let mut used = BTreeSet::new();
    for (path, src) in sources {
        // (cheap: masking every file takes a while)
        if !src.contains("corpus") && !src.contains("CORPUS") {
            continue;
        }
        if src.contains("lcc_testkit as ") {
            out.push(format!("{path}: use `{HELPER}` under its own name: `corpus test` finds the packages by it"));
        }
        for (at, text) in literals(src) {
            if !names_the_corpus(text) {
                continue;
            }
            match list.literal.iter().position(|(p, t)| p == path && t == text) {
                Some(i) => {
                    used.insert(i);
                }
                None => out.push(format!("{path}:{}: \"{text}\": read the corpus through `{HELPER}`", line_of(src, at))),
            }
        }
    }
    for (i, (path, text)) in list.literal.iter().enumerate() {
        if !used.contains(&i) {
            out.push(format!("{LIST}: {path} no longer has the string \"{text}\""));
        }
    }
    for (path, test) in &list.stops_at_first {
        if !sources.iter().any(|(p, src)| p == path && has_fn(src, test)) {
            out.push(format!("{LIST}: no test `{test}` in {path}"));
        }
    }
    let mut seen = BTreeSet::new();
    for file in &list.fast {
        if !seen.insert(file) {
            out.push(format!("{LIST}: {file} is listed twice"));
        }
        if !pinned.iter().any(|(folder, name, _)| *file == format!("{folder}/{name}")) {
            out.push(format!("{LIST}: {file} is not a pinned corpus file"));
        }
    }
    if list.fast.is_empty() {
        out.push(format!("{LIST}: the fast scope is empty"));
    }
    out
}

/// `cargo xtask corpus lint` (a step of `ci`): `corpus test` finds every test that reads the corpus. The helper itself
/// fails a test it wouldn't pick by its name; this refuses reading the corpus without the helper.
pub fn lint(root: &Path) -> Result<(), String> {
    let list = load_list(root)?;
    let problems = problems(&list, &sources(root)?, &crate::pinned_corpus());
    if problems.is_empty() {
        println!("corpus: every test reads it through {HELPER}; {} files in the fast scope", list.fast.len());
        return Ok(());
    }
    Err(format!("corpus: {} problem(s) (docs/ci.md, Corpus tests):\n  {}", problems.len(), problems.join("\n  ")))
}

/// Whether a source uses the helper, imported by its full path or in a group (`use lcc_testkit::{corpus, skip};`).
fn uses_the_helper(src: &str) -> bool {
    src.contains(HELPER)
        || src.split("lcc_testkit::{").skip(1).any(|rest| {
            let group = rest.split(';').next().unwrap_or_default();
            group.split(|c: char| !c.is_alphanumeric() && c != '_').any(|word| word == "corpus")
        })
}

/// The package a source belongs to. `packages` are (name, directory relative to the root).
fn owner<'a>(path: &str, packages: &'a [(String, String)]) -> Option<&'a str> {
    let holds = |dir: &str| !dir.is_empty() && path.strip_prefix(dir).is_some_and(|rest| rest.starts_with('/'));
    packages.iter().filter(|(_, dir)| holds(dir)).max_by_key(|(_, dir)| dir.len()).map(|(name, _)| name.as_str())
}

/// The packages with a test that uses the helper.
fn corpus_packages(sources: &[(String, String)], packages: &[(String, String)]) -> BTreeSet<String> {
    sources.iter().filter(|(_, src)| uses_the_helper(src)).filter_map(|(path, _)| owner(path, packages)).map(str::to_owned).collect()
}

/// The features named by a `cfg` attribute (`not(…)` ones aside: they hide the item when on).
fn cfg_features(attribute: &str) -> Vec<&str> {
    if !attribute.contains("cfg") || attribute.contains("not(") {
        return Vec::new();
    }
    attribute.split("feature = \"").skip(1).filter_map(|rest| rest.split('"').next()).collect()
}

/// The modules a source is in, by its path: its own name and the folders it is in.
fn modules(path: &str) -> impl Iterator<Item = &str> {
    path.split('/').map(|part| part.strip_suffix(".rs").unwrap_or(part))
}

/// The cargo features (`package/feature`) that a corpus test only exists with: on the test itself, on its whole file, or
/// on a module it is in. Without them the test is not compiled, and nothing says so.
fn corpus_features(sources: &[(String, String)], packages: &[(String, String)]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let users: Vec<(&str, &str)> =
        sources.iter().filter(|(_, src)| uses_the_helper(src)).filter_map(|(path, _)| Some((path.as_str(), owner(path, packages)?))).collect();
    for (path, src) in sources {
        let Some(package) = owner(path, packages) else { continue };
        let holds_corpus_tests = |module: &str| users.iter().any(|(path, p)| *p == package && modules(path).any(|m| m == module));
        let is_user = users.iter().any(|(p, _)| p == path);
        let mut attributes = String::new();
        let mut open = false;
        for line in src.lines().map(str::trim) {
            // (an attribute can go over several lines)
            if open || line.starts_with("#[") || line.starts_with("#![") {
                attributes.push_str(line);
                open = attributes.matches('[').count() > attributes.matches(']').count();
                if !open && attributes.starts_with("#![") {
                    if is_user {
                        out.extend(cfg_features(&attributes).iter().map(|f| format!("{package}/{f}")));
                    }
                    attributes.clear();
                } else if !open {
                    attributes.push('\n');
                }
            } else if !line.starts_with("//") {
                let item = line.trim_end_matches([';', '{', ' ']);
                let module = item.strip_prefix("mod ").or_else(|| item.rsplit_once(" mod ").map(|(_, name)| name));
                // (`mod tests {` in a file of corpus tests may hold them)
                let module = module.is_some_and(|name| holds_corpus_tests(name) || is_user && line.ends_with('{'));
                let test = is_user && attributes.contains("#[test]") && (line.contains("corpus") || path.contains("corpus"));
                if module || test {
                    out.extend(attributes.lines().flat_map(cfg_features).map(|f| format!("{package}/{f}")));
                }
                attributes.clear();
            }
        }
    }
    out
}

/// The features (`package/feature`) that the manifests ask for before building a test file that uses the helper
/// (`required-features`): cargo leaves such a test out without a word.
fn required_features(root: &Path, meta: &serde_json::Value, sources: &[(String, String)]) -> BTreeSet<String> {
    let list = |v: &serde_json::Value, key: &str| v.get(key).and_then(serde_json::Value::as_array).cloned().unwrap_or_default();
    let mut out = BTreeSet::new();
    for package in list(meta, "packages") {
        let Some(name) = package.get("name").and_then(serde_json::Value::as_str) else { continue };
        for target in list(&package, "targets") {
            let file = target.get("src_path").and_then(serde_json::Value::as_str).unwrap_or_default();
            let file = Path::new(file).strip_prefix(root).unwrap_or(Path::new(file)).to_string_lossy().replace('\\', "/");
            // (a test in a folder of its own, `tests/it/main.rs`, has its tests in the files beside it)
            let folder = file.strip_suffix("main.rs").unwrap_or(&file);
            if sources.iter().any(|(path, src)| path.starts_with(folder) && uses_the_helper(src)) {
                out.extend(list(&target, "required-features").iter().filter_map(|f| Some(format!("{name}/{}", f.as_str()?))));
            }
        }
    }
    out
}

/// The pinned files that aren't there, `folder/name`; a folder without any of its files is one entry.
fn missing(corpus: &Path, pinned: &[Pinned]) -> (usize, Vec<String>) {
    let mut by_folder: BTreeMap<&str, (usize, Vec<String>)> = BTreeMap::new();
    for (folder, name, _) in pinned {
        let entry = by_folder.entry(folder).or_default();
        entry.0 += 1;
        if !exists(&corpus.join(folder).join(name)) {
            entry.1.push(format!("{folder}/{name}"));
        }
    }
    let count = by_folder.values().map(|(_, m)| m.len()).sum();
    let names = by_folder
        .into_iter()
        .flat_map(|(folder, (of, missing))| if missing.len() == of { vec![format!("{folder}: all {of} files")] } else { missing })
        .collect();
    (count, names)
}

/// The end of a run: what it covered and what it went without.
fn summary(scope: Scope, fast: &[String], present: &[String], missing: &(usize, Vec<String>), skips: &[ci_report::Skip]) -> String {
    use std::fmt::Write as _;
    let left_out = match scope {
        Scope::Full => 0,
        Scope::Fast => present.iter().filter(|f| !fast.contains(f)).count(),
    };
    let mut out = format!("corpus test: scope {}, {} files, {left_out} left out\n", scope.name(), present.len() - left_out);
    if !skips.is_empty() {
        let _ = writeln!(out, "tests that did not run, or not on every file they name ({}):", skips.len());
        for s in skips {
            let _ = writeln!(out, "  {}: {}", s.test, s.reason);
        }
    }
    if missing.0 > 0 {
        let _ = writeln!(out, "pinned files not here ({}; `cargo xtask corpus --download` fetches them):", missing.0);
        for name in &missing.1 {
            let _ = writeln!(out, "  {name}");
        }
    }
    out
}

/// The command `corpus test` runs. `features`: those its tests are behind, `package/feature`. `only`: the list of files in scope (`None`: every file).
fn test_command(
    packages: &BTreeSet<String>,
    features: &BTreeSet<String>,
    corpus: &Path,
    skip_log: &Path,
    only: Option<&Path>,
) -> std::process::Command {
    let mut c = crate::cargo();
    c.arg("test").args(packages.iter().flat_map(|p| ["-p", p.as_str()]));
    c.args(features.iter().flat_map(|f| ["--features", f.as_str()]));
    c.args(["--tests", "--no-fail-fast", "--", "corpus"]);
    // cargo runs a test from its package's folder
    c.env(crate::env_name("CORPUS"), std::path::absolute(corpus).unwrap_or_else(|_| corpus.to_owned()));
    c.env(ci_report::skip_log_env(), skip_log);
    match only {
        Some(list) => c.env(crate::env_name("CORPUS_ONLY"), list),
        // a leftover variable must not narrow a run that says `full`
        None => c.env_remove(crate::env_name("CORPUS_ONLY")),
    };
    c
}

/// `cargo xtask corpus test`: the tests that read the corpus, on the files of `scope` that are there. Fails when a test
/// fails; a missing file is listed at the end.
fn test(root: &Path, scope: Scope) -> Result<(), String> {
    let list = load_list(root)?;
    let corpus = dir(root);
    let pinned = crate::pinned_corpus();
    let meta = crate::metadata()?;
    let (sources, all) = (sources(root)?, crate::ci_quick::packages(root, &meta));
    let packages = corpus_packages(&sources, &all);
    let mut features = corpus_features(&sources, &all);
    features.extend(required_features(root, &meta, &sources));
    if packages.is_empty() {
        return Err(format!("corpus test: no package uses {HELPER}"));
    }
    // a folder of its own: `ci` clears `target/ci`
    let out = root.join("target").join("corpus-test");
    std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    let skip_log = out.join("skips-corpus.jsonl");
    if exists(&skip_log) {
        std::fs::remove_file(&skip_log).map_err(|e| format!("{}: {e}", skip_log.display()))?;
    }
    let only = out.join("scope.txt");
    if scope == Scope::Fast {
        std::fs::write(&only, list.fast.join("\n") + "\n").map_err(|e| format!("{}: {e}", only.display()))?;
    }
    let command = test_command(&packages, &features, &corpus, &skip_log, (scope == Scope::Fast).then_some(only.as_path()));
    let names = packages.iter().map(String::as_str).collect::<Vec<_>>().join(", ");
    let started = std::time::Instant::now();
    let result = crate::run(command, &format!("cargo test ({names}) -- corpus, scope {}", scope.name()));
    let mut present = Vec::new();
    for folder in pinned.iter().map(|(folder, ..)| *folder).collect::<BTreeSet<_>>() {
        for entry in std::fs::read_dir(corpus.join(folder)).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.path().is_file() && !is_note(&name) && !name.ends_with(".part") {
                present.push(format!("{folder}/{name}"));
            }
        }
    }
    println!("\n{}", summary(scope, &list.fast, &present, &missing(&corpus, &pinned), &ci_report::read_skips(&out, root)));
    println!("{} with the build", ci_report::seconds(started.elapsed().as_secs_f64()));
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch folder, removed when dropped.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("xtask-corpus-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("raw")).unwrap();
            Self(dir)
        }

        fn write(&self, name: &str, text: &str) {
            std::fs::write(self.0.join("raw").join(name), text).unwrap();
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The sha256 of "abc".
    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn sources(files: &[(&str, &str)]) -> Vec<(String, String)> {
        files.iter().map(|(p, s)| ((*p).to_owned(), (*s).to_owned())).collect()
    }

    fn list(fast: &[&str]) -> List {
        List { fast: fast.iter().map(|f| (*f).to_owned()).collect(), ..List::default() }
    }

    const PINNED: [Pinned; 1] = [("raw", "a.nef", ABC)];

    #[test]
    fn the_check_names_missing_extra_changed_and_unreadable_files() {
        let dir = Scratch::new("compare");
        let pinned =
            [("raw", "good.nef", ABC), ("raw", "gone.nef", ABC), ("raw", "other.nef", ABC), ("raw", "folder.nef", ABC), ("video", "v.mp4", ABC)];
        dir.write("good.nef", "abc");
        dir.write("other.nef", "abd");
        dir.write("surprise.nef", "abc");
        dir.write("half.nef.part", "a");
        dir.write("README.md", "a note");
        dir.write(".DS_Store", "x");
        // (a folder in place of a file: opening or reading it fails on every platform)
        std::fs::create_dir_all(dir.0.join("raw").join("folder.nef")).unwrap();
        let d = compare(&dir.0, "raw", &pinned);
        assert_eq!(d.missing, ["gone.nef"]);
        assert_eq!(d.extra, ["half.nef.part", "surprise.nef"], "notes and hidden files are not samples");
        assert!(d.changed.len() == 1 && d.changed[0].starts_with("other.nef: ") && d.changed[0].contains(ABC), "{d:?}");
        assert!(d.unreadable.len() == 1 && d.unreadable[0].contains("folder.nef"), "{d:?}");
        assert_eq!(d.count(), 5);
        assert!(dir.0.join("raw/other.nef").is_file(), "the check deletes nothing");
        assert_eq!(compare(&dir.0, "video", &pinned).missing, ["v.mp4"], "an absent folder is missing its files");
    }

    #[test]
    fn the_check_fails_on_a_difference() {
        let dir = Scratch::new("exit");
        assert!(check(&dir.0).unwrap_err().contains("differ"));
    }

    #[test]
    fn a_test_that_spells_out_the_corpus_is_refused() {
        let found = |src: &str| problems(&list(&["raw/a.nef"]), &sources(&[("crates/a/tests/it.rs", src)]), &PINNED);
        for bad in [
            "fn t() {\n    let p = root().join(\"../../corpus/raw\");\n}\n",
            "fn t() {\n    let p = root().join(\"corpus\");\n}\n",
            "fn t() {\n    let p = var_os(\"SOME_CORPUS\");\n}\n",
            "fn t() {\n    let p = env_os(\"CORPUS\");\n}\n",
            "fn t() {\n    let p = r#\"corpus\\raw\"#;\n}\n",
            "fn t() {\n    let p = \"../../corpus/raw/Nikon Z50.NEF\";\n}\n",
        ] {
            let p = found(bad);
            assert!(p.len() == 1 && p[0].starts_with("crates/a/tests/it.rs:2: "), "{bad}: {p:?}");
        }
        for good in [
            "// \"corpus/raw\" in a comment\nfn t() {}\n",
            "fn t() { println!(\"the corpus is absent\"); }\n",
            "fn corpus_t() { lcc_testkit::corpus::files(\"raw\"); }\n",
            "fn t() { let p = \"docs/raf-corpus.sha256\"; }\n",
        ] {
            assert_eq!(found(good), Vec::<String>::new(), "{good}");
        }
    }

    #[test]
    fn an_exemption_holds_for_one_string_of_one_file_and_goes_stale() {
        let src = "fn t() { env_os(\"CORPUS\"); }\n";
        let mut l = list(&["raw/a.nef"]);
        l.literal = vec![("crates/a/src/x.rs".into(), "CORPUS".into())];
        assert!(problems(&l, &sources(&[("crates/a/src/x.rs", src)]), &PINNED).is_empty());
        let p = problems(&l, &sources(&[("crates/b/src/x.rs", src)]), &PINNED);
        assert!(p.len() == 2 && p[0].starts_with("crates/b") && p[1].contains("no longer has"), "{p:?}");
    }

    #[test]
    fn the_list_names_pinned_files_and_real_tests() {
        let src = sources(&[("apps/a/tests/sil.rs", "fn corpus_run() {}\n")]);
        let mut l = list(&["raw/a.nef", "raw/b.nef", "raw/a.nef"]);
        l.stops_at_first = vec![("apps/a/tests/sil.rs".into(), "corpus_run".into()), ("apps/a/tests/sil.rs".into(), "corpus_gone".into())];
        let p = problems(&l, &src, &PINNED);
        assert_eq!(p.len(), 3, "{p:?}");
        assert!(p.iter().any(|p| p.contains("raw/b.nef is not a pinned")) && p.iter().any(|p| p.contains("raw/a.nef is listed twice")), "{p:?}");
        assert!(p.iter().any(|p| p.contains("corpus_gone")), "{p:?}");
        assert!(problems(&list(&[]), &[], &PINNED)[0].contains("empty"));
    }

    #[test]
    fn a_list_entry_without_its_reason_is_refused() {
        assert!(parse_list("[[fast]]\nfile = \"raw/a.nef\"\n").unwrap_err().contains("covers"));
        assert!(parse_list("[[literal]]\npath = \"a\"\ntext = \"b\"\nreason = \" \"\n").unwrap_err().contains("reason"));
        assert!(parse_list("[[fasst]]\nfile = \"a\"\n").unwrap_err().contains("fasst"));
        assert!(parse_list("fast = 3\n").is_err() && parse_list("fast = [3]\n").is_err() && parse_list("[[").is_err());
        let l = parse_list("[[fast]]\nfile = \"raw/a.nef\"\ncovers = \"x\"\n").unwrap();
        assert_eq!(l.fast, ["raw/a.nef"]);
    }

    #[test]
    fn the_packages_are_those_whose_tests_use_the_helper() {
        let packages =
            [("a".to_owned(), "crates/a".to_owned()), ("ab".to_owned(), "crates/ab".to_owned()), ("cli".to_owned(), "apps/cli".to_owned())];
        let src = sources(&[
            ("crates/a/src/lib.rs", "fn x() {}"),
            ("crates/ab/tests/it.rs", "use lcc_testkit::corpus;"),
            ("apps/cli/tests/sil.rs", "lcc_testkit::corpus::files(\"raw\")"),
        ]);
        assert_eq!(corpus_packages(&src, &packages).into_iter().collect::<Vec<_>>(), ["ab", "cli"]);
    }

    #[test]
    fn the_features_a_corpus_test_is_behind_are_turned_on() {
        let packages = [("a".to_owned(), "crates/a".to_owned()), ("b".to_owned(), "crates/b".to_owned())];
        let user = "use lcc_testkit::corpus;\n";
        let src = sources(&[
            (
                "crates/a/src/lib.rs",
                "#[cfg(test)]\n#[cfg(feature = \"sam\")]\n// a note\nmod tests_people;\n#[cfg(feature = \"other\")]\nmod x;\n#[cfg(not(feature = \"no\"))]\nmod tests_people;\n",
            ),
            ("crates/a/src/tests_people.rs", user),
            ("crates/a/src/x.rs", "#[cfg(feature = \"y\")]\n#[test]\nfn plain() {}\n"),
            // (the same module name in a package without corpus tests there)
            ("crates/b/src/lib.rs", "#[cfg(feature = \"z\")]\nmod tests_people;\n"),
            (
                "crates/b/tests/it.rs",
                &format!(
                    "#![cfg(feature = \"file\")]\n{user}#[test]\n#[cfg(feature = \"one\")]\nfn corpus_t() {{}}\n#[cfg(feature = \"helper\")]\nfn h() {{}}\n"
                ),
            ),
        ]);
        assert_eq!(corpus_features(&src, &packages).into_iter().collect::<Vec<_>>(), ["a/sam", "b/file", "b/one"]);
    }

    #[test]
    fn a_gate_on_an_outer_or_inline_module_or_over_several_lines_counts() {
        let packages = [("a".to_owned(), "crates/a".to_owned())];
        let user = "lcc_testkit::corpus::files(\"raw\")";
        let src = sources(&[
            ("crates/a/src/lib.rs", "#[cfg(\n    feature = \"outer\"\n)]\npub(crate) mod people;\n"),
            ("crates/a/src/people/masks.rs", user),
            ("crates/a/src/inline.rs", &format!("#[cfg(all(test, feature = \"inline\"))]\nmod tests {{\n    {user}\n}}\n")),
        ]);
        assert_eq!(corpus_features(&src, &packages).into_iter().collect::<Vec<_>>(), ["a/inline", "a/outer"]);
    }

    #[test]
    fn a_test_file_that_needs_a_feature_gets_it() {
        let meta = serde_json::json!({"packages": [{"name": "a", "targets": [
            {"src_path": "/repo/crates/a/tests/it/main.rs", "required-features": ["x"]},
            {"src_path": "/repo/crates/a/tests/other.rs", "required-features": ["y"]},
        ]}]});
        let src = sources(&[("crates/a/tests/it/raws.rs", "use lcc_testkit::corpus;"), ("crates/a/tests/other.rs", "fn t() {}")]);
        assert_eq!(required_features(Path::new("/repo"), &meta, &src).into_iter().collect::<Vec<_>>(), ["a/x"]);
        assert!(required_features(Path::new("/repo"), &serde_json::json!({}), &src).is_empty());
    }

    #[test]
    fn the_helper_under_another_name_is_refused() {
        let p = problems(&list(&["raw/a.nef"]), &sources(&[("crates/a/src/x.rs", "use lcc_testkit as t; t::corpus::root()")]), &PINNED);
        assert!(p.len() == 1 && p[0].contains("under its own name"), "{p:?}");
    }

    #[test]
    fn the_helper_is_seen_however_it_is_imported() {
        for uses in [
            "use lcc_testkit::corpus;",
            "lcc_testkit::corpus::root()",
            "use lcc_testkit::{Need, corpus};",
            "use lcc_testkit::{\n    corpus::{self, Case},\n    skip,\n};",
        ] {
            assert!(uses_the_helper(uses), "{uses}");
        }
        assert!(!uses_the_helper("use lcc_testkit::{Need, skip}; mod corpus;"));
    }

    #[test]
    fn the_command_runs_the_corpus_tests_only_and_full_drops_a_leftover_scope() {
        let packages: BTreeSet<String> = ["lcc-raw".to_owned()].into();
        let features: BTreeSet<String> = ["lcc-raw/extra".to_owned()].into();
        let var = |c: &std::process::Command, name: &str| -> Option<Option<std::ffi::OsString>> {
            let name = crate::env_name(name);
            c.get_envs().find(|(k, _)| k.to_str() == Some(name.as_str())).map(|(_, v)| v.map(ToOwned::to_owned))
        };
        let full = test_command(&packages, &features, Path::new("c"), Path::new("log"), None);
        let args: Vec<_> = full.get_args().filter_map(|a| a.to_str()).collect();
        assert_eq!(args, ["test", "-p", "lcc-raw", "--features", "lcc-raw/extra", "--tests", "--no-fail-fast", "--", "corpus"]);
        assert_eq!(var(&full, "CORPUS_ONLY"), Some(None), "removed, not inherited");
        assert_eq!(var(&full, "SKIP_LOG"), Some(Some("log".into())));
        assert!(var(&full, "CORPUS").flatten().is_some_and(|p| Path::new(&p).is_absolute()), "tests run from their package's folder");
        let fast = test_command(&packages, &features, Path::new("c"), Path::new("log"), Some(Path::new("scope.txt")));
        assert_eq!(var(&fast, "CORPUS_ONLY"), Some(Some("scope.txt".into())));
    }

    #[test]
    fn the_summary_says_the_scope_what_it_left_out_and_what_is_missing() {
        let present = ["raw/a.nef".to_owned(), "raw/b.nef".to_owned(), "raw/c.nef".to_owned()];
        let skip = ci_report::Skip {
            need: "corpus".into(),
            reason: "corpus/raw/b.nef outside this run's scope".into(),
            test: "corpus_b".into(),
            binary: "it".into(),
            location: "x:1".into(),
            steps: vec![],
        };
        let gone = (1, vec!["raw/d.nef".to_owned()]);
        let fast = summary(Scope::Fast, &["raw/a.nef".to_owned(), "raw/d.nef".to_owned()], &present, &gone, &[skip]);
        assert!(fast.contains("scope fast, 1 files, 2 left out"), "{fast}");
        assert!(fast.contains("corpus_b: corpus/raw/b.nef outside") && fast.contains("  raw/d.nef"), "{fast}");
        let full = summary(Scope::Full, &["raw/a.nef".to_owned()], &present, &(0, vec![]), &[]);
        assert!(full.contains("scope full, 3 files, 0 left out") && !full.contains("not here"), "{full}");
    }

    #[test]
    fn missing_files_are_counted_and_an_absent_folder_is_one_line() {
        let dir = Scratch::new("missing");
        dir.write("a.nef", "abc");
        let pinned = [("raw", "a.nef", ABC), ("raw", "b.nef", ABC), ("video", "v.mp4", ABC), ("video", "w.mp4", ABC)];
        assert_eq!(missing(&dir.0, &pinned), (3, vec!["raw/b.nef".to_owned(), "video: all 2 files".to_owned()]));
    }

    #[test]
    fn scopes_parse() {
        assert_eq!((Scope::parse("full"), Scope::parse("fast")), (Ok(Scope::Full), Ok(Scope::Fast)));
        assert!(Scope::parse("quick").is_err());
        assert!(run(Path::new("."), &["test", "--scoop", "fast"]).unwrap_err().starts_with("usage"));
    }

    /// The People tests are only compiled with the feature the app turns on.
    #[test]
    fn the_people_tests_of_this_repository_are_compiled() {
        let root = crate::root();
        let meta = crate::metadata().unwrap();
        let features = corpus_features(&super::sources(&root).unwrap(), &crate::ci_quick::packages(&root, &meta));
        assert!(features.contains("lcc-engine/sam"), "{features:?}");
    }

    /// This repository passes its own check.
    #[test]
    fn every_corpus_test_of_this_repository_is_found() {
        lint(&crate::root()).unwrap();
    }
}
