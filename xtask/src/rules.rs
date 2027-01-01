//! `cargo xtask rules`: the contributor rules that can be decided from the committed files alone (docs/ci.md,
//! "Repository rules check"). Each exception is listed with its reason in [`LIST`]; an entry nothing needs is a failure.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

const LIST: &str = "ci/rules.toml";
const GPL: &str = "GPL-3.0-or-later";
/// A committed file over this many bytes needs an entry.
const SIZE_LIMIT: u64 = 1_000_000;
const FONTS: &[&str] = &["ttf", "otf", "ttc", "woff", "woff2"];
const MEDIA: &[&str] = &[
    // pictures
    "png", "jpg", "jpeg", "gif", "webp", "avif", "bmp", "tif", "tiff", "heic", "heif", "hif", "jxl", "psd", "psb", "icns", "ico", "exr", "hdr",
    // video, audio and documents
    "mp4", "mov", "m4v", "mkv", "avi", "webm", "mts", "m2ts", "3gp", "mp3", "wav", "m4a", "aac", "flac", "ogg", "pdf", // raws
    "dng", "cr2", "cr3", "crw", "nef", "nrw", "arw", "srf", "sr2", "raf", "rw2", "rwl", "orf", "ori", "pef", "srw", "x3f", "3fr", "fff", "iiq",
    "mef", "mos", "erf", "dcr", "kdc", "mrw", "gpr", "raw",
];
/// The raw and video types whose corpus files are named `<type>-<camera>….<type>`.
const CORPUS_TYPES: &[&str] = &["arw", "srf", "cr2", "cr3", "crw", "nef", "nrw", "raf", "rw2", "orf", "dng", "pef"];
const MANUAL: &str = "docs/manual-site/src/content/docs/";

/// A committed file. `text` is read only for the types a rule looks into.
#[derive(Debug, Default)]
struct File {
    size: u64,
    text: String,
}

type Repo = BTreeMap<String, File>;

/// (rule, key, reason)
type Allowed = Vec<(String, String, String)>;

#[derive(Debug, PartialEq, Eq)]
struct Problem {
    path: String,
    rule: &'static str,
    message: String,
}

/// Each rule's name in [`LIST`], where it is written and how to fix a failure.
const RULES: &[(&str, &str, &str)] = &[
    ("unsafe", "AGENTS.md, Never crash", "add `#![forbid(unsafe_code)]`, or list the crate as an `unsafe` helper with its reason"),
    ("license", "AGENTS.md, Licence and derivation", "use `license.workspace = true`, or list the crate with the reason it differs"),
    ("action", "AGENTS.md, Supply chain and privacy", "pin it as `owner/name@<40-character commit> # version`"),
    ("link", "docs/ci.md, Repository rules check", "point the link at a file in the repo, or remove it"),
    ("file", "AGENTS.md, Assets", "don't commit it (test files go in `corpus/`), or list it with its reason"),
    ("rust", "docs/ci.md, Rust version", "name the version in `rust-toolchain.toml`"),
    ("corpus", "docs/ci.md, Corpus tests", "pin the file in `xtask/src/main.rs`, or list it as private with its reason"),
];

pub fn run(root: &Path, args: &[&str]) -> Result<(), String> {
    if !args.is_empty() {
        return Err("usage: cargo xtask rules".into());
    }
    let repo = read(root)?;
    let allowed = parse_list(&repo.get(LIST).ok_or_else(|| format!("rules: {LIST} is not committed"))?.text)?;
    let problems = check(&repo, &allowed, &crate::pinned_corpus());
    if problems.is_empty() {
        println!("rules: OK ({} committed files, {} listed exceptions)", repo.len(), allowed.len());
        return Ok(());
    }
    for p in &problems {
        eprintln!("{}", describe(p));
    }
    Err(format!("rules: {} problem(s); exceptions are listed in {LIST}", problems.len()))
}

fn describe(p: &Problem) -> String {
    let (where_, fix) = RULES.iter().find(|r| r.0 == p.rule).map_or(("docs/ci.md", ""), |r| (r.1, r.2));
    let fix = if p.path == LIST { "delete the entry" } else { fix };
    format!("{}: [{}] {}\n    Rule: {where_}. Fix: {fix}.", p.path, p.rule, p.message)
}

fn extension(path: &str) -> String {
    Path::new(path).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// A file that builds a container image: `Dockerfile`, `x.Dockerfile`, `Containerfile`.
fn container_file(path: &str) -> bool {
    let name = file_name(path);
    ["Dockerfile", "Containerfile"].iter().any(|kind| name.starts_with(kind) || name.ends_with(&format!(".{kind}")))
}

/// Whether a rule looks inside the file.
fn read_text(path: &str) -> bool {
    matches!(extension(path).as_str(), "rs" | "md" | "mdx" | "toml" | "yml" | "yaml" | "sh") || container_file(path)
}

/// The committed files, as they are in the working tree.
fn read(root: &Path) -> Result<Repo, String> {
    let out = Command::new("git").args(["ls-files", "-z"]).current_dir(root).output().map_err(|e| format!("rules: git: {e}"))?;
    if !out.status.success() {
        return Err(format!("rules: git ls-files failed: {}", String::from_utf8_lossy(&out.stderr)));
    }
    let mut repo = Repo::new();
    for path in String::from_utf8_lossy(&out.stdout).split('\0').filter(|p| !p.is_empty()) {
        let full: PathBuf = root.join(path);
        // deleted but not yet committed, or a submodule or symlink folder
        let Ok(meta) = std::fs::metadata(&full) else { continue };
        if !meta.is_file() {
            continue;
        }
        let text = if read_text(path) {
            String::from_utf8_lossy(&std::fs::read(&full).map_err(|e| format!("rules: {path}: {e}"))?).into_owned()
        } else {
            String::new()
        };
        repo.insert(path.to_string(), File { size: meta.len(), text });
    }
    Ok(repo)
}

fn parse_list(text: &str) -> Result<Allowed, String> {
    let table: toml::Table = text.parse().map_err(|e| format!("{LIST}: {e}"))?;
    let mut allowed = Allowed::new();
    for (rule, rows) in &table {
        if !RULES.iter().any(|r| r.0 == rule) {
            return Err(format!("{LIST}: unknown table `{rule}`"));
        }
        let rows = rows.as_array().ok_or_else(|| format!("{LIST}: `{rule}` must be [[{rule}]] tables"))?;
        for row in rows {
            let field = |key: &str| {
                let value = row.get(key).and_then(toml::Value::as_str).map(str::trim).filter(|v| !v.is_empty());
                value.map(str::to_string).ok_or_else(|| format!("{LIST}: a [[{rule}]] entry has no `{key}`"))
            };
            allowed.push((rule.clone(), field("key")?, field("reason")?));
        }
    }
    Ok(allowed)
}

/// Every rule, less what is listed; then the entries that excused nothing.
fn check(repo: &Repo, allowed: &Allowed, pinned: &[(&str, &str, &str)]) -> Vec<Problem> {
    let mut found = Vec::new();
    unsafe_code(repo, &mut found);
    licenses(repo, &mut found);
    actions(repo, &mut found);
    links(repo, &mut found);
    files(repo, &mut found);
    rust_version(repo, &mut found);
    corpus(repo, pinned, &mut found);

    let mut used = BTreeSet::new();
    let mut left: Vec<Problem> = found
        .into_iter()
        .filter_map(|(problem, key)| {
            let entry = allowed.iter().position(|(rule, listed, _)| {
                // a folder entry (`dir/`) covers media and large files under it, never a font
                let folder =
                    rule == "file" && listed.ends_with('/') && key.starts_with(listed.as_str()) && !FONTS.contains(&extension(&key).as_str());
                rule == problem.rule && (*listed == key || folder)
            });
            match entry {
                Some(at) => {
                    used.insert(at);
                    None
                }
                None => Some(problem),
            }
        })
        .collect();
    for (at, (rule, key, _)) in allowed.iter().enumerate() {
        if !used.contains(&at) {
            let message = format!("the [[{rule}]] entry `{key}` excuses nothing: delete it");
            let rule = RULES.iter().find(|r| r.0 == rule).map_or("link", |r| r.0);
            left.push(Problem { path: LIST.to_string(), rule, message });
        }
    }
    left.sort_by(|a, b| (&a.path, a.rule, &a.message).cmp(&(&b.path, b.rule, &b.message)));
    left
}

/// A problem and the key an entry of [`LIST`] would excuse it by.
type Found = Vec<(Problem, String)>;

fn add(found: &mut Found, rule: &'static str, path: &str, key: &str, message: impl Into<String>) {
    found.push((Problem { path: path.to_string(), rule, message: message.into() }, key.to_string()));
}

/// The root files of the crates under `crates/` and `apps/`: the usual places and the paths a manifest names.
fn production_roots(repo: &Repo) -> BTreeSet<String> {
    let production = |p: &str| p.starts_with("crates/") || p.starts_with("apps/");
    let mut roots: BTreeSet<String> = repo
        .keys()
        .filter(|p| production(p) && p.ends_with(".rs"))
        .filter(|p| {
            let parts: Vec<&str> = p.split('/').collect();
            matches!(parts.as_slice(), [_, _, "src", "lib.rs" | "main.rs"] | [_, _, "src", "bin", _] | [_, _, "src", "bin", _, "main.rs"])
        })
        .cloned()
        .collect();
    for (path, file) in repo.iter().filter(|(p, _)| production(p) && file_name(p) == "Cargo.toml") {
        let dir = path.strip_suffix("/Cargo.toml").unwrap_or("");
        let Ok(table) = file.text.parse::<toml::Table>() else { continue };
        let bins = table.get("bin").and_then(toml::Value::as_array).into_iter().flatten();
        for target in table.get("lib").into_iter().chain(bins) {
            let named = target.get("path").and_then(toml::Value::as_str).and_then(|p| join(dir, p));
            roots.extend(named.filter(|p| repo.contains_key(p)));
        }
    }
    roots
}

/// The lines of a Rust source that are not comments.
fn rust_code(text: &str) -> String {
    let mut code = String::new();
    let mut in_block = false;
    for line in text.lines() {
        let mut rest = line.trim_start();
        if in_block {
            let Some((_, after)) = rest.split_once("*/") else { continue };
            in_block = false;
            rest = after.trim_start();
        }
        if let Some(after) = rest.strip_prefix("/*") {
            match after.split_once("*/") {
                Some((_, tail)) => rest = tail.trim_start(),
                None => {
                    in_block = true;
                    continue;
                }
            }
        }
        if !rest.starts_with("//") {
            code.push_str(rest);
            code.push('\n');
        }
    }
    code
}

fn unsafe_code(repo: &Repo, found: &mut Found) {
    for path in production_roots(repo) {
        let code = repo.get(&path).map(|f| rust_code(&f.text)).unwrap_or_default();
        // an unconditional attribute at the start of a line, over as many lines as it takes
        let forbids = format!("\n{code}")
            .split("\n#![forbid(")
            .skip(1)
            .any(|rest| rest.split(')').next().is_some_and(|list| list.split(',').any(|lint| lint.trim() == "unsafe_code")));
        if !forbids {
            add(found, "unsafe", &path, &path, "a production crate root without `#![forbid(unsafe_code)]`");
        }
    }
}

/// What `AGENTS.md` and `docs/license-status.md` say a crate in `dir` carries.
fn expected_license(dir: &str) -> &'static str {
    match dir {
        "crates/camprof" => "GPL-3.0-or-later OR MIT OR Apache-2.0",
        "crates/fetch" | "crates/segment" | "crates/tflite" => "GPL-3.0-or-later OR Apache-2.0",
        "tools/denoise-train/rawdump" => "MIT OR Apache-2.0",
        _ if dir.starts_with("sdk/") => "MIT",
        _ => GPL,
    }
}

fn licenses(repo: &Repo, found: &mut Found) {
    let workspace = |text: &str| {
        let table: toml::Table = text.parse().ok()?;
        let license = table.get("workspace")?.get("package")?.get("license")?;
        license.as_str().map(str::to_string)
    };
    for (path, file) in repo.iter().filter(|(p, _)| file_name(p) == "Cargo.toml" && !p.starts_with("vendor/")) {
        let dir = path.strip_suffix("/Cargo.toml").unwrap_or("");
        let table: toml::Table = match file.text.parse() {
            Ok(table) => table,
            Err(e) => {
                add(found, "license", path, dir, format!("not valid TOML: {e}"));
                continue;
            }
        };
        let Some(package) = table.get("package") else { continue };
        let license = match package.get("license") {
            Some(toml::Value::String(s)) => Some(s.clone()),
            // inherited: from the nearest folder above that declares a workspace licence
            Some(v) if v.get("workspace").and_then(toml::Value::as_bool) == Some(true) => {
                let mut at = dir;
                loop {
                    at = at.rsplit_once('/').map_or("", |(parent, _)| parent);
                    let manifest = if at.is_empty() { "Cargo.toml".to_string() } else { format!("{at}/Cargo.toml") };
                    let inherited = repo.get(&manifest).and_then(|f| workspace(&f.text));
                    if inherited.is_some() || at.is_empty() {
                        break inherited;
                    }
                }
            }
            _ => None,
        };
        let expected = expected_license(dir);
        match license {
            Some(l) if l == expected => {}
            Some(l) => add(found, "license", path, dir, format!("`license` is \"{l}\", expected \"{expected}\"")),
            None => add(found, "license", path, dir, format!("no `license` field, expected \"{expected}\"")),
        }
    }
}

/// The value of a `key: value` YAML line, without quotes or a trailing comment. Also `- key:`, `"key":` and `{key:`.
fn yaml_value<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let line = line.trim_start();
    let line = line.strip_prefix('-').map_or(line, str::trim_start);
    let flow = line.starts_with('{');
    let line = line.strip_prefix('{').map_or(line, str::trim_start);
    let line = line.strip_prefix(['"', '\'']).unwrap_or(line);
    let value = line.strip_prefix(key)?;
    let value = value.strip_prefix(['"', '\'']).unwrap_or(value).trim_start().strip_prefix(':')?;
    let value = value.split(" #").next().unwrap_or(value).trim();
    let value = if flow && !value.starts_with('[') { value.split([',', '}']).next().unwrap_or(value) } else { value };
    let value = value.trim_end_matches('}').trim_end();
    Some(value.trim_matches(|c| c == '"' || c == '\''))
}

fn yaml(repo: &Repo) -> impl Iterator<Item = (&String, &File)> {
    repo.iter().filter(|(p, _)| p.starts_with(".github/") && matches!(extension(p).as_str(), "yml" | "yaml"))
}

fn actions(repo: &Repo, found: &mut Found) {
    for (path, file) in yaml(repo) {
        for (n, line) in file.text.lines().enumerate() {
            let Some(uses) = yaml_value(line, "uses") else { continue };
            let pinned = |at: &str, len: usize| at.len() == len && at.chars().all(|c| c.is_ascii_hexdigit());
            let ok = uses.starts_with("./")
                || match uses.strip_prefix("docker://") {
                    Some(image) => image.split_once("@sha256:").is_some_and(|(_, digest)| pinned(digest, 64)),
                    None => uses.rsplit_once('@').is_some_and(|(_, commit)| pinned(commit, 40)),
                };
            if !ok {
                add(found, "action", path, uses, format!("line {}: `{uses}` is not pinned by commit", n + 1));
            }
        }
    }
}

/// A line without its `<!-- -->` parts; `open` carries a comment over to the next line.
fn outside_comments(line: &str, open: &mut bool) -> String {
    let mut out = String::new();
    let mut rest = line;
    loop {
        if *open {
            let Some((_, after)) = rest.split_once("-->") else { return out };
            *open = false;
            rest = after;
        }
        let Some((before, after)) = rest.split_once("<!--") else {
            out.push_str(rest);
            return out;
        };
        out.push_str(before);
        *open = true;
        rest = after;
    }
}

/// An inline link's target: up to the `)` that closes it, or between `<` and `>`.
fn inline_target(rest: &str) -> &str {
    let rest = rest.trim_start();
    if let Some((target, _)) = rest.strip_prefix('<').and_then(|r| r.split_once('>')) {
        return target;
    }
    let mut open = 0usize;
    for (at, c) in rest.char_indices() {
        match c {
            '(' => open += 1,
            ')' if open > 0 => open -= 1,
            ')' => return rest.get(..at).and_then(|t| t.split_whitespace().next()).unwrap_or(""),
            _ => {}
        }
    }
    ""
}

/// The link targets of a Markdown file (inline, reference and `href`/`src`), with their line numbers, outside code.
fn link_targets(text: &str) -> Vec<(usize, String)> {
    let mut targets = Vec::new();
    // the open fence: its character and length
    let mut fence: Option<(char, usize)> = None;
    let mut comment = false;
    for (n, line) in text.lines().enumerate() {
        let start = line.trim_start_matches([' ', '\t', '>']);
        let mark = start.chars().next().filter(|c| matches!(c, '`' | '~'));
        let length = mark.map_or(0, |m| start.chars().take_while(|c| *c == m).count());
        if let Some((open, needed)) = fence {
            if mark == Some(open) && length >= needed && start.trim_start_matches(open).trim().is_empty() {
                fence = None;
            }
            continue;
        }
        // a backtick fence has no backtick after its opening run
        if let Some(mark) = mark.filter(|m| !comment && length >= 3 && (*m == '~' || !start.trim_start_matches('`').contains('`'))) {
            fence = Some((mark, length));
            continue;
        }
        // drop inline code: every other piece between backticks
        // (a comment is skipped up to its end before the backticks are paired)
        let line = match line.split_once("-->").filter(|_| comment) {
            Some((_, after)) => {
                comment = false;
                after
            }
            None if comment => continue,
            None => line,
        };
        // every other piece between backticks is code; a backtick with no partner starts none
        let pieces: Vec<&str> = line.split('`').collect();
        let unpaired = pieces.len().is_multiple_of(2);
        let code_free: String = pieces
            .iter()
            .enumerate()
            .filter(|(i, _)| i % 2 == 0 || unpaired && i + 1 == pieces.len())
            .map(|(_, piece)| *piece)
            .collect::<Vec<_>>()
            .join(" ");
        let prose = outside_comments(&code_free, &mut comment);
        let inline = prose.split("](").skip(1).map(inline_target);
        let trimmed = prose.trim_start();
        // `[^1]:` is a footnote, not a link
        let reference = trimmed.strip_prefix('[').filter(|r| !r.starts_with('^')).and_then(|r| r.split_once("]:")).map(|(_, target)| {
            let target = target.trim();
            target.strip_prefix('<').and_then(|t| t.split_once('>')).map_or_else(|| target.split_whitespace().next().unwrap_or(""), |t| t.0)
        });
        let html = ["href=\"", "src=\""].iter().flat_map(|key| prose.split(key).skip(1).filter_map(|rest| rest.split('"').next()));
        for target in inline.chain(reference).chain(html) {
            // `{…}` is filled in by the site
            if !target.is_empty() && !target.contains('{') {
                targets.push((n + 1, target.to_string()));
            }
        }
    }
    targets
}

/// `target` seen from the folder `base`, or `None` when it leaves the repo.
fn join(base: &str, target: &str) -> Option<String> {
    let mut parts: Vec<&str> = base.split('/').filter(|p| !p.is_empty()).collect();
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

fn links(repo: &Repo, found: &mut Found) {
    let mut folders = BTreeSet::from([String::new()]);
    for path in repo.keys() {
        let mut at = path.as_str();
        while let Some((parent, _)) = at.rsplit_once('/') {
            folders.insert(parent.to_string());
            at = parent;
        }
    }
    let exists = |p: &str| repo.contains_key(p) || folders.contains(p);
    let markdown = repo.iter().filter(|(p, _)| matches!(extension(p).as_str(), "md" | "mdx") && !p.starts_with("vendor/"));
    for (path, file) in markdown {
        let folder = path.rsplit_once('/').map_or("", |(f, _)| f);
        // the manual links pages by their address: `develop/basic.mdx` is served as `develop/basic/`
        let page = path.strip_prefix(MANUAL).map(|p| {
            let stem = p.rsplit_once('.').map_or(p, |(stem, _)| stem);
            if stem == "index" { "" } else { stem.strip_suffix("/index").unwrap_or(stem) }
        });
        for (line, target) in link_targets(&file.text) {
            // another site, an anchor in this file, or an address from the site's root
            if target.starts_with(['#', '/']) || target.split(['/', '#', '?']).next().is_some_and(|s| s.contains(':')) {
                continue;
            }
            let bare = target.split(['#', '?']).next().unwrap_or("").replace("%20", " ");
            let as_file = join(folder, &bare).is_some_and(|p| exists(&p));
            let as_page = page.and_then(|page| join(page, &bare)).is_some_and(|route| {
                route.is_empty()
                    || ["md", "mdx"]
                        .iter()
                        .any(|e| repo.contains_key(&format!("{MANUAL}{route}.{e}")) || repo.contains_key(&format!("{MANUAL}{route}/index.{e}")))
            });
            if !as_file && !as_page {
                add(found, "link", path, &format!("{path} {target}"), format!("line {line}: `{target}` points at no file"));
            }
        }
    }
}

fn files(repo: &Repo, found: &mut Found) {
    for (path, file) in repo.iter().filter(|(p, _)| !p.starts_with("vendor/")) {
        let ext = extension(path);
        let what = if FONTS.contains(&ext.as_str()) {
            Some("a committed font".to_string())
        } else if MEDIA.contains(&ext.as_str()) {
            Some("a committed media file".to_string())
        } else if file.size > SIZE_LIMIT {
            Some(format!("{} bytes, over the {SIZE_LIMIT} limit", file.size))
        } else {
            None
        };
        if let Some(what) = what {
            add(found, "file", path, path, what);
        }
    }
}

/// A Rust version or channel at the start of `s` (`1.90`, `stable`, `latest`, …).
fn version_word(s: &str) -> Option<&str> {
    let s = s.trim_start_matches([' ', '=', ':', '"', '\'']);
    let end = s.find(|c: char| !(c.is_ascii_alphanumeric() || c == '.')).unwrap_or(s.len());
    s.get(..end).filter(|w| w.starts_with(|c: char| c.is_ascii_digit()) || matches!(*w, "stable" | "beta" | "nightly" | "latest"))
}

/// The versions a line of a workflow, script or container file names.
fn versions_in(line: &str) -> Vec<&str> {
    let mut named = Vec::new();
    let after = [
        "--default-toolchain",
        "toolchain install",
        "rustup install",
        "rustup default",
        "rustup update",
        "override set",
        "toolchain:",
        "RUSTUP_TOOLCHAIN",
        "cargo +",
    ];
    for key in after {
        named.extend(line.split(key).skip(1).filter_map(version_word));
    }
    // a matrix: `rust: [stable, "1.90"]`
    if let Some(list) = yaml_value(line, "rust") {
        named.extend(list.trim_matches(['[', ']']).split(',').filter_map(version_word));
    }
    // an image: `rust:1.2.3-bookworm`, `rustlang/rust:nightly`, or `FROM rust` with no tag at all
    let words = line.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '='));
    for word in words {
        let image = word.strip_prefix("docker://").unwrap_or(word);
        // whatever registry and path come before the name
        let image = image.rsplit('/').next().unwrap_or(image);
        if let Some(tag) = image.strip_prefix("rust:") {
            named.extend(version_word(tag));
        }
    }
    let from = line.trim_start().strip_prefix("FROM ").map(|rest| rest.split_whitespace().next().unwrap_or(""));
    let untagged = from.into_iter().chain(yaml_value(line, "image")).chain(yaml_value(line, "container"));
    if untagged.into_iter().any(|image| image.rsplit('/').next() == Some("rust")) {
        named.push("latest");
    }
    named
}

fn rust_version(repo: &Repo, found: &mut Found) {
    let channel = |text: &str| {
        let table: toml::Table = text.parse().ok()?;
        table.get("toolchain")?.get("channel")?.as_str().map(str::to_string)
    };
    let Some(pinned) = repo.get("rust-toolchain.toml").and_then(|f| channel(&f.text)) else {
        add(found, "rust", "rust-toolchain.toml", "rust-toolchain.toml", "no `[toolchain] channel`");
        return;
    };
    let mut wrong = |path: &str, line: usize, version: &str| {
        if version != pinned {
            add(found, "rust", path, &format!("{path} {version}"), format!("line {line}: Rust {version}, but the pinned one is {pinned}"));
        }
    };
    for (path, file) in repo.iter().filter(|(p, _)| !p.starts_with("vendor/")) {
        if file_name(path).starts_with("rust-toolchain") {
            let version = channel(&file.text).unwrap_or_else(|| file.text.trim().to_string());
            wrong(path, 1, &version);
            continue;
        }
        let workflow = path.starts_with(".github/") && matches!(extension(path).as_str(), "yml" | "yaml");
        if !(workflow || extension(path) == "sh" || container_file(path)) {
            continue;
        }
        let lines: Vec<&str> = file.text.lines().collect();
        for (at, line) in lines.iter().enumerate() {
            if line.trim_start().starts_with('#') {
                continue;
            }
            for version in versions_in(line) {
                wrong(path, at + 1, version);
            }
            let uses = yaml_value(line, "uses").filter(|_| workflow);
            if uses.is_some_and(|u| u.starts_with("dtolnay/rust-toolchain@")) && !step_has_toolchain(&lines, at) {
                // without `toolchain:` the action installs whatever its own ref names
                wrong(path, at + 1, "stable");
            }
        }
    }
}

/// Whether the YAML step around line `at` (before or after it) has a `toolchain:`.
fn step_has_toolchain(lines: &[&str], at: usize) -> bool {
    let indent = |l: &str| l.len() - l.trim_start().len();
    let starts_item = |l: &str| l.trim_start().starts_with('-');
    let Some(line) = lines.get(at) else { return false };
    let dash = if starts_item(line) { indent(line) } else { indent(line).saturating_sub(2) };
    let first = (0..=at).rev().find(|i| lines.get(*i).is_some_and(|l| starts_item(l) && indent(l) <= dash)).unwrap_or(at);
    lines
        .iter()
        .enumerate()
        .skip(first)
        .take_while(|(i, l)| *i <= at || l.trim().is_empty() || indent(l) > dash)
        .any(|(_, l)| l.contains("toolchain:"))
}

fn corpus(repo: &Repo, pinned: &[(&str, &str, &str)], found: &mut Found) {
    let list = "xtask/src/main.rs";
    let mut names = BTreeSet::new();
    for (folder, name, sha256) in pinned {
        if !names.insert((*folder, *name)) {
            add(found, "corpus", list, name, format!("`{folder}/{name}` is pinned twice"));
        }
        if sha256.len() != 64 || !sha256.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')) {
            add(found, "corpus", list, name, format!("`{folder}/{name}` has no 64-character lower-case sha256"));
        }
    }
    let known: BTreeSet<&str> = pinned.iter().map(|p| p.1).collect();
    let sources = repo.iter().filter(|(p, _)| (p.starts_with("crates/") || p.starts_with("apps/")) && extension(p) == "rs");
    for (path, file) in sources {
        for (n, line) in file.text.lines().enumerate() {
            // the text between each pair of quotes
            let line = line.replace("'\"'", "").replace("\\\"", "");
            for literal in line.split('"').skip(1).step_by(2) {
                let name = file_name(literal);
                let ext = extension(name);
                // the corpus naming scheme: the type again as the first word (`cr3-canon-….cr3`, `arw6-….arw`)
                let first = name.split_once('-').map(|(first, _)| first.trim_end_matches(|c: char| c.is_ascii_digit()));
                let ours = CORPUS_TYPES.iter().any(|t| *t == ext && first == Some(t.trim_end_matches(|c: char| c.is_ascii_digit())));
                if ours && !name.contains(['{', ' ']) && !known.contains(name) {
                    add(found, "corpus", path, name, format!("line {}: `{name}` is not a pinned corpus file", n + 1));
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "rules_tests.rs"]
mod tests;
