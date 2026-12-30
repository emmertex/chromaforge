//! The big tests of the gate (`ci/big-tests.toml`, `docs/ci.md` → Big tests): tests that hold several GiB each. One
//! fits on a 16 GB machine; one on every test thread does not, and the machine swaps. Under nextest, where memory is
//! short, a listed test claims several test threads and only a few of them run at once ([`slots`]). Nothing changes
//! where every thread has [`BIG_TEST_MB`] to itself, and every test still runs.
//!
//! Both halves are needed. Claiming threads alone would stall the run: nextest starts tests in order and waits at one
//! there is no room for, so the big test behind a running one would hold up every test after it. A test whose group is
//! full is set aside instead, and the tests after it start.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::quarantine::{ident_ok, nextest_filter};

pub const FILE: &str = "ci/big-tests.toml";

/// The memory a listed test is charged, in MB: the listed ones peak between 4 and 7 GiB.
const BIG_TEST_MB: u64 = 6 * 1024;

/// Nextest's thread count, as an environment variable.
pub(crate) const THREADS_VAR: &str = "NEXTEST_TEST_THREADS";

/// A listed test: its package and its path in that package's library.
#[derive(Debug, PartialEq)]
pub struct Big {
    pub package: String,
    pub test: String,
}

pub fn parse(text: &str) -> Result<Vec<Big>, String> {
    let table: toml::Table = text.parse().map_err(|e| format!("{FILE}: {e}"))?;
    if let Some(key) = table.keys().find(|k| *k != "tests") {
        return Err(format!("{FILE}: unknown key `{key}` (expected `tests`)"));
    }
    let empty = Vec::new();
    let names = match table.get("tests") {
        None => &empty,
        Some(toml::Value::Array(a)) => a,
        Some(_) => return Err(format!("{FILE}: `tests` must be an array of names")),
    };
    let mut big: Vec<Big> = Vec::new();
    for name in names {
        let parts = name.as_str().and_then(|n| n.split_once("::"));
        let Some((package, test)) = parts.filter(|(p, t)| ident_ok(p) && t.split("::").all(ident_ok)) else {
            return Err(format!("{FILE}: {name} is not `<package>::<test path>` (letters, digits, _ and -)"));
        };
        let entry = Big { package: package.to_string(), test: test.to_string() };
        if big.contains(&entry) {
            return Err(format!("{FILE}: {name} is listed twice"));
        }
        big.push(entry);
    }
    Ok(big)
}

pub fn load(root: &Path) -> Result<Vec<Big>, String> {
    match std::fs::read_to_string(root.join(FILE)) {
        Ok(text) => parse(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("{FILE}: {e}")),
    }
}

/// The test group of the listed tests, named as nextest requires of a tool's own.
const GROUP: &str = "@tool:xtask:big";

/// How the listed tests are run where memory is short.
#[derive(Debug, PartialEq, Clone, Copy)]
pub struct Slots {
    /// Test threads each one claims.
    pub each: usize,
    /// How many of them run at once.
    pub at_once: usize,
}

/// With `threads` test threads and `available_mb` of memory free: a listed test claims threads enough to stand for
/// [`BIG_TEST_MB`], but at most half of them, and as many run at once as the memory holds, at least one, leaving
/// threads enough for the next to be taken off the queue and set aside. `None` (nothing changes) where every thread
/// has [`BIG_TEST_MB`], where there is one thread, or where the memory isn't known.
pub fn slots(threads: usize, available_mb: Option<u64>) -> Option<Slots> {
    let available = available_mb?;
    let all = BIG_TEST_MB.saturating_mul(threads as u64);
    if threads < 2 || available >= all {
        return None;
    }
    let number = |n: u64| usize::try_from(n).unwrap_or(usize::MAX);
    let each = number(all.div_ceil(available.max(1))).clamp(1, threads / 2);
    let at_once = number(available / BIG_TEST_MB).min((threads / each).saturating_sub(1)).max(1);
    Some(Slots { each, at_once })
}

/// The test threads nextest will run `command` with: `NEXTEST_TEST_THREADS` as the command sets it, else as
/// `inherited` from the person's environment (a number, `num-cpus`, or a negative number for that many fewer than
/// the `cpus`), else one per CPU, nextest's default. Read from the command rather than worked out again, so
/// whatever [`crate::cargo`] put there counts, a cap included.
pub fn test_threads(command: &Command, inherited: Option<&OsStr>, cpus: usize) -> usize {
    let set = match command.get_envs().find(|(key, _)| *key == OsStr::new(THREADS_VAR)) {
        Some((_, own)) => own,
        None => inherited,
    };
    let cpus = cpus.max(1);
    match set.and_then(OsStr::to_str) {
        Some("num-cpus") => cpus,
        Some(text) => match text.parse::<i64>() {
            Ok(n) if n > 0 => usize::try_from(n).unwrap_or(usize::MAX),
            Ok(n) if n < 0 => cpus.saturating_sub(usize::try_from(n.unsigned_abs()).unwrap_or(usize::MAX)).max(1),
            // nextest refuses anything else itself
            _ => cpus,
        },
        None => cpus,
    }
}

/// The nextest configuration that runs `tests` as `slots` says under profile `ci`.
fn config(tests: &[Big], slots: Slots) -> String {
    let filters: Vec<String> = tests.iter().map(|b| nextest_filter(&b.package, None, &b.test)).collect();
    // a group's limit counts the threads its tests claim
    let limit = slots.each.saturating_mul(slots.at_once);
    // names are letters, digits, _ and - (`parse`), and a filter's `\/` is only for integration targets: the filter
    // stands in a TOML literal string as it is
    format!(
        "[test-groups]\n'{GROUP}' = {{ max-threads = {limit} }}\n\n[[profile.ci.overrides]]\nfilter = '{}'\ntest-group = '{GROUP}'\nthreads-required = {}\n",
        filters.join(" | "),
        slots.each
    )
}

/// The `--tool-config-file` argument for this run, its file written under `dir`: `None` where the listed tests run as
/// any other.
pub fn tool_config(root: &Path, dir: &Path, threads: usize, available_mb: Option<u64>) -> Result<Option<String>, String> {
    let tests = load(root)?;
    let Some(slots) = slots(threads, available_mb).filter(|_| !tests.is_empty()) else { return Ok(None) };
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let file: PathBuf = std::path::absolute(dir.join("nextest-big-tests.toml")).map_err(|e| format!("{}: {e}", dir.display()))?;
    std::fs::write(&file, config(&tests, slots)).map_err(|e| format!("{}: {e}", file.display()))?;
    eprintln!(
        "note: {} MB of memory free: each of the {} tests in {FILE} takes {} of the {threads} test threads, at most {} of them at once",
        available_mb.unwrap_or_default(),
        tests.len(),
        slots.each,
        slots.at_once
    );
    Ok(Some(format!("xtask:{}", file.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn each_at(each: usize, at_once: usize) -> Option<Slots> {
        Some(Slots { each, at_once })
    }

    #[test]
    fn big_tests_are_held_back_by_the_memory_each_thread_has() {
        // unknown memory, or one thread, changes nothing
        assert_eq!(slots(8, None), None);
        assert_eq!(slots(1, Some(1)), None);
        assert_eq!(slots(0, Some(1)), None);
        // exactly 6 GB a thread: nothing changes; one MB less and it does
        assert_eq!(slots(4, Some(4 * BIG_TEST_MB)), None);
        assert_eq!(slots(4, Some(4 * BIG_TEST_MB + 1)), None);
        assert_eq!(slots(4, Some(4 * BIG_TEST_MB - 1)), each_at(2, 1));
        // a 16 GB machine with about 11 GB free at 7 threads: one big test at a time, claiming three, four beside it
        assert_eq!(slots(7, Some(11_162)), each_at(3, 1));
        // the memory holds three, but a fourth could not be taken off the queue: two
        assert_eq!(slots(10, Some(24_000)), each_at(3, 2));
        // less memory than one needs: still one at a time, never more than half the threads
        assert_eq!(slots(3, Some(5_000)), each_at(1, 1));
        assert_eq!(slots(8, Some(0)), each_at(4, 1));
    }

    /// Nextest waits at a test there is no room for, so a run that can't take the next big test off the queue stalls.
    #[test]
    fn there_is_always_room_to_set_the_next_big_test_aside() {
        for threads in 2..=64 {
            for available in (0..=40 * BIG_TEST_MB).step_by(997) {
                if let Some(s) = slots(threads, Some(available)) {
                    assert!(s.each >= 1 && s.at_once >= 1 && (s.at_once + 1) * s.each <= threads, "{threads} {available} {s:?}");
                }
            }
        }
    }

    #[test]
    fn the_thread_count_is_the_one_nextest_is_given() {
        let os = OsStr::new;
        let plain = Command::new("cargo");
        let mut capped = Command::new("cargo");
        capped.env(THREADS_VAR, "4");
        // what the command sets wins over what it would inherit
        assert_eq!(test_threads(&capped, Some(os("16")), 10), 4);
        assert_eq!(test_threads(&plain, Some(os("16")), 10), 16);
        assert_eq!(test_threads(&plain, None, 10), 10, "nextest's default");
        assert_eq!(test_threads(&plain, Some(os("num-cpus")), 10), 10);
        assert_eq!(test_threads(&plain, Some(os("-2")), 10), 8);
        assert_eq!(test_threads(&plain, Some(os("-10")), 10), 1);
        assert_eq!(test_threads(&plain, Some(os("-99")), 10), 1);
        for refused in ["", "0", "four", "1.5"] {
            assert_eq!(test_threads(&plain, Some(os(refused)), 10), 10, "{refused}");
        }
        let mut removed = Command::new("cargo");
        removed.env_remove(THREADS_VAR);
        assert_eq!(test_threads(&removed, Some(os("16")), 10), 10, "removed, so not inherited");
    }

    #[test]
    fn a_bad_list_is_an_error() {
        assert_eq!(parse("").unwrap(), Vec::new());
        assert_eq!(parse("tests = [\"a-b::c::d\"]").unwrap(), [Big { package: "a-b".into(), test: "c::d".into() }]);
        for bad in [
            "test = []",
            "tests = \"a::b\"",
            "tests = [1]",
            "tests = [\"nopackage\"]",
            "tests = [\"a::\"]",
            "tests = [\"a::b'c\"]",
            "tests = [\"a::b\", \"a::b\"]",
            "tests = [",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_config_names_each_test_and_is_toml() {
        let tests = parse("tests = [\"lcc-a::x::y\", \"lcc-b::z\"]").unwrap();
        let table: toml::Table = config(&tests, Slots { each: 3, at_once: 2 }).parse().unwrap();
        let entry = &table["profile"]["ci"]["overrides"][0];
        assert_eq!(entry["threads-required"].as_integer(), Some(3));
        assert_eq!(entry["test-group"].as_str(), Some(GROUP));
        assert_eq!(table["test-groups"][GROUP]["max-threads"].as_integer(), Some(6), "two tests of three threads");
        assert_eq!(entry["filter"].as_str(), Some("(binary_id(=lcc-a) & test(=x::y)) | (binary_id(=lcc-b) & test(=z))"));
    }

    #[test]
    fn no_file_is_written_where_nothing_changes() {
        let root = crate::root();
        let dir = std::env::temp_dir().join(format!("xtask-big-tests-{}", std::process::id()));
        assert_eq!(tool_config(&root, &dir, 4, Some(64 * BIG_TEST_MB)).unwrap(), None);
        assert!(!dir.exists());
        let arg = tool_config(&root, &dir, 4, Some(BIG_TEST_MB)).unwrap().unwrap();
        let file = arg.strip_prefix("xtask:").unwrap();
        assert!(Path::new(file).is_absolute(), "nextest takes only an absolute path: {file}");
        assert!(std::fs::read_to_string(file).unwrap().contains("threads-required = 2"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A renamed or removed test would drop out of the lane without a word: nextest says nothing about a filter that
    /// matches no test.
    #[test]
    fn every_listed_test_is_in_its_crate() {
        let root = crate::root();
        let listed = load(&root).unwrap();
        assert!(!listed.is_empty(), "{FILE} is missing or empty");
        for Big { package, test } in listed {
            let dir = package.strip_prefix("lcc-").map(|short| root.join("crates").join(short)).filter(|d| d.is_dir());
            let dir = dir.unwrap_or_else(|| panic!("{FILE}: no crate folder for package {package}"));
            let mut segments: Vec<&str> = test.split("::").collect();
            let function = segments.pop().unwrap();
            // the file of the innermost module that has one (`tests` is usually inline in its parent's file)
            let source = (1..=segments.len()).rev().find_map(|n| {
                let mut at = dir.join("src");
                at.extend(segments.iter().take(n));
                std::fs::read_to_string(at.with_extension("rs")).or_else(|_| std::fs::read_to_string(at.join("mod.rs"))).ok()
            });
            let found = source.is_some_and(|text| text.contains(&format!("fn {function}(")));
            assert!(found, "{FILE}: {package}::{test} is not there; renamed or removed?");
        }
    }
}
