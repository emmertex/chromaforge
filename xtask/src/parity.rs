//! `cargo xtask parity [--write]`: check `docs/parity-checklist.md` (`cmd:`/`ctl:`/paths) and `docs/gaps.md` uniqueness.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

pub const DOC: &str = "docs/parity-checklist.md";
pub const GAPS: &str = "docs/gaps.md";
const BEGIN: &str = "<!-- parity:summary -->";
const END: &str = "<!-- /parity:summary -->";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Done,
    Partial,
    Missing,
    OutOfScope,
}

impl Status {
    fn parse(cell: &str) -> Option<Status> {
        let c = cell.trim_start();
        [("✅", Status::Done), ("🟡", Status::Partial), ("⬜", Status::Missing), ("🚫", Status::OutOfScope)]
            .into_iter()
            .find(|(e, _)| c.starts_with(e))
            .map(|(_, s)| s)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ref {
    Cmd(String),
    Ctl(String),
    /// Repository-relative path, optional 1-based line.
    Path(String, Option<usize>),
}

#[derive(Clone, Debug)]
pub struct Row {
    pub id: String,
    pub tier: String,
    pub status: Status,
    pub section: String,
}

#[derive(Debug, Default)]
pub struct Doc {
    pub rows: Vec<Row>,
    /// (line, reference) for every reference anywhere in the document.
    pub refs: Vec<(usize, Ref)>,
    pub errors: Vec<String>,
}

fn is_row_id(s: &str) -> bool {
    let Some((prefix, rest)) = s.split_once('-') else { return false };
    matches!(prefix, "LR" | "LRC" | "MENU" | "KEY" | "KEYC" | "IMM" | "CF")
        && !rest.is_empty()
        && rest.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '-')
}

/// Directories whose paths are checked (others, e.g. `plan/`, are ignored).
const CHECKED_DIRS: &[&str] = &["crates/", "apps/", "docs/", "xtask/", "assets/"];

/// A concrete id (not a placeholder such as `cmd:<id>` in prose).
fn concrete(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '*'))
}

fn classify(span: &str) -> Option<Ref> {
    if let Some(id) = span.strip_prefix("cmd:").filter(|id| concrete(id)) {
        return Some(Ref::Cmd(id.to_string()));
    }
    if let Some(id) = span.strip_prefix("ctl:").filter(|id| concrete(id)) {
        return Some(Ref::Ctl(id.to_string()));
    }
    if CHECKED_DIRS.iter().any(|d| span.starts_with(d)) && !span.contains(' ') {
        return Some(match span.rsplit_once(':') {
            Some((p, l)) if l.parse::<usize>().is_ok() => Ref::Path(p.to_string(), l.parse().ok()),
            _ => Ref::Path(span.to_string(), None),
        });
    }
    None
}

/// Inline-code spans of one line (single backticks).
fn code_spans(line: &str) -> Vec<&str> {
    line.split('`').skip(1).step_by(2).collect()
}

pub fn parse(md: &str) -> Doc {
    let mut doc = Doc::default();
    let mut section = String::new();
    let mut seen = HashSet::new();
    let mut in_comment = false;
    for (i, line) in md.lines().enumerate() {
        let n = i + 1;
        let t = line.trim();
        if t.starts_with("<!--") && !t.contains("-->") {
            in_comment = true;
        }
        if in_comment {
            in_comment = !t.contains("-->");
            continue;
        }
        if let Some(h) = t.strip_prefix("## ") {
            section = h.trim().to_string();
            continue;
        }
        for span in code_spans(line) {
            if let Some(r) = classify(span) {
                doc.refs.push((n, r));
            }
        }
        if !t.starts_with('|') {
            continue;
        }
        let cells: Vec<&str> = t.trim_matches('|').split('|').map(str::trim).collect();
        let Some(id) = cells.first().copied().filter(|c| is_row_id(c)) else { continue };
        if cells.len() < 6 {
            doc.errors.push(format!("{DOC}:{n}: {id}: expected 6 columns (Id | Feature | Tier | Status | Evidence | Notes)"));
            continue;
        }
        let Some(status) = Status::parse(cells[3]) else {
            doc.errors.push(format!("{DOC}:{n}: {id}: status `{}` is not one of ✅ 🟡 ⬜ 🚫", cells[3]));
            continue;
        };
        if !seen.insert(id.to_string()) {
            doc.errors.push(format!("{DOC}:{n}: duplicate id {id}"));
        }
        doc.rows.push(Row { id: id.to_string(), tier: cells[2].to_string(), status, section: section.clone() });
    }
    doc
}

/// Ids in the menu tables (`("view.detail", "Detail", Some("D"), "View"),` lines): the language
/// commands live in their own table, which the Language menu builds from the i18n language list.
pub fn ui_command_ids(menus_rs: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for table in [
        "pub const UI_COMMANDS",
        "pub const LANGUAGE_COMMANDS",
        "pub const SHELL_COMMANDS",
        "pub const COMMANDS",
        // the fork's tables (menus_fork.rs): the grading modes and its Edit sections
        "const GRADING_COMMANDS",
        "const EDIT_SECTIONS",
        "const PLUGIN_COMMANDS",
    ] {
        let Some(start) = menus_rs.find(table) else { continue };
        let body = &menus_rs[start..];
        let body = &body[..body.find("];").unwrap_or(body.len())];
        // Match tuple anywhere in body (rustfmt may single-line); exclude `Some("D")`.
        for (at, _) in body.match_indices("(\"") {
            let element_start = at > 0 && !body[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_' || c == '.');
            if element_start && let Some((id, _)) = body[at + 2..].split_once('"') {
                ids.push(id.to_string());
            }
        }
    }
    ids
}

fn known(set: &BTreeSet<String>, id: &str) -> bool {
    match id.strip_suffix('*') {
        Some(prefix) => set.iter().any(|s| s.starts_with(prefix)),
        None => set.contains(id),
    }
}

/// Reference problems (empty = OK). `file_lines` returns a repository file's line count (None = missing).
pub fn check(doc: &Doc, commands: &BTreeSet<String>, controls: &BTreeSet<String>, file_lines: impl Fn(&str) -> Option<usize>) -> Vec<String> {
    let mut out = doc.errors.clone();
    for (n, r) in &doc.refs {
        match r {
            Ref::Cmd(id) if !known(commands, id) => out.push(format!("{DOC}:{n}: unknown command `cmd:{id}`")),
            Ref::Ctl(id) if !known(controls, id) => out.push(format!("{DOC}:{n}: unknown develop control `ctl:{id}`")),
            Ref::Path(p, line) => match (file_lines(p), line) {
                (None, _) => out.push(format!("{DOC}:{n}: missing path `{p}`")),
                (Some(len), Some(l)) if *l == 0 || *l > len => out.push(format!("{DOC}:{n}: `{p}:{l}` is past the end ({len} lines)")),
                _ => {}
            },
            _ => {}
        }
    }
    out
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Counts {
    pub done: usize,
    pub partial: usize,
    pub missing: usize,
    pub oos: usize,
    pub p0: (usize, usize),
    pub p1: (usize, usize),
}

impl Counts {
    fn add(&mut self, r: &Row) {
        match r.status {
            Status::Done => self.done += 1,
            Status::Partial => self.partial += 1,
            Status::Missing => self.missing += 1,
            Status::OutOfScope => self.oos += 1,
        }
        let done = usize::from(r.status == Status::Done);
        match r.tier.as_str() {
            "P0" => self.p0 = (self.p0.0 + done, self.p0.1 + 1),
            "P1" => self.p1 = (self.p1.0 + done, self.p1.1 + 1),
            _ => {}
        }
    }
}

/// Per-section counts in document order, plus the total.
pub fn summarize(doc: &Doc) -> (Vec<(String, Counts)>, Counts) {
    let mut sections: Vec<(String, Counts)> = Vec::new();
    let mut total = Counts::default();
    for r in &doc.rows {
        if sections.last().is_none_or(|(s, _)| *s != r.section) {
            sections.push((r.section.clone(), Counts::default()));
        }
        sections.last_mut().expect("pushed").1.add(r);
        total.add(r);
    }
    (sections, total)
}

fn pct((done, n): (usize, usize)) -> String {
    match (done * 100 + n / 2).checked_div(n) {
        Some(p) => format!("{done}/{n} ({p}%)"),
        None => "—".into(),
    }
}

pub fn summary_table(doc: &Doc) -> String {
    let (sections, total) = summarize(doc);
    let mut s = String::from("| Section | ✅ | 🟡 | ⬜ | 🚫 | P0 done | P1 done |\n|---|---:|---:|---:|---:|---:|---:|\n");
    let row =
        |name: &str, c: &Counts| format!("| {name} | {} | {} | {} | {} | {} | {} |\n", c.done, c.partial, c.missing, c.oos, pct(c.p0), pct(c.p1));
    for (name, c) in &sections {
        s += &row(name, c);
    }
    s += &row("**Total**", &total);
    s += &format!("\n{}\n", weighted_line(doc));
    s
}

/// Weighted completion of the in-scope rows (✅ = 1, 🟡 = ½, ⬜ = 0; 🚫 left out) for `tier`
/// (`None` = all): (percent, rows).
pub fn weighted(doc: &Doc, tier: Option<&str>) -> (f64, usize) {
    let rows: Vec<&Row> = doc.rows.iter().filter(|r| r.status != Status::OutOfScope && tier.is_none_or(|t| r.tier == t)).collect();
    let score: f64 = rows
        .iter()
        .map(|r| match r.status {
            Status::Done => 1.0,
            Status::Partial => 0.5,
            _ => 0.0,
        })
        .sum();
    (if rows.is_empty() { 0.0 } else { score * 100.0 / rows.len() as f64 }, rows.len())
}

/// "Weighted completion: 65.7% of 500 rows (P0 …, P1 …, P2 …)".
pub fn weighted_line(doc: &Doc) -> String {
    let (all, n) = weighted(doc, None);
    let tiers: Vec<String> = ["P0", "P1", "P2"]
        .iter()
        .filter_map(|t| Some(weighted(doc, Some(t))).filter(|w| w.1 > 0).map(|(p, n)| format!("{t} {p:.1}% of {n}")))
        .collect();
    format!("Weighted completion (✅ = 1, 🟡 = ½, 🚫 left out): **{all:.1}%** of {n} in-scope rows — {}.", tiers.join(" · "))
}

/// Replace the summary between the markers.
pub fn with_summary(md: &str, table: &str) -> Option<String> {
    let b = md.find(BEGIN)? + BEGIN.len();
    let e = md[b..].find(END)? + b;
    Some(format!("{}\n{}{}", &md[..b], table, &md[e..]))
}

/// Gap numbers listed more than once in the `## Ranked` table of `docs/gaps.md` (a row's first
/// cell is its number, `B` marking a beta blocker: `| 10 B | …`).
pub fn check_gaps(md: &str) -> Vec<String> {
    let mut first: HashMap<u32, usize> = HashMap::new();
    let mut problems = Vec::new();
    let mut ranked = false;
    for (i, line) in md.lines().enumerate() {
        if let Some(heading) = line.strip_prefix("## ") {
            ranked = heading.trim() == "Ranked";
            continue;
        }
        let Some(cell) = line.strip_prefix('|').and_then(|r| r.split('|').next()) else { continue };
        let cell = cell.trim();
        let Ok(n) = cell.strip_suffix(" B").unwrap_or(cell).trim().parse::<u32>() else { continue };
        if !ranked {
            continue;
        }
        match first.get(&n) {
            Some(at) => problems.push(format!("{GAPS}:{}: gap {n} is listed again (first at line {at}): keep one row per gap", i + 1)),
            None => {
                first.insert(n, i + 1);
            }
        }
    }
    problems
}

/// With this env var (after the brand's prefix) set to a file, the test [`IDS_TEST`] writes the ids there.
const IDS_ENV: &str = "PARITY_IDS";
/// The test, in lcc-engine and in lcc-ui-egui, that lists the command and control ids.
const IDS_TEST: &str = "tests_parity_ids::parity_ids";

/// A test binary with [`IDS_TEST`] in it, and its package's folder.
pub struct IdsBinary {
    pub exe: PathBuf,
    pub package: PathBuf,
}

/// The command and control ids the tracker's `cmd:` and `ctl:` references are checked against.
#[derive(Debug)]
struct Ids {
    commands: BTreeSet<String>,
    controls: BTreeSet<String>,
}

/// The file [`IDS_TEST`] writes: `{"commands": [id, …], "controls": [id, …]}`. A missing or empty list
/// is an error: checked against it, every reference would look broken.
fn parse_ids(json: &str) -> Result<Ids, String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| format!("bad JSON: {e}"))?;
    let list = |key: &str| -> Result<BTreeSet<String>, String> {
        let items = v[key].as_array().filter(|a| !a.is_empty()).ok_or_else(|| format!("no {key} listed"))?;
        items.iter().map(|id| id.as_str().map(str::to_string).ok_or_else(|| format!("{key}: an id that is no string"))).collect()
    };
    Ok(Ids { commands: list("commands")?, controls: list("controls")? })
}

/// The ids from a test binary the gate's test step has just built. Running it takes seconds; building the
/// CLI to print them takes minutes. They are the engine's commands only, so none the CLI would not list.
fn ids_from_tests(root: &Path, tests: &IdsBinary) -> Result<Ids, String> {
    let dir = crate::ci_report::dir(root);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let file = dir.join("parity-ids.json");
    // a file left by an earlier run must not stand in for this one
    match std::fs::remove_file(&file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("{}: {e}", file.display())),
        _ => {}
    }
    let status = std::process::Command::new(&tests.exe)
        .args(["--exact", IDS_TEST, "--quiet"])
        .current_dir(&tests.package)
        .env("CARGO_MANIFEST_DIR", &tests.package)
        .env(crate::env_name(IDS_ENV), &file)
        .status()
        .map_err(|e| format!("{}: {e}", tests.exe.display()))?;
    if !status.success() {
        return Err(format!("{IDS_TEST}: exited with {status}"));
    }
    // (a test binary with no such test exits well and writes nothing)
    parse_ids(&std::fs::read_to_string(&file).map_err(|e| format!("{IDS_TEST} wrote nothing: {}: {e}", file.display()))?)
}

/// The problems to report: none when the test build's lists have everything cited. Otherwise, or
/// without those lists, what checking against the CLI's own finds.
fn confirmed(from_tests: Option<Vec<String>>, from_cli: impl FnOnce() -> Result<Vec<String>, String>) -> Result<Vec<String>, String> {
    match from_tests {
        Some(found) if found.is_empty() => Ok(found),
        found => {
            if found.is_some() {
                eprintln!("note: parity found problems in the test build's lists, so it checks them against the CLI's own");
            }
            from_cli()
        }
    }
}

/// The ids as the CLI lists them, building it first.
fn ids_from_cli() -> Result<Ids, String> {
    let cli = cli_as_tests_build_it();
    Ok(Ids { commands: registry(cli.as_deref(), "commands")?, controls: registry(cli.as_deref(), "controls")? })
}

/// Reuse SIL test binary if available to avoid a duplicate build.
fn cli_as_tests_build_it() -> Option<std::path::PathBuf> {
    let out = crate::cargo()
        .args(["test", "-q", "-p", "lcc-cli", "--test", "sil", "--no-run", "--message-format=json-render-diagnostics"])
        .stderr(std::process::Stdio::inherit())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok()).find_map(|m| {
        let bin = m["reason"] == "compiler-artifact"
            && m["target"]["kind"].as_array().is_some_and(|k| k.iter().any(|k| k == "bin"))
            && m["target"]["name"] == "app-cli";
        bin.then(|| m["executable"].as_str().map(std::path::PathBuf::from)).flatten()
    })
}

fn registry(cli: Option<&Path>, what: &str) -> Result<BTreeSet<String>, String> {
    let out = match cli {
        Some(exe) => std::process::Command::new(exe).args([what, "--json"]).output(),
        None => crate::cargo().args(["run", "-q", "-p", "lcc-cli", "--", what, "--json"]).output(),
    }
    .map_err(|e| format!("app-cli {what}: {e}"))?;
    if !out.status.success() {
        return Err(format!("app-cli {what} --json failed:\n{}", String::from_utf8_lossy(&out.stderr)));
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).map_err(|e| format!("app-cli {what}: bad JSON: {e}"))?;
    Ok(v.as_array().into_iter().flatten().filter_map(|c| c["id"].as_str().map(str::to_string)).collect())
}

/// `tests`: a test binary this run has just built, to take the ids from. A reference not found in them
/// is checked against the CLI's own lists before anything is reported.
pub fn run(root: &Path, write: bool, tests: Option<&IdsBinary>) -> Result<(), String> {
    let path = root.join(DOC);
    let md = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let doc = parse(&md);
    let menus = std::fs::read_to_string(root.join("crates/ui-egui/src/menus.rs")).map_err(|e| format!("menus.rs: {e}"))?;
    // UI commands are read from the source: the CLI lists only the headless ones
    let mut parsed = ui_command_ids(&menus);
    // the module shell's commands (crates/ui-egui/src/module.rs)
    let shell = std::fs::read_to_string(root.join("crates/ui-egui/src/module.rs")).map_err(|e| format!("module.rs: {e}"))?;
    parsed.extend(ui_command_ids(&shell));
    // the Map module's commands (crates/ui-egui/src/map/mod.rs)
    let map = std::fs::read_to_string(root.join("crates/ui-egui/src/map/mod.rs")).map_err(|e| format!("map/mod.rs: {e}"))?;
    parsed.extend(ui_command_ids(&map));
    // the fork's module command tables (Print, saved creations)
    for f in ["crates/ui-egui/src/print_ui.rs", "crates/ui-egui/src/creations_ui.rs"] {
        parsed.extend(ui_command_ids(&std::fs::read_to_string(root.join(f)).map_err(|e| format!("{f}: {e}"))?));
    }
    // the fork's own UI commands (grading modes, its Edit sections)
    let fork = std::fs::read_to_string(root.join("crates/ui-egui/src/menus_fork.rs")).map_err(|e| format!("menus_fork.rs: {e}"))?;
    parsed.extend(ui_command_ids(&fork));
    let check_against = |mut ids: Ids| {
        ids.commands.extend(parsed.iter().cloned());
        check(&doc, &ids.commands, &ids.controls, |p| {
            let full = root.join(p);
            if full.is_dir() { Some(0) } else { std::fs::read_to_string(full).ok().map(|s| s.lines().count()) }
        })
    };
    let from_tests = tests.and_then(|tests| match ids_from_tests(root, tests) {
        Ok(ids) => Some(ids),
        Err(e) => {
            eprintln!("note: parity can't take the ids from the test build, so it builds the CLI for them: {e}");
            None
        }
    });
    let mut problems = confirmed(from_tests.map(check_against), || ids_from_cli().map(check_against))?;
    let gaps = std::fs::read_to_string(root.join(GAPS)).map_err(|e| format!("{GAPS}: {e}"))?;
    problems.extend(check_gaps(&gaps));

    let table = summary_table(&doc);
    println!("Lightroom parity ({DOC}): {} rows, {} references\n", doc.rows.len(), doc.refs.len());
    print!("{table}");
    if write {
        let new = with_summary(&md, &table).ok_or_else(|| format!("{DOC}: summary markers `{BEGIN}` … `{END}` not found"))?;
        if new != md {
            std::fs::write(&path, new).map_err(|e| format!("{}: {e}", path.display()))?;
            println!("\nupdated the summary in {DOC}");
        }
    } else if with_summary(&md, &table).is_some_and(|new| new != md) {
        println!("\nnote: the summary in {DOC} is stale — run `cargo xtask parity --write`");
    }
    // Ids from the Lightroom Classic feature catalog that have no row yet (only a warning).
    let catalog = root.join("plan/lightroom-classic/feature-catalog.md");
    if let Ok(cat) = std::fs::read_to_string(&catalog) {
        let have: HashSet<&str> = doc.rows.iter().map(|r| r.id.as_str()).collect();
        let missing: Vec<&str> = cat
            .lines()
            .filter_map(|l| l.trim().strip_prefix("| ")?.split(['|', ' ']).next())
            .filter(|id| id.starts_with("LR-") && !have.contains(id))
            .collect();
        if !missing.is_empty() {
            println!("\nwarning: catalog ids without a row: {}", missing.join(", "));
        }
    }
    if problems.is_empty() {
        println!("\nOK: every command, control and path referenced in {DOC} exists; {GAPS} lists each gap once.");
        Ok(())
    } else {
        println!();
        for p in &problems {
            println!("  - {p}");
        }
        Err(format!("{} problem(s) in {DOC} / {GAPS}", problems.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_listed_ids_are_read() {
        let ids = parse_ids(r#"{"commands": ["a.b", "c.d", "a.b"], "controls": ["light.exposure"]}"#).unwrap();
        assert_eq!(ids.commands.iter().collect::<Vec<_>>(), ["a.b", "c.d"]);
        assert_eq!(ids.controls.iter().collect::<Vec<_>>(), ["light.exposure"]);
    }

    #[test]
    fn only_a_clean_check_against_the_test_build_skips_the_cli() {
        let found = |p: &str| vec![p.to_owned()];
        assert_eq!(confirmed(Some(Vec::new()), || Err("built the CLI".to_owned())), Ok(Vec::new()));
        // what the test build's lists lack is not reported unless the CLI's lack it too
        assert_eq!(confirmed(Some(found("cmd:app.export")), || Ok(Vec::new())), Ok(Vec::new()));
        assert_eq!(confirmed(Some(found("a")), || Ok(found("b"))), Ok(found("b")));
        assert_eq!(confirmed(None, || Ok(found("b"))), Ok(found("b")));
        assert_eq!(confirmed(None, || Err("no CLI".to_owned())), Err("no CLI".to_owned()));
    }

    #[test]
    fn a_binary_without_the_test_gives_no_ids() {
        let root = std::env::temp_dir().join(format!("xtask-parity-ids-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        // this test binary has no such test: it exits well and writes nothing, as after a rename
        let this = IdsBinary { exe: std::env::current_exe().unwrap(), package: root.clone() };
        let e = ids_from_tests(&root, &this).map(drop).unwrap_err();
        assert!(e.contains("wrote nothing"), "{e}");
        // nor may the file an earlier run left stand in
        std::fs::write(crate::ci_report::dir(&root).join("parity-ids.json"), r#"{"commands": ["a"], "controls": ["b"]}"#).unwrap();
        assert!(ids_from_tests(&root, &this).is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_list_that_would_break_every_reference_is_an_error() {
        for bad in [
            "",
            "[]",
            "not json",
            r#"{"controls": ["x"]}"#,
            r#"{"commands": ["x"]}"#,
            r#"{"commands": [], "controls": ["x"]}"#,
            r#"{"commands": ["x"], "controls": []}"#,
            r#"{"commands": "x", "controls": ["x"]}"#,
            r#"{"commands": ["x", 1], "controls": ["x"]}"#,
        ] {
            assert!(parse_ids(bad).is_err(), "{bad}");
        }
    }

    const SAMPLE: &str = "\
# Tracker

Prose mentioning `cmd:edit.undo`, placeholders `cmd:<id>` / `ctl:` and `plan/lightroom/03.md` (not checked) and `rating:3`.

<!-- parity:summary -->
old
<!-- /parity:summary -->

<!--
| LR-IGNORED-ROW | in a comment | P0 | ✅ | `cmd:nope` | |
-->

## A. Import (IMP)

| Id | Feature | Tier | Status | Evidence | Missing / notes |
|---|---|---|---|---|---|
| LR-IMP-ONE | One | P0 | ✅ | `cmd:library.import`, `crates/engine/src/import.rs:12` | |
| LR-IMP-TWO | Two | P1 | 🟡 | `ctl:light.*` | partial |
| LR-IMP-THREE | Three | OOS | 🚫 | | |

| Action | Ours | Theirs |
|---|---|---|
| Pick flag | P | Z |

## B. Library (LIB)

| Id | Feature | Tier | Status | Evidence | Missing / notes |
|---|---|---|---|---|---|
| LR-LIB-ONE | One | P0 | ⬜ | `cmd:album.nope` | |
| LR-LIB-ONE | Dup | P1 | done | | |
| KEY-SHORT | too | few |
";

    fn set(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_rows_sections_and_statuses() {
        let d = parse(SAMPLE);
        let ids: Vec<&str> = d.rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["LR-IMP-ONE", "LR-IMP-TWO", "LR-IMP-THREE", "LR-LIB-ONE"]);
        assert_eq!(d.rows[0].section, "A. Import (IMP)");
        assert_eq!(d.rows[3].section, "B. Library (LIB)");
        assert_eq!(d.rows[1].status, Status::Partial);
        assert_eq!(d.rows[2].status, Status::OutOfScope);
        assert_eq!(d.rows[1].tier, "P1");
        // the bad-status duplicate and the short row are errors; the comment row is ignored
        assert_eq!(d.errors.len(), 2, "{:?}", d.errors);
        assert!(d.errors.iter().any(|e| e.contains("status `done`")));
        assert!(d.errors.iter().any(|e| e.contains("KEY-SHORT")));
    }

    #[test]
    fn gaps_are_listed_once() {
        let md = "\
# Gaps

## Ranked

| # | Gap | Hours |
|---:|---|---:|
| 1 B | one | 3 |
| 2 | two | 4 |
| 2 | two, as the other branch left it | 5 |
| 10 B | ten | 6 |
| 10 B | ten again | 6 |

## Closed recently

| # | Gap |
|---|---|
| 1 | an old one, numbered as it was |
";
        let p = check_gaps(md);
        assert_eq!(p.len(), 2, "{p:?}");
        assert!(p[0].contains(":9: gap 2 is listed again (first at line 8)"), "{p:?}");
        assert!(p[1].contains(":11: gap 10 is listed again (first at line 10)"), "{p:?}");
        assert!(check_gaps("## Ranked\n\n| 1 | a |\n| 2 B | b |\n").is_empty());
    }

    #[test]
    fn collects_references_everywhere() {
        let d = parse(SAMPLE);
        let refs: Vec<&Ref> = d.refs.iter().map(|(_, r)| r).collect();
        assert!(refs.contains(&&Ref::Cmd("edit.undo".into())));
        assert!(refs.contains(&&Ref::Path("crates/engine/src/import.rs".into(), Some(12))));
        assert!(refs.contains(&&Ref::Ctl("light.*".into())));
        assert!(!refs.iter().any(|r| matches!(r, Ref::Cmd(id) if id == "nope")), "comment rows are skipped");
        assert!(!refs.iter().any(|r| matches!(r, Ref::Path(p, _) if p.starts_with("plan/"))));
        assert_eq!(refs.len(), 5);
    }

    #[test]
    fn check_reports_unknown_ids_and_paths() {
        let d = parse(SAMPLE);
        let cmds = set(&["edit.undo", "library.import"]);
        let ctls = set(&["light.exposure"]);
        let problems = check(&d, &cmds, &ctls, |p| (p == "crates/engine/src/import.rs").then_some(100));
        let unknown: Vec<&String> = problems.iter().filter(|p| p.contains("unknown")).collect();
        assert_eq!(unknown.len(), 1, "{problems:?}");
        assert!(unknown[0].contains("cmd:album.nope"));
        // a line past the end of the file is stale too
        let short = check(&d, &cmds, &ctls, |_| Some(5));
        assert!(short.iter().any(|p| p.contains("import.rs:12")));
        // missing files and unknown controls
        let none = check(&d, &cmds, &set(&[]), |_| None);
        assert!(none.iter().any(|p| p.contains("missing path")));
        assert!(none.iter().any(|p| p.contains("ctl:light.*")));
    }

    #[test]
    fn summary_counts_and_rewrites_between_markers() {
        let d = parse(SAMPLE);
        let (sections, total) = summarize(&d);
        assert_eq!(sections.len(), 2);
        assert_eq!(sections[0].1, Counts { done: 1, partial: 1, missing: 0, oos: 1, p0: (1, 1), p1: (0, 1) });
        assert_eq!(total.p0, (1, 2));
        let table = summary_table(&d);
        assert!(table.contains("| A. Import (IMP) | 1 | 1 | 0 | 1 | 1/1 (100%) | 0/1 (0%) |"), "{table}");
        assert!(table.contains("| **Total** | 1 | 1 | 1 | 1 | 1/2 (50%) | 0/1 (0%) |"), "{table}");
        // three in-scope rows: 1 + ½ + 0
        assert_eq!(weighted(&d, None), (50.0, 3));
        assert_eq!(weighted(&d, Some("P0")), (50.0, 2));
        assert!(table.contains("**50.0%** of 3 in-scope rows — P0 50.0% of 2 · P1 50.0% of 1."), "{table}");
        let new = with_summary(SAMPLE, &table).unwrap();
        assert!(!new.contains("\nold\n"));
        assert!(new.contains(&format!("{BEGIN}\n{table}{END}")));
        assert_eq!(with_summary(&new, &table).unwrap(), new, "idempotent");
    }

    #[test]
    fn reads_ui_command_ids() {
        let src = "pub const UI_COMMANDS: &[UiCommand] = &[\n    (\"view.detail\", \"Detail\", Some(\"D\"), \"View\"),\n    (\"app.about\", \"About\", None, \"\"),\n];\nfn x() { (\"not.this\", 1); }";
        assert_eq!(ui_command_ids(src), ["view.detail", "app.about"]);
        let languages =
            "pub const LANGUAGE_COMMANDS: &[UiCommand] = &[\n    (\"app.language.english\", Locale::En.name(), None, \"Edit>Language\"),\n];\n";
        assert_eq!(ui_command_ids(&format!("{languages}{src}")), ["view.detail", "app.about", "app.language.english"]);
    }

    /// The real menu tables yield ids, each once.
    #[test]
    fn menus_rs_ui_command_ids_are_found_and_unique() {
        let menus = include_str!("../../crates/ui-egui/src/menus.rs");
        let ids = ui_command_ids(menus);
        assert!(!ids.is_empty(), "no ui command ids found in menus.rs");
        let mut seen = std::collections::HashSet::new();
        for id in &ids {
            assert!(seen.insert(id), "{id} is listed twice");
        }
    }
}
