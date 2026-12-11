//! The contract between the release workflow and the updater (#1674): the `latest.json` feed and
//! the artifact file names are made by scripts in `packaging/` and read here. These tests run the
//! producer, or read what it builds names from, and check the updater picks each platform's file.
#![cfg(not(target_arch = "wasm32"))]

use std::path::{Path, PathBuf};
use std::process::Command;

use lcc_updater::{Kind, Options, Release, Target, Version, from_release, newest, release_download_prefix};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

const VERSION: &str = "99.1.0";

/// A release's files as the packaging scripts name them today (see
/// [`packaging_scripts_name_files_as_the_updater_reads_them`]), with the extras a release carries.
fn release_files() -> Vec<String> {
    let b = lcc_brand::BINARY;
    let v = VERSION;
    let mut files: Vec<String> = [
        "android-arm64-v8a-x86_64.aab",
        "android-arm64-v8a.apk",
        "android-x86_64.apk",
        "linux-x86_64.AppImage",
        "linux-x86_64.AppImage.zsync",
        "linux-x86_64.deb",
        "linux-x86_64.flatpak",
        "linux-x86_64.rpm",
        "linux-x86_64.tar.gz",
        "linux-riscv64.tar.gz",
        "freebsd-x86_64.tar.gz",
        "macos-arm64.dmg",
        "macos-x64.dmg",
        "windows-arm64-portable.zip",
        "windows-arm64.msi",
        "windows-x64-portable.zip",
        "windows-x64.msi",
    ]
    .iter()
    .map(|tail| format!("{b}-{v}-{tail}"))
    .collect();
    files.push(format!("{b}-web-{v}.zip"));
    files
}

/// What each platform the updater runs on must be offered: (`std::env::consts` OS, arch,
/// installer file tail, portable copy's file tail).
const PLATFORMS: &[(&str, &str, &str, &str)] = &[
    ("windows", "x86_64", "windows-x64.msi", "windows-x64-portable.zip"),
    ("windows", "aarch64", "windows-arm64.msi", "windows-arm64-portable.zip"),
    ("macos", "aarch64", "macos-arm64.dmg", "macos-arm64.dmg"),
    ("macos", "x86_64", "macos-x64.dmg", "macos-x64.dmg"),
    ("linux", "x86_64", "linux-x86_64.AppImage", "linux-x86_64.AppImage"),
    ("linux", "riscv64", "linux-riscv64.tar.gz", "linux-riscv64.tar.gz"),
    ("freebsd", "x86_64", "freebsd-x86_64.tar.gz", "freebsd-x86_64.tar.gz"),
];

/// Every shipped platform matches exactly its own files out of a whole release, and the best of
/// them is the one it installs from.
#[test]
fn each_platform_picks_exactly_its_own_file() {
    let files = release_files();
    let b = lcc_brand::BINARY;
    for (os, arch, installer, portable) in PLATFORMS {
        let target = Target::of(os, arch).unwrap_or_else(|| panic!("{os}/{arch} is a shipped platform"));
        let slug = format!("-{}-{}", target.os.slug(), target.arch);
        for name in &files {
            let own = name.contains(&format!("{slug}.")) || name.contains(&format!("{slug}-portable."));
            let installable = Kind::of(name).is_some_and(|k| k != Kind::Checksums);
            if target.matches_name(name) || target.matches_portable(name) {
                assert!(own && installable, "{os}/{arch} took {name}, which is not its file");
            }
        }
        let release = release_of(&files);
        let pick = |portable| release.best_asset(&target, portable).map(|a| a.name.clone());
        assert_eq!(pick(false), Some(format!("{b}-{VERSION}-{installer}")), "{os}/{arch}");
        assert_eq!(pick(true), Some(format!("{b}-{VERSION}-{portable}")), "{os}/{arch} portable");
    }
}

/// Names that are near ours but not ours are passed over: a debug build, a renamed file, delta
/// metadata, another architecture that shares a prefix.
#[test]
fn near_miss_names_are_not_taken() {
    let b = lcc_brand::BINARY;
    let win = Target::of("windows", "x86_64").expect("windows x64");
    let lin = Target::of("linux", "x86_64").expect("linux x86_64");
    for name in [
        format!("{b}-{VERSION}-windows-x64-debug.msi"),
        format!("{b}-{VERSION}-windows-x64.msi.sig"),
        format!("{b}-{VERSION}-windows-x64_64.msi"),
        "windows-x64.msi".to_string(),
        format!("{b}-windows-x64.msi.zip"),
    ] {
        assert!(!win.matches_name(&name) && !win.matches_portable(&name), "{name}");
    }
    for name in [
        format!("{b}-{VERSION}-linux-x86_64.AppImage.zsync"),
        format!("{b}-{VERSION}-linux-x86_64-debug.AppImage"),
        format!("{b}-{VERSION}-linux-x86_64.AppImage.tar"),
    ] {
        assert!(!lin.matches_name(&name) && !lin.matches_portable(&name), "{name}");
    }
}

/// The packaging scripts still build each name as `<binary>-<version>-<os>-<arch>…`, which the
/// file list above (and so the updater's matching) assumes.
#[test]
fn packaging_scripts_name_files_as_the_updater_reads_them() {
    let root = repo_root();
    for (script, fragment) in [
        ("packaging/linux/package.sh", r#"BASENAME="$APP-$VERSION-linux-$ARCH""#),
        ("packaging/linux/package.sh", r#"$BASENAME.AppImage""#),
        ("packaging/linux/package.sh", r#"$BASENAME.tar.gz""#),
        ("packaging/linux/flatpak-bundle.sh", r#"BASENAME="$APP-$VERSION-linux-$ARCH""#),
        ("packaging/linux/flatpak-bundle.sh", r#"$BASENAME.flatpak""#),
        ("packaging/freebsd/package.sh", r#"BASENAME="$APP-$VERSION-freebsd-$ARCH""#),
        ("packaging/freebsd/package.sh", r#"$BASENAME.tar.gz""#),
        ("packaging/macos/package.sh", r#"$BRAND_BINARY-$VERSION-macos-$ARCH.dmg""#),
        ("packaging/windows/package.ps1", r#""$($Brand.binary)-$Version-windows-$Arch.msi""#),
        ("packaging/windows/package.ps1", r#""$($Brand.binary)-$Version-windows-$Arch-portable.zip""#),
    ] {
        let text = std::fs::read_to_string(root.join(script)).unwrap_or_else(|e| panic!("{script}: {e}"));
        assert!(
            text.contains(fragment),
            "{script} no longer names its file with {fragment}: update crates/updater/src/target.rs and this test together"
        );
    }
}

/// `packaging/latest-json.sh` on a fixture release, read back by the updater; `None` (after
/// recording a skip) where bash or jq is missing.
fn run_feed_script(files: &[String], prerelease: bool) -> Option<String> {
    if cfg!(windows) {
        lcc_testkit::skip!(System, "packaging/latest-json.sh runs on the Linux release runner; not run on Windows");
        return None;
    }
    if Command::new("jq").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
        lcc_testkit::skip!(System, "jq is not installed");
        return None;
    }
    let dir = lcc_testkit::TempDir::new("updater-latest-json");
    let sums: String = files.iter().enumerate().map(|(i, f)| format!("{:064x}  {f}\n", i + 1)).collect();
    std::fs::write(dir.path().join("SHA256SUMS.txt"), sums).expect("write sums");
    let assets: String = files.iter().enumerate().map(|(i, f)| format!("{f} {}\n", 1000 + i)).collect();
    std::fs::write(dir.path().join("assets.txt"), assets).expect("write assets");
    let notes = dir.path().join("notes.md");
    std::fs::write(&notes, "### Fixed\n- a \"quoted\" thing\n").expect("write notes");
    let out = Command::new("bash")
        .arg(repo_root().join("packaging/latest-json.sh"))
        .arg(dir.path())
        .env("VERSION", VERSION)
        .env("TAG", format!("v{VERSION}"))
        .env("PRERELEASE", if prerelease { "true" } else { "false" })
        .env("DISPLAY_NAME", "App")
        .env("NOTES_FILE", &notes)
        .env("REPO", "someone/elsewhere")
        .env("BRAND_TOML", repo_root().join("brand.toml"))
        .env("PUB_DATE", "2026-12-11T00:00:00Z")
        .output()
        .expect("run bash");
    assert!(out.status.success(), "latest-json.sh failed: {}", String::from_utf8_lossy(&out.stderr));
    Some(std::fs::read_to_string(dir.path().join("latest.json")).expect("latest.json written"))
}

/// A release offering `files` under the brand's repository, as the updater would read it.
fn release_of(files: &[String]) -> Release {
    let assets: Vec<_> = files
        .iter()
        .map(|f| serde_json::json!({"name": f, "url": format!("{}v{VERSION}/{f}", release_download_prefix(lcc_brand::REPOSITORY)), "size": 1}))
        .collect();
    let by_hand = serde_json::json!({"tag": format!("v{VERSION}"), "assets": assets});
    Release::parse(&by_hand, false).expect("a release")
}

/// The feed the release workflow writes parses with the updater's parser, keeps every installable
/// file with its size and SHA-256, and names files under a repository the updater accepts, so an
/// installed build is offered its update.
#[test]
fn the_release_feed_is_one_the_updater_reads_and_trusts() {
    let files = release_files();
    let Some(body) = run_feed_script(&files, false) else { return };
    let release = newest(&body, false).expect("the feed parses");
    assert_eq!(release.version, Version::parse(VERSION).expect("version"));
    assert_eq!(release.tag, format!("v{VERSION}"));
    assert_eq!(release.title, format!("App v{VERSION}"));
    assert!(release.notes.contains("a \"quoted\" thing"), "notes: {}", release.notes);
    assert_eq!(release.published.as_deref(), Some("2026-12-11"));
    assert!(!release.prerelease);
    let installable = files.iter().filter(|f| Kind::of(f).is_some()).count();
    assert_eq!(release.assets.len(), installable, "every installable file is in the feed");
    for a in &release.assets {
        assert!(a.size >= 1000, "{}: size", a.name);
        assert_eq!(a.sha256.as_ref().map(String::len), Some(64), "{}: sha256", a.name);
    }

    // brand.toml's release_repository (or the repository) is one the updater takes files from
    let opts = Options { current: Version::parse("1.0.0").expect("version"), ..Options::default() };
    for (os, arch, installer, _) in PLATFORMS {
        let target = Target::of(os, arch).expect("platform");
        let update = from_release(&opts, target, release.clone(), None)
            .unwrap_or_else(|e| panic!("{os}/{arch}: {e}"))
            .unwrap_or_else(|| panic!("{os}/{arch}: no update offered"));
        assert!(update.asset.name.ends_with(installer), "{os}/{arch} got {}", update.asset.name);
    }

    // a prerelease is marked so, and only offered to someone who asked for prereleases
    let Some(body) = run_feed_script(&files, true) else { return };
    assert!(newest(&body, false).is_err(), "a prerelease is not offered by default");
    assert!(newest(&body, true).expect("prerelease parses").prerelease);
}

/// The repository the feed names files under is the brand's repository or one it was renamed
/// from, both of which the updater accepts.
#[test]
fn the_release_repository_is_accepted_by_the_updater() {
    let release_repo = if lcc_brand::RELEASE_REPOSITORY.is_empty() { lcc_brand::REPOSITORY } else { lcc_brand::RELEASE_REPOSITORY };
    let norm = |r: &str| r.trim().trim_end_matches('/').trim_end_matches(".git").to_ascii_lowercase();
    let accepted = std::iter::once(lcc_brand::REPOSITORY).chain(lcc_brand::LEGACY_REPOSITORIES.iter().copied()).map(norm).collect::<Vec<_>>();
    assert!(
        accepted.contains(&norm(release_repo)),
        "brand.toml release_repository {release_repo} is neither the repository nor in [legacy] repositories: installed builds would refuse the feed's files"
    );
}
