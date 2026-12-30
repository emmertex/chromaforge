//! `cargo xtask quarantine check|filter|test [--platform P]`: manage known-flaky tests (`ci/quarantine.toml`, `docs/ci.md`).

use std::path::Path;

use crate::ci_report;

pub const FILE: &str = "ci/quarantine.toml";
const PLATFORMS: [&str; 3] = ["linux", "macos", "windows"];

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub name: String,
    pub binary: Option<String>,
    pub platforms: Vec<String>,
    pub issue: String,
    pub until: String,
    pub reason: String,
}

impl Entry {
    fn package(&self) -> &str {
        self.name.split_once("::").map_or("", |(p, _)| p)
    }
    fn test_path(&self) -> &str {
        self.name.split_once("::").map_or("", |(_, t)| t)
    }
    pub fn filter(&self) -> String {
        nextest_filter(self.package(), self.binary.as_deref(), self.test_path())
    }
    pub fn issue_link(&self) -> String {
        match (self.issue.strip_prefix('#'), std::env::var("GITHUB_REPOSITORY")) {
            (Some(n), Ok(repo)) if !repo.is_empty() => format!("https://github.com/{repo}/issues/{n}"),
            _ => self.issue.clone(),
        }
    }
    pub fn expired(&self, today: &str) -> bool {
        self.until.as_str() < today
    }
    pub fn applies(&self, platform: &str) -> bool {
        self.platforms.iter().any(|p| p == platform)
    }
}

pub(crate) fn ident_ok(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

pub(crate) fn date_ok(s: &str) -> bool {
    let b = s.as_bytes();
    let digits = |r: std::ops::Range<usize>| b.get(r).is_some_and(|d| d.iter().all(u8::is_ascii_digit));
    let num = |r: std::ops::Range<usize>| s.get(r).and_then(|x| x.parse::<u32>().ok()).unwrap_or(0);
    b.len() == 10
        && digits(0..4)
        && digits(5..7)
        && digits(8..10)
        && b.get(4) == Some(&b'-')
        && b.get(7) == Some(&b'-')
        && (1..=12).contains(&num(5..7))
        && (1..=31).contains(&num(8..10))
}

pub fn parse(text: &str) -> Result<Vec<Entry>, String> {
    let table: toml::Table = text.parse().map_err(|e| format!("{FILE}: {e}"))?;
    let mut errors = Vec::new();
    for key in table.keys() {
        if key != "test" {
            errors.push(format!("unknown top-level key `{key}` (expected [[test]] entries)"));
        }
    }
    let empty = Vec::new();
    let tests = match table.get("test") {
        None => &empty,
        Some(toml::Value::Array(a)) => a,
        Some(_) => return Err(format!("{FILE}: `test` must be an array of tables ([[test]])")),
    };
    let mut entries = Vec::new();
    for (i, t) in tests.iter().enumerate() {
        let at = format!("[[test]] #{}", i + 1);
        let Some(t) = t.as_table() else {
            errors.push(format!("{at}: not a table"));
            continue;
        };
        for key in t.keys() {
            if !["name", "binary", "platforms", "issue", "until", "reason"].contains(&key.as_str()) {
                errors.push(format!("{at}: unknown key `{key}`"));
            }
        }
        let s = |k: &str| t.get(k).and_then(toml::Value::as_str).map(str::to_string);
        let name = s("name").unwrap_or_default();
        let at = if name.is_empty() { at } else { format!("{at} ({name})") };
        let ok_name = name.split_once("::").is_some_and(|(p, rest)| ident_ok(p) && !rest.is_empty() && rest.split("::").all(ident_ok));
        if !ok_name {
            errors.push(format!("{at}: `name` must be `<package>::<test path>` (letters, digits, _ and -)"));
        }
        let binary = s("binary");
        if t.contains_key("binary") && !binary.as_deref().is_some_and(ident_ok) {
            errors.push(format!("{at}: `binary` must be an integration-test target name"));
        }
        let platforms: Vec<String> = t
            .get("platforms")
            .and_then(toml::Value::as_array)
            .map(|a| a.iter().map(|v| v.as_str().unwrap_or("").to_string()).collect())
            .unwrap_or_default();
        if platforms.is_empty() || platforms.iter().any(|p| !PLATFORMS.contains(&p.as_str())) {
            errors.push(format!("{at}: `platforms` must be a non-empty list of {PLATFORMS:?}"));
        }
        let issue = s("issue").unwrap_or_default();
        let number = issue.strip_prefix('#').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        if !(number || issue.starts_with("https://")) || issue.chars().any(char::is_whitespace) {
            errors.push(format!("{at}: `issue` must be the tracking issue (`#N` in this repository, or its https:// URL)"));
        }
        let until = s("until").unwrap_or_default();
        if !date_ok(&until) {
            errors.push(format!("{at}: `until` must be a YYYY-MM-DD date"));
        }
        let reason = s("reason").unwrap_or_default();
        if reason.trim().is_empty() {
            errors.push(format!("{at}: `reason` is required"));
        }
        entries.push(Entry { name, binary, platforms, issue, until, reason });
    }
    for (i, e) in entries.iter().enumerate() {
        if entries.iter().take(i).any(|o| o.name == e.name && o.binary == e.binary) {
            errors.push(format!("duplicate entry `{}`", e.name));
        }
    }
    if errors.is_empty() { Ok(entries) } else { Err(format!("{FILE}:\n  {}", errors.join("\n  "))) }
}

pub fn load(root: &Path) -> Result<Vec<Entry>, String> {
    match std::fs::read_to_string(root.join(FILE)) {
        Ok(text) => parse(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("{FILE}: {e}")),
    }
}

pub fn split<'a>(entries: &'a [Entry], platform: &str, today: &str) -> (Vec<&'a Entry>, Vec<&'a Entry>) {
    let here = entries.iter().filter(|e| e.applies(platform));
    let (expired, active): (Vec<_>, Vec<_>) = here.partition(|e| e.expired(today));
    (active, expired)
}

pub fn gating_filter(active: &[&Entry]) -> Option<String> {
    if active.is_empty() {
        return None;
    }
    let any: Vec<String> = active.iter().map(|e| e.filter()).collect();
    Some(format!("not ({})", any.join(" | ")))
}

/// The nextest filter for one test of `package`; `binary` is its target when that isn't the library.
pub(crate) fn nextest_filter(package: &str, binary: Option<&str>, test: &str) -> String {
    // nextest calls an integration test `package::name`, and a bin, example or bench `package::kind/name`
    let id = binary.map_or_else(|| format!("={package}"), |b| format!("/^{package}::((bin|example|bench)\\/)?{b}$/"));
    format!("(binary_id({id}) & test(={test}))")
}

/// The nextest filters of a run under the quarantine and the run-alone list: the tests that run together (`None`:
/// all of them), then those that run one at a time (`None`: there are none).
pub(crate) fn lanes(active: &[&Entry], alone: &[String]) -> (Option<String>, Option<String>) {
    let quarantined: Vec<String> = active.iter().map(|e| e.filter()).collect();
    let apart: Vec<&str> = quarantined.iter().chain(alone).map(String::as_str).collect();
    let together = (!apart.is_empty()).then(|| format!("not ({})", apart.join(" | ")));
    let one_at_a_time = (!alone.is_empty()).then(|| {
        let listed = format!("({})", alone.join(" | "));
        match gating_filter(active) {
            Some(not_quarantined) => format!("{listed} & {not_quarantined}"),
            None => listed,
        }
    });
    (together, one_at_a_time)
}

pub(crate) fn civil(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

pub fn today() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    civil(i64::try_from(secs / 86_400).unwrap_or(0))
}

pub fn host_platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(windows) {
        "windows"
    } else {
        "linux"
    }
}

fn platform_arg(rest: &[&str]) -> Result<String, String> {
    match rest.iter().position(|a| *a == "--platform") {
        None => Ok(host_platform().to_string()),
        Some(i) => match rest.get(i + 1) {
            Some(p) if PLATFORMS.contains(p) => Ok((*p).to_string()),
            _ => Err(format!("--platform takes one of {PLATFORMS:?}")),
        },
    }
}

fn warn(title: &str, msg: &str) {
    println!("::warning title={title}::{msg}");
}

pub fn nextest_installed() -> bool {
    crate::cargo().args(["nextest", "--version"]).output().is_ok_and(|o| o.status.success())
}

/// One command of the CI `test` step.
struct TestRun {
    command: std::process::Command,
    what: String,
    /// The quarantined test this runs: its failure is a warning.
    quarantined: Option<Entry>,
}

/// The commands of the CI `test` step. Without nextest the doctests are the only one here: the test programs run
/// through [`crate::test_workspace`]. Every one is given the skip log, so a test that skips is in
/// `target/ci/report.json` whichever of them ran it.
fn ci_test_runs(root: &Path, active: &[&Entry], alone: &[String], nextest: bool) -> Vec<TestRun> {
    let mut runs = Vec::new();
    let mut add = |args: &[&str], what: String, quarantined: Option<Entry>| {
        let mut command = crate::cargo();
        command.args(args).env(ci_report::skip_log_env(), ci_report::skip_log(root, "test"));
        runs.push(TestRun { command, what, quarantined });
    };
    let doc = ["test", "--workspace", "--doc"];
    if !nextest {
        add(&doc, "cargo test --workspace --doc".into(), None);
        return runs;
    }
    let all = ["nextest", "run", "--workspace", "--profile", "ci"];
    let (together, one_at_a_time) = lanes(active, alone);
    match together {
        Some(f) => add(&[&all[..], &["-E", &f]].concat(), format!("cargo nextest run --workspace --profile ci -E '{f}'"), None),
        None => add(&all, "cargo nextest run --workspace --profile ci".into(), None),
    }
    // the run-alone list (ci/run-alone.toml): one test at a time, and still gating
    if let Some(f) = one_at_a_time {
        let args = [&all[..], &["--test-threads", "1", "--no-tests", "warn", "-E", &f]].concat();
        add(&args, format!("cargo nextest run --workspace --profile ci --test-threads 1 -E '{f}'"), None);
    }
    add(&doc, "cargo test --workspace --doc".into(), None);
    for e in active {
        let filter = e.filter();
        let args = [&all[..], &["--no-tests", "warn", "-E", &filter]].concat();
        add(&args, format!("quarantined: {}", e.name), Some((*e).clone()));
    }
    runs
}

pub fn ci_test(root: &Path, platform: &str) -> Result<(), String> {
    let entries = load(root)?;
    let nextest = nextest_installed();
    let (active, expired) = split(&entries, platform, &today());
    if nextest {
        for e in &expired {
            warn(
                "Quarantine entry expired",
                &format!("{} expired on {} and gates CI again; fix it or renew the entry ({})", e.name, e.until, e.issue_link()),
            );
        }
    } else {
        eprintln!("quarantine: cargo-nextest is not installed; running the test programs and doctests (no retries, nothing excluded)");
        crate::test_workspace(root, &ci_report::skip_log(root, "test"))?;
    }
    let listed: Vec<String> = crate::run_alone::load(root)?.iter().map(crate::run_alone::Entry::filter).collect();
    let mut runs = ci_test_runs(root, &active, &listed, nextest);
    if nextest && let Some(TestRun { command, what, .. }) = runs.first_mut() {
        // the big tests (ci/big-tests.toml) are held back where memory is short
        let (available_mb, _) = crate::ci_memory_and_jobs();
        let cpus = std::thread::available_parallelism().map_or(4, |n| n.get());
        let inherited = std::env::var_os(crate::big_tests::THREADS_VAR);
        let threads = crate::big_tests::test_threads(command, inherited.as_deref(), cpus);
        let dir = crate::dist::target_dir(root).join("tmp");
        if let Some(config) = crate::big_tests::tool_config(root, &dir, threads, available_mb)? {
            command.args(["--tool-config-file", &config]);
            *what = format!("{what} --tool-config-file '{config}'");
        }
    }
    let mut result = Ok(());
    for TestRun { command, what, quarantined } in runs {
        let ran = crate::run(command, &what);
        match quarantined {
            None => result = result.and(ran),
            Some(e) if ran.is_err() => warn(
                "Quarantined test failed",
                &format!("{} failed on {platform} (quarantined until {}, {}): {}", e.name, e.until, e.issue_link(), e.reason),
            ),
            Some(_) => {}
        }
    }
    result
}

pub fn run(root: &Path, rest: &[&str]) -> Result<(), String> {
    match rest.first().copied() {
        Some("check") => {
            let n = load(root)?.len();
            println!("{FILE}: {n} entr{} ok", if n == 1 { "y" } else { "ies" });
            Ok(())
        }
        Some("filter") => {
            let entries = load(root)?;
            let (active, _) = split(&entries, &platform_arg(rest)?, &today());
            println!("{}", gating_filter(&active).unwrap_or_else(|| "all()".into()));
            Ok(())
        }
        Some("test") => {
            let platform = platform_arg(rest)?;
            // (on its own this is the whole CI run: `target/ci` has to be there for the skip log)
            ci_report::prepare(root)?;
            ci_test(root, &platform)
        }
        _ => Err("usage: cargo xtask quarantine check | filter [--platform P] | test [--platform P]".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r##"
[[test]]
name = "lcc-ui-egui::tests_dialog_fit::export_dialog_is_unchanged_in_a_tall_window"
platforms = ["macos"]
issue = "https://github.com/o/r/issues/1"
until = "2026-10-27"
reason = "window metrics"

[[test]]
name = "lcc-ui-egui::export_hooks_run_off_the_ui_thread_with_an_activity_row"
binary = "plugin_worker"
platforms = ["windows", "linux"]
issue = "#2"
until = "2026-10-01"
reason = "timing"
"##;

    #[test]
    fn parses_and_builds_filters() {
        let e = parse(GOOD).unwrap();
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].filter(), "(binary_id(=lcc-ui-egui) & test(=tests_dialog_fit::export_dialog_is_unchanged_in_a_tall_window))");
        assert_eq!(
            e[1].filter(),
            r"(binary_id(/^lcc-ui-egui::((bin|example|bench)\/)?plugin_worker$/) & test(=export_hooks_run_off_the_ui_thread_with_an_activity_row))"
        );
    }

    #[test]
    fn platform_and_expiry_select_entries() {
        let e = parse(GOOD).unwrap();
        let (active, expired) = split(&e, "macos", "2026-10-13");
        assert_eq!((active.len(), expired.len()), (1, 0));
        assert!(gating_filter(&active).unwrap().starts_with("not ((binary_id(=lcc-ui-egui) &"));
        let (active, expired) = split(&e, "windows", "2026-10-13");
        assert_eq!((active.len(), expired.len()), (0, 1));
        assert_eq!(gating_filter(&active), None);
        let (active, _) = split(&e, "macos", "2026-10-27");
        assert_eq!(active.len(), 1);
        let (active, expired) = split(&e, "macos", "2026-10-28");
        assert_eq!((active.len(), expired.len()), (0, 1));
    }

    /// Without the variable a skip is only a line on stderr: the report counts none and the nightly's skip gate has
    /// nothing to check.
    #[test]
    fn every_ci_test_command_records_the_tests_that_skip() {
        let root = Path::new("/workspace");
        let entries = parse(GOOD).unwrap();
        let active: Vec<&Entry> = entries.iter().collect();
        let listed = ["(binary_id(=a) & test(=b))".to_string()];
        for (nextest, active, alone, commands) in [
            (true, &active[..], &listed[..], 5),
            (true, &active[..], &[], 4),
            (true, &[], &listed[..], 3),
            (true, &[], &[], 2),
            (false, &active[..], &listed[..], 1),
        ] {
            let runs = ci_test_runs(root, active, alone, nextest);
            assert_eq!(runs.len(), commands, "nextest: {nextest}");
            for r in &runs {
                let log = r.command.get_envs().find(|(k, _)| *k == std::ffi::OsStr::new(&ci_report::skip_log_env())).and_then(|(_, v)| v);
                assert_eq!(log, Some(ci_report::skip_log(root, "test").as_os_str()), "`{}` records no skips", r.what);
            }
            assert_eq!(runs.iter().filter(|r| r.quarantined.is_some()).count(), if nextest { active.len() } else { 0 });
            let one_at_a_time = runs.iter().filter(|r| r.quarantined.is_none() && r.command.get_args().any(|a| a == "--test-threads")).count();
            assert_eq!(one_at_a_time, usize::from(nextest && !alone.is_empty()), "the listed tests run alone, and gate");
        }
    }

    #[test]
    fn bad_entries_fail() {
        for bad in [
            "[[test]]\nname = \"nocrate\"\nplatforms=[\"linux\"]\nissue=\"https://x\"\nuntil=\"2026-01-01\"\nreason=\"r\"",
            "[[test]]\nname = \"a::b\"\nplatforms=[\"beos\"]\nissue=\"https://x\"\nuntil=\"2026-01-01\"\nreason=\"r\"",
            "[[test]]\nname = \"a::b\"\nplatforms=[\"linux\"]\nuntil=\"2026-01-01\"\nreason=\"r\"",
            "[[test]]\nname = \"a::b\"\nplatforms=[\"linux\"]\nissue=\"https://x\"\nuntil=\"soon\"\nreason=\"r\"",
            "[[test]]\nname = \"a::b\"\nplatforms=[\"linux\"]\nissue=\"https://x\"\nuntil=\"2026-13-01\"\nreason=\"r\"",
            "[[test]]\nname = \"a::b\"\nplatforms=[\"linux\"]\nissue=\"https://x\"\nuntil=\"2026-01-01\"",
            "[[test]]\nname = \"a::b) | all()\"\nplatforms=[\"linux\"]\nissue=\"https://x\"\nuntil=\"2026-01-01\"\nreason=\"r\"",
            "[[test]]\nname = \"a::b\"\nplatforms=[\"linux\"]\nissue=\"https://x\"\nuntil=\"2026-01-01\"\nreason=\"r\"\nextra=1",
            "[[test]]\nname = \"a::b\"\nplatforms=[\"linux\"]\nissue=\"https://x\"\nuntil=\"2026-01-01\"\nreason=\"r\"\n[[test]]\nname = \"a::b\"\nplatforms=[\"linux\"]\nissue=\"https://x\"\nuntil=\"2026-01-01\"\nreason=\"r\"",
            "test = 3",
            "[[test]]\nname = \"a::b\"\nplatforms=[\"linux\"]\nissue=\"#x\"\nuntil=\"2026-01-01\"\nreason=\"r\"",
        ] {
            assert!(parse(bad).is_err(), "accepted: {bad}");
        }
        assert_eq!(parse("").unwrap(), Vec::new());
    }

    #[test]
    fn civil_dates() {
        assert_eq!(civil(0), "1970-01-01");
        assert_eq!(civil(20_739), "2026-10-13");
        assert_eq!(civil(11_016), "2000-02-29");
    }
}
