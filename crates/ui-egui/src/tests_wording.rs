//! The Secondary Display has one name. A new string, doc or manual page that calls it the "second window" or
//! "second monitor" fails here.

use std::path::{Path, PathBuf};

/// Frozen history keeps the old wording: released notes and changelogs, and the upstream review ledger.
/// `docs/whats-new` (the frozen file and the per-change entries) is free text anyone adds to, so it is not read.
const FROZEN: &[&str] = &["docs/changelog", "docs/whats-new", "docs/upstream-pr-reviews", "target/", "node_modules", "dist/", ".astro"];

/// Catalog keys that translate a line of frozen history (`docs/whats-new.md`), so the old wording stays in them.
const FROZEN_KEYS: &[&str] = &["Slideshow, second window, All Metadata, System Info."];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out);
        } else {
            out.push(p);
        }
    }
}

fn old_wording(line: &str) -> bool {
    let l = line.to_lowercase();
    ["second window", "second monitor", "second-window", "second display", "second screen", "secondary window"].iter().any(|w| l.contains(w))
}

#[test]
fn nothing_calls_the_secondary_display_the_second_window_or_monitor() {
    let root = root();
    let mut files = Vec::new();
    for sub in ["crates", "apps", "xtask", "docs"] {
        walk(&root.join(sub), &mut files);
    }
    if files.is_empty() {
        return; // not built from a checkout: nothing to read
    }
    let mut hits = Vec::new();
    for f in files {
        let rel = f.strip_prefix(&root).unwrap_or(&f).to_string_lossy().replace('\\', "/");
        if rel.ends_with("tests_wording.rs") || FROZEN.iter().any(|p| rel.starts_with(p) || rel.contains(&format!("/{p}"))) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&f) else { continue };
        for (n, line) in text.lines().enumerate() {
            if old_wording(line) && !FROZEN_KEYS.iter().any(|k| line.contains(k)) {
                hits.push(format!("{rel}:{}: {}", n + 1, line.trim()));
            }
        }
    }
    assert!(
        hits.is_empty(),
        "say \"Secondary Display\", not the old names (a genuine other use: add its file to FROZEN or its catalog key to FROZEN_KEYS):\n{}",
        hits.join("\n")
    );
}
