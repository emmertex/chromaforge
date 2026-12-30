//! `cargo xtask notes [--check | --release <version> [--date <YYYY-MM-DD>] [--dry-run]]`: release notes, one entry file
//! per user-visible change (`docs/changelog/unreleased/README.md`).

use std::path::Path;

const CHANGELOG_DIR: &str = "docs/changelog";
const UNRELEASED: &str = "docs/changelog/unreleased";
/// Where What's New entries were until 26.52: a pull request from before may still bring one.
const FORMER: &[&str] = &["docs/whats-new", "docs/whats-new.md"];

const USAGE: &str = "usage: cargo xtask notes --check | --release <version> [--date <YYYY-MM-DD>] [--dry-run]";

pub fn run(root: &Path, args: &[&str]) -> Result<(), String> {
    match args {
        ["--check"] => check(root),
        ["--release", version, rest @ ..] => {
            let (mut date, mut dry_run) = (None, false);
            let mut rest = rest.iter();
            while let Some(arg) = rest.next() {
                match (*arg, rest.as_slice().first()) {
                    ("--dry-run", _) => dry_run = true,
                    ("--date", Some(given)) if lcc_notes::valid_date(given) => {
                        date = Some((*given).to_string());
                        rest.next();
                    }
                    _ => return Err(USAGE.to_string()),
                }
            }
            // the clock is asked only without a `--date`, so a broken one can be worked around
            let date = date.map_or_else(today, Ok)?;
            release(root, version, &date, dry_run)
        }
        _ => Err(USAGE.to_string()),
    }
}

/// Today's date, UTC.
fn today() -> Result<String, String> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok().and_then(|d| i64::try_from(d.as_secs()).ok());
    now.and_then(|s| chrono::DateTime::from_timestamp(s, 0))
        .map(|t| t.format("%Y-%m-%d").to_string())
        .ok_or_else(|| "the clock gives no date; pass --date <YYYY-MM-DD>".to_string())
}

/// The errors, one per line, with paths relative to the repo and `/`-separated on every OS.
fn list(errors: &[lcc_notes::Error], root: &Path) -> String {
    let prefix = format!("{}/", root.display()).replace('\\', "/");
    errors.iter().map(|e| format!("\n  {}", e.to_string().replace('\\', "/").replace(&prefix, ""))).collect()
}

/// What has to change before a release: entries that are well-formed but not as they should be, and files where
/// What's New entries used to be. Only a warning in `--check`, because a pull request whose checks passed before the
/// rules changed can still land such a file, and an error would then stop every other pull request.
fn to_fix(root: &Path, entries: &[lcc_notes::Entry]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> =
        entries.iter().flat_map(|e| lcc_notes::to_fix(e).into_iter().map(|m| format!("{UNRELEASED}/{}: {m}", e.name))).collect();
    for former in FORMER {
        let path = root.join(former);
        let mut files = Vec::new();
        if path.is_file() {
            files.push((*former).to_string());
        } else if path.is_dir() {
            for item in std::fs::read_dir(&path).map_err(|e| format!("{former}: {e}"))? {
                let name = item.map_err(|e| format!("{former}: {e}"))?.file_name().to_string_lossy().into_owned();
                if !name.starts_with('.') {
                    files.push(format!("{former}/{name}"));
                }
            }
        }
        files.sort();
        out.extend(files.into_iter().map(|f| format!("{f}: What's New has no entries of its own any more; describe the change in {UNRELEASED}/")));
    }
    Ok(out)
}

fn lines(items: &[String]) -> String {
    items.iter().map(|i| format!("\n  {i}")).collect()
}

pub fn check(root: &Path) -> Result<(), String> {
    let entries = lcc_notes::read_unreleased(&root.join(UNRELEASED))
        .map_err(|errors| format!("notes: entries to fix ({UNRELEASED}/README.md):{}", list(&errors, root)))?;
    println!("notes: well-formed: {}", count(entries.len()));
    let fix = to_fix(root, &entries)?;
    if !fix.is_empty() {
        println!("warning: notes: to fix before the next release ({UNRELEASED}/README.md):{}", lines(&fix));
    }
    Ok(())
}

fn count(n: usize) -> String {
    format!("{n} {}", if n == 1 { "entry" } else { "entries" })
}

fn valid_version(version: &str) -> bool {
    version.starts_with(|c: char| c.is_ascii_digit()) && version.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
}

fn release(root: &Path, version: &str, date: &str, dry_run: bool) -> Result<(), String> {
    if !valid_version(version) {
        return Err(format!("`{version}` is not a version (like 0.9.1 or 0.10.0-rc1); nothing changed\n{USAGE}"));
    }
    let dir = root.join(UNRELEASED);
    let entries = lcc_notes::read_unreleased(&dir).map_err(|errors| format!("entries to fix first; nothing changed:{}", list(&errors, root)))?;
    let fix = to_fix(root, &entries)?;
    if !fix.is_empty() {
        return Err(format!("to fix first ({UNRELEASED}/README.md); nothing changed:{}", lines(&fix)));
    }
    if entries.is_empty() {
        return Err(format!("no entries in {UNRELEASED}/; nothing changed"));
    }
    let target = root.join(CHANGELOG_DIR).join(format!("{version}.md"));
    let existing = match std::fs::read_to_string(&target) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("{}: {e}; nothing changed", target.display())),
    };
    let text = lcc_notes::release_changelog(existing.as_deref(), version, date, &entries);
    let shown = format!("{CHANGELOG_DIR}/{version}.md");
    if dry_run {
        print!("{text}");
        println!("\nnotes: --dry-run: {} would go into {shown}; nothing changed", count(entries.len()));
        return Ok(());
    }
    std::fs::write(&target, text).map_err(|e| format!("{}: {e}; nothing changed", target.display()))?;
    let mut left = Vec::new();
    for entry in &entries {
        let path = dir.join(&entry.name);
        if let Err(e) = std::fs::remove_file(&path) {
            left.push(format!("{}: {e}", path.display()));
        }
    }
    if !left.is_empty() {
        return Err(format!(
            "{shown} written, but these entries are still there; delete them by hand before running --release again \
             (it would add them twice):\n  {}",
            left.join("\n  ")
        ));
    }
    println!("notes: {} gathered into {shown} {}", count(entries.len()), if existing.is_some() { "(added to it)" } else { "(new)" });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Root(PathBuf);
    impl Drop for Root {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn root(name: &str) -> Root {
        let dir = std::env::temp_dir().join(format!("xtask-notes-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(UNRELEASED)).unwrap();
        Root(dir)
    }

    fn write(root: &Path, rel: &str, text: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn warnings(root: &Path) -> String {
        to_fix(root, &lcc_notes::read_unreleased(&root.join(UNRELEASED)).unwrap()).unwrap().join("\n")
    }

    #[test]
    fn check_names_each_malformed_entry() {
        let r = root("bad");
        write(&r.0, "docs/changelog/unreleased/2026-10-16-bad.md", "- no heading\n");
        write(&r.0, "docs/changelog/unreleased/2026-02-30-date.md", "## Fixes\n- a\n");
        let err = check(&r.0).unwrap_err();
        assert!(err.contains("docs/changelog/unreleased/2026-10-16-bad.md: line 1"), "{err}");
        assert!(err.contains("docs/changelog/unreleased/2026-02-30-date.md: `2026-02-30` is not a date"), "{err}");
    }

    #[test]
    fn entries_in_the_former_places_and_long_bullets_warn_and_stop_a_release() {
        let r = root("grace");
        write(&r.0, "docs/changelog/unreleased/2026-10-16-a.md", "## Fixes\n- **A**\n");
        assert_eq!(warnings(&r.0), "");
        for (file, text, want) in [
            ("docs/whats-new/2026-10-16-late.md", "### Late\n- l\n", "docs/whats-new/2026-10-16-late.md: What's New has no entries"),
            ("docs/whats-new.md", "# What's new\n", "docs/whats-new.md: What's New has no entries"),
            ("docs/changelog/unreleased/2026-10-17-b.md", "## Fixed\n- b\n", "2026-10-17-b.md: `## Fixed` is not one"),
            ("docs/changelog/unreleased/2026-10-17-b.md", &format!("## Fixes\n- {}\n", "b".repeat(300)), "has 300 characters"),
        ] {
            write(&r.0, file, text);
            assert_eq!(check(&r.0), Ok(()), "{file}: a late file doesn't stop other pull requests");
            assert!(warnings(&r.0).contains(want), "{file}: {}", warnings(&r.0));
            let err = run(&r.0, &["--release", "0.9.1"]).unwrap_err();
            assert!(err.contains("nothing changed") && err.contains(want), "{err}");
            assert!(!r.0.join("docs/changelog/0.9.1.md").exists() && r.0.join("docs/changelog/unreleased/2026-10-16-a.md").exists());
            std::fs::remove_file(r.0.join(file)).unwrap();
        }
        run(&r.0, &["--release", "0.9.1"]).unwrap();
    }

    #[test]
    fn release_gathers_the_entries_and_deletes_them() {
        let r = root("release");
        write(&r.0, "docs/changelog/unreleased/2026-10-16-a.md", "## Fixes\n- **A**\n  - Detail\n");
        write(&r.0, "docs/changelog/unreleased/2026-10-17-b.md", "## Library\n- **B**\n");
        write(&r.0, "docs/changelog/unreleased/README.md", "How entries work\n");
        run(&r.0, &["--release", "0.9.1", "--dry-run"]).unwrap();
        assert!(!r.0.join("docs/changelog/0.9.1.md").exists(), "--dry-run writes nothing");
        assert!(r.0.join("docs/changelog/unreleased/2026-10-16-a.md").exists(), "--dry-run deletes nothing");
        run(&r.0, &["--release", "0.9.1", "--date", "2026-10-18"]).unwrap();
        let text = std::fs::read_to_string(r.0.join("docs/changelog/0.9.1.md")).unwrap();
        assert_eq!(text, "# 0.9.1 (2026-10-18)\n\n## Library\n\n- **B**\n\n## Fixes\n\n- **A**\n  - Detail\n");
        let left: Vec<String> =
            std::fs::read_dir(r.0.join(UNRELEASED)).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(left, ["README.md"], "the gathered entries are gone, the README stays");
        let err = run(&r.0, &["--release", "0.9.1"]).unwrap_err();
        assert!(err.contains("no entries"), "{err}");
    }

    #[test]
    fn a_release_without_a_date_takes_todays() {
        let r = root("today");
        write(&r.0, "docs/changelog/unreleased/2026-10-16-a.md", "## Fixes\n- **A**\n");
        let before = today().unwrap();
        run(&r.0, &["--release", "0.9.1"]).unwrap();
        let text = std::fs::read_to_string(r.0.join("docs/changelog/0.9.1.md")).unwrap();
        let date = lcc_notes::release_date(&text).unwrap();
        assert!(date == before || date == today().unwrap(), "{date}");
    }

    #[test]
    fn release_changes_nothing_when_an_entry_is_malformed_or_the_arguments_are_odd() {
        let r = root("refuse");
        write(&r.0, "docs/changelog/unreleased/2026-10-16-a.md", "## Fixes\n- **A**\n");
        for version in ["../0.9.1", "v0.9.1", "", "0.9 1"] {
            assert!(run(&r.0, &["--release", version]).unwrap_err().contains("is not a version"), "{version:?}");
        }
        for args in [
            &["--release"][..],
            &[],
            &["--release", "0.9.1", "--date"],
            &["--release", "0.9.1", "--date", "2026-02-30"],
            &["--release", "0.9.1", "x"],
        ] {
            assert!(run(&r.0, args).unwrap_err().contains("usage"), "{args:?}");
        }
        write(&r.0, "docs/changelog/unreleased/2026-10-16-b.md", "- no section\n");
        assert!(run(&r.0, &["--release", "0.9.1"]).unwrap_err().contains("nothing changed"));
        assert!(!r.0.join("docs/changelog/0.9.1.md").exists());
        assert!(r.0.join("docs/changelog/unreleased/2026-10-16-a.md").exists());
    }
}
