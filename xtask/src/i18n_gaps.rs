//! The second half of `cargo xtask i18n --check`: every text the source looks up in the catalogs has a translation in
//! every language. The scan is the one the UI's tests use, compiled here too, so the check needs no UI build.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[path = "../../crates/ui-egui/src/i18n_scan_core.rs"]
mod scan;

/// One language's catalogs: plain messages and formats, without the empty translations (the app shows English there).
struct Language {
    code: String,
    plain: BTreeSet<String>,
    formats: BTreeSet<String>,
}

fn languages(root: &Path) -> Result<Vec<Language>, String> {
    let keys = |path: &Path| -> Result<BTreeSet<String>, String> {
        let (_, entries) = super::read(path)?;
        Ok(entries.into_iter().filter(|(_, text)| !text.is_empty()).map(|(key, _)| key).collect())
    };
    let mut out = Vec::new();
    for path in super::catalogs(root)? {
        let Some(code) = path.file_stem().and_then(|n| n.to_str()) else { continue };
        if !code.ends_with("-formats") {
            let formats = keys(&path.with_file_name(format!("{code}-formats.json")))?;
            out.push(Language { code: code.to_string(), plain: keys(&path)?, formats });
        }
    }
    if out.is_empty() {
        return Err(format!("i18n: no catalogs in {}", super::DIR));
    }
    Ok(out)
}

/// The lines of What's New, built as the UI's `build.rs` builds it (wrapped bullets joined, long ones shortened). The
/// dialog looks each one up, so a language may translate one and the others not.
fn release_note_lines(root: &Path) -> Result<BTreeSet<String>, String> {
    let notes = root.join("docs/changelog");
    if !notes.is_dir() {
        return Ok(BTreeSet::new());
    }
    let unreleased = lcc_notes::read_unreleased(&notes.join("unreleased")).map_err(|errors| {
        let named: String = errors.iter().map(|e| format!("\n  {e}")).collect();
        format!("release notes to fix first (`cargo xtask notes --check`):{named}")
    })?;
    let releases = lcc_notes::read_releases(&notes).map_err(|e| e.to_string())?;
    let text = lcc_notes::whats_new(&unreleased, &releases);
    Ok(text.lines().map(str::trim).map(|line| line.strip_prefix("- ").unwrap_or(line).to_string()).collect())
}

/// The English of a `"<context>|<English>"` lookup; the UI's tests hold each context to the list in `i18n.rs`.
fn without_context(text: &str) -> &str {
    match text.split_once('|') {
        Some((context, english)) if !context.is_empty() && context.chars().all(|c| c.is_ascii_lowercase() || c == ' ' || c == '-') => english,
        _ => text,
    }
}

/// The scan's name for a file (`panels/a.rs` in the UI, `engine/a.rs` elsewhere) as a path from the workspace.
fn shown(root: &Path, file: &str) -> String {
    let own = format!("crates/ui-egui/src/{file}");
    if root.join(&own).is_file() {
        return own;
    }
    match file.split_once('/') {
        Some(("app", rest)) => format!("apps/app/src/{rest}"),
        Some((name, rest)) => format!("crates/{name}/src/{rest}"),
        None => own,
    }
}

pub fn check(root: &Path) -> Result<(), String> {
    let languages = languages(root)?;
    let ui = scan::ui_sources(root)?;
    // (a format any language has, every language needs)
    let mut formats: BTreeMap<String, BTreeSet<&str>> =
        languages.iter().flat_map(|l| l.formats.iter()).map(|key| (key.clone(), BTreeSet::new())).collect();
    let others = scan::other_crates(root)?;
    for source in ui.iter().chain(others.iter().filter(|s| s.file.starts_with("app/"))) {
        for message in scan::tr_format_messages(&source.code) {
            formats.entry(message).or_default().insert(&source.file);
        }
    }

    let found = scan::translated_texts(&ui, &others);
    let mut missing = Vec::new();
    let mut report = |text: &str, files: Vec<&str>, lacking: Vec<&str>| {
        if !lacking.is_empty() {
            let files: Vec<String> = files.iter().map(|file| shown(root, file)).collect();
            let files = if files.is_empty() { "another language's catalog".to_string() } else { files.join(", ") };
            missing.push(format!("\n  {files}: {text:?} is missing in {}", lacking.join(", ")));
        }
    };
    for (text, files) in &formats {
        let lacking = languages.iter().filter(|l| !l.formats.contains(text)).map(|l| l.code.as_str()).collect();
        report(text, files.iter().copied().collect(), lacking);
    }
    for (text, files) in &found {
        if formats.contains_key(text) {
            continue;
        }
        let plain = without_context(text);
        let lacking = languages.iter().filter(|l| !l.plain.contains(plain)).map(|l| l.code.as_str()).collect();
        report(plain, files.iter().map(String::as_str).collect(), lacking);
    }
    // what one language has, every language needs: the labels the UI looks up from tables are in no scan
    let notes = release_note_lines(root)?;
    let looked_up: BTreeSet<&str> = found.keys().map(|text| without_context(text)).collect();
    for text in languages.iter().flat_map(|l| l.plain.iter()).collect::<BTreeSet<_>>() {
        if without_context(text) == text && !looked_up.contains(text.as_str()) && !notes.contains(text) {
            let lacking = languages.iter().filter(|l| !l.plain.contains(text)).map(|l| l.code.as_str()).collect();
            report(text, Vec::new(), lacking);
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "i18n: {} text(s) with no translation; add each to the catalogs in {} (a machine translation is enough; \
             docs/localization.md):{}",
            missing.len(),
            super::DIR,
            missing.concat()
        ));
    }
    println!("i18n: {} texts translated in {} languages", found.len(), languages.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A workspace with two languages and nothing to translate; removed when dropped.
    struct Repo(PathBuf);

    impl Repo {
        fn new(test: &str) -> Self {
            let repo = Repo(std::env::temp_dir().join(format!("xtask-gaps-{}-{test}", std::process::id())));
            let _ = std::fs::remove_dir_all(&repo.0);
            std::fs::create_dir_all(repo.0.join("apps/app/src")).unwrap();
            std::fs::create_dir_all(repo.0.join("crates/ui-egui/src")).unwrap();
            for code in ["de", "fr"] {
                repo.write(&format!("crates/ui-egui/locales/{code}.json"), "{}");
                repo.write(&format!("crates/ui-egui/locales/{code}-formats.json"), "{}");
            }
            repo
        }

        fn write(&self, path: &str, text: impl AsRef<[u8]>) {
            let path = self.0.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        fn refusal(&self) -> String {
            check(&self.0).expect_err("the check should fail")
        }
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_text_a_language_lacks_is_named_with_its_file_and_the_languages() {
        let repo = Repo::new("lacks");
        repo.write("crates/ui-egui/src/panels/a.rs", r#"fn f() { tr("Open the thing"); tr_format!("{n} things", n = n); }"#);
        repo.write("crates/engine/src/b.rs", r#"fn g() { said::message(lcc_brand::msgid("No room for {name}"), &[]); }"#);
        repo.write("apps/app/src/main.rs", r#"const C: &str = lcc_brand::msgid("Starting up");"#);
        let e = repo.refusal();
        for line in [
            r#"crates/ui-egui/src/panels/a.rs: "Open the thing" is missing in de, fr"#,
            r#"crates/ui-egui/src/panels/a.rs: "{n} things" is missing in de, fr"#,
            r#"crates/engine/src/b.rs: "No room for {name}" is missing in de, fr"#,
            r#"apps/app/src/main.rs: "Starting up" is missing in de, fr"#,
        ] {
            assert!(e.contains(line), "{line}\n{e}");
        }
        assert!(e.contains("4 text(s)"), "{e}");
    }

    #[test]
    fn a_translated_text_passes_and_an_empty_translation_or_the_wrong_catalog_does_not() {
        let repo = Repo::new("translated");
        repo.write("crates/ui-egui/src/a.rs", r#"fn f() { tr("Open"); tr("focus|Tracking"); tr_format!("{n} things", n = n); }"#);
        for code in ["de", "fr"] {
            repo.write(&format!("crates/ui-egui/locales/{code}.json"), r#"{"Open": "x", "Tracking": "y"}"#);
            repo.write(&format!("crates/ui-egui/locales/{code}-formats.json"), r#"{"{n} things": "{n} z"}"#);
        }
        assert_eq!(check(&repo.0), Ok(()));

        repo.write("crates/ui-egui/locales/fr.json", r#"{"Open": "", "Tracking": "y", "{n} things": "{n} z"}"#);
        repo.write("crates/ui-egui/locales/fr-formats.json", "{}");
        let e = repo.refusal();
        assert!(e.contains(r#""Open" is missing in fr"#) && e.contains(r#""{n} things" is missing in fr"#), "{e}");
    }

    #[test]
    fn what_one_language_has_every_language_needs_but_for_release_notes_and_contexts() {
        let repo = Repo::new("union");
        repo.write("docs/changelog/1.0.0.md", "# 1.0.0\n\n## Fixed\n\n- A release note that\n  wraps.\n");
        repo.write("crates/ui-egui/locales/de.json", r#"{"A release note that wraps.": "x", "focus|Tracking": "y"}"#);
        assert_eq!(check(&repo.0), Ok(()));
        repo.write("crates/ui-egui/locales/de.json", r#"{"A table's label": "x"}"#);
        let e = repo.refusal();
        assert!(e.contains(r#"another language's catalog: "A table's label" is missing in fr"#), "{e}");
    }

    #[test]
    fn an_error_message_needs_no_mark_to_be_checked_and_one_that_only_joins_values_needs_no_translation() {
        let repo = Repo::new("said");
        repo.write("crates/engine/src/b.rs", r#"fn g() { crate::said::message("{name}: {why}", &[]); }"#);
        assert_eq!(check(&repo.0), Ok(()));
        repo.write("crates/engine/src/b.rs", r#"fn g() { crate::said::message("cannot open {path}", &[]); }"#);
        let e = repo.refusal();
        assert!(e.contains(r#"crates/engine/src/b.rs: "cannot open {path}" is missing in de, fr"#), "{e}");
    }

    #[test]
    fn the_app_launchers_own_lookups_are_checked() {
        let repo = Repo::new("app");
        repo.write("apps/app/src/menu.rs", r#"fn f() { lcc_ui_egui::i18n::tr("Menu item"); tr_format!("{n} windows", n = n); attr("not one"); }"#);
        let e = repo.refusal();
        assert!(e.contains(r#"apps/app/src/menu.rs: "Menu item" is missing in de, fr"#), "{e}");
        assert!(e.contains(r#"apps/app/src/menu.rs: "{n} windows" is missing in de, fr"#) && e.contains("2 text(s)"), "{e}");
    }

    /// `--check` is what `cargo xtask ci` runs: it has to reach the gaps, not only the catalogs' form.
    #[test]
    fn the_i18n_check_command_fails_on_a_gap() {
        let repo = Repo::new("command");
        repo.write("crates/ui-egui/src/a.rs", r#"fn f() { tr("Open the thing"); }"#);
        // (the form is checked first, so these must be in it)
        for name in ["de", "de-formats", "fr", "fr-formats"] {
            repo.write(&format!("crates/ui-egui/locales/{name}.json"), "{}\n");
        }
        let e = super::super::run(&repo.0, &["--check"]).expect_err("the command should fail");
        assert!(e.contains("Open the thing"), "{e}");
    }

    #[test]
    fn test_code_needs_no_translation() {
        let repo = Repo::new("tests");
        repo.write("crates/ui-egui/src/tests_a.rs", r#"fn f() { tr("In a test file"); }"#);
        repo.write("crates/ui-egui/src/a.rs", "#[cfg(test)]\nmod tests {\n    fn f() { tr(\"In a test module\"); }\n}\n");
        repo.write("crates/testkit/src/lib.rs", r#"const A: &str = lcc_brand::msgid("A kit's row");"#);
        assert_eq!(check(&repo.0), Ok(()));
    }

    #[test]
    fn a_file_that_cannot_be_read_is_an_error_naming_it() {
        let repo = Repo::new("broken");
        repo.write("crates/ui-egui/locales/de.json", "{");
        assert!(repo.refusal().contains("crates/ui-egui/locales/de.json"));

        repo.write("crates/ui-egui/locales/de.json", "{}");
        repo.write("crates/ui-egui/src/bad.rs", [0xff, 0xfe, b'"']);
        assert!(repo.refusal().contains("bad.rs"));

        std::fs::remove_file(repo.0.join("crates/ui-egui/src/bad.rs")).unwrap();
        std::fs::remove_file(repo.0.join("crates/ui-egui/locales/fr-formats.json")).unwrap();
        assert!(repo.refusal().contains("fr-formats.json"));

        repo.write("crates/ui-egui/locales/fr-formats.json", "{}");
        repo.write("docs/changelog/unreleased/2026-01-01-bad.md", "no section\n");
        let e = repo.refusal();
        assert!(e.contains("2026-01-01-bad.md"), "{e}");

        assert!(check(&repo.0.join("nowhere")).is_err());
    }

    #[test]
    fn broken_source_text_is_no_panic() {
        let repo = Repo::new("hostile");
        let pieces = [
            "tr(\"never closed",
            "tr(\"\\u{",
            "tr(\"\\u{FFFFFFFFF}\")",
            "msgid(",
            "fn é(x: &str) { tr(x)",
            "macro_rules! m (($a:expr",
            "macro_rules! m { ($a:expr) => { tr($a) ",
            "m!(('\\",
            "(\"\\",
            "if (\"é{\"",
            "::(",
            "'",
        ];
        for (i, piece) in pieces.iter().enumerate() {
            repo.write(&format!("crates/ui-egui/src/h{i}.rs"), piece);
        }
        repo.write("crates/ui-egui/src/all.rs", pieces.join("\n"));
        repo.write("crates/ui-egui/src/long.rs", format!("fn f(x: &str) {{ {} }}", "é".repeat(5000)));
        let _ = check(&repo.0);
    }
}
