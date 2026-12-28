//! What `cargo xtask notes` still calls until it follows the one-entry form: the two kinds of entry there were, and the
//! hash of the frozen `docs/whats-new.md`. Nothing in `docs/whats-new/` reaches the app any more.

use super::{Entry, Error, NOT_ENTRIES, clean, entry_date, error, heading_levels, read_folder, read_unreleased, trimmed_block};
use std::path::Path;

/// Hash of `docs/whats-new.md`, in `docs/whats-new/`.
pub const UPSTREAM_STAMP: &str = "upstream.sha256";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The former `docs/whats-new/`: one `### Heading` and its lines.
    WhatsNew,
    /// `docs/changelog/unreleased/`: [`read_unreleased`].
    Changelog,
}

/// Reads and checks every entry of `kind` in `dir`, as [`read_unreleased`] does.
pub fn read_entries(kind: Kind, dir: &Path) -> Result<Vec<Entry>, Vec<Error>> {
    match kind {
        Kind::Changelog => read_unreleased(dir),
        Kind::WhatsNew => read_folder(dir, &[NOT_ENTRIES, &[UPSTREAM_STAMP]].concat(), parse_whats_new),
    }
}

fn parse_whats_new(name: &str, text: &str) -> Result<Entry, Error> {
    let date = entry_date(name).map_err(|m| error(name, m))?;
    let text = clean(text);
    let lines: Vec<&str> = text.lines().collect();
    let Some(first) = lines.iter().position(|l| !l.trim().is_empty()) else {
        return Err(error(name, "empty"));
    };
    let head = lines.get(first).copied().unwrap_or_default().trim_end();
    let Some(heading) = head.strip_prefix("### ").map(str::trim).filter(|h| !h.is_empty()) else {
        return Err(error(name, format!("line {}: a What's New entry starts with `### <title>`", first + 1)));
    };
    let rest = lines.get(first + 1..).unwrap_or_default();
    if let Some(i) = heading_levels(rest.iter().copied()).position(|(_, level)| matches!(level, Some(1..=3))) {
        return Err(error(name, format!("line {}: a second heading: one entry per file", first + 2 + i)));
    }
    let body = trimmed_block(rest);
    if body.is_empty() {
        return Err(error(name, "nothing under the heading"));
    }
    Ok(Entry { name: name.to_string(), date, heading: heading.to_string(), body })
}
