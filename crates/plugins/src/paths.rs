//! Paths as plug-ins and people see them.
//!
//! On Windows a canonical path (`std::fs::canonicalize`) is a *verbatim* one: `\\?\C:\Users\…` or
//! `\\?\UNC\server\share\…`. The system takes such a path exactly as written: `/` is not a
//! separator there, so a plug-in that joins a name with `/` (as most do) names a file that can't
//! exist (os error 123), and a person reading a message sees noise before the path. The host keeps
//! canonical paths for its own checks; whatever it lends a plug-in or shows in a message goes
//! through [`plain`] first, and a path a plug-in sends back goes through [`from_plugin`].
//!
//! [`plain`] drops the verbatim prefix only when the plain path names the very same file (the
//! rules the `dunce` crate follows, written here from the Windows path documentation): short
//! enough for the classic 260-character limit, no reserved device name (`CON`, `NUL`, `COM1`, …)
//! as a component, no component ending in a dot or a space, no character a plain path reads
//! differently. Otherwise the path stays verbatim. Elsewhere paths are returned unchanged.

use std::path::{Path, PathBuf};

/// The longest plain path Windows takes without the verbatim prefix (`MAX_PATH` less the NUL).
const MAX_PLAIN: usize = 259;

/// `p` without its Windows verbatim prefix where the plain path means the same file; `p` itself
/// otherwise (and always outside Windows).
pub fn plain(p: &Path) -> PathBuf {
    if !cfg!(windows) {
        return p.to_path_buf();
    }
    match p.to_str().and_then(plain_text) {
        Some(s) => PathBuf::from(s),
        None => p.to_path_buf(),
    }
}

/// [`plain`] as text, for a message or a reply to a plug-in.
pub fn shown(p: impl AsRef<Path>) -> String {
    plain(p.as_ref()).to_string_lossy().into_owned()
}

/// A path a plug-in sent, ready to be checked: on Windows a verbatim one (`\\?\…`, which the host
/// may have lent) with `/` read as the separator the plug-in meant (no file name holds a `/`).
pub fn from_plugin(path: &str) -> PathBuf {
    if cfg!(windows) && is_verbatim(path) {
        let rest = path.get(4..).unwrap_or_default();
        return PathBuf::from(format!(r"\\?\{}", rest.replace('/', r"\")));
    }
    PathBuf::from(path)
}

/// Text (an error, a log line) with every Windows verbatim prefix that can go ([`plain`]) gone.
/// Only the prefixes change: the rest of the text is left alone.
pub fn plain_in_text(text: &str) -> String {
    if !cfg!(windows) || !text.contains(r"\\?\") {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    // bounded: each round consumes at least the prefix
    while let Some(at) = rest.find(r"\\?\") {
        let (before, tail) = rest.split_at_checked(at).unwrap_or((rest, ""));
        out.push_str(before);
        // the path runs to the next character that can't be in one (or a `: ` / `; ` / `, `)
        let (path, after) = tail.split_at_checked(path_end(tail)).unwrap_or((tail, ""));
        out.push_str(&plain_text(path).unwrap_or_else(|| path.to_string()));
        if after.len() >= rest.len() {
            // never: `path` holds at least the prefix
            out.push_str(after);
            return out;
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Where the verbatim path at the start of `tail` ends in a message.
fn path_end(tail: &str) -> usize {
    let mut prev: Option<char> = None;
    for (i, c) in tail.char_indices() {
        if i >= 4 && (matches!(c, '"' | '\'' | '(' | ')' | '<' | '>' | '|' | '\n' | '\r' | '\t') || c.is_control()) {
            return i;
        }
        if i > 4 && c == ' ' && matches!(prev, Some(':' | ';' | ',')) {
            return i - 1;
        }
        prev = Some(c);
    }
    tail.len()
}

fn is_verbatim(s: &str) -> bool {
    s.starts_with(r"\\?\")
}

/// The plain form of verbatim path text `s` when it is safe (see the module docs), else `None`.
fn plain_text(s: &str) -> Option<String> {
    let rest = s.strip_prefix(r"\\?\")?;
    let plain = if let Some(unc) = rest.strip_prefix(r"UNC\") {
        // `\\?\UNC\server\share\…` → `\\server\share\…`
        let mut parts = unc.splitn(3, '\\');
        let (server, share) = (parts.next()?, parts.next()?);
        if server.is_empty() || share.is_empty() {
            return None;
        }
        format!(r"\\{unc}")
    } else {
        // `\\?\C:\…` → `C:\…` (a drive letter, then a separator or nothing)
        let b = rest.as_bytes();
        let drive = b.first().is_some_and(u8::is_ascii_alphabetic) && b.get(1) == Some(&b':');
        if !drive || !(b.len() == 2 || b.get(2) == Some(&b'\\')) {
            return None;
        }
        if b.len() == 2 { format!(r"{rest}\") } else { rest.to_string() }
    };
    if plain.chars().count() > MAX_PLAIN {
        return None;
    }
    let body = match plain.strip_prefix(r"\\") {
        Some(unc) => unc,
        None => plain.get(3..)?,
    };
    body.split('\\').filter(|c| !c.is_empty()).all(safe_component).then_some(plain)
}

/// Whether a plain path reads component `c` as written.
fn safe_component(c: &str) -> bool {
    if c == "." || c == ".." || c.ends_with('.') || c.ends_with(' ') {
        return false;
    }
    if c.chars().any(|ch| ch.is_control() || matches!(ch, '/' | '<' | '>' | ':' | '"' | '|' | '?' | '*')) {
        return false;
    }
    // a device name, with or without an extension (`NUL`, `nul.txt`, `COM1.log`)
    let stem = c.split('.').next().unwrap_or(c).trim_end().to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.get(3..).unwrap_or_default().chars().all(|d| d.is_ascii_digit() || matches!(d, '¹' | '²' | '³')));
    !device
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbatim_drive_and_unc_paths_become_plain() {
        assert_eq!(plain_text(r"\\?\C:\Users\a\tmp\x.dng").as_deref(), Some(r"C:\Users\a\tmp\x.dng"));
        assert_eq!(plain_text(r"\\?\C:").as_deref(), Some(r"C:\"));
        assert_eq!(plain_text(r"\\?\C:\").as_deref(), Some(r"C:\"));
        assert_eq!(plain_text(r"\\?\UNC\server\share\a.dng").as_deref(), Some(r"\\server\share\a.dng"));
    }

    #[test]
    fn paths_a_plain_form_would_misread_stay_verbatim() {
        for s in [
            r"\\?\C:\a\NUL",
            r"\\?\C:\a\com1.txt",
            r"\\?\C:\a\trailing.",
            r"\\?\C:\a\trailing ",
            r"\\?\C:\a\..\b",
            r"\\?\C:\a\b/c",
            r"\\?\C:\a\b?c",
            r"\\?\Volume{0000}\a",
            r"\\?\GLOBALROOT\Device\x",
            r"\\?\UNC\server",
            r"\\?\",
            r"C:\not\verbatim",
        ] {
            assert_eq!(plain_text(s), None, "{s}");
        }
        let long = format!(r"\\?\C:\{}", "a".repeat(300));
        assert_eq!(plain_text(&long), None);
        // ordinary names that only look like devices are fine
        assert!(plain_text(r"\\?\C:\a\console\com10\lpt\nul_x").is_some());
    }

    #[test]
    fn hostile_text_never_panics() {
        for s in ["", r"\\?\", r"\\?\é", "\\\\?\\C:\u{1F600}", r"\\?\\\?\\\?\", r"a \\?\C:\x: b \\?\UNC\s\h\y; c"] {
            let _ = plain_text(s);
            let _ = plain_in_text(s);
            let _ = from_plugin(s);
            let _ = shown(Path::new(s));
        }
    }

    #[cfg(windows)]
    #[test]
    fn messages_lose_the_prefix_but_keep_the_rest() {
        assert_eq!(
            plain_in_text(r"fs.copy failed: access denied (\\?\C:\Users\a\x.dng): then \\?\C:\b"),
            r"fs.copy failed: access denied (C:\Users\a\x.dng): then C:\b"
        );
        assert_eq!(plain_in_text(r"\\?\C:\a\x.dng: not a file"), r"C:\a\x.dng: not a file");
        assert_eq!(plain_in_text("nothing here"), "nothing here");
    }

    /// A lent folder joined with `/`, as plug-ins do, names a file the system can open, and one
    /// sent back verbatim with `/` in it is read as meant.
    #[cfg(windows)]
    #[test]
    fn a_canonical_folder_lent_plain_takes_slash_joined_names() {
        let base = std::env::temp_dir().join(format!("lcc-plugins-plain-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let real = std::fs::canonicalize(&base).unwrap();
        assert!(real.to_string_lossy().starts_with(r"\\?\"));
        // the bug: a verbatim folder joined with `/` can't be written
        assert!(std::fs::write(format!("{}/x.txt", real.display()), b"x").is_err());
        let lent = shown(&real);
        assert!(!lent.starts_with(r"\\?\"), "{lent}");
        std::fs::write(format!("{lent}/x.txt"), b"x").unwrap();
        let back = from_plugin(&format!("{}/x.txt", real.display()));
        assert_eq!(std::fs::read(&back).unwrap(), b"x");
        let _ = std::fs::remove_dir_all(&base);
    }
}
