//! Shared workspace test tooling (dev-dependency only, std-only).
//!
//! - [`skip!`]: prints to stderr and appends a JSON line to `skip_log_env` (set by `cargo xtask ci`)
//!   when a test cannot run (missing GPU, corpus, craft-fonts, or model).
//! - [`corpus`]: the gitignored test corpus, the one way a test reads it.
//! - [`TempDir`]: auto-cleaned per-test directory in `std::env::temp_dir()`.
//! - [`crash`]: the disk a process killed at a chosen point would have left.
//! - [`limit`]: a cap too large to reach, lowered for a test.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod corpus;

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;

pub mod crash;
pub mod limit;

/// A named pipe (FIFO) at `path`; `false` where there is no `mkfifo` (Windows), so the test skips:
/// `if !lcc_testkit::make_fifo(&p) { lcc_testkit::skip!(System, "mkfifo is not available"); return; }`.
pub fn make_fifo(path: &Path) -> bool {
    // (not by whether a `mkfifo` is on the PATH: a Unix-like shell on Windows has one that makes no real FIFO)
    cfg!(unix) && std::process::Command::new("mkfifo").arg(path).status().is_ok_and(|s| s.success())
}

/// What `f` returns, or an error when it has not returned within `secs` seconds: for a call that must not block (the
/// open of a FIFO would wait for a writer for good). A call that is stuck stays stuck in its thread, which the test
/// process ends with itself.
pub fn within<T: Send + 'static>(secs: u64, f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(std::time::Duration::from_secs(secs)).map_err(|e| match e {
        std::sync::mpsc::RecvTimeoutError::Timeout => format!("did not return within {secs} s"),
        // (the thread ended without sending: the call panicked)
        std::sync::mpsc::RecvTimeoutError::Disconnected => "panicked".to_string(),
    })
}

/// Auto-cleaned `<temp>/<name>-<pid>` directory (emptied on `new`, removed on `drop`).
#[derive(Debug)]
pub struct TempDir(std::path::PathBuf);

impl TempDir {
    pub fn new(name: &str) -> TempDir {
        let path = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let _ = std::fs::create_dir_all(&path);
        TempDir(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl std::ops::Deref for TempDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<std::ffi::OsStr> for TempDir {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.0.as_os_str()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        remove_dir_retrying(&self.0);
    }
}

pub const REMOVE_TRIES: u32 = 10;
pub const REMOVE_PAUSE: std::time::Duration = std::time::Duration::from_millis(100);

/// Removes `dir`, retrying up to [`REMOVE_TRIES`] times (Windows background threads may still hold handles).
pub fn remove_dir_retrying(dir: &Path) {
    for attempt in 1..=REMOVE_TRIES {
        if std::fs::remove_dir_all(dir).is_ok() || !dir.exists() {
            return;
        }
        if attempt < REMOVE_TRIES {
            std::thread::sleep(REMOVE_PAUSE);
        }
    }
}

pub const SETTLE_QUIET: std::time::Duration = std::time::Duration::from_millis(500);
pub const SETTLE_MAX: std::time::Duration = std::time::Duration::from_secs(5);

/// Removes `dir` and keeps removing it if background threads recreate it, until quiet for
/// [`SETTLE_QUIET`] or [`SETTLE_MAX`] elapses.
pub fn remove_dir_settled(dir: &Path) {
    let start = std::time::Instant::now();
    let mut gone_since: Option<std::time::Instant> = None;
    while start.elapsed() < SETTLE_MAX {
        if dir.exists() {
            gone_since = None;
            let _ = std::fs::remove_dir_all(dir);
        } else {
            let since = *gone_since.get_or_insert_with(std::time::Instant::now);
            if since.elapsed() >= SETTLE_QUIET {
                return;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

/// A file's path in a [`TempDir`] of its own, `<temp>/<folder>-<process id>/<file>`, for a test
/// that needs one file: the folder goes when this is dropped. Derefs to the file's [`Path`].
#[derive(Debug)]
pub struct TempFile {
    dir: TempDir,
    path: std::path::PathBuf,
}

impl TempFile {
    /// `file` in the empty folder `<temp>/<folder>-<process id>` (not created: the test writes it).
    pub fn new(folder: &str, file: &str) -> TempFile {
        let dir = TempDir::new(folder);
        let path = dir.join(file);
        TempFile { dir, path }
    }

    /// The file's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The folder it is in.
    pub fn dir(&self) -> &TempDir {
        &self.dir
    }
}

impl std::ops::Deref for TempFile {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for TempFile {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<std::ffi::OsStr> for TempFile {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.path.as_os_str()
    }
}

/// The environment variable naming the file skips are appended to (JSON lines).
/// The skip-log variable's name: `<PREFIX>_SKIP_LOG` (`env_prefix` in `brand.toml`).
pub fn skip_log_env() -> String {
    lcc_brand::env_var("SKIP_LOG")
}

/// What a skipped test needed and didn't find.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    /// A usable GPU adapter (`lcc_gpu::available()`).
    Gpu,
    /// A file from the gitignored `corpus/` (`cargo xtask corpus --download`) or a private corpus.
    Corpus,
    /// Faces from craft-fonts, embedded only in builds with `CRAFT_FONTS_DIR`.
    Fonts,
    /// A model file named by an environment variable (SAM 3, YuNet, …).
    Model,
    /// An input file named by an environment variable (opt-in tests).
    Input,
    /// Something the operating system provides (system ICC profiles, …).
    System,
    /// More memory than the computer has: the test asks for work that is refused on a smaller one.
    Memory,
    /// Support this build doesn't have yet (a decoder that refuses a file variant, an optional
    /// cargo feature that is off).
    Feature,
    /// An opt-in measurement (timing probe, benchmark): runs only with `<PREFIX>_PROBES=1`, see [`probe`].
    Probe,
}

impl Need {
    /// The name in the skip log and the CI summary.
    pub fn as_str(self) -> &'static str {
        match self {
            Need::Gpu => "gpu",
            Need::Corpus => "corpus",
            Need::Fonts => "fonts",
            Need::Model => "model",
            Need::Input => "input",
            Need::System => "system",
            Need::Memory => "memory",
            Need::Feature => "feature",
            Need::Probe => "probe",
        }
    }
}

/// Record that this test (or part of it) can't run here: `skip!(Gpu, "no GPU adapter ({why})")`.
/// The first argument names a [`Need`] variant; the rest is a `format!` message. Doesn't return
/// from the test: follow it with `return` (or `continue`) as the test needs.
#[macro_export]
macro_rules! skip {
    ($need:ident, $($arg:tt)+) => {
        $crate::record($crate::Need::$need, &::std::format!($($arg)+), ::std::file!(), ::std::line!())
    };
}

/// Whether an opt-in probe or benchmark should run: true when `<PREFIX>_PROBES` is set to a non-empty value other
/// than `0`. Otherwise records a `Probe` skip naming `what` (so `cargo xtask ci` lists it) and returns false.
#[track_caller]
pub fn probe(what: &str) -> bool {
    let on = lcc_brand::env("PROBES").is_some_and(|v| !v.is_empty() && v != "0");
    if !on {
        let at = std::panic::Location::caller();
        record(Need::Probe, &format!("{what}: opt-in measurement, set {}=1 to run it", lcc_brand::env_var("PROBES")), at.file(), at.line());
    }
    on
}

/// Whether a test that opens real LAN sockets (the mDNS multicast group, on every interface) should run:
/// only when `<PREFIX>_LAN_TESTS` is set to a non-empty value other than `0`, else false with a `System`
/// skip. Off by default because Windows and macOS ask "accept incoming network connections?" for each
/// rebuilt test binary; the CI workflows set it. Every other device-sync test uses `Reach::Loopback`,
/// which stays on 127.0.0.1. `discovery` is for a test that needs devices to find each other over mDNS:
/// that also skips on the macOS CI runner, where discovery times out (checked in person on real Macs,
/// see "Checked in person, not on CI" in `docs/ci.md`). Put it first in every such test.
#[track_caller]
pub fn lan_tests(discovery: bool) -> bool {
    let var = lcc_brand::env("LAN_TESTS");
    let mac_ci = cfg!(target_os = "macos") && std::env::var_os("CI").is_some();
    let Some(why) = lan_skip_reason(var.as_deref(), discovery, mac_ci, &lcc_brand::env_var("LAN_TESTS")) else { return true };
    let at = std::panic::Location::caller();
    record(Need::System, &why, at.file(), at.line());
    false
}

/// Why [`lan_tests`] skips, if it does: `var` is the opt-in variable's value, `name` its full name.
fn lan_skip_reason(var: Option<&str>, discovery: bool, mac_ci: bool, name: &str) -> Option<String> {
    if !var.is_some_and(|v| !v.is_empty() && v != "0") {
        Some(format!("opens sockets on every interface, set {name}=1 to run it"))
    } else if discovery && mac_ci {
        Some("LAN discovery on the macOS CI runner (tested in person)".to_owned())
    } else {
        None
    }
}

/// What [`skip!`] calls: print the note and append it to the skip log, if one is set. Never fails
/// the test: a log that can't be written loses the entry, not the run.
pub fn record(need: Need, reason: &str, file: &str, line: u32) {
    eprintln!("skipped ({}): {reason}", need.as_str());
    let log = std::env::var_os(skip_log_env()).filter(|p| !p.is_empty());
    if let Some(log) = log {
        let thread = std::thread::current();
        let binary = std::env::current_exe().ok().and_then(|p| p.file_stem().map(|s| binary_name(&s.to_string_lossy()).to_owned()));
        let entry = entry(need, reason, thread.name().unwrap_or(""), binary.as_deref().unwrap_or(""), file, line);
        append(Path::new(&log), &entry);
    }
}

/// Append one line in a single write, so lines from parallel tests don't interleave.
fn append(path: &Path, line: &str) {
    let file = std::fs::OpenOptions::new().create(true).append(true).open(path);
    if let Err(e) = file.and_then(|mut f| f.write_all(line.as_bytes())) {
        eprintln!("{}: can't append to {}: {e}", skip_log_env(), path.display());
    }
}

/// A test binary's name without the hash cargo appends (`equivalence-0123abcd` → `equivalence`).
fn binary_name(stem: &str) -> &str {
    match stem.rsplit_once('-') {
        Some((name, hash)) if !name.is_empty() && hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()) => name,
        _ => stem,
    }
}

/// One skip-log line (JSON, newline-terminated).
fn entry(need: Need, reason: &str, test: &str, binary: &str, file: &str, line: u32) -> String {
    let mut s = String::from("{");
    for (i, (key, value)) in [("need", need.as_str()), ("reason", reason), ("test", test), ("binary", binary)].into_iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        let _ = write!(s, "\"{key}\":\"{}\"", escape(value));
    }
    let _ = writeln!(s, ",\"location\":\"{}:{line}\"}}", escape(&file.replace('\\', "/")));
    s
}

/// A JSON string's contents.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out
}

/// A little-endian, uncompressed, 16-bit TIFF of `w`×`h` pixels with `spp` samples each (`px`
/// gives a pixel's samples), a `Software` tag of `software`, and `ExtraSamples` only when given.
pub fn tiff16(w: u32, h: u32, spp: u16, software: &str, extra_samples: Option<u16>, px: impl Fn(u32, u32) -> Vec<u16>) -> Vec<u8> {
    let mut soft = software.as_bytes().to_vec();
    soft.push(0);
    let mut entries: Vec<(u16, u16, u32, u32)> = vec![
        (256, 4, 1, w),
        (257, 4, 1, h),
        (258, 3, u32::from(spp), 0),
        (259, 3, 1, 1),
        (262, 3, 1, 2),
        (273, 4, 1, 0),
        (277, 3, 1, u32::from(spp)),
        (278, 4, 1, h),
        (279, 4, 1, w * h * u32::from(spp) * 2),
        (284, 3, 1, 1),
        (305, 2, soft.len() as u32, 0),
    ];
    if let Some(e) = extra_samples {
        entries.push((338, 3, 1, u32::from(e)));
    }
    entries.sort_by_key(|e| e.0);
    let ifd_len = 2 + entries.len() * 12 + 4;
    let bps_at = 8 + ifd_len as u32;
    let soft_at = bps_at + 2 * u32::from(spp);
    let strip_at = soft_at + soft.len() as u32;
    let mut b = b"II*\0\x08\0\0\0".to_vec();
    b.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for (tag, kind, count, value) in entries {
        let value = match tag {
            258 => bps_at,
            273 => strip_at,
            305 => soft_at,
            _ => value,
        };
        b.extend_from_slice(&tag.to_le_bytes());
        b.extend_from_slice(&kind.to_le_bytes());
        b.extend_from_slice(&count.to_le_bytes());
        b.extend_from_slice(&value.to_le_bytes());
    }
    b.extend_from_slice(&[0; 4]);
    for _ in 0..spp {
        b.extend_from_slice(&16u16.to_le_bytes());
    }
    b.extend_from_slice(&soft);
    for y in 0..h {
        for x in 0..w {
            for v in px(x, y).iter().take(spp as usize) {
                b.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
    b
}

#[cfg(test)]
mod tests {
    #[test]
    fn lan_tests_run_only_for_a_value_that_is_neither_empty_nor_zero() {
        let name = "X_LAN_TESTS";
        for on in ["1", "yes", "true"] {
            assert_eq!(lan_skip_reason(Some(on), false, false, name), None, "{on} turns them on");
        }
        for off in [None, Some(""), Some("0")] {
            let why = lan_skip_reason(off, false, false, name).expect("skipped unless asked for");
            assert!(why.contains(name), "the skip names the variable: {why}");
        }
    }

    #[test]
    fn the_macos_ci_runner_skips_only_the_tests_that_need_discovery() {
        assert!(lan_skip_reason(Some("1"), true, true, "X").is_some());
        assert_eq!(lan_skip_reason(Some("1"), false, true, "X"), None, "a test that doesn't need discovery still runs there");
        assert_eq!(lan_skip_reason(Some("1"), true, false, "X"), None, "and discovery runs anywhere that isn't the macOS CI runner");
    }

    use super::*;

    #[test]
    fn an_entry_is_one_json_line_with_its_text_escaped() {
        let line = entry(Need::Corpus, "skip: C:\\corpus\\raw \"absent\"\n\u{1}", "corpus::decodes", "it", "crates\\raw\\tests\\it\\corpus.rs", 28);
        assert!(line.ends_with('\n'));
        assert_eq!(line.matches('\n').count(), 1, "{line}");
        assert_eq!(
            line,
            "{\"need\":\"corpus\",\"reason\":\"skip: C:\\\\corpus\\\\raw \\\"absent\\\"\\n\\u0001\",\"test\":\"corpus::decodes\",\
             \"binary\":\"it\",\"location\":\"crates/raw/tests/it/corpus.rs:28\"}\n"
        );
    }

    #[test]
    fn a_temp_dir_goes_with_its_contents_and_a_missing_one_is_no_error() {
        let dir = TempDir::new("lcc-testkit-tempdir");
        let path = dir.to_path_buf();
        std::fs::create_dir_all(dir.join("a").join("b")).unwrap();
        std::fs::write(dir.join("a").join("b").join("c.txt"), b"x").unwrap();
        drop(dir);
        assert!(!path.exists(), "removed with what is inside");
        let t0 = std::time::Instant::now();
        remove_dir_retrying(&path);
        assert!(t0.elapsed() < REMOVE_PAUSE, "a folder that is already gone takes no retries");
    }

    /// A file still open when the folder is dropped (Windows can't remove it then): the removal
    /// keeps trying, and the folder goes once the file is closed a moment later.
    #[test]
    fn removal_waits_for_a_file_closed_a_moment_later() {
        let dir = TempDir::new("lcc-testkit-tempdir-open");
        let path = dir.to_path_buf();
        let file = std::fs::File::create(dir.join("held.bin")).unwrap();
        let closer = std::thread::spawn(move || {
            std::thread::sleep(REMOVE_PAUSE * 2);
            drop(file);
        });
        drop(dir);
        closer.join().unwrap();
        // on systems that remove open files at once the folder is gone anyway
        assert!(!path.exists());
    }

    /// A late writer (a background job of an app the test dropped) writes the folder again after
    /// it was removed: the settled removal removes it again and returns with it gone.
    #[test]
    fn a_settled_removal_outlasts_a_late_writer() {
        let dir = std::env::temp_dir().join(format!("lcc-testkit-settled-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("thumbs")).unwrap();
        let late = dir.clone();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(150));
            let _ = std::fs::create_dir_all(late.join("thumbs").join("36"));
            let _ = std::fs::write(late.join("thumbs").join("36").join("x.lcthumb"), b"x");
        });
        remove_dir_settled(&dir);
        writer.join().unwrap();
        assert!(!dir.exists(), "written again after the first removal, and removed again");
    }

    #[test]
    fn binary_names_lose_cargos_hash_only() {
        assert_eq!(binary_name("equivalence-0f3a9c2b1d4e5f60"), "equivalence");
        assert_eq!(binary_name("lcc_engine-0f3a9c2b1d4e5f60"), "lcc_engine");
        assert_eq!(binary_name("sparse_corpus"), "sparse_corpus");
        assert_eq!(binary_name("cr3-corpus"), "cr3-corpus");
        assert_eq!(binary_name("-0f3a9c2b1d4e5f60"), "-0f3a9c2b1d4e5f60");
        assert_eq!(binary_name("tool-cafe"), "tool-cafe");
    }

    #[test]
    fn appended_lines_accumulate() {
        // Exclusive, private: the pid-derived name in a shared /tmp can be planted by another account
        // (CWE-59), so an existing directory fails the test instead of it symlinking inside.
        let dir = std::env::temp_dir().join(format!("lcc-testkit-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let log = dir.join("skips.jsonl");
        if std::fs::symlink_metadata(&log).is_ok() {
            std::fs::remove_file(&log).unwrap();
        }
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let log = log.clone();
                std::thread::spawn(move || append(&log, &entry(Need::Gpu, &format!("no GPU {i}"), "t", "b", "f.rs", i)))
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let text = std::fs::read_to_string(&log).unwrap();
        assert_eq!(text.lines().count(), 8);
        assert!(text.lines().all(|l| l.starts_with("{\"need\":\"gpu\"") && l.ends_with('}')));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_log_directory_does_not_fail_the_test() {
        append(Path::new("/nonexistent-app-dir/skips.jsonl"), "{}\n");
    }
}
