//! The run-alone lane of the gate (`ci/run-alone.toml`, `docs/ci.md` → Run alone). Under nextest (CI) the listed
//! tests are a second, one-at-a-time run (`crate::quarantine::ci_test`). Otherwise each test
//! program runs with as many threads as the machine can take, less the listed tests, which then run one at a time,
//! each in a process of its own (a test can be upset by what another left behind). A
//! test that fails in the first run is run again by itself: passing there is a strike (the step passes and says so),
//! failing there is a failure.
//!
//! Which tests failed comes from libtest's `--logfile`. Only its `ok <name>` lines are used, matched whole against the
//! names `--list` gave: a failure's message can run over several lines in that file, so no `failed` line is read. A run
//! that reports success must also have logged every test it was given. This needs libtest's own harness.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::quarantine::{civil, date_ok, ident_ok};

pub const FILE: &str = "ci/run-alone.toml";
/// More failures than this in one program are not a busy machine: none of them is run again.
const MOST_RERUNS: usize = 5;
/// A test with this many strikes is to be listed.
pub const STRIKES_TO_LIST: usize = 2;
/// How far ahead the review date of a suggested entry is.
const REVIEW_DAYS: i64 = 90;
/// libtest's exit code when tests failed. Anything else (a signal, an abort) is the program failing, not a test.
const TESTS_FAILED: i32 = 101;

/// Why a listed test can't run with the others: a closed set, so that the list can be counted and worked down. A test
/// that also fails alone is broken rather than flaky: it is fixed, and has no kind here.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    /// Passes alone; fails more the more runs beside it.
    Load,
    /// Fails after another test in the same process.
    Order,
    /// Fails with the others and passes alone, and which of the two it is hasn't been found out.
    Unexplained,
}

impl Kind {
    const ALL: [Kind; 3] = [Kind::Load, Kind::Order, Kind::Unexplained];

    /// As written in the list.
    pub fn word(self) -> &'static str {
        match self {
            Kind::Load => "load",
            Kind::Order => "order",
            Kind::Unexplained => "unexplained",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub name: String,
    /// The integration test's (or binary's) target; `None` for the library's unit tests.
    pub binary: Option<String>,
    pub kind: Kind,
    pub reason: String,
    pub review: String,
}

impl Entry {
    /// The nextest filter for this test.
    pub fn filter(&self) -> String {
        let (package, test) = self.name.split_once("::").unwrap_or((&self.name, ""));
        crate::quarantine::nextest_filter(package, self.binary.as_deref(), test)
    }
}

pub fn parse(text: &str) -> Result<Vec<Entry>, String> {
    let table: toml::Table = text.parse().map_err(|e| format!("{FILE}: {e}"))?;
    let mut errors = Vec::new();
    for key in table.keys().filter(|k| *k != "test") {
        errors.push(format!("unknown top-level key `{key}` (expected [[test]] entries)"));
    }
    let empty = Vec::new();
    let tests = match table.get("test") {
        None => &empty,
        Some(toml::Value::Array(a)) => a,
        Some(_) => return Err(format!("{FILE}: `test` must be an array of tables ([[test]])")),
    };
    let mut entries: Vec<Entry> = Vec::new();
    for (i, t) in tests.iter().enumerate() {
        let at = format!("[[test]] #{}", i + 1);
        let Some(t) = t.as_table() else {
            errors.push(format!("{at}: not a table"));
            continue;
        };
        for key in t.keys().filter(|k| !["name", "binary", "kind", "reason", "review"].contains(&k.as_str())) {
            errors.push(format!("{at}: unknown key `{key}`"));
        }
        let s = |k: &str| t.get(k).and_then(toml::Value::as_str).map(str::to_string);
        let name = s("name").unwrap_or_default();
        if !name.split_once("::").is_some_and(|(p, rest)| ident_ok(p) && rest.split("::").all(ident_ok)) {
            errors.push(format!("{at}: `name` must be `<package>::<test path>` (letters, digits, _ and -)"));
        }
        let binary = s("binary");
        if t.contains_key("binary") && !binary.as_deref().is_some_and(ident_ok) {
            errors.push(format!("{at}: `binary` must be a test target's name"));
        }
        let kind = Kind::ALL.into_iter().find(|k| s("kind").as_deref() == Some(k.word()));
        if kind.is_none() {
            let words: Vec<&str> = Kind::ALL.iter().map(|k| k.word()).collect();
            errors.push(format!("{at}: `kind` must be one of {}", words.join(", ")));
        }
        let reason = s("reason").unwrap_or_default();
        if reason.trim().is_empty() {
            errors.push(format!("{at}: `reason` is required"));
        }
        let review = s("review").unwrap_or_default();
        if !date_ok(&review) {
            errors.push(format!("{at}: `review` must be a YYYY-MM-DD date"));
        }
        if entries.iter().any(|o| o.name == name && o.binary == binary) {
            errors.push(format!("duplicate entry `{name}`"));
        }
        // (an entry without a kind is an error above, and no list with errors is returned)
        entries.push(Entry { name, binary, kind: kind.unwrap_or(Kind::Unexplained), reason, review });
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

/// One test program: its package, and its target's name unless it is the library's unit tests.
#[derive(Clone, Copy)]
pub struct Id<'a> {
    pub package: &'a str,
    pub binary: Option<&'a str>,
}

impl Id<'_> {
    /// The listed tests of this program, by test path.
    pub fn listed<'e>(&self, entries: &'e [Entry]) -> Vec<&'e str> {
        entries
            .iter()
            .filter(|e| e.binary.as_deref() == self.binary)
            .filter_map(|e| e.name.split_once("::").filter(|(p, _)| *p == self.package).map(|(_, test)| test))
            .collect()
    }

    /// `test` of this program in words: what the strikes and the report call it.
    pub fn label(&self, test: &str) -> String {
        match self.binary {
            Some(b) => format!("{}::{test} (in {b})", self.package),
            None => format!("{}::{test}", self.package),
        }
    }

    /// The entry to add to [`FILE`] for `test`.
    pub fn entry_text(&self, test: &str, review: &str) -> String {
        let binary = self.binary.map(|b| format!("binary = \"{b}\"\n")).unwrap_or_default();
        format!(
            "[[test]]\nname = \"{}::{test}\"\n{binary}kind = \"{}\"\nreason = \"failed with the other tests and passed alone, {STRIKES_TO_LIST} times\"\nreview = \"{review}\"\n",
            self.package,
            Kind::Unexplained.word()
        )
    }
}

/// The review date of an entry made on `days_since_1970`.
pub fn review_date(days_since_1970: i64) -> String {
    civil(days_since_1970.saturating_add(REVIEW_DAYS))
}

/// How one run of a test program ended.
pub struct Ran {
    /// The exit code; `None` when a signal ended it.
    pub code: Option<i32>,
    /// The tests it logged as `ok`.
    pub passed: BTreeSet<String>,
}

/// A test program as the lane uses it (the built binary; a script in tests).
pub trait Program {
    /// The names `--list` gives; with `ignored`, only the ignored ones.
    fn list(&mut self, ignored: bool) -> Result<BTreeSet<String>, String>;
    fn run(&mut self, args: &[&str]) -> Result<Ran, String>;
}

#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    /// Failed with the other tests, passed alone.
    pub flaky: Vec<String>,
    /// Listed, but no test of that name is in the program.
    pub unknown: Vec<String>,
    /// Why the program's tests failed, when they did.
    pub failure: Option<String>,
}

/// Run `program`'s tests: all but `listed` together, then each of `listed` by itself.
pub fn run(program: &mut dyn Program, listed: &[&str]) -> Result<Outcome, String> {
    let known = program.list(false)?;
    let ignored = program.list(true)?;
    let unknown = listed.iter().filter(|t| !known.contains(**t)).map(|t| (*t).to_owned()).collect();
    let mut out = Outcome { unknown, ..Outcome::default() };
    let alone: Vec<&str> = listed.iter().copied().filter(|t| known.contains(*t) && !ignored.contains(*t)).collect();
    let mut failures = Vec::new();

    // (`--exact` makes each `--skip` a whole name, not a part of one)
    let mut args = vec!["--exact"];
    for &t in &alone {
        args.extend(["--skip", t]);
    }
    let together = program.run(&args)?;
    let failed: Vec<&str> =
        known.iter().map(String::as_str).filter(|t| !ignored.contains(*t) && !alone.contains(t) && !together.passed.contains(*t)).collect();
    match together.code {
        Some(0) => failures.extend(never_passed(&failed)),
        Some(TESTS_FAILED) => {
            if failed.is_empty() {
                failures.push("it failed, but its log names no failing test".to_owned());
            } else if failed.len() > MOST_RERUNS {
                failures.push(format!("{} tests failed, more than the {MOST_RERUNS} that are run again alone", failed.len()));
            } else {
                for name in failed {
                    let again = program.run(&["--exact", name, "--test-threads=1"])?;
                    if again.code == Some(0) && again.passed.contains(name) {
                        out.flaky.push(name.to_owned());
                    } else {
                        failures.push(format!("{name} failed again on its own"));
                    }
                }
            }
        }
        code => failures.push(format!("the test program ended early ({}): nothing is run again", ending(code))),
    }

    for &name in &alone {
        let ran = program.run(&["--exact", name, "--test-threads=1"])?;
        if ran.code == Some(0) {
            let missing: Vec<&str> = [name].into_iter().filter(|t| !ran.passed.contains(*t)).collect();
            failures.extend(never_passed(&missing));
        } else {
            failures.push(format!("{name}, listed in {FILE}, failed on its own"));
        }
    }
    out.failure = (!failures.is_empty()).then(|| failures.join("; "));
    Ok(out)
}

/// Why a run that exited successfully still fails: a test that ends the program with 0 leaves the rest unrun.
fn never_passed(missing: &[&str]) -> Option<String> {
    missing.first().map(|first| format!("it reported success, but {} test(s) never logged as passed (first: {first})", missing.len()))
}

fn ending(code: Option<i32>) -> String {
    code.map_or_else(|| "ended by a signal".to_owned(), |c| format!("exit code {c}"))
}

/// A built test binary.
pub struct Exe<'a> {
    /// The command without test arguments: the program, its folder and environment.
    pub command: &'a dyn Fn() -> Command,
    /// Where libtest writes its log (an absolute path: the program runs in its package's folder).
    pub log: PathBuf,
    pub what: &'a str,
    /// Test threads, unless `RUST_TEST_THREADS` says otherwise.
    pub threads: usize,
}

impl Program for Exe<'_> {
    fn list(&mut self, ignored: bool) -> Result<BTreeSet<String>, String> {
        let mut c = (self.command)();
        c.arg("--list");
        if ignored {
            c.arg("--ignored");
        }
        let out = c.stdout(std::process::Stdio::piped()).output().map_err(|e| format!("{}: failed to spawn: {e}", self.what))?;
        if !out.status.success() {
            return Err(format!("{} --list: exited with {}", self.what, out.status));
        }
        Ok(String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.strip_suffix(": test")).map(str::to_owned).collect())
    }

    fn run(&mut self, args: &[&str]) -> Result<Ran, String> {
        // an earlier run's log must never pass for this one's
        match std::fs::remove_file(&self.log) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("{}: {e}", self.log.display())),
            _ => {}
        }
        let mut c = (self.command)();
        c.args(args).arg("--logfile").arg(&self.log);
        if std::env::var_os("RUST_TEST_THREADS").is_none() {
            c.env("RUST_TEST_THREADS", self.threads.to_string());
        }
        eprintln!("$ {} {}", self.what, args.join(" "));
        let status = c.status().map_err(|e| format!("{}: failed to spawn: {e}", self.what))?;
        let log = std::fs::read(&self.log).map_err(|e| format!("{}: no test log ({}): {e}", self.what, self.log.display()))?;
        // tidying only: the next run removes a leftover before it starts
        let _ = std::fs::remove_file(&self.log);
        let passed = String::from_utf8_lossy(&log).lines().filter_map(|l| l.strip_prefix("ok ")).map(str::to_owned).collect();
        Ok(Ran { code: status.code(), passed })
    }
}

/// Where strikes are counted: the clone's git directory, so its worktrees share them and `cargo clean` keeps them.
pub fn strike_file(root: &Path) -> Result<PathBuf, String> {
    let out = Command::new("git").args(["rev-parse", "--git-common-dir"]).current_dir(root).output().map_err(|e| format!("git rev-parse: {e}"))?;
    let dir = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if !out.status.success() || dir.is_empty() {
        return Err("git rev-parse --git-common-dir found no git directory".to_owned());
    }
    Ok(root.join(dir).join("run-alone-strikes.tsv"))
}

/// Note a strike against `test` on `date`, and return how many it has now.
pub fn strike(file: &Path, test: &str, date: &str) -> Result<usize, String> {
    let io = |e: std::io::Error| format!("{}: {e}", file.display());
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(file).map_err(io)?;
    writeln!(f, "{date}\t{test}").map_err(io)?;
    let text = std::fs::read_to_string(file).map_err(io)?;
    Ok(text.lines().filter(|l| l.split_once('\t').is_some_and(|(_, t)| t == test)).count())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(n: &[&str]) -> BTreeSet<String> {
        n.iter().map(|s| (*s).to_owned()).collect()
    }

    /// A program whose tests pass unless named: `fails` with the others only, `broken` also alone.
    #[derive(Default)]
    struct Script {
        tests: Vec<&'static str>,
        ignored: Vec<&'static str>,
        fails: Vec<&'static str>,
        broken: Vec<&'static str>,
        crashes: bool,
        /// Never logged, whatever the exit code says.
        silent: Vec<&'static str>,
        /// What each run was given.
        runs: Vec<String>,
    }

    impl Program for Script {
        fn list(&mut self, ignored: bool) -> Result<BTreeSet<String>, String> {
            Ok(names(if ignored { &self.ignored } else { &self.tests }))
        }

        fn run(&mut self, args: &[&str]) -> Result<Ran, String> {
            self.runs.push(args.join(" "));
            let together = !args.contains(&"--test-threads=1");
            let skipped: Vec<&str> = args.windows(2).filter(|w| w.first() == Some(&"--skip")).filter_map(|w| w.get(1).copied()).collect();
            let picked: Vec<&str> = if together {
                self.tests.iter().copied().filter(|t| !skipped.contains(t) && !self.ignored.contains(t)).collect()
            } else {
                self.tests.iter().copied().filter(|t| args.contains(t)).collect()
            };
            let fails = |t: &str| self.broken.contains(&t) || (together && self.fails.contains(&t));
            let passed = picked.iter().filter(|t| !fails(t) && !self.silent.contains(t)).map(|t| (*t).to_owned()).collect();
            let failed = picked.iter().any(|t| fails(t));
            let code = if self.crashes && together { None } else { Some(if failed { TESTS_FAILED } else { 0 }) };
            Ok(Ran { code, passed })
        }
    }

    const SEVEN: [&str; 7] = ["a", "b", "c", "d", "e", "f", "g"];

    #[test]
    fn listed_tests_are_skipped_then_each_run_by_itself() {
        let mut p = Script { tests: vec!["a", "b", "m::a"], ..Script::default() };
        assert_eq!(run(&mut p, &["a", "b"]).unwrap(), Outcome::default());
        assert_eq!(p.runs, ["--exact --skip a --skip b", "--exact a --test-threads=1", "--exact b --test-threads=1"]);
    }

    #[test]
    fn with_nothing_to_run_alone_there_is_no_second_run() {
        // `--exact` with no name would run the whole program again, one test at a time
        for (listed, unknown) in [(&[][..], 0), (&["gone"][..], 1), (&["slow"][..], 0)] {
            let mut p = Script { tests: vec!["a", "slow"], ignored: vec!["slow"], ..Script::default() };
            let out = run(&mut p, listed).unwrap();
            assert_eq!(p.runs, ["--exact"], "{listed:?}");
            assert_eq!(out.unknown.len(), unknown, "{listed:?}");
            assert_eq!(out.failure, None);
        }
    }

    #[test]
    fn a_failure_that_passes_alone_is_flaky_and_one_that_fails_again_is_a_failure() {
        let mut p = Script { tests: SEVEN.to_vec(), fails: vec!["b"], broken: vec!["c"], ..Script::default() };
        let out = run(&mut p, &[]).unwrap();
        assert_eq!(out.flaky, ["b"]);
        assert_eq!(out.failure.as_deref(), Some("c failed again on its own"));
        assert_eq!(p.runs, ["--exact", "--exact b --test-threads=1", "--exact c --test-threads=1"]);
    }

    #[test]
    fn up_to_five_failures_are_run_again_and_six_are_not() {
        for (n, reruns) in [(1, 1), (MOST_RERUNS - 1, 4), (MOST_RERUNS, 5), (MOST_RERUNS + 1, 0)] {
            let mut p = Script { tests: SEVEN.to_vec(), fails: SEVEN.iter().copied().take(n).collect(), ..Script::default() };
            let out = run(&mut p, &[]).unwrap();
            assert_eq!(p.runs.len(), 1 + reruns, "{n} failures");
            assert_eq!(out.flaky.len(), reruns, "{n} failures");
            assert_eq!(out.failure.is_some(), n > MOST_RERUNS, "{n} failures");
        }
    }

    #[test]
    fn an_ignored_test_is_not_taken_for_a_failed_one() {
        let mut p = Script { tests: vec!["a", "slow"], ignored: vec!["slow"], fails: vec!["a"], ..Script::default() };
        let out = run(&mut p, &[]).unwrap();
        assert_eq!((out.flaky, out.failure), (vec!["a".to_owned()], None));
    }

    #[test]
    fn a_program_that_ends_early_fails_without_reruns_and_still_runs_the_listed_tests() {
        let mut p = Script { tests: vec!["a", "b"], crashes: true, ..Script::default() };
        let out = run(&mut p, &["b"]).unwrap();
        assert!(out.failure.unwrap().contains("ended early (ended by a signal)"));
        assert_eq!(p.runs, ["--exact --skip b", "--exact b --test-threads=1"]);
    }

    #[test]
    fn a_listed_test_that_fails_alone_fails_the_step() {
        let mut p = Script { tests: vec!["a", "b"], broken: vec!["b"], ..Script::default() };
        let out = run(&mut p, &["b"]).unwrap();
        assert!(out.failure.unwrap().contains("failed on its own"));
        assert!(out.flaky.is_empty());
    }

    #[test]
    fn success_without_every_test_logged_as_passed_is_a_failure() {
        for listed in [&[][..], &["b"][..]] {
            let mut p = Script { tests: vec!["a", "b"], silent: vec!["b"], ..Script::default() };
            let why = run(&mut p, listed).unwrap().failure.unwrap();
            assert!(why.contains("1 test(s) never logged as passed (first: b)"), "{listed:?}: {why}");
        }
        // nor is a rerun that exits successfully without it
        let mut p = Script { tests: vec!["a"], fails: vec!["a"], silent: vec!["a"], ..Script::default() };
        let out = run(&mut p, &[]).unwrap();
        assert!(out.flaky.is_empty());
        assert_eq!(out.failure.as_deref(), Some("a failed again on its own"));
    }

    const PROBE: &str = "run_alone::tests::probe_fails_when_asked";

    /// Fails on request, for the test below, with a failure libtest writes over several lines of the log.
    #[test]
    #[should_panic(expected = "as expected")]
    fn probe_fails_when_asked() {
        assert!(std::env::var_os("RUN_ALONE_PROBE_FAIL").is_none(), "something else\nok {PROBE}");
        panic!("as expected");
    }

    #[test]
    fn a_real_test_programs_list_log_and_exit_code_are_read() {
        let dir = std::env::temp_dir().join(format!("xtask-run-alone-{}-exe", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let me = std::env::current_exe().unwrap();
        for fail in [false, true] {
            let command = || {
                let mut c = Command::new(&me);
                c.stdout(std::process::Stdio::null()).env_remove("RUN_ALONE_PROBE_FAIL");
                if fail {
                    c.env("RUN_ALONE_PROBE_FAIL", "1");
                }
                c
            };
            let mut exe = Exe { command: &command, log: dir.join("log"), what: "xtask", threads: 2 };
            let ran = exe.run(&["--exact", PROBE]).unwrap();
            assert_eq!(ran.code, Some(if fail { TESTS_FAILED } else { 0 }));
            assert_eq!(ran.passed, names(if fail { &[] } else { &[PROBE] }));
            assert!(exe.list(false).unwrap().contains(PROBE));
            assert!(!exe.list(true).unwrap().contains(PROBE));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn entries_are_matched_by_package_and_target() {
        let entries = parse(
            "[[test]]\nname = \"lcc-a::m::t\"\nkind = \"load\"\nreason = \"r\"\nreview = \"2027-01-02\"\n\
             [[test]]\nname = \"lcc-a::m::t\"\nbinary = \"it\"\nkind = \"order\"\nreason = \"r\"\nreview = \"2027-01-02\"\n",
        )
        .unwrap();
        assert_eq!(entries.iter().map(|e| e.kind).collect::<Vec<_>>(), [Kind::Load, Kind::Order]);
        let lib = Id { package: "lcc-a", binary: None };
        assert_eq!(lib.listed(&entries), ["m::t"]);
        assert_eq!(Id { binary: Some("it"), ..lib }.listed(&entries), ["m::t"]);
        assert!(Id { binary: Some("other"), ..lib }.listed(&entries).is_empty());
        assert!(Id { package: "lcc-b", ..lib }.listed(&entries).is_empty());
        // the entry the gate suggests reads back as the test it was made for
        let id = Id { binary: Some("it"), ..lib };
        let made = parse(&id.entry_text("m::u", &review_date(0))).unwrap();
        assert_eq!(id.listed(&made), ["m::u"]);
        assert!(made.iter().all(|e| e.review == "1970-04-01" && e.kind == Kind::Unexplained));
    }

    #[test]
    fn the_list_in_the_repository_reads() {
        assert!(!load(&crate::root()).unwrap().is_empty());
    }

    #[test]
    fn bad_entries_are_errors_naming_what_is_wrong() {
        let good = "[[test]]\nname = \"p::t\"\nkind = \"load\"\nreason = \"r\"\nreview = \"2027-01-02\"\n";
        assert_eq!(parse("").unwrap(), []);
        for (text, says) in [
            ("test = 1".to_owned(), "array of tables"),
            ("[[tests]]".to_owned(), "unknown top-level key"),
            (good.replace("p::t", "t"), "`name` must be"),
            (good.replace("p::t", "p::"), "`name` must be"),
            (good.replace("\"r\"", "\" \""), "`reason` is required"),
            (good.replace("kind = \"load\"\n", ""), "`kind` must be one of load, order, unexplained"),
            (good.replace("\"load\"", "\"Load\""), "`kind` must be"),
            (good.replace("\"load\"", "\"broken\""), "`kind` must be"),
            (good.replace("\"load\"", "1"), "`kind` must be"),
            (good.replace("2027-01-02", "soon"), "`review` must be"),
            (format!("{good}until = \"x\"\n"), "unknown key `until`"),
            (format!("{good}binary = \"a b\"\n"), "`binary` must be"),
            (format!("{good}{good}"), "duplicate entry"),
        ] {
            let e = parse(&text).unwrap_err();
            assert!(e.contains(says), "{text:?}: {e}");
        }
    }

    #[test]
    fn under_nextest_listed_tests_are_kept_out_of_the_first_run_and_quarantined_ones_out_of_both() {
        let entries = parse(
            "[[test]]\nname = \"lcc-a::m::t\"\nkind = \"load\"\nreason = \"r\"\nreview = \"2027-01-02\"\n\
             [[test]]\nname = \"lcc-a::u\"\nbinary = \"it\"\nkind = \"load\"\nreason = \"r\"\nreview = \"2027-01-02\"\n",
        )
        .unwrap();
        let listed: Vec<String> = entries.iter().map(Entry::filter).collect();
        assert_eq!(listed, ["(binary_id(=lcc-a) & test(=m::t))", r"(binary_id(/^lcc-a::((bin|example|bench)\/)?it$/) & test(=u))"]);
        assert_eq!(crate::quarantine::lanes(&[], &[]), (None, None));
        let (together, alone) = crate::quarantine::lanes(&[], &listed);
        assert_eq!(together.unwrap(), format!("not ({} | {})", listed[0], listed[1]));
        assert_eq!(alone.unwrap(), format!("({} | {})", listed[0], listed[1]));
        let quarantined = crate::quarantine::parse(
            "[[test]]\nname = \"lcc-b::q\"\nplatforms = [\"linux\"]\nissue = \"#1\"\nuntil = \"2027-01-02\"\nreason = \"r\"\n",
        )
        .unwrap();
        let active: Vec<&crate::quarantine::Entry> = quarantined.iter().collect();
        let (together, alone) = crate::quarantine::lanes(&active, &listed);
        let q = quarantined[0].filter();
        assert_eq!(together.unwrap(), format!("not ({q} | {} | {})", listed[0], listed[1]));
        assert_eq!(alone.unwrap(), format!("({} | {}) & not ({q})", listed[0], listed[1]));
    }

    #[test]
    fn strikes_are_counted_per_test() {
        let dir = std::env::temp_dir().join(format!("xtask-run-alone-{}-strikes", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("s.tsv");
        std::fs::remove_file(&file).ok();
        assert_eq!(strike(&file, "p::t", "2027-01-01").unwrap(), 1);
        assert_eq!(strike(&file, "p::t2", "2027-01-01").unwrap(), 1);
        assert_eq!(strike(&file, "p::t", "2027-01-02").unwrap(), STRIKES_TO_LIST);
        assert!(strike(&dir, "p::t", "2027-01-02").is_err(), "a folder can't be written: said, not counted");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_checked_in_list_reads() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        assert!(!load(root).unwrap().is_empty());
    }
}
