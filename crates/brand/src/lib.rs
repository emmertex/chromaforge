//! Build-time brand constants from `brand.toml` (or `$BRAND_FILE`).

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::path::PathBuf;
use std::sync::Mutex;

include!(concat!(env!("OUT_DIR"), "/brand.rs"));

/// Marks a text that is kept here and translated where it is painted (a table, a `match` arm, a name another crate
/// hands the UI), so that the UI's source scan asks every catalog for it. It returns `text` as it is.
pub const fn msgid(text: &'static str) -> &'static str {
    text
}

pub fn env_var(name: &str) -> String {
    format!("{ENV_PREFIX}_{name}")
}

pub fn env(name: &str) -> Option<String> {
    env_os(name).and_then(|v| v.into_string().ok())
}

/// `{ENV_PREFIX}_{name}` with `LEGACY_ENV_PREFIXES` fallback (warns once to stderr on legacy hit).
pub fn env_os(name: &str) -> Option<std::ffi::OsString> {
    env_os_named(name).map(|(_, v)| v)
}

/// [`env_os`] with the name of the variable the value came from (current or legacy), for a message about it.
pub fn env_os_named(name: &str) -> Option<(String, std::ffi::OsString)> {
    if let Some(v) = std::env::var_os(env_var(name)) {
        return Some((env_var(name), v));
    }
    for prefix in LEGACY_ENV_PREFIXES {
        let legacy = format!("{prefix}_{name}");
        if let Some(v) = std::env::var_os(&legacy) {
            warn_legacy_env(&legacy, &env_var(name));
            return Some((legacy, v));
        }
    }
    None
}

pub fn env_is_set(name: &str) -> bool {
    env_os(name).is_some()
}

fn warn_legacy_env(legacy: &str, current: &str) {
    static WARNED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let Ok(mut warned) = WARNED.lock() else { return };
    if !warned.iter().any(|w| w == legacy) {
        warned.push(legacy.to_string());
        eprintln!("warning: environment variable {legacy} is deprecated; use {current}");
    }
}

/// Host-provided directory overrides (e.g. Android); takes precedence over env defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformDirs {
    pub config_root: PathBuf,
    pub pictures: PathBuf,
}

static PLATFORM_DIRS: std::sync::OnceLock<PlatformDirs> = std::sync::OnceLock::new();

pub fn set_platform_dirs(dirs: PlatformDirs) -> bool {
    PLATFORM_DIRS.set(dirs).is_ok()
}

pub fn platform_dirs() -> Option<&'static PlatformDirs> {
    PLATFORM_DIRS.get()
}

/// True under `cfg(test)` or Cargo `<crate>-<16hex>` test binaries.
pub fn is_test_binary() -> bool {
    static TEST: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TEST.get_or_init(|| {
        cfg!(test)
            || std::env::current_exe().ok().is_some_and(|exe| {
                exe.file_stem()
                    .and_then(|s| s.to_str())
                    .and_then(|s| s.rsplit_once('-'))
                    .is_some_and(|(_, hash)| hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            })
    })
}

fn test_config_root() -> PathBuf {
    std::env::temp_dir().join("lcc-test-settings").join(std::process::id().to_string())
}

fn config_root() -> Option<PathBuf> {
    if is_test_binary() {
        return Some(test_config_root());
    }
    if let Some(d) = platform_dirs() {
        Some(d.config_root.clone())
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
    } else if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    }
}

/// Where files that can be made again, or are only needed while a job runs, go (`~/Library/Caches/<app>`,
/// `%LOCALAPPDATA%\<app>`, `~/.cache/<app>`).
pub fn cache_dir() -> Option<PathBuf> {
    // (never under whatever folder the app was started from: an empty `HOME`, a relative `XDG_CACHE_HOME`)
    cache_root().filter(|r| r.is_absolute()).map(|r| r.join(settings_dir_name(SETTINGS_DIR)))
}

fn cache_root() -> Option<PathBuf> {
    if is_test_binary() {
        return Some(test_config_root().join("cache"));
    }
    if let Some(d) = platform_dirs() {
        Some(d.config_root.join("cache"))
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Caches"))
    } else if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CACHE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
    }
}

pub fn settings_dir_name(name: &str) -> String {
    if cfg!(any(target_os = "macos", windows)) { name.to_string() } else { name.to_lowercase() }
}

pub fn settings_dir() -> Option<PathBuf> {
    config_root().map(|r| r.join(settings_dir_name(SETTINGS_DIR)))
}

pub fn legacy_settings_dirs() -> Vec<PathBuf> {
    let Some(root) = config_root() else { return Vec::new() };
    LEGACY_SETTINGS_DIRS.iter().map(|d| root.join(settings_dir_name(d))).collect()
}

pub const MIGRATED_MARKER: &str = "migrated-from";

/// Copies first existing legacy settings dir to `settings_dir()` (never moves) and writes `MIGRATED_MARKER`.
pub fn migrate_legacy_settings() -> std::io::Result<Option<PathBuf>> {
    let Some(current) = settings_dir() else { return Ok(None) };
    migrate_settings_from(&current, &legacy_settings_dirs())
}

pub fn migrate_settings_from(current: &std::path::Path, legacy: &[PathBuf]) -> std::io::Result<Option<PathBuf>> {
    if !is_unmigrated(current) {
        return Ok(None);
    }
    let Some(old) = legacy.iter().find(|d| d.is_dir() && d.as_path() != current) else { return Ok(None) };
    let existed = current.exists();
    if let Err(e) = copy_dir(old, current) {
        // Preserve pre-existing dir (e.g. already opened `logs/`).
        if !existed {
            let _ = std::fs::remove_dir_all(current);
        }
        return Err(e);
    }
    std::fs::write(current.join(MIGRATED_MARKER), format!("{}\n", old.display()))?;
    Ok(Some(old.clone()))
}

/// True if `current` is absent or contains only `logs` (early log init must not block migration).
fn is_unmigrated(current: &std::path::Path) -> bool {
    let Ok(entries) = std::fs::read_dir(current) else { return !current.exists() };
    entries.flatten().all(|e| e.file_name() == "logs")
}

/// Copies `name` from first legacy dir if absent in `settings_dir()` (never overwrites).
pub fn migrate_legacy_settings_file(name: &str) -> std::io::Result<Option<PathBuf>> {
    let Some(current) = settings_dir() else { return Ok(None) };
    migrate_file_from(&current, &legacy_settings_dirs(), name)
}

pub fn migrate_file_from(current: &std::path::Path, legacy: &[PathBuf], name: &str) -> std::io::Result<Option<PathBuf>> {
    copy_if_absent(current, legacy, name, false)
}

/// [`migrate_file_from`] for a file that holds secrets: the copy is private (0600 on Unix) from the moment it exists.
pub fn migrate_private_file_from(current: &std::path::Path, legacy: &[PathBuf], name: &str) -> std::io::Result<Option<PathBuf>> {
    copy_if_absent(current, legacy, name, true)
}

fn copy_if_absent(current: &std::path::Path, legacy: &[PathBuf], name: &str, private: bool) -> std::io::Result<Option<PathBuf>> {
    let dest = current.join(name);
    if std::fs::symlink_metadata(&dest).is_ok() {
        return Ok(None);
    }
    let Some(from) = legacy.iter().filter(|d| d.as_path() != current).map(|d| d.join(name)).find(|f| f.is_file()) else {
        return Ok(None);
    };
    std::fs::create_dir_all(current)?;
    let mut src = std::fs::File::open(&from)?;
    // Atomic no-overwrite.
    let mut open = std::fs::OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    if private {
        std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
    }
    #[cfg(not(unix))]
    let _ = private;
    let mut out = match open.open(&dest) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(None),
        Err(e) => return Err(e),
    };
    if let Err(e) = std::io::copy(&mut src, &mut out).and_then(|_| out.sync_all()) {
        drop(out);
        let _ = std::fs::remove_file(&dest);
        return Err(e);
    }
    Ok(Some(from))
}

fn copy_dir(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let dest = to.join(entry.file_name());
        if ty.is_dir() {
            copy_dir(&entry.path(), &dest)?;
        } else if ty.is_file() {
            std::fs::copy(entry.path(), &dest)?;
        }
        // Skip symlinks/special files.
    }
    Ok(())
}

pub fn preset_exts() -> impl Iterator<Item = &'static str> {
    std::iter::once(PRESET_EXT).chain(LEGACY_PRESET_EXTS.iter().copied())
}

pub fn catalog_exts() -> impl Iterator<Item = &'static str> {
    std::iter::once(CATALOG_EXT).chain(LEGACY_CATALOG_EXTS.iter().copied())
}

pub fn library_default_names() -> Vec<String> {
    let mut v = vec![LIBRARY_DEFAULT.to_string()];
    v.extend(LEGACY_SETTINGS_DIRS.iter().map(|d| format!("{d} Library")));
    v
}

pub fn fill(text: &str) -> String {
    text.replace("{app}", DISPLAY_NAME).replace("{upstream}", UPSTREAM_NAME)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tests_never_use_the_real_settings_folder() {
        assert!(is_test_binary());
        let dir = settings_dir().unwrap();
        assert!(dir.starts_with(std::env::temp_dir()), "{}", dir.display());
        assert!(legacy_settings_dirs().iter().all(|d| d.starts_with(std::env::temp_dir())));
    }

    #[test]
    fn settings_folder_migration() {
        {
            let base = std::env::temp_dir().join(format!("brand-mig-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&base);
            let old = base.join("old");
            std::fs::create_dir_all(old.join("sub")).unwrap();
            std::fs::write(old.join("settings.json"), "{}").unwrap();
            std::fs::write(old.join("sub/x"), "x").unwrap();
            let new = base.join("new");
            let got = migrate_settings_from(&new, &[base.join("missing"), old.clone()]).unwrap();
            assert_eq!(got.as_deref(), Some(old.as_path()));
            assert!(old.join("settings.json").exists(), "legacy folder is kept");
            assert_eq!(std::fs::read_to_string(new.join("sub/x")).unwrap(), "x");
            assert!(new.join(MIGRATED_MARKER).exists());
            assert_eq!(migrate_settings_from(&new, &[old]).unwrap(), None);
            let _ = std::fs::remove_dir_all(&base);
        }
        {
            let base = std::env::temp_dir().join(format!("brand-mig-logs-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&base);
            let old = base.join("old");
            std::fs::create_dir_all(&old).unwrap();
            std::fs::write(old.join("settings.json"), "{}").unwrap();
            let new = base.join("new");
            std::fs::create_dir_all(new.join("logs")).unwrap();
            std::fs::write(new.join("logs/app.log"), "x").unwrap();
            assert!(migrate_settings_from(&new, std::slice::from_ref(&old)).unwrap().is_some());
            assert!(new.join("settings.json").exists());
            assert!(new.join("logs/app.log").exists());
            std::fs::write(old.join("other.json"), "{}").unwrap();
            assert_eq!(migrate_settings_from(&new, &[old]).unwrap(), None);
            assert!(!new.join("other.json").exists());
            let _ = std::fs::remove_dir_all(&base);
        }
    }

    fn file_mig_base(tag: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!("brand-file-mig-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        base
    }

    #[cfg(unix)]
    #[test]
    fn a_secret_is_migrated_private() {
        use std::os::unix::fs::PermissionsExt;
        let base = file_mig_base("private");
        let (old, new) = (base.join("old"), base.join("new"));
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("keys.json"), "{}").unwrap();
        std::fs::set_permissions(old.join("keys.json"), std::fs::Permissions::from_mode(0o644)).unwrap();
        migrate_private_file_from(&new, &[old], "keys.json").unwrap().unwrap();
        assert_eq!(std::fs::metadata(new.join("keys.json")).unwrap().permissions().mode() & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn single_file_migration() {
        // file migration copies from the first legacy folder that has it
        {
            let base = file_mig_base("copy");
            let (first, second, third) = (base.join("first"), base.join("second"), base.join("third"));
            // the first legacy folder exists but lacks the file; the second and third have one each
            std::fs::create_dir_all(&first).unwrap();
            std::fs::create_dir_all(&second).unwrap();
            std::fs::create_dir_all(&third).unwrap();
            std::fs::write(second.join("surfaces.json"), "from second").unwrap();
            std::fs::write(third.join("surfaces.json"), "from third").unwrap();
            // the settings folder exists already (so the folder migration skipped it) with other settings
            let new = base.join("new");
            std::fs::create_dir_all(&new).unwrap();
            std::fs::write(new.join("ui.json"), "{}").unwrap();
            let legacy = [base.join("missing"), first, second.clone(), third];
            let got = migrate_file_from(&new, &legacy, "surfaces.json").unwrap();
            assert_eq!(got, Some(second.join("surfaces.json")));
            assert_eq!(std::fs::read_to_string(new.join("surfaces.json")).unwrap(), "from second");
            assert!(second.join("surfaces.json").exists(), "the legacy file is kept");
            assert_eq!(std::fs::read_to_string(new.join("ui.json")).unwrap(), "{}");
            // next start: the copy is the app's own now
            assert_eq!(migrate_file_from(&new, &legacy, "surfaces.json").unwrap(), None);
            // a settings folder that doesn't exist yet is created
            let fresh = base.join("fresh");
            assert!(migrate_file_from(&fresh, &legacy, "surfaces.json").unwrap().is_some());
            assert_eq!(std::fs::read_to_string(fresh.join("surfaces.json")).unwrap(), "from second");
            let _ = std::fs::remove_dir_all(&base);
        }
        // file migration never overwrites
        {
            let base = file_mig_base("keep");
            let old = base.join("old");
            std::fs::create_dir_all(&old).unwrap();
            std::fs::write(old.join("surfaces.json"), "legacy").unwrap();
            let new = base.join("new");
            std::fs::create_dir_all(&new).unwrap();
            std::fs::write(new.join("surfaces.json"), "mine").unwrap();
            assert_eq!(migrate_file_from(&new, std::slice::from_ref(&old), "surfaces.json").unwrap(), None);
            assert_eq!(std::fs::read_to_string(new.join("surfaces.json")).unwrap(), "mine");
            // an empty file is still the app's own
            std::fs::write(new.join("surfaces.json"), "").unwrap();
            assert_eq!(migrate_file_from(&new, std::slice::from_ref(&old), "surfaces.json").unwrap(), None);
            assert_eq!(std::fs::read_to_string(new.join("surfaces.json")).unwrap(), "");
            // so is a folder in its place
            let other = base.join("other");
            std::fs::create_dir_all(other.join("surfaces.json")).unwrap();
            assert_eq!(migrate_file_from(&other, std::slice::from_ref(&old), "surfaces.json").unwrap(), None);
            assert!(other.join("surfaces.json").is_dir());
            let _ = std::fs::remove_dir_all(&base);
        }
        // file migration does nothing without a legacy file
        {
            let base = file_mig_base("none");
            let old = base.join("old");
            // the legacy folder has other settings, and a folder (not a file) by the name
            std::fs::create_dir_all(old.join("surfaces.json")).unwrap();
            std::fs::write(old.join("ui.json"), "{}").unwrap();
            let new = base.join("new");
            let legacy = [base.join("missing"), old];
            assert_eq!(migrate_file_from(&new, &legacy, "surfaces.json").unwrap(), None);
            assert!(!new.exists(), "no settings folder is created for nothing");
            // no legacy folders at all
            assert_eq!(migrate_file_from(&new, &[], "surfaces.json").unwrap(), None);
            // the settings folder listed as a legacy one is not copied onto itself
            std::fs::create_dir_all(&new).unwrap();
            assert_eq!(migrate_file_from(&new, std::slice::from_ref(&new), "surfaces.json").unwrap(), None);
            assert!(!new.join("surfaces.json").exists());
            let _ = std::fs::remove_dir_all(&base);
        }
    }
}
