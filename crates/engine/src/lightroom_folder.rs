//! Recognise a Lightroom Classic or Capture One catalog where a library of the app was asked for (issue #891).
//!
//! A Lightroom catalog folder holds `Name.lrcat` (SQLite) next to `Name Previews.lrdata`,
//! `Name Smart Previews.lrdata`, `Name Helper.lrdata`, `Name.lrcat-data`, the `-wal` / `-shm` /
//! `.lock` files of an open catalog and `Backups/`. Opening any of these as a library would create
//! an empty library of the app inside Lightroom's folder; [`Session::open_library`] refuses with
//! [`EngineError::LightroomCatalog`] instead, and the app offers File ▸ Import Lightroom Catalog….
//!
//! A Capture One catalog is refused the same way: a library made in one would be written into it.
//!
//! What counts (names are looked at, and to choose among several `.lrcat` files when each was
//! written; no catalog is opened or read):
//! - a library of the app (`catalog.snap` or `catalog.log` in the folder) is never another
//!   program's catalog, whatever else the folder holds: it opens as before;
//! - a path named `*.lrcat` or one of its companions (`*.lrcat-wal`, `*.lrcat-shm`,
//!   `*.lrcat-journal`, `*.lrcat.lock`);
//! - a folder named `*.lrdata` or `*.lrcat-data` (Lightroom's previews and data);
//! - a folder holding a `*.lrcat` at its top level (the catalog folder itself), or `Backups/`
//!   next to one;
//! - a Capture One database (`*.cocatalogdb`), a folder holding one at its top level, a folder
//!   named `*.cocatalog` (the package), and any path inside such a package.
//!
//! The folder scan is bounded ([`SCAN_LIMIT`] entries, top level only) and every I/O error just
//! means "not found": this never fails and never panics.
//!
//! [`Session::open_library`]: crate::Session::open_library
//! [`EngineError::LightroomCatalog`]: crate::EngineError::LightroomCatalog

use std::path::{Path, PathBuf};

/// The most directory entries looked at in one folder.
pub const SCAN_LIMIT: usize = 10_000;

/// A Lightroom Classic or Capture One catalog (or part of one) found where a library was asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LightroomPlace {
    /// The `.lrcat` or `.cocatalogdb` file to import, when one was found.
    pub catalog: Option<PathBuf>,
}

/// Companion files of an open catalog, after the `.lrcat` (lower case).
const COMPANIONS: [&str; 4] = ["-wal", "-shm", "-journal", ".lock"];
/// Lightroom's own `.lrdata` folders: `Name<suffix>.lrdata` belongs to `Name.lrcat`.
const LRDATA_SUFFIXES: [&str; 4] = [" Smart Previews", " Previews", " Helper", " Sync"];

/// `path`'s file name, lower-cased (lossy: only used to compare with ASCII suffixes).
fn lower_name(path: &Path) -> Option<String> {
    path.file_name().map(|n| n.to_string_lossy().to_lowercase())
}

/// `name` ends with `suffix`, ignoring ASCII case; returns the part before it (`None` for a
/// non-UTF-8 name, or when the cut would not be on a character boundary).
fn strip_suffix_nocase<'a>(name: &'a str, suffix: &str) -> Option<&'a str> {
    let cut = name.len().checked_sub(suffix.len())?;
    let tail = name.get(cut..)?;
    tail.eq_ignore_ascii_case(suffix).then(|| name.get(..cut)).flatten()
}

/// `name` is `*.lrcat` (any case).
fn is_lrcat_name(name: &str) -> bool {
    name.to_lowercase().ends_with(".lrcat")
}

/// The files with the extension `ext` (any case) at the top level of `dir`, looking at no more than `limit` entries.
/// AppleDouble files (`._name`, which macOS leaves beside a file on some drives) are not them. Unreadable folders and
/// entries are skipped.
fn files_with_extension(dir: &Path, ext: &str, limit: usize) -> Vec<PathBuf> {
    let Ok(listing) = lcc_readcap::list_dir_capped(dir, limit) else { return Vec::new() };
    if listing.truncated {
        // (the choice is among what was looked at: a catalog past the limit is not seen)
        log::warn!("catalog check: {} holds more than {limit} entries; only the first of them were looked at", dir.display());
    }
    let mut found = Vec::new();
    for entry in listing.entries {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let path = Path::new(name);
        if name.starts_with("._") || !path.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)) {
            continue;
        }
        let path = entry.path();
        // (follows a symlink; a folder named `*.lrcat` is not a catalog)
        if path.is_file() {
            found.push(path);
        }
    }
    found.sort();
    found
}

/// The `*.lrcat` file at the top level of `dir` that was written last (the first by name among those written at the same
/// time), looking at no more than [`SCAN_LIMIT`] entries. Of a folder's catalogs, the one in use is the one written
/// last: an older copy an upgrade left behind may sort before it.
pub fn find_lrcat(dir: &Path) -> Option<PathBuf> {
    find_lrcat_among(dir, SCAN_LIMIT)
}

/// [`find_lrcat`] looking at no more than `limit` entries.
pub(crate) fn find_lrcat_among(dir: &Path, limit: usize) -> Option<PathBuf> {
    let found = files_with_extension(dir, "lrcat", limit);
    let written = |path: &PathBuf| std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let several = found.len() > 1;
    let chosen = found.iter().max_by_key(|path| (written(path), std::cmp::Reverse(*path))).cloned();
    if several && let Some(chosen) = &chosen {
        let others = found.iter().filter(|p| *p != chosen).map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ");
        log::warn!("Lightroom: offering {}, the catalog written last; also there: {others}", chosen.display());
    }
    chosen
}

/// `path` is named as a Capture One package (`*.cocatalog`).
fn is_package_name(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("cocatalog"))
}

/// `path` is named as a Capture One database (`*.cocatalogdb`).
fn is_database_name(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("cocatalogdb"))
}

/// The Capture One catalog `path` is, or is part of.
fn capture_one_at(path: &Path, is_dir: bool) -> Option<LightroomPlace> {
    if is_database_name(path) && !is_dir {
        return Some(LightroomPlace { catalog: path.is_file().then(|| path.to_path_buf()) });
    }
    if is_dir {
        let database = crate::capture_one_catalog::database_file(path);
        if database.is_some() || is_package_name(path) {
            return Some(LightroomPlace { catalog: database });
        }
    }
    // a folder inside a package, one that is to be made there too (looked for from the full path: a relative one,
    // given from inside the package, doesn't name it)
    let full = std::path::absolute(path).ok()?;
    let package = full.ancestors().skip(1).find(|a| is_package_name(a) && a.is_dir())?;
    crate::capture_one_catalog::database_file(package).map(|database| LightroomPlace { catalog: Some(database) })
}

/// Whether what was refused as a library at `path`, with the `catalog` found, is Capture One's. By the names alone, so
/// that it reads the same when the drive has gone.
pub fn is_capture_one_refusal(path: &Path, catalog: Option<&Path>) -> bool {
    is_package_name(path) || is_database_name(path) || catalog.is_some_and(is_database_name)
}

/// What [`EngineError::LightroomCatalog`] says of `path`, refused as a library: which program's catalog it is, and how to
/// bring it in.
///
/// [`EngineError::LightroomCatalog`]: crate::EngineError::LightroomCatalog
pub(crate) fn refusal(path: &Path, catalog: Option<&Path>) -> String {
    let (program, menu) = if is_capture_one_refusal(path, catalog) {
        ("Capture One", "Import Lightroom or Capture One Catalog…")
    } else {
        ("Lightroom Classic", "Import Lightroom Catalog…")
    };
    let found = catalog.map_or_else(String::new, |c| format!(" ({})", c.display()));
    format!("{} is a {program} catalog, not a catalog of the app; import it into one with File ▸ {menu}{found}", path.display())
}

/// `candidate` if it is a file, else the first catalog in `dir`.
fn catalog_or_scan(candidate: Option<PathBuf>, dir: Option<&Path>) -> Option<PathBuf> {
    candidate.filter(|c| c.is_file()).or_else(|| dir.and_then(find_lrcat))
}

/// Whether `path`, given as a library folder, is a Lightroom Classic or Capture One catalog or part of one (see
/// the module docs). `None`: neither, open it as a library.
pub fn lightroom_catalog_at(path: &Path) -> Option<LightroomPlace> {
    let is_dir = path.is_dir();
    if is_dir && crate::library::is_library(path) {
        return None;
    }
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    let name = path.file_name().and_then(|n| n.to_str());
    let lower = lower_name(path).unwrap_or_default();
    // the catalog file itself (a folder named `*.lrcat` is looked into below)
    if lower.ends_with(".lrcat") && !is_dir {
        return Some(LightroomPlace { catalog: path.is_file().then(|| path.to_path_buf()) });
    }
    // an open catalog's companion files: `Name.lrcat-wal` → `Name.lrcat`
    for c in COMPANIONS {
        if lower.ends_with(&format!(".lrcat{c}")) && !is_dir {
            let candidate = name.and_then(|n| strip_suffix_nocase(n, c)).and_then(|n| parent.map(|p| p.join(n)));
            return Some(LightroomPlace { catalog: catalog_or_scan(candidate, parent) });
        }
    }
    // `Name.lrcat-data` → `Name.lrcat`
    if let Some(stem) = name.and_then(|n| strip_suffix_nocase(n, "-data"))
        && is_lrcat_name(stem)
    {
        let candidate = parent.map(|p| p.join(stem));
        return Some(LightroomPlace { catalog: catalog_or_scan(candidate, parent) });
    }
    // `Name Previews.lrdata` (and Smart Previews, Helper, Sync) → `Name.lrcat`
    if let Some(stem) = name.and_then(|n| strip_suffix_nocase(n, ".lrdata")) {
        let base = LRDATA_SUFFIXES.iter().find_map(|s| strip_suffix_nocase(stem, s)).unwrap_or(stem);
        let candidate = parent.map(|p| p.join(format!("{base}.lrcat")));
        return Some(LightroomPlace { catalog: catalog_or_scan(candidate, parent) });
    }
    if lower.ends_with(".lrdata") || lower.ends_with(".lrcat-data") {
        // (a non-UTF-8 name)
        return Some(LightroomPlace { catalog: parent.and_then(find_lrcat) });
    }
    if is_dir {
        // the catalog folder
        if let Some(catalog) = find_lrcat(path) {
            return Some(LightroomPlace { catalog: Some(catalog) });
        }
        // `Backups/` next to a catalog
        if lower == "backups"
            && let Some(catalog) = parent.and_then(find_lrcat)
        {
            return Some(LightroomPlace { catalog: Some(catalog) });
        }
    }
    capture_one_at(path, is_dir)
}
