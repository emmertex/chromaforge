//! The one way a test reads the gitignored test corpus (`corpus/`, `cargo xtask corpus`).
//!
//! `cargo xtask corpus test` runs the tests with `corpus` in their name, in the packages that use this module. So
//! opening the corpus from a test without `corpus` in its name fails that test, and `cargo xtask corpus lint` refuses
//! a corpus path or variable spelled out in the source.
//!
//! - [`file`] / [`bytes`]: one file, or `None` with the skip recorded.
//! - [`each_file`] / [`each_case`] / [`each_path`] / [`each`]: every file, one failure not hiding the next: all of them are checked,
//!   and the test then fails once with each file and its reason.
//!
//! `<PREFIX>_CORPUS` names another corpus folder. `<PREFIX>_CORPUS_ONLY` names a list of the files in scope
//! (`folder/name` lines, `cargo xtask corpus test --scope fast` writes it); a test skips the others.

use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::{Need, record};

/// The variable naming another corpus folder: `<PREFIX>_CORPUS`.
pub fn root_env() -> String {
    lcc_brand::env_var("CORPUS")
}

/// The variable naming the list of files in scope: `<PREFIX>_CORPUS_ONLY`.
pub fn only_env() -> String {
    lcc_brand::env_var("CORPUS_ONLY")
}

/// A corpus folder and the files of it in scope (`None`: all of them).
#[derive(Debug)]
struct Corpus {
    root: PathBuf,
    only: Option<BTreeSet<String>>,
}

/// Why a file can't be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Without {
    Absent,
    OutOfScope,
}

/// The files of a scope list: one `folder/name` per line, `#` starts a comment line.
fn parse_only(text: &str) -> BTreeSet<String> {
    text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(str::to_owned).collect()
}

impl Corpus {
    fn in_scope(&self, folder: &str, name: &str) -> bool {
        self.only.as_ref().is_none_or(|only| only.contains(&format!("{folder}/{name}")))
    }

    /// `folder/name`, or why not. A file that is there but can't be looked at is found, so that reading it fails the test.
    fn find(&self, folder: &str, name: &str) -> Result<PathBuf, Without> {
        let path = self.root.join(folder).join(name);
        if !self.in_scope(folder, name) {
            Err(Without::OutOfScope)
        } else if matches!(path.try_exists(), Ok(false)) {
            Err(Without::Absent)
        } else {
            Ok(path)
        }
    }

    /// The files directly in `folder` that are in scope, sorted, and how many others there are. Unfinished downloads
    /// and notes don't count. An absent folder has none; one that can't be listed is an error.
    fn list(&self, folder: &str) -> Result<(Vec<PathBuf>, usize), String> {
        let dir = self.root.join(folder);
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), 0)),
            Err(e) => return Err(format!("can't list {}: {e}", dir.display())),
        };
        let (mut files, mut others) = (Vec::new(), 0);
        for entry in entries {
            let path = entry.map_err(|e| format!("can't list {}: {e}", dir.display()))?.path();
            let name = name_of(&path);
            if !path.is_file() || !is_sample(&name) {
                continue;
            }
            if self.in_scope(folder, &name) {
                files.push(path);
            } else {
                others += 1;
            }
        }
        files.sort();
        Ok((files, others))
    }
}

/// Whether a file in a corpus folder is a sample: not an unfinished download, a note or a hidden file.
fn is_sample(name: &str) -> bool {
    let ext = Path::new(name).extension().map(|e| e.to_ascii_lowercase());
    !name.starts_with('.') && !ext.is_some_and(|e| e == "part" || e == "txt" || e == "md")
}

fn name_of(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Whether `cargo xtask corpus test` picks a test of this name.
fn is_corpus_test(name: &str) -> bool {
    name.contains("corpus")
}

/// The corpus this run uses. Fails the test when `cargo xtask corpus test` would not pick it, or when the scope list
/// can't be read (running on every file would look like the scope was kept).
#[track_caller]
fn shared() -> &'static Corpus {
    static SHARED: OnceLock<Result<Corpus, String>> = OnceLock::new();
    let thread = std::thread::current();
    // the test harness names a test's thread after it; other threads have no name, or one of their own ("main")
    let test = thread.name().filter(|n| *n != "main").unwrap_or("corpus");
    assert!(is_corpus_test(test), "`{test}` reads the corpus, so its name must contain `corpus`: `cargo xtask corpus test` picks tests by it");
    let corpus = SHARED.get_or_init(|| {
        let root = lcc_brand::env_os("CORPUS")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("corpus"));
        let only = match lcc_brand::env_os("CORPUS_ONLY").filter(|p| !p.is_empty()) {
            Some(list) => {
                let text = std::fs::read_to_string(&list).map_err(|e| format!("{}: can't read {}: {e}", only_env(), Path::new(&list).display()))?;
                Some(parse_only(&text))
            }
            None => None,
        };
        Ok(Corpus { root, only })
    });
    static NONE: OnceLock<Corpus> = OnceLock::new();
    match corpus {
        Ok(corpus) => corpus,
        Err(why) => {
            assert!(why.is_empty(), "{why}");
            NONE.get_or_init(|| Corpus { root: PathBuf::new(), only: Some(BTreeSet::new()) })
        }
    }
}

/// The corpus folder, for a test that lists it in its own way. Prefer the functions below: they record the skips.
#[track_caller]
pub fn root() -> PathBuf {
    shared().root.clone()
}

/// Whether this run leaves files out (`<PREFIX>_CORPUS_ONLY`), for a check on how much a test has seen.
#[track_caller]
pub fn scoped() -> bool {
    shared().only.is_some()
}

/// The text of a skip: which files of `folder` a test went without, the first few by name.
fn skip_reason(folder: &str, of: usize, names: &[&str], why: Without) -> String {
    const NAMED: usize = 3;
    let what = match why {
        Without::Absent => "absent (cargo xtask corpus --download)",
        Without::OutOfScope => "outside this run's scope",
    };
    let mut list = names.iter().take(NAMED).map(|n| format!("corpus/{folder}/{n}")).collect::<Vec<_>>().join(", ");
    if names.len() > NAMED {
        list.push_str(&format!(" and {} more", names.len() - NAMED));
    }
    if of > 1 { format!("{} of {of} files {what}: {list}", names.len()) } else { format!("{list} {what}") }
}

/// `corpus/<folder>/<name>`, or `None` with the skip recorded.
#[track_caller]
pub fn file(folder: &str, name: &str) -> Option<PathBuf> {
    match shared().find(folder, name) {
        Ok(path) => Some(path),
        Err(why) => {
            let at = std::panic::Location::caller();
            record(Need::Corpus, &skip_reason(folder, 1, &[name], why), at.file(), at.line());
            None
        }
    }
}

/// The contents of `corpus/<folder>/<name>`, or `None` with the skip recorded. A file that can't be read fails the test.
#[track_caller]
pub fn bytes(folder: &str, name: &str) -> Option<Vec<u8>> {
    let path = file(folder, name)?;
    match std::fs::read(&path) {
        Ok(bytes) => Some(bytes),
        Err(e) => {
            assert!(path.as_os_str().is_empty(), "can't read {}: {e}", path.display());
            None
        }
    }
}

/// The files directly in `corpus/<folder>`, sorted, without unfinished downloads and notes. Records a skip when there
/// is none, and when the scope leaves some out.
#[track_caller]
pub fn files(folder: &str) -> Vec<PathBuf> {
    let (files, others) = match shared().list(folder) {
        Ok(listed) => listed,
        Err(why) => {
            assert!(why.is_empty(), "{why}");
            return Vec::new();
        }
    };
    let at = std::panic::Location::caller();
    if others > 0 {
        record(
            Need::Corpus,
            &format!("{others} of {} files of corpus/{folder} outside this run's scope", others + files.len()),
            at.file(),
            at.line(),
        );
    } else if files.is_empty() {
        record(Need::Corpus, &format!("corpus/{folder} absent or empty (cargo xtask corpus --download)"), at.file(), at.line());
    }
    files
}

/// Runs `body` on every file directly in `corpus/<folder>`, with its name and path, and fails once at the end with each
/// file that failed. The number of files checked.
#[track_caller]
pub fn each_file(folder: &str, mut body: impl FnMut(&str, &Path)) -> usize {
    each(files(folder), |p| name_of(p), |p| body(&name_of(&p), &p))
}

/// An entry of a test's list of corpus files: a file name, or a tuple that starts with one.
pub trait Case {
    /// The file's name in its corpus folder.
    fn file(&self) -> &str;
}

impl Case for &str {
    fn file(&self) -> &str {
        self
    }
}

impl Case for String {
    fn file(&self) -> &str {
        self
    }
}

macro_rules! tuple_cases {
    ($(($($rest:ident)+))+) => {
        $(impl<$($rest),+> Case for (&str, $($rest),+) {
            fn file(&self) -> &str {
                self.0
            }
        })+
    };
}
tuple_cases! { (A) (A B) (A B C) (A B C D) (A B C D E) (A B C D E F) (A B C D E F G) (A B C D E F G H) }

/// Runs `body` on every case whose file (in `corpus/<folder>`) is there, with the file's name and
/// contents, and fails once at the end with each file that failed. Records what it went without. The number of cases checked.
#[track_caller]
pub fn each_case<C: Case>(folder: &str, cases: &[C], mut body: impl FnMut(&str, Vec<u8>, &C)) -> usize {
    each_path(folder, cases, |name, path, case| {
        let read = std::fs::read(path);
        assert!(read.is_ok(), "can't read {}: {read:?}", path.display());
        body(name, read.unwrap_or_default(), case);
    })
}

/// [`each_case`] for a test that opens the file itself: `body` gets the path, not the contents.
#[track_caller]
pub fn each_path<C: Case>(folder: &str, cases: &[C], mut body: impl FnMut(&str, &Path, &C)) -> usize {
    let corpus = shared();
    let (mut found, mut absent, mut out) = (Vec::new(), Vec::new(), Vec::new());
    for case in cases {
        match corpus.find(folder, case.file()) {
            Ok(path) => found.push((path, case)),
            Err(Without::Absent) => absent.push(case.file()),
            Err(Without::OutOfScope) => out.push(case.file()),
        }
    }
    let at = std::panic::Location::caller();
    for (names, why) in [(absent, Without::Absent), (out, Without::OutOfScope)] {
        if !names.is_empty() {
            record(Need::Corpus, &skip_reason(folder, cases.len(), &names, why), at.file(), at.line());
        }
    }
    each(found, |(_, case)| case.file().to_owned(), |(path, case)| body(case.file(), &path, case))
}

/// Runs `body` on every item, a panic of one not stopping the rest, and fails once at the end naming each that failed
/// and why. The number of items checked.
#[track_caller]
pub fn each<T>(items: impl IntoIterator<Item = T>, name: impl Fn(&T) -> String, body: impl FnMut(T)) -> usize {
    let (checked, failed) = run_each(items, name, body);
    assert!(failed.is_empty(), "{} of {checked} corpus files failed:\n{}", failed.len(), failed.join("\n"));
    checked
}

/// How many items `body` ran on, and `name: reason` for each it panicked on.
fn run_each<T>(items: impl IntoIterator<Item = T>, name: impl Fn(&T) -> String, mut body: impl FnMut(T)) -> (usize, Vec<String>) {
    let (mut checked, mut failed) = (0, Vec::new());
    for item in items {
        let name = name(&item);
        checked += 1;
        if let Err(panic) = catch_unwind(AssertUnwindSafe(|| body(item))) {
            let why = panic.downcast_ref::<String>().map(String::as_str).or_else(|| panic.downcast_ref::<&str>().copied()).unwrap_or("panicked");
            failed.push(format!("{name}: {why}"));
        }
    }
    (checked, failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TempDir;

    fn corpus(dir: &TempDir, only: Option<&str>) -> Corpus {
        std::fs::create_dir_all(dir.join("raw").join("a folder")).unwrap();
        for name in ["b.nef", "a.arw", "half.part", "notes.txt", "README.md", ".DS_Store"] {
            std::fs::write(dir.join("raw").join(name), name).unwrap();
        }
        Corpus { root: dir.to_path_buf(), only: only.map(parse_only) }
    }

    #[test]
    fn a_failure_of_one_file_does_not_hide_the_others() {
        let mut seen = Vec::new();
        let (checked, failed) = run_each(
            ["a", "b", "c", "d"],
            |n| (*n).to_owned(),
            |n| {
                seen.push(n);
                assert_ne!(n, "b", "not b");
                if n == "c" {
                    std::panic::panic_any(7);
                }
            },
        );
        assert_eq!((checked, seen), (4, vec!["a", "b", "c", "d"]), "every file is checked");
        assert_eq!(failed.len(), 2, "{failed:?}");
        assert!(failed[0].starts_with("b: ") && failed[0].contains("not b"), "the file and its reason: {failed:?}");
        assert_eq!(failed[1], "c: panicked", "a panic without a message still counts");
    }

    #[test]
    fn a_failed_file_fails_the_test_with_every_reason() {
        let caught = catch_unwind(|| each(["a", "b"], |n| (*n).to_owned(), |n| assert!(n.is_empty(), "{n} is wrong"))).unwrap_err();
        let text = caught.downcast_ref::<String>().unwrap();
        assert!(text.contains("2 of 2") && text.contains("a: a is wrong") && text.contains("b: b is wrong"), "{text}");
        assert_eq!(each(["a"], |n| (*n).to_owned(), |_| ()), 1);
    }

    #[test]
    fn a_folder_lists_its_samples_only_and_an_absent_one_has_none() {
        let dir = TempDir::new("lcc-testkit-files");
        let all = corpus(&dir, None);
        let (files, others) = all.list("raw").unwrap();
        assert_eq!(files.iter().map(|p| name_of(p)).collect::<Vec<_>>(), ["a.arw", "b.nef"]);
        assert_eq!(others, 0);
        assert_eq!(all.list("video"), Ok((Vec::new(), 0)));
        assert!(all.list("raw/a.arw").is_err(), "a file in place of the folder is not an empty folder");
    }

    #[test]
    fn a_scope_leaves_the_other_files_out_and_says_so() {
        let dir = TempDir::new("lcc-testkit-scope");
        let fast = corpus(&dir, Some("# comment\n\nraw/b.nef\n raw/gone.nef \n"));
        let (files, others) = fast.list("raw").unwrap();
        assert_eq!((files.iter().map(|p| name_of(p)).collect::<Vec<_>>(), others), (vec!["b.nef".to_owned()], 1));
        assert_eq!(fast.find("raw", "a.arw"), Err(Without::OutOfScope));
        assert_eq!(fast.find("raw", "gone.nef"), Err(Without::Absent), "in scope and not downloaded");
        assert!(fast.find("raw", "b.nef").is_ok());
        assert!(fast.find("people", "b.nef").is_err(), "the scope names the folder too");
    }

    #[test]
    fn a_skip_names_a_few_files_and_counts_the_rest() {
        let one = skip_reason("raw", 1, &["a.nef"], Without::Absent);
        assert!(one.starts_with("corpus/raw/a.nef absent"), "{one}");
        let many = skip_reason("raw", 9, &["a", "b", "c", "d", "e"], Without::OutOfScope);
        assert!(many.starts_with("5 of 9 files outside") && many.contains("corpus/raw/c and 2 more") && !many.contains("raw/d"), "{many}");
    }

    #[test]
    fn a_test_without_the_word_in_its_name_can_not_open_it() {
        assert!(is_corpus_test("corpus::decodes") && is_corpus_test("a::corpus_nef"));
        assert!(!is_corpus_test("nef::decodes"));
        let as_test = |name: &str| std::thread::Builder::new().name(name.to_owned()).spawn(root).unwrap().join().is_ok();
        assert!(as_test("nef::corpus_decodes"));
        assert!(!as_test("nef::decodes"), "a test the command does not pick fails");
    }
}
