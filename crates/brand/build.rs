//! Generates `brand.rs` from `brand.toml` (or `$BRAND_FILE`).
//! Subset: `[section]`, `key = "str"`, `key = ["str", ...]`, `#` comments.

use std::fmt::Write as _;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=BRAND_FILE");
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"));
    let path = match std::env::var_os("BRAND_FILE").filter(|v| !v.is_empty()) {
        Some(p) => {
            let p = PathBuf::from(p);
            if p.is_relative() { manifest.join("../..").join(p) } else { p }
        }
        None => manifest.join("../../brand.toml"),
    };
    println!("cargo:rerun-if-changed={}", path.display());
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read brand file {}: {e}", path.display()));
    let entries = parse(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));

    let mut out = String::new();
    for (section, key, value) in &entries {
        let name = format!("{}_{}", section, key).to_uppercase();
        let name = match section.as_str() {
            "product" | "identity" | "stable" => key.to_uppercase(),
            _ => name,
        };
        match value {
            Value::Str(s) => writeln!(out, "pub const {name}: &str = {s:?};").unwrap(),
            Value::List(l) => writeln!(out, "pub const {name}: &[&str] = &{l:?};").unwrap(),
        }
    }
    for required in REQUIRED {
        let (section, key) = required.split_once('.').unwrap();
        if !entries.iter().any(|(s, k, _)| s == section && k == key) {
            panic!("{}: missing required key `{required}`", path.display());
        }
    }
    if let Some((_, _, Value::Str(repository))) = entries.iter().find(|(s, k, _)| s == "product" && k == "repository") {
        let issues = format!("{}/issues", repository.trim_end_matches('/'));
        writeln!(out, "pub const REPOSITORY_ISSUES: &str = {issues:?};").unwrap();
    }
    for (required, name, default) in OPTIONAL {
        let (section, key) = required.split_once('.').unwrap();
        if !entries.iter().any(|(s, k, _)| s == section && k == key) {
            writeln!(out, "pub const {name}: {default};").unwrap();
        }
    }
    let dest = PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets OUT_DIR")).join("brand.rs");
    std::fs::write(dest, out).expect("write brand.rs");
}

const REQUIRED: &[&str] = &[
    "product.display_name",
    "product.short_name",
    "product.tagline",
    "product.vendor",
    "product.homepage",
    "product.repository",
    "product.binary",
    "product.cli_binary",
    "product.env_prefix",
    "product.mcp_server",
    "product.icon_svg",
    "product.logo_svg",
    "identity.app_id",
    "identity.settings_dir",
    "identity.library_default",
    "identity.catalog_ext",
    "identity.preset_ext",
    "identity.url_scheme",
    "stable.xmp_namespace_uri",
    "stable.xmp_namespace_prefix",
    "stable.catalog_magic",
    "legacy.settings_dirs",
    "legacy.env_prefixes",
    "legacy.preset_exts",
    "legacy.catalog_exts",
    "legacy.app_ids",
];

/// `(key, const_name, type_and_default)`.
const OPTIONAL: &[(&str, &str, &str)] = &[
    ("updates.public_keys", "UPDATES_PUBLIC_KEYS", "&[&str] = &[]"),
    ("product.website", "WEBSITE", "&str = HOMEPAGE"),
    ("product.docs", "DOCS", "&str = REPOSITORY"),
    ("product.discord", "DISCORD", "&str = \"\""),
    ("product.calibration_discord", "CALIBRATION_DISCORD", "&str = \"\""),
    ("product.calibration_thread", "CALIBRATION_THREAD", "&str = \"\""),
    ("plugins.marketplace", "PLUGINS_MARKETPLACE", "&str = \"\""),
    ("plugins.marketplace_index", "PLUGINS_MARKETPLACE_INDEX", "&str = \"\""),
    ("upstream.name", "UPSTREAM_NAME", "&str = \"\""),
    ("upstream.repository", "UPSTREAM_REPOSITORY", "&str = \"\""),
    ("legacy.repositories", "LEGACY_REPOSITORIES", "&[&str] = &[]"),
    ("legacy.display_names", "LEGACY_DISPLAY_NAMES", "&[&str] = &[]"),
    ("legacy.bare_software_names", "LEGACY_BARE_SOFTWARE_NAMES", "&[&str] = &[]"),
    ("product.release_repository", "RELEASE_REPOSITORY", "&str = \"\""),
];

enum Value {
    Str(String),
    List(Vec<String>),
}

fn parse(text: &str) -> Result<Vec<(String, String, Value)>, String> {
    let mut section = String::new();
    let mut out = Vec::new();
    for (n, raw) in text.lines().enumerate() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        let err = |m: &str| format!("line {}: {m}: {raw}", n + 1);
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name.trim().to_string();
            continue;
        }
        let (key, value) = line.split_once('=').ok_or_else(|| err("expected `key = value`"))?;
        let key = key.trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(err("bad key"));
        }
        let value = value.trim();
        let value = if let Some(inner) = value.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
            let mut items = Vec::new();
            let mut rest = inner.trim();
            while !rest.is_empty() {
                let (s, tail) = string(rest).ok_or_else(|| err("bad list item"))?;
                items.push(s);
                rest = tail.trim_start();
                rest = rest.strip_prefix(',').unwrap_or(rest).trim_start();
            }
            Value::List(items)
        } else {
            let (s, tail) = string(value).ok_or_else(|| err("expected a quoted string"))?;
            if !tail.trim().is_empty() {
                return Err(err("trailing text"));
            }
            Value::Str(s)
        };
        if section.is_empty() {
            return Err(err("key outside a [section]"));
        }
        out.push((section.clone(), key.to_string(), value));
    }
    Ok(out)
}

fn string(s: &str) -> Option<(String, &str)> {
    let s = s.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = s.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some((out, &s[i + 1..])),
            '\\' => out.push(chars.next()?.1),
            c => out.push(c),
        }
    }
    None
}

fn strip_comment(line: &str) -> &str {
    let mut in_str = false;
    let mut escaped = false;
    for (i, c) in line.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if in_str => escaped = true,
            '"' => in_str = !in_str,
            '#' if !in_str => return &line[..i],
            _ => {}
        }
    }
    line
}
