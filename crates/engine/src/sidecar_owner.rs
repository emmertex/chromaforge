//! Which XMP sidecar in a folder is whose: the one rule Import → Move, photo renames, Delete from
//! Disk and sidecar reads and saves decide by, from the folder's listing (issue #1588, entry 1; Andrew's
//! decision 2026-12-11). Reads and saves also keep the catalog's rule
//! ([`crate::sidecar::StemOwners`]), for a raw the library holds whose file is away.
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
//! - **Reads, saves and renames** hold a file that is no raw off `<stem>.xmp` when a **raw** there
//!   has the stem ([`raw_owns_stem_at`]), whether or not the library holds that raw. Between two raws
//!   (a DNG beside the file it was converted from) or two other files (an export beside a TIFF) the
//!   folder takes nothing away: the library's rules decide, as before.
//! - **A folder that can't be listed** is never cleared of a sidecar: nothing in it counts as
//!   unshared.

use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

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
pub fn path_key(path: &str) -> String {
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

/// Whether a raw in the listing `names` has `name`'s stem sidecar, `name` being a file that is no raw.
pub(crate) fn raw_owns_instead(name: &str, names: &[String]) -> bool {
    !crate::import::is_raw_pair_name(name)
        && sharing(split(name).0, names).any(|n| !is_entry_of(n, name, names) && crate::import::is_raw_pair_name(n))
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

/// The shortest time a folder's listing answers [`raw_owns_stem_at`] before it is read again.
#[cfg(not(target_arch = "wasm32"))]
const LISTING_KEPT: Duration = Duration::from_secs(2);

/// The longest, however slow the folder was to list: a raw copied into it is seen by then.
#[cfg(not(target_arch = "wasm32"))]
const LISTING_KEPT_MOST: Duration = Duration::from_secs(30);

/// The most folders kept listed.
#[cfg(not(target_arch = "wasm32"))]
const MAX_KEPT_FOLDERS: usize = 1024;

/// How long a listing that took `took` to read is kept: ten times that, so a folder slow to list (a network share) is
/// not listed again for every photo in it; at most [`LISTING_KEPT_MOST`].
#[cfg(not(target_arch = "wasm32"))]
fn kept_for(took: Duration) -> Duration {
    took.saturating_mul(10).clamp(LISTING_KEPT, LISTING_KEPT_MOST)
}

/// A folder's photo files by the stem they share a sidecar by ([`stem_key`]).
#[cfg(not(target_arch = "wasm32"))]
type Stems = HashMap<String, Vec<String>>;

/// The folders listed: when each was read, for how long that answers, and what it held.
#[cfg(not(target_arch = "wasm32"))]
type Listings = Mutex<Option<HashMap<PathBuf, (Instant, Duration, Arc<Stems>)>>>;

#[cfg(not(target_arch = "wasm32"))]
static KEPT: Listings = Mutex::new(None);

/// Whether a raw beside the file at `path` has its stem's sidecar ([`raw_owns_instead`]; a folder that can't be listed:
/// no). The listing is kept a moment ([`kept_for`]): every photo of a folder asks, and owning changes only as photo
/// files come and go.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn raw_owns_stem_at(path: &Path) -> bool {
    raw_owns_stem_kept(&KEPT, path, &Instant::now)
}

/// No file system to list.
#[cfg(target_arch = "wasm32")]
pub(crate) fn raw_owns_stem_at(_: &Path) -> bool {
    false
}

/// [`raw_owns_stem_at`] from the listings `kept`, by `clock`. The lock is not held while a folder is listed: a share that
/// is slow to answer must not hold up a lookup in another folder.
#[cfg(not(target_arch = "wasm32"))]
fn raw_owns_stem_kept(kept: &Listings, path: &Path, clock: &dyn Fn() -> Instant) -> bool {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name().map(|n| n.to_string_lossy())) else { return false };
    let key = folded_stem(&name);
    let started = clock();
    let found = kept
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .and_then(|k| k.get(dir))
        .filter(|(read, keep, _)| started.saturating_duration_since(*read) < *keep)
        .map(|(_, _, stems)| stems.clone());
    // a listing made before the file was there (an import, a rename, a move) says nothing of what is beside it now
    let found = found.filter(|stems| {
        let whole = fold(&name);
        stems.get(&key).is_some_and(|group| group.iter().any(|n| fold(n) == whole)) || !path.is_file()
    });
    let stems = match found {
        Some(stems) => stems,
        None => {
            let Some(names) = list(dir) else { return false };
            let mut stems = Stems::new();
            for n in names {
                if let Some(k) = stem_key(&n) {
                    stems.entry(k).or_default().push(n);
                }
            }
            let stems = Arc::new(stems);
            let read = clock();
            let mut kept = kept.lock().unwrap_or_else(PoisonError::into_inner);
            let kept = kept.get_or_insert_with(HashMap::new);
            if kept.len() >= MAX_KEPT_FOLDERS {
                kept.clear();
            }
            kept.insert(dir.to_path_buf(), (read, kept_for(read.saturating_duration_since(started)), stems.clone()));
            stems
        }
    };
    stems.get(&key).is_some_and(|group| raw_owns_instead(&name, group))
}

/// Forget every listing kept, for a test that changes a folder within the time one is kept.
#[cfg(test)]
pub(crate) fn forget_listings() {
    #[cfg(not(target_arch = "wasm32"))]
    {
        *KEPT.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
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

    /// A listing answers until its time is up, and a file it lacks has the folder read again at once.
    #[test]
    fn a_listing_is_kept_a_moment_and_read_again_for_a_file_it_lacks() {
        let dir = lcc_testkit::TempDir::new("lc-owner-kept");
        let jpg = dir.join("IMG_1.JPG");
        std::fs::write(&jpg, b"jpeg").unwrap();
        let kept: Listings = Mutex::new(None);
        let start = Instant::now();
        let at = |after: Duration| raw_owns_stem_kept(&kept, &jpg, &move || start + after);
        assert!(!at(Duration::ZERO));
        std::fs::write(dir.join("IMG_1.CR3"), b"raw").unwrap();
        assert!(!at(LISTING_KEPT - Duration::from_nanos(1)), "kept");
        assert!(at(LISTING_KEPT), "read again once its time is up");

        // a pair that arrived after the listing: read again for the file the listing lacks, within its time
        let new = dir.join("IMG_2.JPG");
        std::fs::write(dir.join("IMG_2.CR3"), b"raw").unwrap();
        std::fs::write(&new, b"jpeg").unwrap();
        assert!(raw_owns_stem_kept(&kept, &new, &move || start + LISTING_KEPT));
        // a file that is not there is answered from what is kept: its stem is not listed, so nothing contests it
        assert!(!raw_owns_stem_kept(&kept, &dir.join("IMG_3.JPG"), &move || start + LISTING_KEPT));
        // a folder that can't be listed
        assert!(!raw_owns_stem_kept(&kept, &dir.join("gone").join("IMG_1.JPG"), &Instant::now));
    }

    /// A slow listing is kept longer, so a slow share is not listed for every photo, but not for ever.
    #[test]
    fn a_listing_is_kept_ten_times_as_long_as_it_took_within_bounds() {
        let ms = Duration::from_millis(1);
        for (bound, took) in [(LISTING_KEPT, LISTING_KEPT / 10), (LISTING_KEPT_MOST, LISTING_KEPT_MOST / 10)] {
            assert_eq!(kept_for(took), bound);
            let (below, above) = (kept_for(took - ms), kept_for(took + ms));
            if bound == LISTING_KEPT {
                assert_eq!((below, above), (bound, bound + ms * 10));
            } else {
                assert_eq!((below, above), (bound - ms * 10, bound));
            }
        }
        assert_eq!(kept_for(Duration::ZERO), LISTING_KEPT);
        assert_eq!(kept_for(Duration::MAX), LISTING_KEPT_MOST);
    }

    /// Only a raw holds another file off its stem sidecar for reads, saves and renames.
    #[test]
    fn only_a_raw_takes_the_stem_sidecar_from_another_file() {
        let pair = names(&["IMG_1.CR3", "IMG_1.JPG", "IMG_1.xmp"]);
        assert!(raw_owns_instead("IMG_1.JPG", &pair) && !raw_owns_instead("IMG_1.CR3", &pair));
        // a catalog path spelled in another case than the listing is that listed file
        assert!(!raw_owns_instead("img_1.cr3", &pair));
        assert!(!raw_owns_instead("IMG_1.tif", &names(&["IMG_1.tif", "IMG_1.jpg"])), "an export beside a TIFF");
        assert!(!raw_owns_instead("IMG_1.MOV", &names(&["IMG_1.HEIC", "IMG_1.MOV"])));
        // two raws, as a conversion to DNG leaves them: neither is held off
        let raws = names(&["IMG_1.CR3", "IMG_1.dng"]);
        assert!(!raw_owns_instead("IMG_1.dng", &raws) && !raw_owns_instead("IMG_1.CR3", &raws));
        // any other file beside the raw, whatever it is
        assert!(raw_owns_instead("IMG_1.tif", &names(&["IMG_1.CR3", "IMG_1.tif"])));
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
