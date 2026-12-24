//! Which XMP sidecar in a folder is whose: the one rule Import → Move, photo renames and Delete from
//! Disk decide by, from the folder's listing (issue #1588, entry 1; Andrew's decision 2026-12-11).
//!
//! - **Names match as a volume that ignores letter case and Unicode form compares them** ([`fold`]: `img_1.xmp` is
//!   `IMG_1.PNG`'s, a decomposed `é` is a composed one), except that a spelling
//!   that is exactly another file's in the folder is that file's (a case-sensitive volume holding
//!   `IMG_1.JPG` and `img_1.jpg` gives `img_1.jpg.xmp` to `img_1.jpg`).
//! - **`<file>.xmp`** (`IMG_1.CR3.xmp`) belongs to that file alone.
//! - **`<stem>.xmp`** (`IMG_1.xmp`) belongs to one file among those sharing its stem: a raw first,
//!   then the first by name (the order [`crate::sidecar::StemOwners`] gives the library). Only that
//!   file carries it when it moves or is renamed (a `{seq}` rename never gives the JPEG a copy of the
//!   raw's packet); it is removed from its folder only once no file sharing its stem is left there.
//! - **A folder that can't be listed** is never cleared of a sidecar: nothing in it counts as
//!   unshared.

use std::path::{Path, PathBuf};

/// `name` folded as a volume that ignores letter case and Unicode form compares names (APFS, HFS+, NTFS, exFAT and SMB
/// shares all do): decomposed, lower-cased, upper-cased and lower-cased again (the full fold such a volume uses: `ß` and
/// `ẞ` are `ss`, a final sigma is a sigma, a long s an s, which lower-casing alone does not), and composed. The one way
/// any code in the engine decides that two file names are one name: the export placer's taken names
/// ([`crate::export::TakenNames`]), the rename planner's claims and this module's owner rule all compare through it.
pub(crate) fn fold(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    name.nfd().flat_map(char::to_lowercase).flat_map(char::to_uppercase).flat_map(char::to_lowercase).nfc().collect()
}

/// `path` as one key of a volume that ignores letter case and Unicode form ([`fold`]); Windows accepts both separators,
/// so those are one too. The one way any code in the engine decides that two paths are one path: the export placer's
/// taken names ([`crate::export::TakenNames`]), the rename planner's claims and its same-file tests all compare through
/// it, so a spelling difference (`ß`/`SS`, composed/decomposed, `/` and a backslash) cannot be one name in one place and two in another.
pub(crate) fn path_key(path: &str) -> String {
    fold(&if cfg!(windows) { path.replace('\\', "/") } else { path.to_string() })
}

/// A file name's stem and extension (`IMG_1`, `CR3`); a name with no dot is all stem.
fn split(name: &str) -> (&str, &str) {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, ext),
        _ => (name, ""),
    }
}

/// Whether `name` ends in `.xmp`, any letter case.
pub(crate) fn is_xmp(name: &str) -> bool {
    split(name).1.eq_ignore_ascii_case("xmp")
}

/// Where a photo file stands for its stem's sidecar: a raw first, then its name in lower case, then as spelled.
fn rank(name: &str) -> (bool, String, &str) {
    (!crate::import::is_raw_pair_name(name), name.to_lowercase(), name)
}

/// The photo files of a folder listing (`names`) that share `stem` (compared as [`fold`] compares). The one test of "a
/// file beside this stem's sidecar": [`stem_user`] and [`stem_user_beside`] are both this.
fn sharing<'a>(stem: &str, names: &'a [String]) -> impl Iterator<Item = &'a str> {
    let stem = fold(stem);
    names.iter().map(String::as_str).filter(move |n| stem_key(n).is_some_and(|k| k == stem))
}

/// The key the listed entry `n` shares a stem sidecar by (its stem, [`fold`]ed), when it is a photo file that can:
/// not a sidecar itself, of a type the app imports. [`stem_user`] and Delete from Disk's per-folder table are both
/// built from this.
pub(crate) fn stem_key(n: &str) -> Option<String> {
    (!is_xmp(n) && crate::import::is_supported(Path::new(n))).then(|| fold(split(n).0))
}

/// The stem of the file name `name`, [`fold`]ed: what [`stem_key`] and a `<stem>.xmp` are matched by.
pub(crate) fn folded_stem(name: &str) -> String {
    fold(split(name).0)
}

/// Whether listed entry `n` is the file `name` names: the same spelling, or the same letters in another case while
/// the listing doesn't hold `name`'s own spelling (one file answering to two spellings on a case-insensitive volume;
/// a case-sensitive folder holding `IMG.JPG` and `img.jpg` lists both, and they are two files).
fn is_entry_of(n: &str, name: &str, names: &[String]) -> bool {
    n == name || (fold(n) == fold(name) && !names.iter().any(|m| m == name))
}

/// Whether `name` (a photo file of the folder listed as `names`) owns its stem's sidecar.
pub(crate) fn owns_stem(name: &str, names: &[String]) -> bool {
    let best =
        sharing(split(name).0, names).filter(|n| !is_entry_of(n, name, names)).chain(std::iter::once(name)).min_by(|a, b| rank(a).cmp(&rank(b)));
    best == Some(name)
}

/// Another photo file in the listing that shares stem sidecar `sidecar`'s stem and isn't among `leaving` (names): one
/// that still uses it.
pub(crate) fn stem_user<'a>(sidecar: &str, names: &'a [String], leaving: &[&str]) -> Option<&'a str> {
    sharing(split(sidecar).0, names).find(|n| !leaving.contains(n))
}

/// A photo file in the listing `names` that shares the stem of `file` (a photo file of that folder, or one about to be
/// written there) and is not `file` itself ([`is_entry_of`]): another file that stem's sidecar may be the owner of
/// (`IMG_1.NEF` for an export named `IMG_1.jpg`). The export placer asks this before it replaces a sidecar.
pub(crate) fn stem_user_beside<'a>(file: &str, names: &'a [String]) -> Option<&'a str> {
    sharing(split(file).0, names).find(|n| !is_entry_of(n, file, names))
}

/// The sidecars among `names` (one folder's listing) that are `name`'s: `(sidecar, named after the stem)`.
/// `<file>.xmp` always; `<stem>.xmp` only when `name` owns it ([`owns_stem`]) or `with_shared_stem`.
pub(crate) fn sidecars_of<'a>(name: &str, names: &'a [String], with_shared_stem: bool) -> Vec<(&'a str, bool)> {
    // the photo as the folder lists it (a catalog path may spell it in another case on a case-insensitive volume)
    let name = names.iter().map(String::as_str).find(|n| !is_xmp(n) && is_entry_of(n, name, names)).unwrap_or(name);
    let (stem, ext) = split(name);
    let lower = fold(name);
    let stem_lower = fold(stem);
    // a spelling that is exactly another photo file's, or its stem's, is that file's
    let others: Vec<&str> = names.iter().map(String::as_str).filter(|n| !is_entry_of(n, name, names) && !is_xmp(n)).collect();
    let owns = with_shared_stem || owns_stem(name, names);
    let mut out: Vec<(&str, bool)> = names
        .iter()
        .map(String::as_str)
        // (a file is never its own sidecar)
        .filter(|n| is_xmp(n) && *n != name)
        .filter_map(|n| {
            let base = split(n).0;
            let (b_stem, b_ext) = split(base);
            // `IMG_1.cr3.xmp` names `IMG_1.CR3` too: some apps lower-case the photo's extension
            let whole = fold(base) == lower || (!ext.is_empty() && fold(b_stem) == stem_lower && b_ext.eq_ignore_ascii_case(ext));
            if whole {
                let theirs = base != name && others.contains(&base);
                return (!theirs).then_some((n, false));
            }
            if fold(base) == stem_lower && owns {
                let theirs = base != stem && others.iter().any(|o| split(o).0 == base);
                return (!theirs).then_some((n, true));
            }
            None
        })
        .collect();
    out.sort_unstable();
    out
}

/// The names in folder `dir`, or `None` when it can't be listed (a sidecar then counts as shared: never removed).
pub(crate) fn list(dir: &Path) -> Option<Vec<String>> {
    try_list(dir).ok()
}

/// [`list`], with why the folder can't be listed.
fn try_list(dir: &Path) -> std::io::Result<Vec<String>> {
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    let mut names = Vec::new();
    for e in std::fs::read_dir(dir)? {
        names.push(e?.file_name().to_string_lossy().into_owned());
    }
    Ok(names)
}

/// [`sidecars_of`] for the file at `path`, from its folder's listing, as paths. For a step that must not take "can't be
/// read" for "there are none" (a Move removes the photo from its folder): the error says why the folder, or a sidecar
/// listed in it, can't be read.
pub(crate) fn sidecars_beside(path: &Path, with_shared_stem: bool) -> std::io::Result<Vec<(PathBuf, bool)>> {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name().map(|n| n.to_string_lossy().into_owned())) else { return Ok(Vec::new()) };
    let names = try_list(dir)?;
    let mut out = Vec::new();
    for (n, stem) in sidecars_of(&name, &names, with_shared_stem) {
        let p = dir.join(n);
        match std::fs::metadata(&p) {
            Ok(m) if m.is_file() => out.push((p, stem)),
            Ok(_) => {}
            // gone since the listing, or a link to nothing: there is no sidecar to carry
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(n: &[&str]) -> Vec<String> {
        n.iter().map(|s| s.to_string()).collect()
    }

    /// The rule on its own: case ignored unless the spelling is exactly another file's; the stem sidecar is the
    /// raw's; a JPEG beside it has only its own.
    #[test]
    fn whose_sidecar_is_which() {
        let card = names(&["IMG_1.CR3", "IMG_1.JPG", "img_1.xmp", "IMG_1.JPG.xmp", "IMG_2.png", "img_2.XMP"]);
        assert_eq!(sidecars_of("IMG_1.CR3", &card, false), vec![("img_1.xmp", true)]);
        assert_eq!(sidecars_of("IMG_1.JPG", &card, false), vec![("IMG_1.JPG.xmp", false)]);
        assert_eq!(sidecars_of("IMG_1.JPG", &card, true), vec![("IMG_1.JPG.xmp", false), ("img_1.xmp", true)]);
        assert_eq!(sidecars_of("IMG_2.png", &card, false), vec![("img_2.XMP", true)]);
        assert!(owns_stem("IMG_1.CR3", &card) && !owns_stem("IMG_1.JPG", &card));
        // a JPEG on its own owns its stem
        assert!(owns_stem("IMG_1.JPG", &names(&["IMG_1.JPG", "IMG_1.xmp"])));
        // two files on a case-sensitive volume: each spelling is its own file's
        let two = names(&["IMG_1.JPG", "img_1.jpg", "img_1.jpg.xmp", "IMG_1.JPG.xmp"]);
        assert_eq!(sidecars_of("IMG_1.JPG", &two, false), vec![("IMG_1.JPG.xmp", false)]);
        assert_eq!(sidecars_of("img_1.jpg", &two, false), vec![("img_1.jpg.xmp", false)]);
        // a catalog path spelled in another case than the listing is that listed file (a case-insensitive volume)
        let listed = names(&["IMG.CR3", "IMG.JPG", "IMG.xmp", "IMG.CR3.xmp"]);
        assert_eq!(sidecars_of("img.cr3", &listed, false), vec![("IMG.CR3.xmp", false), ("IMG.xmp", true)]);
        assert!(owns_stem("img.cr3", &listed));
        // the stem sidecar stays while a file sharing its stem stays
        assert_eq!(stem_user("img_1.xmp", &card, &["IMG_1.CR3"]), Some("IMG_1.JPG"));
        assert_eq!(stem_user("img_1.xmp", &card, &["IMG_1.CR3", "IMG_1.JPG"]), None);
    }

    /// Hostile listings: names without a stem, dots only, no extension, odd Unicode: no panic, nothing claimed wrongly.
    #[test]
    fn odd_names_dont_panic() {
        let odd = names(&[".xmp", "..xmp", "xmp", ".", "", "ß.XMP", "ẞ.jpg", "a.b.c.xmp", "a.b.c"]);
        for n in &odd {
            let _ = sidecars_of(n, &odd, false);
            let _ = owns_stem(n, &odd);
            let _ = stem_user(n, &odd, &[]);
        }
        assert!(sidecars_of("photo.jpg", &odd, false).is_empty());
    }
}
