use super::*;

fn repo(files: &[(&str, &str)]) -> Repo {
    files.iter().map(|(path, text)| (path.to_string(), File { size: text.len() as u64, text: text.to_string() })).collect()
}

/// `path: message` of everything one rule finds.
fn found(rule: fn(&Repo, &mut Found), files: &[(&str, &str)]) -> Vec<String> {
    let mut out = Vec::new();
    rule(&repo(files), &mut out);
    out.into_iter().map(|(p, _)| format!("{}: {}", p.path, p.message)).collect()
}

#[test]
fn a_production_root_has_to_forbid_unsafe_code() {
    let good = "//! x\n#![forbid(unsafe_code)]\n";
    let long = "/* a */\n#![forbid(\n    missing_docs,\n    unsafe_code,\n)]\n";
    assert!(found(unsafe_code, &[("crates/a/src/lib.rs", good), ("apps/b/src/main.rs", long)]).is_empty());
    for not_really in ["#![cfg_attr(test, forbid(unsafe_code))]\n", "/*\n#![forbid(unsafe_code)]\n*/\n", "// #![forbid(unsafe_code)]\n"] {
        assert_eq!(found(unsafe_code, &[("crates/a/src/lib.rs", not_really)]).len(), 1, "{not_really}");
    }
    let bad = "//! `#![forbid(unsafe_code)]` is only mentioned\n";
    let paths = ["crates/a/src/lib.rs", "apps/b/src/main.rs", "crates/a/src/bin/t.rs"];
    assert_eq!(found(unsafe_code, &paths.map(|p| (p, bad))).len(), 3);
    assert_eq!(found(unsafe_code, &[("crates/a/src/bin/t/main.rs", bad)]).len(), 1);
    let manifest = "[lib]\npath = \"lib/root.rs\"\n[[bin]]\npath = \"tool.rs\"\n";
    let named = [("crates/a/Cargo.toml", manifest), ("crates/a/lib/root.rs", bad), ("crates/a/tool.rs", bad)];
    assert_eq!(found(unsafe_code, &named).len(), 2);
    let elsewhere = [("crates/a/src/x.rs", bad), ("sdk/p/src/lib.rs", bad), ("xtask/src/main.rs", bad)];
    assert!(found(unsafe_code, &elsewhere).is_empty());
}

#[test]
fn a_licence_field_has_to_be_the_one_the_rules_give_that_crate() {
    let root = ("Cargo.toml", "[workspace.package]\nlicense = \"GPL-3.0-or-later\"\n");
    let inherit = "[package]\nname = \"x\"\nlicense.workspace = true\n";
    let mit = "[package]\nname = \"x\"\nlicense = \"MIT\"\n";
    assert!(found(licenses, &[root, ("crates/a/Cargo.toml", inherit), ("sdk/plugin/Cargo.toml", mit)]).is_empty());
    let none = "[package]\nname = \"x\"\n";
    let bad = [root, ("crates/a/Cargo.toml", mit), ("crates/b/Cargo.toml", none), ("sdk/c/Cargo.toml", inherit)];
    assert_eq!(found(licenses, &bad).len(), 3);
    // an inherited licence is only as good as the workspace's
    let wrong = ("Cargo.toml", "[workspace.package]\nlicense = \"MIT\"\n");
    assert_eq!(found(licenses, &[wrong, ("crates/a/Cargo.toml", inherit)]).len(), 1);
}

#[test]
fn an_action_has_to_be_pinned_by_commit() {
    let sha = "0123456789012345678901234567890123456789";
    let good = format!("steps:\n  - uses: a/b@{sha} # v1\n  - uses: ./.github/actions/x\n  # - uses: a/b@v1\n");
    assert!(found(actions, &[(".github/workflows/w.yml", &good)]).is_empty());
    let bad =
        "jobs:\n  j:\n    uses: o/r/.github/workflows/x.yml@main\nsteps:\n  - uses: a/b@v2\n  - uses: \"a/b@abc123\"\n  - uses: docker://alpine:3\n";
    assert_eq!(found(actions, &[(".github/actions/x/action.yml", bad)]).len(), 4);
    for form in ["-   uses: a@v1", "- {uses: a@v1}", "- \"uses\": a@v1", "uses : a@v1"] {
        assert_eq!(found(actions, &[(".github/workflows/w.yml", form)]).len(), 1, "{form}");
    }
    let flow = format!("- {{uses: a/b@{sha}, with: {{x: 1}}}}\n");
    assert!(found(actions, &[(".github/workflows/w.yml", &flow)]).is_empty());
    let image = format!("- uses: docker://alpine@sha256:{}\n", "a".repeat(64));
    assert!(found(actions, &[(".github/workflows/w.yml", &image)]).is_empty());
}

#[test]
fn a_relative_link_has_to_reach_a_file_or_a_manual_page() {
    let page = "docs/manual-site/src/content/docs/ai/search.mdx";
    let good = [
        ("README.md", "[a](docs/x.md#part) [b](docs) [c](https://x.org) [d](#here) [e](mailto:a@b) `[f](gone.md)`\n```\n[g](gone.md)\n```\n"),
        ("docs/x.md", "[up](../README.md \"title\") [ref]: \n[r]: <x.md>\n"),
        (page, "[sibling](../models/) [home](../../) [by file](../index.mdx)\n"),
        ("docs/manual-site/src/content/docs/ai/models.mdx", "[up](../search/)\n"),
        ("docs/manual-site/src/content/docs/index.mdx", "[down](ai/search/)\n"),
        ("docs/manual-site/src/content/docs/ai/index.mdx", "[child](search/)\n"),
    ];
    assert_eq!(found(links, &good), Vec::<String>::new());
    let bad = [("docs/x.md", "[a](y.md) ![b](img/c.png) [c](../../out.md)\n[r]: z.md\n"), (page, "[no](../nothing/)\n")];
    assert_eq!(found(links, &bad).len(), 5);
}

#[test]
fn html_links_are_checked_and_footnotes_comments_and_long_fences_are_not_links() {
    let good = "[^1]: See the note.\n[a](a(1).md) [b](<a(1).md>)\n<!-- [c](gone.md)\n-->\n````\n```\n[d](gone.md)\n````\n> ```\n> [e](gone.md)\n> ```\n<a href=\"a(1).md\">x</a> <a href=\"{page}\">y</a>\n";
    assert_eq!(found(links, &[("x.md", good), ("a(1).md", "")]), Vec::<String>::new());
    let quoted = "Write `<!--` to hide text.\n[x](gone.md)\n<!--\n`-->` [y](lost.md)\n";
    assert_eq!(found(links, &[("x.md", quoted)]).len(), 2);
    let bad = "<a href=\"LICENSE-X.txt\">l</a> <img src=\"img/no.png\">\n```\n```\n[after](gone.md)\n";
    assert_eq!(found(links, &[("x.md", bad)]).len(), 3);
}

#[test]
fn scripts_and_container_files_are_read_and_a_stale_entry_says_to_delete_it() {
    for path in ["a.rs", "b.sh", "docker/Containerfile", "docker/build.Dockerfile", "Dockerfile.ci", "w.yml"] {
        assert!(read_text(path), "{path}");
    }
    assert!(!read_text("a.json"));
    let stale = describe(&Problem { path: LIST.to_string(), rule: "unsafe", message: "m".into() });
    assert!(stale.contains("delete the entry") && stale.contains("AGENTS.md"), "{stale}");
    let real = describe(&Problem { path: "a.rs".into(), rule: "unsafe", message: "m".into() });
    assert!(real.starts_with("a.rs: [unsafe] m") && real.contains("forbid(unsafe_code)"), "{real}");
}

#[test]
fn fonts_media_and_large_files_have_to_be_listed() {
    let mut r =
        repo(&[("src/a.rs", "x"), ("a/b.TTF", ""), ("a/shot.jpg", ""), ("a/big.json", ""), ("a/x.3FR", ""), ("a/y.srw", ""), ("a/z.pdf", "")]);
    r.get_mut("a/big.json").unwrap().size = SIZE_LIMIT + 1;
    let mut out = Vec::new();
    files(&r, &mut out);
    assert_eq!(out.len(), 6);
}

#[test]
fn a_folder_entry_covers_media_and_large_files_but_no_font() {
    let r = repo(&[("shots/a.jpg", ""), ("shots/b.ttf", ""), ("rust-toolchain.toml", "[toolchain]\nchannel = \"1.0.0\"\n")]);
    let allowed = parse_list("[[file]]\nkey = \"shots/\"\nreason = \"screenshots\"\n").unwrap();
    let left: Vec<String> = check(&r, &allowed, &[]).into_iter().map(|p| p.path).collect();
    assert_eq!(left, ["shots/b.ttf"]);
}

#[test]
fn an_entry_excuses_its_own_rule_only_and_a_stale_one_fails() {
    let r = repo(&[("crates/a/src/lib.rs", ""), ("rust-toolchain.toml", "[toolchain]\nchannel = \"1.0.0\"\n")]);
    let list = |rule: &str| parse_list(&format!("[[{rule}]]\nkey = \"crates/a/src/lib.rs\"\nreason = \"r\"\n")).unwrap();
    assert!(check(&r, &list("unsafe"), &[]).is_empty());
    let other = check(&r, &list("file"), &[]);
    assert_eq!(other.len(), 2, "the finding stands and the entry is stale: {other:?}");
    assert!(other.iter().any(|p| p.path == LIST && p.message.contains("excuses nothing")));
}

#[test]
fn the_list_needs_a_known_table_a_key_and_a_reason() {
    for bad in ["[[nope]]\nkey = \"a\"\nreason = \"b\"", "[[file]]\nkey = \"a\"", "[[file]]\nkey = \"a\"\nreason = \" \"", "file = 3", "["] {
        assert!(parse_list(bad).is_err(), "{bad}");
    }
}

#[test]
fn every_rust_version_has_to_be_the_pinned_one() {
    let pin = ("rust-toolchain.toml", "[toolchain]\nchannel = \"1.100.1\"\n");
    let good = "steps:\n  - uses: dtolnay/rust-toolchain@abc # stable\n    with:\n      targets: x\n      toolchain: \"1.100.1\"\n  - run: rustup default 1.100.1\n    image: rust:1.100.1-bookworm\n    toolchain: ${{ matrix.rust }}\n  # rust:1.0\n";
    assert_eq!(found(rust_version, &[pin, (".github/workflows/w.yml", good)]), Vec::<String>::new());
    for bad in [
        "    toolchain: \"1.99.0\"\n",
        "  - uses: dtolnay/rust-toolchain@abc\n    with: { toolchain: stable }\n",
        "  - uses: dtolnay/rust-toolchain@abc\n  - run: x\n    toolchain: 1.100.1\n",
        "  - name: x\n    uses: dtolnay/rust-toolchain@abc\n  - run: y\n",
        "    image: rust:1.99-bookworm\n",
        "    run: sh -s -- --default-toolchain nightly\n",
        "    run: rustup toolchain install 1.99.0\n",
        "        rust: [1.100.1, stable]\n",
        "    image: rust:latest\n",
        "    container: rustlang/rust:nightly\n",
        "      RUSTUP_TOOLCHAIN: nightly\n",
        "    run: cargo +nightly build\n",
        "    run: rustup override set 1.90.0\n",
        "    run: rustup update stable\n",
        "    run: rustup install 1.90.0\n",
        "FROM docker.io/library/rust:1.90\n",
        "    container: docker.io/library/rust\n",
        "    image: rust\n",
    ] {
        assert_eq!(found(rust_version, &[pin, (".github/workflows/w.yml", bad)]).len(), 1, "{bad}");
    }
    for (path, text) in [("packaging/Dockerfile", "FROM rust:1.99\n"), ("d/Containerfile", "FROM rust\n"), ("s/x.sh", "rustup default stable\n")] {
        assert_eq!(found(rust_version, &[pin, (path, text)]).len(), 1, "{path}");
    }
    let before = "  - with:\n      toolchain: 1.100.1\n    uses: dtolnay/rust-toolchain@abc\n";
    assert!(found(rust_version, &[pin, (".github/workflows/w.yml", before)]).is_empty());
    assert_eq!(found(rust_version, &[pin, ("sdk/rust-toolchain", "1.99.0\n")]).len(), 1);
    assert_eq!(found(rust_version, &[("README.md", "")]).len(), 1, "no pinned version at all");
}

#[test]
fn pins_are_unique_and_hashed_and_tests_name_pinned_files() {
    let sha = "a".repeat(64);
    let pins = [("raw", "arw-x.arw", sha.as_str()), ("raw", "arw-x.arw", sha.as_str()), ("video", "v.mp4", "ABC")];
    let test = "let a = [\"arw-x.arw\", \"raw/arw-x.arw\", \"a.arw\", \"arw6-12bit.arw\", \"cr3-none.cr3\", \"{name}-x.arw\", \"dng-{}.dng\"];";
    let mut out = Vec::new();
    corpus(&repo(&[("crates/a/tests/it.rs", test), ("xtask/src/x.rs", "\"cr3-other.cr3\"")]), &pins, &mut out);
    let keys: Vec<&str> = out.iter().map(|(_, key)| key.as_str()).collect();
    assert_eq!(keys, ["arw-x.arw", "v.mp4", "arw6-12bit.arw", "cr3-none.cr3"]);
    let paths = "f('\"'); g(\"../../corpus/raw/cr3-gone.cr3\"); h(\"a \\\"q\\\" b\", \"corpus/raw/nef-gone.nef\");";
    let mut out = Vec::new();
    corpus(&repo(&[("apps/a/src/x.rs", paths)]), &[], &mut out);
    let keys: Vec<&str> = out.iter().map(|(_, key)| key.as_str()).collect();
    assert_eq!(keys, ["cr3-gone.cr3", "nef-gone.nef"]);
}
