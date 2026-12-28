use super::*;

fn entry(name: &str, text: &str) -> Entry {
    parse_entry(name, text).unwrap_or_else(|e| panic!("{e}"))
}

fn release(version: &str, text: &str) -> Release {
    Release { version: version.into(), text: text.into() }
}

#[test]
fn names_carry_a_real_date_and_a_plain_slug() {
    for good in ["2026-10-16-release-notes.md", "2024-02-29-leap.md", "2026-01-31-a.md", "2026-10-16-v2-fix.md"] {
        assert!(entry_date(good).is_ok(), "{good} should be accepted");
    }
    for bad in [
        "2026-10-16-release-notes.txt",
        "2026-10-16.md",
        "2026-10-16-.md",
        "2026-10-16_notes.md",
        "2023-02-29-not-leap.md",
        "2026-13-01-month.md",
        "2026-04-31-day.md",
        "2026-00-10-zero.md",
        "26-10-16-short.md",
        "2026-10-16-Capital.md",
        "2026-10-16-two--dashes.md",
        "2026-10-16-trailing-.md",
        "2026-10-16-spa ce.md",
        "notes.md",
        "README.md",
    ] {
        assert!(entry_date(bad).is_err(), "{bad} should be refused");
    }
}

#[test]
fn hostile_names_and_texts_are_errors_not_panics() {
    // multi-byte characters around the byte offsets the name is cut at
    for name in ["2026-10-1é-x.md", "2026-10-16é-x.md", "é", "", ".md", "2026-10-16-\u{0}.md", "２０２６-10-16-x.md"] {
        assert!(entry_date(name).is_err(), "{name:?} should be refused");
    }
    let long = format!("## é\n- {}\n  - é\n", "é (#".repeat(5000));
    for text in [
        "",
        "\n\n",
        "##",
        "## ",
        "#",
        "\u{feff}",
        "\r\n\r\n",
        "## é\n- é",
        "#é x\n- y",
        "## A\n  - lone detail\n",
        "- (#",
        "- x (#)",
        "- x (#1, )",
        "- x (#é) Thanks @é",
        "- Thanks @",
        "  é\n- é\n é",
        "# (2026-10-16)",
        "# é (é)",
        "```\n## x",
        &long,
    ] {
        if let Ok(e) = parse_entry("2026-10-16-x.md", text) {
            let _ = to_fix(&e);
        }
        let _ = app_view(text);
        let _ = release_date(text);
        let _ = release_changelog(Some(text), "", &[]);
        let _ = whats_new(&[], &[release(text, text)]);
    }
    let _ = version_key("99999999999999999999.é.-");
}

#[test]
fn an_entry_is_one_section() {
    let e = entry("2026-10-16-x.md", "\n## Fixes  \n\n- **A:** b.\n  - Detail.\n\n");
    assert_eq!((e.date.as_str(), e.heading.as_str(), e.body.as_str()), ("2026-10-16", "Fixes", "- **A:** b.\n  - Detail.\n"));
    let crlf = entry("2026-10-16-x.md", "\u{feff}## Fixes\r\n- b\r\n");
    assert_eq!((crlf.heading.as_str(), crlf.body.as_str()), ("Fixes", "- b\n"), "a BOM and CRLF are read as plain lines");
    for (text, want) in [
        ("", "empty"),
        ("- a\n", "line 1: an entry starts with `## <section>`"),
        ("### Fixes\n- a\n", "starts with `## <section>`"),
        ("## Fixes\n- a\n## Library\n- b\n", "line 3: a second `##` section"),
        ("## Fixes\n# 0.9.1\n", "line 2: a `#` heading"),
        ("## Fixes\n", "nothing under the heading"),
    ] {
        let e = parse_entry("2026-10-16-x.md", text).err().unwrap_or_else(|| panic!("{text:?} should be refused"));
        assert!(e.message.contains(want), "{text:?}: {} should say {want}", e.message);
        assert_eq!(e.file, "2026-10-16-x.md", "the error names the file");
    }
    assert!(parse_entry("2026-10-16-x.md", "## Fixes\n- a\n```\n# x\n## y\n```\n").is_ok(), "a `#` line in a code block is not a heading");
    assert!(parse_entry("2026-10-16-x.md", "## Fixes\n```\n# x\n```\n## y\n").is_err(), "headings after the block count again");
}

#[test]
fn what_a_release_cannot_take_is_named() {
    let fix = |text: &str| to_fix(&entry("2026-10-16-x.md", text));
    let fits = "é".repeat(MAX_BULLET);
    assert_eq!(fix(&format!("## Fixes\n- {fits} (#12). Thanks @someone.\n  - {fits}{fits}\n")).len(), 1, "the full stop after the number counts");
    assert!(fix(&format!("## Fixes\n- {fits} (#12) Thanks @someone.\n  - {fits}{fits}\n")).is_empty(), "characters the app shows, detail aside");
    let long = fix(&format!("## Fixes\n- short\n- {fits}é\n"));
    assert!(long.len() == 1 && long[0].contains("241 characters") && long[0].contains("  - "), "{long:?}");
    assert_eq!(fix(&format!("## Fixes\n- {fits}\n  wrapped\n")).len(), 1, "a wrapped bullet counts whole");
    let section = fix("## Fixed\n- a\n");
    assert!(section.len() == 1 && section[0].contains("`## Fixed`") && section[0].contains("Fixes"), "{section:?}");
    assert!(fix("## Fixes\nA paragraph.\n")[0].contains("no `- ` bullet"));
}

#[test]
fn the_app_shows_each_bullet_on_one_line_without_its_detail() {
    let notes = "# 0.9.1 (2026-10-16)\n\nIntro.\n\n## Library\n\n- **Grid:** faster\n  than before (#12, #34). Thanks @some-one.\n  - Detail\n    wrapped.\n\n  A further paragraph.\n- Second (see `#12`), a pair (#1) in the middle\n\n### More\n- c (#x) stays\n\n## Development\n\n- hidden\n\n## Release builds and CI\n- hidden\n\n## Fixes\n- d\n\n## Empty\n";
    assert_eq!(
        app_view(notes),
        "Intro.\n\n## Library\n- **Grid:** faster than before.\n- Second (see `#12`), a pair in the middle\n### More\n- c (#x) stays\n\n## Fixes\n- d\n"
    );
    assert_eq!(plain_bullet("Many thanks @x for this. Thanks @a, @b and @c."), "Many thanks @x for this.");
    assert_eq!(plain_bullet("Good. Thanks @a for the idea."), "Good. Thanks @a for the idea.", "a sentence that says more stays");
    assert_eq!(app_view("- a\n```\n## not a heading\n```\n- b\n"), "- a\n```\n## not a heading\n```\n- b\n");
}

#[test]
fn a_long_bullet_of_an_older_release_is_cut_at_a_sentence_or_to_its_lead() {
    let view = |bullet: &str| app_view(&format!("## Library\n\n- {bullet}\n"));
    let long = "é".repeat(MAX_BULLET);
    assert_eq!(
        view(&format!("**Faster grid:** it no longer stutters. It keeps rows, e.g. ten. {long}")),
        "## Library\n- **Faster grid:** it no longer stutters.\n"
    );
    assert_eq!(
        view(&format!("**Faster grid:** it no longer stutters. It keeps ten rows. É{long}")),
        "## Library\n- **Faster grid:** it no longer stutters. It keeps ten rows.\n"
    );
    assert_eq!(view(&format!("**Faster grid:** {long}. More.")), "## Library\n- **Faster grid**\n", "no sentence fits: the lead");
    assert_eq!(view(&format!("**Faster grid:** see (this. That) {long}. More.")), "## Library\n- **Faster grid**\n", "never inside parentheses");
    for whole in [long.clone() + "é", format!("**{long}"), format!("`a. B {long}")] {
        assert_eq!(view(&whole), format!("## Library\n- {whole}\n"), "nothing to cut at: it stays");
    }
    assert_eq!(view(&format!("Smart albums gain (many, more) fields, {long}")), "## Library\n- Smart albums gain (many, more) fields…\n");
    let fits = "é".repeat(MAX_BULLET - 5) + ". Ab.";
    assert_eq!(view(&fits), format!("## Library\n- {fits}\n"), "one that fits is left alone");
}

#[test]
fn an_unclosed_code_fence_is_refused_and_a_closed_one_is_not() {
    let e = parse_entry("2026-10-16-a.md", "## Fixes\n\n- a\n  ```\n  code\n").unwrap_err();
    assert!(e.message.contains("fence"), "{e}");
    assert!(parse_entry("2026-10-16-a.md", "## Fixes\n\n- a\n  ```\n  ## code\n  ```\n").is_ok());
}

#[test]
fn what_only_the_app_could_show_is_named_before_a_release() {
    let problems = |body: &str| to_fix(&entry("2026-10-16-a.md", &format!("## Fixes\n\n{body}"))).join("\n");
    assert!(problems("- one \u{2014} two\n").contains("em dash"));
    assert!(problems("- one\n\nA paragraph \u{2014} shown too.\n").contains("em dash"));
    assert!(problems("- one\n  - {app} two\n").contains("{app}"));
    assert_eq!(problems("- one\n  - two \u{2014} three\n"), "", "the detail isn't shown in the app");
}

#[test]
fn the_app_leaves_out_the_names_the_published_notes_end_with() {
    let notes = "## Fixes\n\n- a\n\n## New Contributors\n\n- @x made their first contribution\n\n## Contributors\n\n@x, @y\n";
    assert_eq!(app_view(notes), "## Fixes\n- a\n");
}

#[test]
fn a_huge_hostile_bullet_is_read_in_one_pass() {
    // quadratic work on this would take minutes
    for unit in [" (#", " (#1", " (#1, ", " **", "`. A "] {
        let started = std::time::Instant::now();
        let text = format!("- {})\n", unit.repeat(400_000));
        assert!(!app_view(&text).is_empty());
        assert!(started.elapsed().as_secs() < 5, "{unit:?} took {:?}", started.elapsed());
    }
}

#[test]
fn whats_new_groups_by_release_with_the_unreleased_first() {
    let entries = [entry("2026-10-17-b.md", "## Fixes\n- fix (#3)\n"), entry("2026-10-18-a.md", "## Library\n- grid\n  - detail\n")];
    let releases = [release("0.9.1", "# 0.9.1 (2026-10-16)\n\n## Fixes\n\n- old\n"), release("0.9.0", "# 0.9.0\n\n## Odd\n\n- undated\n")];
    assert_eq!(
        whats_new(&entries, &releases),
        "# What's new in {app}\n\n## Not released yet\n### Library\n- grid\n\n### Fixes\n- fix\n\n## 0.9.1 (2026-10-16)\n### Fixes\n- old\n\n## 0.9.0\n### Odd\n- undated\n"
    );
    assert!(!whats_new(&[], &releases).contains(UNRELEASED), "no group without entries");
}

#[test]
fn whats_new_holds_the_newest_releases_only() {
    let all: Vec<Release> =
        (0..RELEASES_SHOWN + 5).rev().map(|n| release(&format!("26.1.{n}"), &format!("# 26.1.{n} (2026-01-02)\n\n## Fixes\n- r{n}\n"))).collect();
    let text = whats_new(&[], &all);
    assert_eq!(text.lines().filter(|l| l.starts_with("## ")).count(), RELEASES_SHOWN);
    assert!(text.contains("- r24\n") && text.contains("- r5\n") && !text.contains("- r4\n"), "{text}");
}

#[test]
fn a_release_date_is_read_from_the_title_only() {
    assert_eq!(release_date("\n# 26.52.0 (2026-12-21)  \n\n## Fixes\n"), Some("2026-12-21"));
    for text in ["", "# 26.52.0", "# 26.52.0 (2026-02-30)", "# 26.52.0 (soon)", "## Fixes\n# 26.52.0 (2026-12-21)", "26.52.0 (2026-12-21)"] {
        assert_eq!(release_date(text), None, "{text:?}");
    }
}

#[test]
fn a_new_release_file_lists_sections_in_the_usual_order() {
    let entries = [
        entry("2026-10-17-b.md", "## Fixes\n- **Later fix**\n"),
        entry("2026-10-16-a.md", "## Fixes\n- **Earlier fix**\n  - Its detail\n"),
        entry("2026-10-16-z.md", "## Unlisted\n- **Odd one**\n"),
        entry("2026-10-18-c.md", "## Library\n- **Grid**\n"),
        entry("2026-10-18-d.md", "## Highlights\n- **Big**\n"),
    ];
    let out = release_changelog(None, "0.9.1", &entries);
    let want = "# 0.9.1\n\n## Highlights\n\n- **Big**\n\n## Library\n\n- **Grid**\n\n## Fixes\n\n- **Earlier fix**\n  - Its detail\n- **Later fix**\n\n## Unlisted\n\n- **Odd one**\n";
    assert_eq!(out, want);
}

#[test]
fn a_started_release_file_keeps_its_text_and_gains_the_entries() {
    let started = "# 0.9.1\n\nIntro written by hand.\n\n## Fixes\n\n- **By hand**\n\n## Notes\n\nKept as is.\n";
    let entries = [entry("2026-10-16-a.md", "## Fixes\n- **Gathered**\n"), entry("2026-10-16-b.md", "## Library\n- **New section**\n")];
    let out = release_changelog(Some(started), "0.9.1", &entries);
    let want = "# 0.9.1\n\nIntro written by hand.\n\n## Fixes\n\n- **By hand**\n- **Gathered**\n\n## Notes\n\nKept as is.\n\n## Library\n\n- **New section**\n";
    assert_eq!(out, want);
    let paragraph = release_changelog(Some("# 0.9.1 (2026-10-01)\n\n## Fixes\n\nA paragraph.\n"), "0.9.1", &entries[..1]);
    assert_eq!(
        paragraph, "# 0.9.1 (2026-10-01)\n\n## Fixes\n\nA paragraph.\n\n- **Gathered**\n",
        "a date given by hand stays; a paragraph and a list stay apart"
    );
}

struct Dir(std::path::PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn folder(name: &str, files: &[(&str, &str)]) -> Dir {
    let dir = std::env::temp_dir().join(format!("lcc-notes-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    for (file, text) in files {
        std::fs::write(dir.join(file), text).unwrap();
    }
    Dir(dir)
}

#[test]
fn reading_a_folder_reports_every_bad_file_and_skips_finder_files() {
    let d = folder(
        "entries",
        &[
            ("2026-10-16-b.md", "## Fixes\n- b\n"),
            ("2026-10-15-a.md", "## Fixes\n- a\n"),
            ("README.md", "# How entries work\n"),
            (".DS_Store", "\0\0"),
            ("notes.txt", "x"),
            ("2026-10-16-bad.md", "- no heading\n"),
        ],
    );
    let errors = read_unreleased(&d.0).err().unwrap_or_default();
    let files: Vec<String> = errors.iter().map(|e| Path::new(&e.file).file_name().unwrap_or_default().to_string_lossy().into_owned()).collect();
    assert_eq!(files, ["2026-10-16-bad.md", "notes.txt", "sub"], "each bad file is named once: {errors:?}");
    for name in ["notes.txt", "2026-10-16-bad.md"] {
        std::fs::remove_file(d.0.join(name)).unwrap();
    }
    std::fs::remove_dir(d.0.join("sub")).unwrap();
    let entries = read_unreleased(&d.0).unwrap();
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["2026-10-15-a.md", "2026-10-16-b.md"], "oldest first; README and .DS_Store skipped");
    assert_eq!(read_unreleased(&d.0.join("missing")), Ok(Vec::new()), "no folder, no entries");
}

#[test]
fn a_former_whats_new_entry_is_still_checked() {
    let d = folder("former", &[("2026-10-16-a.md", "### A\n- a\n"), ("README.md", "x"), (UPSTREAM_STAMP, "x")]);
    std::fs::remove_dir(d.0.join("sub")).unwrap();
    assert_eq!(read_entries(Kind::WhatsNew, &d.0).unwrap().len(), 1, "the README and the hash are not entries");
    for text in ["", "## A\n- a\n", "### A\n", "### A\n- a\n### B\n- b\n", "### A\n## B\n"] {
        std::fs::write(d.0.join("2026-10-17-bad.md"), text).unwrap();
        assert_eq!(read_entries(Kind::WhatsNew, &d.0).err().map(|e| e.len()), Some(1), "{text:?}");
    }
}

#[test]
fn releases_are_read_newest_version_first() {
    let names = ["0.9.0-rc1.md", "0.9.0.md", "26.9.0.md", "26.10.0.md", "26.10.12.md", "26.10.2.md", "README.md", "notes.txt"];
    let d = folder("releases", &names.map(|n| (n, "# x\n")));
    let versions: Vec<String> = read_releases(&d.0).unwrap().into_iter().map(|r| r.version).collect();
    assert_eq!(versions, ["26.10.12", "26.10.2", "26.10.0", "26.9.0", "0.9.0", "0.9.0-rc1"]);
    assert!(read_releases(&d.0.join("missing")).is_err(), "the folder has to be there");
}
