//! `cargo xtask process-versions`: verify the process versions are numbered V1 to Vn in order, that `Process::ALL` and
//! `Process::LATEST` agree with that, and that `docs/process-versions.md` has one table row for each, in order.
//!
//! PRs to `staging` run no tests, so this is how two branches that take the same number are caught before they merge.
//! It reads text only: nothing is built. What it can't read is an error, never a pass.

use std::collections::BTreeSet;
use std::path::Path;

use crate::toasts::mask;

const SOURCE: &str = "crates/develop/src/settings.rs";
const DOC: &str = "docs/process-versions.md";
const SECTION: &str = "## Versions";

pub fn run(root: &Path, args: &[&str]) -> Result<(), String> {
    match args {
        [] | ["--check"] => check(root),
        _ => Err("usage: cargo xtask process-versions [--check]".into()),
    }
}

pub fn check(root: &Path) -> Result<(), String> {
    let read = |path: &str| std::fs::read_to_string(root.join(path)).map_err(|e| format!("process-versions: can't read {path}: {e}"));
    let code = parse_source(&read(SOURCE)?)?;
    let rows = parse_doc(&read(DOC)?)?;
    let mut problems = source_problems(&code);
    problems.extend(doc_problems(code.variants.len(), &rows));
    if problems.is_empty() {
        println!("process-versions: OK (V1 to V{}, each with its row in {DOC})", code.variants.len());
        return Ok(());
    }
    for p in &problems {
        eprintln!("{p}");
    }
    Err(format!(
        "process-versions: {} problem(s). A new process takes the next number in `{SOURCE}` (if the base branch has taken yours, \
         take the one after) and adds its row to the table in {DOC}",
        problems.len()
    ))
}

#[derive(Debug, Default, PartialEq)]
struct Source {
    /// `enum Process`, in the order written.
    variants: Vec<String>,
    /// `Process::ALL`.
    all: Vec<String>,
    latest: String,
    /// `Process::version`'s arms: variant and number.
    numbers: Vec<(String, u32)>,
}

/// The text between the end of the first `after` and the next `close` of the same nesting depth as `open`.
fn block<'a>(code: &'a str, after: &str, open: char, close: char) -> Result<&'a str, String> {
    let gone = || format!("process-versions: {SOURCE} no longer has `{after}`, which this check reads");
    let (_, rest) = code.split_once(after).ok_or_else(gone)?;
    let mut depth = 0usize;
    for (i, c) in rest.char_indices() {
        if c == open {
            depth += 1;
        } else if c == close {
            match depth.checked_sub(1) {
                Some(d) => depth = d,
                None => return rest.get(..i).ok_or_else(gone),
            }
        }
    }
    Err(format!("process-versions: `{after}` in {SOURCE} is never closed"))
}

fn items(body: &str) -> impl Iterator<Item = &str> {
    body.split(',').map(str::trim).filter(|s| !s.is_empty())
}

fn parse_source(text: &str) -> Result<Source, String> {
    let code = mask(text);
    let odd = |what: &str, item: &str| format!("process-versions: can't read {what} `{item}` in {SOURCE}");

    let mut variants = Vec::new();
    for v in items(block(&code, "pub enum Process {", '{', '}')?) {
        if !v.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(odd("the variant", v));
        }
        variants.push(v.to_owned());
    }

    let (_, all) = code
        .split_once("pub const ALL: [Process;")
        .ok_or_else(|| format!("process-versions: {SOURCE} no longer has `pub const ALL: [Process; …]`"))?;
    let all = items(block(all, "= [", '[', ']')?)
        .map(|a| a.strip_prefix("Process::").map(str::to_owned).ok_or_else(|| odd("the `Process::ALL` entry", a)))
        .collect::<Result<Vec<_>, _>>()?;

    let latest = code
        .split_once("pub const LATEST: Process = Process::")
        .and_then(|(_, rest)| rest.split_once(';'))
        .map(|(name, _)| name.trim().to_owned())
        .ok_or_else(|| format!("process-versions: {SOURCE} no longer has `pub const LATEST: Process = Process::…;`"))?;

    let version = block(&code, "pub const fn version(self) -> ProcessVersion {", '{', '}')?;
    let mut numbers = Vec::new();
    for arm in items(block(version, "match self {", '{', '}')?) {
        let parsed = arm.split_once("=>").and_then(|(variant, number)| {
            let variant = variant.trim().strip_prefix("Process::")?;
            let number = number.trim().strip_prefix("ProcessVersion(")?.strip_suffix(')')?;
            Some((variant.to_owned(), number.trim().parse().ok()?))
        });
        numbers.push(parsed.ok_or_else(|| odd("the `version` arm", arm))?);
    }

    if variants.is_empty() {
        return Err(format!("process-versions: `enum Process` in {SOURCE} has no variants"));
    }
    Ok(Source { variants, all, latest, numbers })
}

fn source_problems(s: &Source) -> Vec<String> {
    let mut problems = Vec::new();
    for (place, name) in (1u32..).zip(&s.variants) {
        if *name != format!("V{place}") {
            problems.push(format!(
                "{SOURCE}: {name} is in place {place} of `enum Process`, where V{place} belongs (a number is repeated, skipped or out of order)"
            ));
        }
        let numbers: Vec<u32> = s.numbers.iter().filter(|(v, _)| v == name).map(|(_, n)| *n).collect();
        if numbers != [place] {
            problems.push(format!("{SOURCE}: `Process::version` gives {name} {numbers:?}, not [{place}]"));
        }
    }
    for name in &s.variants {
        if !s.all.contains(name) {
            problems.push(format!("{SOURCE}: `Process::ALL` leaves out {name}"));
        }
    }
    if problems.is_empty() && s.all != s.variants {
        let at = s.all.iter().enumerate().find(|(i, a)| s.variants.get(*i) != Some(a)).map_or("", |(_, a)| a.as_str());
        problems.push(format!("{SOURCE}: `Process::ALL` has {at} repeated or out of order"));
    }
    if let Some(last) = s.variants.last().filter(|last| **last != s.latest) {
        problems.push(format!("{SOURCE}: `Process::LATEST` is {}, but the highest process is {last}", s.latest));
    }
    problems
}

/// The version of each row of the table under [`SECTION`], in the order written.
fn parse_doc(text: &str) -> Result<Vec<u32>, String> {
    let mut lines = text.lines();
    if !lines.by_ref().any(|l| l.trim_end() == SECTION) {
        return Err(format!("process-versions: {DOC} has no `{SECTION}` section"));
    }
    // the first table only, up to the first line that ends it: a row anywhere else doesn't render in it, so it isn't one
    let mut table = lines.take_while(|l| !l.starts_with("## ")).skip_while(|l| !l.starts_with('|')).take_while(|l| l.starts_with('|'));
    if !table.next().is_some_and(|l| l.starts_with("| Process |")) || !table.next().is_some_and(|l| l.starts_with("|--")) {
        return Err(format!("process-versions: {DOC} has no `| Process | … |` table under `{SECTION}`"));
    }
    let mut rows = Vec::new();
    for line in table {
        let version = line.strip_prefix("| **V").and_then(|r| r.split_once("**")).and_then(|(n, _)| n.parse().ok());
        rows.push(version.ok_or_else(|| {
            let start: String = line.chars().take(40).collect();
            format!("process-versions: {DOC}: a table row starts `| **V<number>**`, not `{start}`")
        })?);
    }
    if rows.is_empty() {
        return Err(format!("process-versions: the table in {DOC} has no rows"));
    }
    Ok(rows)
}

fn doc_problems(latest: usize, rows: &[u32]) -> Vec<String> {
    let exists = |v: u32| v >= 1 && usize::try_from(v).is_ok_and(|v| v <= latest);
    let mut problems = Vec::new();
    let mut seen = BTreeSet::new();
    let mut previous = 0;
    for &v in rows {
        if !exists(v) {
            problems.push(format!("{DOC}: a row for V{v}, which `enum Process` doesn't have"));
        } else if !seen.insert(v) {
            problems.push(format!("{DOC}: V{v} has two rows"));
        } else if v < previous {
            problems.push(format!("{DOC}: the row for V{v} comes after V{previous}'s; rows go in number order"));
        }
        if exists(v) {
            previous = previous.max(v);
        }
    }
    for v in (1u32..).take(latest) {
        if !seen.contains(&v) {
            problems.push(format!("{DOC}: no row for V{v}"));
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `settings.rs` with these variants and numbers, in the shape the check reads.
    fn source(variants: &[(&str, u32)], all: &[&str], latest: &str) -> String {
        let names: String = variants.iter().map(|(v, _)| format!("    /// About {v}, with a comma and a }}.\n    {v},\n")).collect();
        let arms: String = variants.iter().map(|(v, n)| format!("            Process::{v} => ProcessVersion({n}),\n")).collect();
        let listed: String = all.iter().map(|v| format!("Process::{v}, ")).collect();
        format!(
            "impl ProcessVersion {{\n    pub const LATEST: ProcessVersion = Process::LATEST.version();\n}}\n\
             pub enum Process {{\n{names}}}\n\
             impl Process {{\n    pub const ALL: [Process; {}] = [{listed}];\n    pub const LATEST: Process = Process::{latest};\n\
             \x20   pub const fn version(self) -> ProcessVersion {{\n        match self {{\n{arms}        }}\n    }}\n}}\n",
            all.len()
        )
    }

    fn problems(variants: &[(&str, u32)], all: &[&str], latest: &str) -> String {
        source_problems(&parse_source(&source(variants, all, latest)).unwrap()).join("\n")
    }

    const GOOD: [(&str, u32); 3] = [("V1", 1), ("V2", 2), ("V3", 3)];

    fn doc(rows: &[&str]) -> String {
        let rows: String = rows.iter().map(|v| format!("| **{v}** | Changes. |\n")).collect();
        format!("# Process versions\n\n## Versions\n\n| Process | Changes |\n|---|---|\n{rows}\n## Later\n\n| **V9** | not this table |\n")
    }

    #[test]
    fn numbers_in_order_pass() {
        assert_eq!(problems(&GOOD, &["V1", "V2", "V3"], "V3"), "");
        assert!(doc_problems(3, &parse_doc(&doc(&["V1", "V2", "V3"])).unwrap()).is_empty());
    }

    #[test]
    fn a_repeated_skipped_or_unordered_number_is_named() {
        let all = ["V1", "V2", "V3"];
        assert!(problems(&[("V1", 1), ("V2", 2), ("V3", 2)], &all, "V3").contains("gives V3 [2], not [3]"));
        assert!(problems(&[("V1", 1), ("V2", 2), ("V3", 4)], &all, "V3").contains("gives V3 [4]"));
        assert!(problems(&[("V1", 1), ("V2", 2), ("V4", 4)], &["V1", "V2", "V4"], "V4").contains("V4 is in place 3"));
        assert!(problems(&[("V1", 1), ("V3", 3), ("V2", 2)], &["V1", "V3", "V2"], "V2").contains("V3 is in place 2"));
    }

    #[test]
    fn all_and_latest_must_match_the_variants() {
        assert!(problems(&GOOD, &["V1", "V3"], "V3").contains("`Process::ALL` leaves out V2"));
        assert!(problems(&GOOD, &["V1", "V3", "V2"], "V3").contains("V3 repeated or out of order"));
        assert!(problems(&GOOD, &["V1", "V2", "V3", "V3"], "V3").contains("V3 repeated or out of order"));
        assert!(problems(&GOOD, &["V1", "V2", "V3"], "V2").contains("LATEST` is V2, but the highest process is V3"));
    }

    #[test]
    fn missing_double_unknown_and_unordered_rows_are_named() {
        let check = |rows: &[&str]| doc_problems(3, &parse_doc(&doc(rows)).unwrap()).join("\n");
        assert!(check(&["V1", "V3"]).contains("no row for V2"));
        assert!(check(&["V1", "V2", "V2", "V3"]).contains("V2 has two rows"));
        assert!(check(&["V1", "V2", "V3", "V4"]).contains("a row for V4"));
        assert!(check(&["V0", "V1", "V2", "V3"]).contains("a row for V0"));
        assert!(check(&["V1", "V3", "V2"]).contains("row for V2 comes after V3"));
    }

    #[test]
    fn a_row_outside_the_table_does_not_count() {
        for before in ["\n", "A paragraph.\n\n", "<!--\n"] {
            let detached = doc(&["V1", "V2", "V3"]).replace("| **V3** |", &format!("{before}| **V3** |"));
            assert!(doc_problems(3, &parse_doc(&detached).unwrap()).join("\n").contains("no row for V3"), "after {before:?}");
        }
    }

    #[test]
    fn a_changed_shape_is_an_error_not_a_pass() {
        let good = source(&GOOD, &["V1", "V2", "V3"], "V3");
        for needle in ["pub enum Process {", "pub const ALL: [Process;", "pub const LATEST: Process =", "pub const fn version", "match self {"] {
            let changed = good.replace(needle, "gone");
            assert!(parse_source(&changed).is_err(), "without `{needle}`");
        }
        assert!(parse_source("").is_err());
        assert!(parse_source("pub enum Process {").is_err(), "never closed");
        assert!(parse_source(&good.replace("=> ProcessVersion(2)", "=> Self::two()")).is_err());
        assert!(parse_source(&source(&[], &[], "V1")).is_err(), "no variants");

        let table = doc(&["V1"]);
        assert!(parse_doc("").is_err());
        assert!(parse_doc(&table.replace("## Versions", "## Others")).is_err());
        assert!(parse_doc(&table.replace("| Process |", "| Name |")).is_err());
        assert!(parse_doc(&doc(&[])).is_err(), "no rows");
        assert!(parse_doc(&table.replace("| **V1** |", "| V1 |")).unwrap_err().contains("| V1 |"));
        assert!(parse_doc(&table.replace("| **V1** |", "| **Vé** |")).is_err());
    }

    #[test]
    fn a_missing_file_is_reported_and_the_real_files_pass() {
        let nowhere = std::env::temp_dir().join(format!("xtask-process-versions-{}-none", std::process::id()));
        assert!(check(&nowhere).unwrap_err().contains("can't read crates/develop/src/settings.rs"));
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("xtask is in the workspace");
        check(root).unwrap();
    }
}
