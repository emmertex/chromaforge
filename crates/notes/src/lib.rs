//! Release notes: one file per user-visible change, so two pull requests never edit the same file, and one text for both
//! places that show it.
//!
//! - **An entry** is `docs/changelog/unreleased/<YYYY-MM-DD>-<slug>.md`: one `## Section` from [`SECTIONS`] and its
//!   bullets. A bullet's own line is for people using the app; bullets indented under it are detail.
//! - **A release** gathers them into `docs/changelog/<version>.md` ([`release_changelog`], `cargo xtask notes --release`),
//!   which is the release page's text, detail included.
//! - **The app** (Help ▸ What's New, Check for Updates) shows [`app_view`]: the bullets without their detail. What's New is
//!   [`whats_new`]: the entries not released yet, then the newest [`RELEASES_SHOWN`] releases, joined at build time
//!   (`crates/ui-egui/build.rs`); nothing joined is committed.
//!
//! The date in an entry's name only orders it within its section. Errors name the file and the problem; nothing here
//! panics.

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

mod former;
pub use former::{Kind, UPSTREAM_STAMP, read_entries};

/// Files in the entry folder that are not entries.
pub const NOT_ENTRIES: &[&str] = &["README.md"];
/// The sections an entry may use, in the order a release lists them. Older releases use other names too.
pub const SECTIONS: &[&str] = &[
    "Highlights",
    "Develop",
    "Library",
    "Import, export and formats",
    "Print, book and slideshow",
    "Sync and sharing",
    "Interface",
    "Controllers",
    "Plug-ins",
    "AI models",
    "Performance",
    "Fixes",
    "Updates and security",
    "Release builds and CI",
    "Development",
];
/// Sections on the release page but not in the app: those for people who build it, and the lists of names the published
/// notes end with (`.github/scripts/release-contributors.sh`).
pub const NOT_IN_APP: &[&str] = &["Release builds and CI", "Development", "New Contributors", "Contributors"];
/// The most characters a bullet may show in the app.
pub const MAX_BULLET: usize = 240;
/// How many releases What's New holds.
pub const RELEASES_SHOWN: usize = 20;
/// What's New's title.
const TITLE: &str = "# What's new in {app}";
/// The heading of the entries no release has yet.
pub const UNRELEASED: &str = "Not released yet";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    /// The file's name (a path, from [`read_unreleased`]).
    pub file: String,
    pub message: String,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.file, self.message)
    }
}

impl std::error::Error for Error {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The file name, `YYYY-MM-DD-<slug>.md`.
    pub name: String,
    /// `YYYY-MM-DD`, from the name.
    pub date: String,
    /// The section, from the `## ` heading.
    pub heading: String,
    /// The lines under the heading, blank ends trimmed; every line ends in `\n`.
    pub body: String,
}

fn error(file: &str, message: impl Into<String>) -> Error {
    Error { file: file.to_string(), message: message.into() }
}

fn digits(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// `YYYY-MM-DD` if it is a real calendar date.
pub fn valid_date(date: &str) -> bool {
    let mut parts = date.split('-');
    let (Some(y), Some(m), Some(d), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    if y.len() != 4 || m.len() != 2 || d.len() != 2 {
        return false;
    }
    let (Some(y), Some(m), Some(d)) = (digits(y), digits(m), digits(d)) else {
        return false;
    };
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&d)
}

/// The date in an entry file name, `YYYY-MM-DD-<slug>.md` (slug: lowercase letters, digits, single hyphens).
pub fn entry_date(name: &str) -> Result<String, String> {
    let shape = "name it `YYYY-MM-DD-<slug>.md` (the date it was written; the slug in lowercase letters, digits \
                 and hyphens)";
    let Some(stem) = name.strip_suffix(".md") else {
        return Err(format!("not a `.md` file: {shape}"));
    };
    let (Some(date), Some(dash), Some(slug)) = (stem.get(..10), stem.get(10..11), stem.get(11..)) else {
        return Err(format!("no date and slug: {shape}"));
    };
    if !valid_date(date) {
        return Err(format!("`{date}` is not a date: {shape}"));
    }
    let slug_ok = dash == "-"
        && !slug.is_empty()
        && slug.split('-').all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()));
    if !slug_ok {
        return Err(format!("bad slug `{slug}`: {shape}"));
    }
    Ok(date.to_string())
}

/// Lines without a byte-order mark or `\r`.
fn clean(text: &str) -> String {
    text.strip_prefix('\u{feff}').unwrap_or(text).replace("\r\n", "\n")
}

/// The lines between the first and last non-blank one, each ending in `\n` and otherwise as written.
fn trimmed_block(lines: &[&str]) -> String {
    let start = lines.iter().position(|l| !l.trim().is_empty());
    let end = lines.iter().rposition(|l| !l.trim().is_empty());
    match (start, end) {
        (Some(s), Some(e)) => lines.get(s..=e).unwrap_or_default().iter().map(|l| format!("{l}\n")).collect(),
        _ => String::new(),
    }
}

/// A heading line's level: `# x` → 1, `## x` → 2, `### x` → 3; anything else (`#hashtag`, text) → None.
fn heading_level(line: &str) -> Option<usize> {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    (hashes > 0 && line.get(hashes..hashes + 1) == Some(" ")).then_some(hashes)
}

/// Each line's heading level, `None` inside a fenced code block (a `# comment` in a shell snippet is not a heading).
fn heading_levels<'a>(lines: impl IntoIterator<Item = &'a str>) -> impl Iterator<Item = (&'a str, Option<usize>)> {
    let mut fence: Option<&str> = None;
    lines.into_iter().map(move |line| {
        let trimmed = line.trim_start();
        if let Some(mark) = ["```", "~~~"].into_iter().find(|m| trimmed.starts_with(m)) {
            match fence {
                None => fence = Some(mark),
                Some(open) if open == mark => fence = None,
                Some(_) => {}
            }
            return (line, None);
        }
        (line, if fence.is_some() { None } else { heading_level(line) })
    })
}

pub fn parse_entry(name: &str, text: &str) -> Result<Entry, Error> {
    let date = entry_date(name).map_err(|m| error(name, m))?;
    let text = clean(text);
    let lines: Vec<&str> = text.lines().collect();
    let Some(first) = lines.iter().position(|l| !l.trim().is_empty()) else {
        return Err(error(name, "empty"));
    };
    let head = lines.get(first).copied().unwrap_or_default().trim_end();
    let Some(heading) = head.strip_prefix("## ").map(str::trim).filter(|h| !h.is_empty()) else {
        return Err(error(name, format!("line {}: an entry starts with `## <section>` (e.g. `## Fixes`)", first + 1)));
    };
    let rest = lines.get(first + 1..).unwrap_or_default();
    for (i, (_, level)) in heading_levels(rest.iter().copied()).enumerate() {
        let n = first + 2 + i;
        let bad = match level {
            Some(1) => "a `#` heading: the release's title comes from `--release`",
            Some(2) => "a second `##` section: one section per file",
            _ => continue,
        };
        return Err(error(name, format!("line {n}: {bad}")));
    }
    if open_fence(rest) {
        return Err(error(name, "a code fence that isn't closed would swallow the sections after this one"));
    }
    let body = trimmed_block(rest);
    if body.is_empty() {
        return Err(error(name, "nothing under the heading"));
    }
    Ok(Entry { name: name.to_string(), date, heading: heading.to_string(), body })
}

/// Whether a code fence is still open after the last of `lines`: a line added there would be code.
fn open_fence(lines: &[&str]) -> bool {
    heading_levels(lines.iter().copied().chain(["## "])).last().is_some_and(|(_, level)| level.is_none())
}

/// What a well-formed entry should change before a release: a section not in [`SECTIONS`], no bullet, a
/// bullet longer than [`MAX_BULLET`] in the app, an em dash in what the app shows (its text has none), or `{app}` (which only
/// the app fills in, not the release page).
pub fn to_fix(entry: &Entry) -> Vec<String> {
    let mut out = Vec::new();
    if !SECTIONS.contains(&entry.heading.as_str()) {
        out.push(format!("`## {}` is not one of the sections: {}", entry.heading, SECTIONS.join("; ")));
    }
    let shown = short_lines(&entry.body);
    if !shown.iter().any(|(_, l)| l.starts_with("- ")) {
        out.push("no `- ` bullet".to_string());
    }
    for bullet in shown.iter().filter_map(|(_, l)| l.strip_prefix("- ")) {
        let n = bullet.chars().count();
        if n > MAX_BULLET {
            let start: String = bullet.chars().take(40).collect();
            out.push(format!("the bullet \"{start}…\" has {n} characters; at most {MAX_BULLET}, the rest as `  - ` bullets under it"));
        }
    }
    if shown.iter().any(|(_, l)| l.contains('\u{2014}')) {
        out.push("an em dash in a line the app shows: use a comma, colon, full stop or parentheses".to_string());
    }
    if entry.body.contains("{app}") {
        out.push("`{app}` shows as written on the release page: say \"the app\"".to_string());
    }
    out
}

/// Reads and checks every entry in `dir`, oldest first (date, then name). A missing folder has none; hidden files
/// (`.DS_Store`) and [`NOT_ENTRIES`] are skipped; any other non-entry is an error.
pub fn read_unreleased(dir: &Path) -> Result<Vec<Entry>, Vec<Error>> {
    read_folder(dir, NOT_ENTRIES, parse_entry)
}

/// The entries in `dir`, each read by `parse` from its name and text; the names in `not_entries` are skipped.
fn read_folder(dir: &Path, not_entries: &[&str], parse: fn(&str, &str) -> Result<Entry, Error>) -> Result<Vec<Entry>, Vec<Error>> {
    let shown = dir.display().to_string();
    let listing = match std::fs::read_dir(dir) {
        Ok(listing) => listing,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(vec![error(&shown, e.to_string())]),
    };
    let (mut entries, mut errors) = (Vec::new(), Vec::new());
    for item in listing {
        let item = match item {
            Ok(item) => item,
            Err(e) => {
                errors.push(error(&shown, e.to_string()));
                continue;
            }
        };
        let path = item.path();
        let file = path.display().to_string();
        let Some(name) = item.file_name().to_str().map(str::to_string) else {
            errors.push(error(&file, "the name is not UTF-8"));
            continue;
        };
        if name.starts_with('.') || not_entries.contains(&name.as_str()) {
            continue;
        }
        if path.is_dir() {
            errors.push(error(&file, "a folder: entries are files directly in this folder"));
            continue;
        }
        match std::fs::read_to_string(&path) {
            Ok(text) => match parse(&name, &text) {
                Ok(entry) => entries.push(entry),
                Err(e) => errors.push(error(&file, e.message)),
            },
            Err(e) => errors.push(error(&file, e.to_string())),
        }
    }
    if !errors.is_empty() {
        errors.sort_by(|a, b| a.file.cmp(&b.file));
        return Err(errors);
    }
    entries.sort_by(|a, b| (&a.date, &a.name).cmp(&(&b.date, &b.name)));
    Ok(entries)
}

/// A Markdown file cut at its `## ` headings: the text before the first, then each heading's title and lines.
struct Sections<'a> {
    preamble: Vec<&'a str>,
    sections: Vec<(String, Vec<&'a str>)>,
}

fn sections(text: &str) -> Sections<'_> {
    let mut out = Sections { preamble: Vec::new(), sections: Vec::new() };
    for (line, level) in heading_levels(text.lines()) {
        if level == Some(2) {
            let title = line.get(3..).unwrap_or_default().trim().to_string();
            out.sections.push((title, Vec::new()));
        } else if let Some((_, lines)) = out.sections.last_mut() {
            lines.push(line);
        } else {
            out.preamble.push(line);
        }
    }
    out
}

/// A changelog section's position: [`SECTIONS`] first, then others in first-appearance order.
fn section_rank(section: &str, unknown: &[String]) -> usize {
    SECTIONS.iter().position(|s| *s == section).unwrap_or_else(|| SECTIONS.len() + unknown.iter().position(|s| s == section).unwrap_or(unknown.len()))
}

/// `docs/changelog/<version>.md` with `entries` gathered in: each under its `## Section`, after any entries already
/// there, in date order. `existing` (the file as started by hand) is kept as written and gains its missing sections at
/// the end; without it, a new file with sections titled `# <version>` with sections in [`SECTIONS`] order.
pub fn release_changelog(existing: Option<&str>, version: &str, entries: &[Entry]) -> String {
    let mut sorted: Vec<&Entry> = entries.iter().collect();
    sorted.sort_by(|a, b| (&a.date, &a.name).cmp(&(&b.date, &b.name)));
    let mut unknown: Vec<String> = Vec::new();
    for e in &sorted {
        if !SECTIONS.contains(&e.heading.as_str()) && !unknown.contains(&e.heading) {
            unknown.push(e.heading.clone());
        }
    }
    let existing = existing.map(clean);
    let parsed = existing.as_deref().map(sections);
    let mut out = match &parsed {
        Some(p) if !trimmed_block(&p.preamble).is_empty() => trimmed_block(&p.preamble),
        _ => format!("# {version}\n"),
    };
    let mut done: BTreeSet<&str> = BTreeSet::new();
    let bodies = |section: &str| -> String { sorted.iter().filter(|e| e.heading == section).map(|e| e.body.as_str()).collect() };
    if let Some(p) = &parsed {
        for (title, lines) in &p.sections {
            out.push_str(&format!("\n## {title}\n"));
            let block = trimmed_block(lines);
            let added = if done.insert(title.as_str()) { bodies(title) } else { String::new() };
            if !block.is_empty() || !added.is_empty() {
                out.push('\n');
            }
            out.push_str(&block);
            // a hand-written paragraph ends before the gathered bullets start
            if block.lines().last().is_some_and(|l| !l.starts_with(['-', '*', ' '])) && !added.is_empty() {
                out.push('\n');
            }
            out.push_str(&added);
        }
    }
    let mut new_sections: Vec<&str> = sorted.iter().map(|e| e.heading.as_str()).filter(|h| !done.contains(h)).collect();
    new_sections.sort_by_key(|s| section_rank(s, &unknown));
    new_sections.dedup();
    for section in new_sections {
        out.push_str(&format!("\n## {section}\n\n{}", bodies(section)));
    }
    out
}

/// A bullet of a release from before the limit, cut to it: the sentences that fit, else its bold lead, else the words
/// that fit and "…". The release page has the rest.
fn shortened(bullet: &str) -> String {
    if bullet.chars().count() <= MAX_BULLET {
        return bullet.to_string();
    }
    // never inside code, bold or parentheses, whose other half would be lost
    let whole = |s: &str| {
        s.matches('`').count().is_multiple_of(2) && s.matches("**").count().is_multiple_of(2) && s.matches('(').count() == s.matches(')').count()
    };
    let starts_a_sentence = |rest: &str| rest.starts_with(|c: char| c.is_uppercase() || matches!(c, '`' | '*' | '['));
    let cut = bullet
        .match_indices(". ")
        .filter_map(|(at, _)| bullet.split_at_checked(at + 1))
        .take_while(|(before, _)| before.chars().count() <= MAX_BULLET)
        .filter(|(before, rest)| whole(before) && starts_a_sentence(rest.trim_start()))
        .last();
    if let Some((before, _)) = cut {
        return before.to_string();
    }
    let lead = bullet.strip_prefix("**").and_then(|b| b.split_once("**")).map(|(lead, _)| lead.trim_end_matches([':', ' ']));
    if let Some(lead) = lead.filter(|l| !l.is_empty() && l.chars().count() < MAX_BULLET) {
        return format!("**{lead}**");
    }
    let words = bullet.match_indices(' ').map(|(at, _)| bullet.get(..at).unwrap_or_default());
    let fit = words.take_while(|w| w.chars().count() < MAX_BULLET).filter(|w| whole(w) && !w.is_empty()).last();
    fit.map_or_else(|| bullet.to_string(), |w| format!("{}…", w.trim_end_matches([',', ';', ':', '.', ' '])))
}

/// A bullet as the app shows it: without issue numbers (`(#12)`, `(#12, #34)`) and a closing "Thanks @name."
fn plain_bullet(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(" (#") {
        let (before, tail) = rest.split_at(at);
        let inner = tail.get(2..).unwrap_or_default();
        // stops at the first character no list of issues has, so hostile text is still read in one pass
        let list = inner.find(|c: char| !(c.is_ascii_digit() || matches!(c, '#' | ',' | ' ')));
        let end = list
            .filter(|end| inner.get(*end..).is_some_and(|r| r.starts_with(')')))
            .filter(|end| inner.get(..*end).is_some_and(|refs| refs.split(", ").all(|r| r.strip_prefix('#').is_some_and(|n| digits(n).is_some()))));
        out.push_str(before);
        match end {
            Some(end) => rest = inner.get(end + 1..).unwrap_or_default(),
            None => {
                out.push_str(" (#");
                rest = tail.get(3..).unwrap_or_default();
            }
        }
    }
    out.push_str(rest);
    if let Some(at) = out.rfind(" Thanks @") {
        let names = out.get(at + 8..).unwrap_or_default().trim_end_matches('.');
        let is_name = |w: &str| w.strip_prefix('@').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
        if names.split([' ', ',']).filter(|w| !w.is_empty()).all(|w| w == "and" || is_name(w)) {
            out.truncate(at);
        }
    }
    out.trim_end().to_string()
}

/// `text`'s lines as the app shows them: each bullet on one line without its detail, headings and paragraphs as written,
/// blank lines left out. Each with its heading level.
fn short_lines(text: &str) -> Vec<(Option<usize>, String)> {
    /// Where an indented line belongs.
    enum At {
        /// To the bullet or paragraph that is the last line out: it is wrapped.
        Line,
        /// To a bullet's detail.
        Detail,
        /// To nothing.
        Start,
    }
    let mut out: Vec<(Option<usize>, String)> = Vec::new();
    let mut at = At::Start;
    for (line, level) in heading_levels(text.lines()) {
        let line = line.trim_end();
        let trimmed = line.trim_start();
        let indented = trimmed.len() < line.len();
        if trimmed.is_empty() {
            // what is indented after a blank line is a further paragraph of the bullet
            at = if matches!(at, At::Start) { At::Start } else { At::Detail };
        } else if level.is_some() {
            out.push((level, line.to_string()));
            at = At::Start;
        } else if indented && matches!(at, At::Detail) {
        } else if indented && matches!(at, At::Line) {
            if ["- ", "* ", "+ ", "```", "~~~"].iter().any(|m| trimmed.starts_with(m)) {
                at = At::Detail;
            } else if let Some((_, last)) = out.last_mut() {
                last.push(' ');
                last.push_str(trimmed);
            }
        } else {
            out.push((None, line.to_string()));
            at = if line.starts_with("- ") { At::Line } else { At::Start };
        }
    }
    for (_, line) in &mut out {
        if let Some(bullet) = line.strip_prefix("- ") {
            *line = format!("- {}", plain_bullet(bullet));
        }
    }
    out
}

/// Release notes as the app shows them: each bullet on one line without its detail, issue numbers and thanks; no title,
/// and no section of [`NOT_IN_APP`]. A heading with nothing under it is left out.
pub fn app_view(notes: &str) -> String {
    let mut out = String::new();
    let (mut hidden, mut waiting) = (false, None);
    for (level, line) in short_lines(&clean(notes)) {
        match level {
            Some(1) => {}
            Some(2) => {
                hidden = NOT_IN_APP.contains(&line.get(3..).unwrap_or_default().trim());
                waiting = Some(line);
            }
            _ if hidden => {}
            _ => {
                if let Some(heading) = waiting.take() {
                    out.push_str(&format!("{}{heading}\n", if out.is_empty() { "" } else { "\n" }));
                }
                match line.strip_prefix("- ") {
                    Some(bullet) => out.push_str(&format!("- {}", shortened(bullet))),
                    None => out.push_str(&line),
                }
                out.push('\n');
            }
        }
    }
    out
}

/// A release's changelog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    /// The whole file.
    pub text: String,
}

/// The date in a changelog's title, `# <version> (<YYYY-MM-DD>)`.
pub fn release_date(text: &str) -> Option<&str> {
    let title = text.lines().find(|l| !l.trim().is_empty())?.trim_end();
    let date = title.strip_prefix("# ")?.strip_suffix(')')?.rsplit_once(" (")?.1;
    valid_date(date).then_some(date)
}

/// Orders versions: the numbers, then a prerelease (`0.9.0-rc1`) before its release.
fn version_key(version: &str) -> (Vec<u32>, bool, &str) {
    let (numbers, pre) = version.split_once('-').map_or((version, None), |(n, p)| (n, Some(p)));
    (numbers.split('.').map(|n| digits(n).unwrap_or(0)).collect(), pre.is_none(), pre.unwrap_or_default())
}

/// The released changelogs in `dir` (`docs/changelog/`), newest version first. A file not named after a version is
/// not one.
pub fn read_releases(dir: &Path) -> Result<Vec<Release>, Error> {
    let failed = |path: &Path, e: std::io::Error| error(&path.display().to_string(), e.to_string());
    let mut out = Vec::new();
    for item in std::fs::read_dir(dir).map_err(|e| failed(dir, e))? {
        let path = item.map_err(|e| failed(dir, e))?.path();
        let version = path.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".md"));
        let Some(version) = version.filter(|v| v.starts_with(|c: char| c.is_ascii_digit())) else { continue };
        let text = std::fs::read_to_string(&path).map_err(|e| failed(&path, e))?;
        out.push(Release { version: version.to_string(), text });
    }
    out.sort_by(|a, b| version_key(&b.version).cmp(&version_key(&a.version)));
    Ok(out)
}

/// Help ▸ What's New: a `## ` group for the entries no release has yet (none without entries), then one for each of the
/// newest [`RELEASES_SHOWN`] of `releases` (newest first), headed `<version> (<date>)`, or the version alone when its
/// title has no date. Sections are `### ` inside a group.
pub fn whats_new(unreleased: &[Entry], releases: &[Release]) -> String {
    let mut out = format!("{TITLE}\n");
    let mut group = |heading: &str, notes: &str| {
        out.push_str(&format!("\n## {heading}\n"));
        for line in app_view(notes).lines() {
            match line.strip_prefix("## ") {
                Some(section) => out.push_str(&format!("### {section}\n")),
                None => out.push_str(&format!("{line}\n")),
            }
        }
    };
    if !unreleased.is_empty() {
        group(UNRELEASED, &release_changelog(None, UNRELEASED, unreleased));
    }
    for r in releases.iter().take(RELEASES_SHOWN) {
        match release_date(&r.text) {
            Some(date) => group(&format!("{} ({date})", r.version), &r.text),
            None => group(&r.version, &r.text),
        }
    }
    out
}

#[cfg(test)]
mod tests;
