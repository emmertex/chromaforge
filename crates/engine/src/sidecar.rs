//! XMP sidecars: `<stem>.xmp` (default) or `<file>.xmp` next to the original.
//!
//! **Write** ([`Session::save_sidecar`], `photo.saveMetadataToFile`, or automatically after every
//! change when [`XmpPrefs::auto_write`] is on): rating, colour label, title, caption, copyright,
//! creator, keywords, capture time and GPS in the standard namespaces, plus our complete develop
//! settings (`lc:settings`, JSON), the pick/reject flag (`lc:flag`) and location (`lc:location`),
//! and the photo's regions (`mwg-rs:Regions`: named faces, faces ignored here as `IgnoredFace`,
//! pets, focus; not the unnamed faces Detect Faces found) when they differ from the sidecar's own
//! list (issue #1799).
//! A sidecar is written only beside an original that is an existing file at an absolute path;
//! otherwise the save fails.
//!
//! An existing sidecar is never replaced wholesale (issue #92): The app's properties
//! ([`OWNED`], [`OWNED_IF_STATED`]) are merged into it ([`lcc_meta::merge_xmp`]) and
//! everything else — another editor's `crs:` develop settings, `xmpMM` history, unknown
//! namespaces — is kept byte for byte. A sidecar that can't be read as XMP is first copied to
//! `<name>.xmp.bak-<time>` (never overwritten), then replaced. Writes are atomic (temp file,
//! fsync, rename).
//!
//! **Shared names** (Stem naming): `IMG_0001.CR3` and `IMG_0001.JPG` would share `IMG_0001.xmp`.
//! When two catalogued files map to one stem sidecar, it belongs to one of them (a raw first, then
//! the first by file name — [`Session::sidecar_naming`]); the others use `<file>.xmp`
//! (`IMG_0001.JPG.xmp`) for writing and reading, so neither overwrites the other. An import ranks
//! the files it is adding against the library the same way ([`ImportStems`]): a JPEG or a TIFF
//! arriving beside its raw's `IMG_0001.xmp` reads its own `<file>.xmp`, never the raw's packet
//! (issue #1905). The folder has a say too ([`crate::sidecar_owner`]), in reads, imports, writes and
//! renames: beside a raw the library was never given (only the JPEGs imported), the JPEG still uses
//! its own.
//!
//! **Read** (on import, and `photo.readMetadataFromFile`): the sidecar wins for metadata (GPS
//! included: a position in the sidecar replaces the one the camera embedded, as the MWG guidelines
//! have it for XMP over Exif), except the capture time: a time embedded in the file wins, and the sidecar's (`exif:DateTimeOriginal`,
//! else `photoshop:DateCreated`, else `xmp:CreateDate`) fills in only when the file has none; develop
//! settings are restored from `lc:settings` when present, else mapped from interoperable `crs:`
//! fields ([`crate::crs`]). For raw/DNG files without a sidecar the file's embedded XMP is used.
//! Manual reads also accept the first complete standard XMP APP1 in a bounded JPEG header (see `read_jpeg_xmp`).

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lcc_catalog::{ColorLabel, Flag, MediaKind, Op, Photo, PhotoId, SidecarStat, Source, XmpStatus};
use lcc_develop::DevelopSettings;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{EngineError, Result, Session};

/// Sidecar file naming.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SidecarNaming {
    /// `IMG_0001.xmp` (the common convention; shared by `IMG_0001.CR3` and `IMG_0001.JPG`).
    #[default]
    Stem,
    /// `IMG_0001.CR3.xmp` (unambiguous when raw+JPEG pairs live side by side).
    Full,
}

/// Library preferences for XMP sidecars.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct XmpPrefs {
    /// Write the sidecar after every change to a photo's metadata or develop settings.
    pub auto_write: bool,
    pub naming: SidecarNaming,
    /// Read a sidecar another app changed on disk when the photo is unchanged in the catalog
    /// since the last sync (`photo.autoReadMetadata`); both changed stays a conflict. On by
    /// default: it only replaces values the catalog still holds as last synced, as one undo step,
    /// so no work done here is lost (`docs/xmp-interop.md` → Reading other apps' changes).
    pub auto_read: bool,
    /// Auto-write also for photos only browsed in a folder (not added to the library yet). Off by
    /// default: culling and edits made while browsing stay in the library and nothing is written
    /// into the folder (a client's card or archive) until the photos are added.
    pub write_browsed: bool,
    /// Write the Image Quality Scanner's and Assisted Culling's scores into sidecars (`lc:quality*`, `lc:cull*`, issue
    /// #1769), so they go with the files to another catalog. Off by default: a scan of a whole library would otherwise
    /// rewrite every sidecar. Exports never carry them.
    pub write_analysis: bool,
}

impl Default for XmpPrefs {
    fn default() -> Self {
        XmpPrefs { auto_write: false, naming: SidecarNaming::default(), auto_read: true, write_browsed: false, write_analysis: false }
    }
}

/// The sidecar path for an original, by naming convention.
pub fn sidecar_path(original: &str, naming: SidecarNaming) -> PathBuf {
    match naming {
        SidecarNaming::Stem => Path::new(original).with_extension("xmp"),
        SidecarNaming::Full => PathBuf::from(format!("{original}.xmp")),
    }
}

/// An existing sidecar for `original`: the preferred naming first, then the other one (also
/// accepting `.XMP` and `.Xmp`, and a full name whose photo extension differs in case, such as
/// `IMG_1.cr3.xmp` beside `IMG_1.CR3`, which a case-sensitive file system would otherwise miss).
///
/// Under either naming the stem one, `IMG_1.xmp`, is not read by a file a raw beside it holds it
/// from ([`crate::sidecar_owner::raw_owns_stem_at`]): reading the JPEG of a raw + JPEG pair never
/// takes the raw's packet (issue #1588, entry 1). Under Full naming (a photo whose stem sidecar
/// another catalogued file owns, or the library's choice) it is read only by the file that owns it
/// among those beside it, raw or not. The folder is looked at only when such a stem sidecar is
/// there and comes first among the names.
pub fn find_sidecar(original: &str, naming: SidecarNaming) -> Option<PathBuf> {
    find_sidecar_with(original, naming, Path::is_file, |names| find_in_another_case(Path::new(original), names, false))
}

/// [`find_sidecar`] for a caller that already has the folder listed (the folder scan's look for news, [`crate::sync`]):
/// `is_file` says whether a candidate is a file, and `other_case` finds one of the candidates spelled in another letter
/// case. One finder, so the scan and the read find the same file.
pub(crate) fn find_sidecar_with(
    original: &str,
    naming: SidecarNaming,
    mut is_file: impl FnMut(&Path) -> bool,
    mut other_case: impl FnMut(&mut dyn Iterator<Item = PathBuf>) -> Option<PathBuf>,
) -> Option<PathBuf> {
    let mut claim = StemClaim::new(original, naming);
    let found = sidecar_candidates(original, naming).find(|p| is_file(p) && claim.ours(p));
    found.or_else(|| match other_case(&mut sidecar_candidates(original, naming)) {
        // a stem sidecar that is another file's: the file's own may be spelled in another case too
        Some(p) if !claim.ours(&p) => other_case(&mut sidecar_candidates(original, naming).filter(|c| claim.ours(c))),
        found => found,
    })
}

/// Whether a name [`sidecar_candidates`] lists may be read as `original`'s sidecar: the one rule of ownership that
/// [`find_sidecar`] and the folder scan's look for sidecar news ([`crate::sync`]) share, so the scan never lists as news a
/// sidecar the read would refuse (the JPEG of a raw + JPEG pair, whose stem sidecar is the raw's: issue #1588).
pub(crate) struct StemClaim<'a> {
    original: &'a str,
    /// The stem sidecar's names (somebody else's unless `original` owns it).
    stem_names: [PathBuf; 3],
    naming: SidecarNaming,
    /// Whether `original` owns its stem's sidecar, worked out (from its folder's listing) the first time it is needed.
    owns: Option<bool>,
}

impl<'a> StemClaim<'a> {
    pub(crate) fn new(original: &'a str, naming: SidecarNaming) -> StemClaim<'a> {
        StemClaim { original, stem_names: xmp_cases(sidecar_path(original, SidecarNaming::Stem)), naming, owns: None }
    }

    pub(crate) fn ours(&mut self, candidate: &Path) -> bool {
        if !self.stem_names.iter().any(|n| n.as_os_str().eq_ignore_ascii_case(candidate.as_os_str())) {
            return true;
        }
        let (original, naming) = (Path::new(self.original), self.naming);
        // Under Full naming the stem one is somebody else's unless this file owns it among all those beside it; under
        // Stem naming only a raw takes it away.
        *self
            .owns
            .get_or_insert_with(|| !crate::sidecar_owner::raw_owns_stem_at(original) && (naming == SidecarNaming::Stem || owns_stem_beside(original)))
    }
}

/// Whether the file at `original` owns its stem's sidecar among the files beside it (a folder that can't be listed:
/// it does).
fn owns_stem_beside(original: &Path) -> bool {
    let (Some(dir), Some(name)) = (original.parent(), original.file_name()) else { return true };
    crate::sidecar_owner::list(dir).is_none_or(|names| crate::sidecar_owner::owns_stem(&name.to_string_lossy(), &names))
}

/// Most entries of a folder listed to find a sidecar spelled in another letter case.
#[cfg(not(target_arch = "wasm32"))]
const MAX_CASE_LISTING: usize = 100_000;

/// How long a folder's listing answers [`find_in_another_case`] before it is read again (the grid asks for
/// every visible cell).
#[cfg(not(target_arch = "wasm32"))]
const CASE_LISTING_FOR: std::time::Duration = std::time::Duration::from_secs(2);

/// Folders asked about: whether each is case-sensitive, and its listing (names, when read) while fresh.
#[cfg(not(target_arch = "wasm32"))]
type CaseCache = HashMap<PathBuf, (bool, Option<(std::time::Instant, std::sync::Arc<Vec<String>>)>)>;

#[cfg(not(target_arch = "wasm32"))]
static CASE_FOLDERS: std::sync::Mutex<Option<CaseCache>> = std::sync::Mutex::new(None);

/// On a case-sensitive volume only: `original`'s sidecar spelled in another letter case than any
/// of its `candidates` ([`sidecar_candidates`]: `img_1.xmp` beside `IMG_1.PNG`, as some apps write it), found in the
/// folder's listing, so a read finds it and a save merges into it rather than writing a second
/// one beside it (issue #1588, entry 1). A spelling that is exactly another file's (`img_1.jpg.xmp`
/// or `img_1.xmp` beside both `IMG_1.JPG` and `img_1.jpg`) is that file's and is left alone. On a
/// case-insensitive volume (where the photo answers to its name in another case) the candidates
/// already found it: nothing is listed.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn find_in_another_case(original: &Path, candidates: impl Iterator<Item = PathBuf>, fresh: bool) -> Option<PathBuf> {
    let candidates: Vec<PathBuf> = candidates.collect();
    let found = listed_in_another_case(original, candidates.iter().cloned(), fresh)?;
    // a name from a cached listing may be gone by now (moved, deleted): only a file that is there counts
    if fresh || found.is_file() {
        return Some(found);
    }
    listed_in_another_case(original, candidates.into_iter(), true).filter(|p| p.is_file())
}

/// [`find_in_another_case`]'s match in the folder's listing, cached unless `fresh`.
#[cfg(not(target_arch = "wasm32"))]
fn listed_in_another_case(original: &Path, candidates: impl Iterator<Item = PathBuf>, fresh: bool) -> Option<PathBuf> {
    let (dir, name) = (original.parent()?, original.file_name()?.to_str()?);
    let names = case_sensitive_listing(dir, name, fresh)?;
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    match_in_another_case(dir, name, candidates, &names)
}

/// The path of the name in `names` (those of folder `dir`) that is one of `candidates` but for letter case, and is not
/// another file's sidecar than `name`'s; in the candidates' order.
pub(crate) fn match_in_another_case(dir: &Path, name: &str, candidates: impl Iterator<Item = PathBuf>, names: &[&str]) -> Option<PathBuf> {
    let wanted: Vec<String> = candidates.filter_map(|c| c.file_name().and_then(|n| n.to_str()).map(str::to_lowercase)).collect();
    let others: Vec<&str> = names.iter().copied().filter(|n| *n != name && !crate::sidecar_owner::is_xmp(n)).collect();
    // in the candidates' order: the preferred naming first
    wanted
        .iter()
        .find_map(|w| {
            names.iter().copied().find(|n| {
                if n.to_lowercase() != *w {
                    return false;
                }
                let base = n.rsplit_once('.').map_or(*n, |(b, _)| b);
                !others.iter().any(|o| *o == base || o.rsplit_once('.').is_some_and(|(stem, _)| stem == base))
            })
        })
        .map(|n| dir.join(n))
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn find_in_another_case(_: &Path, _: impl Iterator<Item = PathBuf>, _: bool) -> Option<PathBuf> {
    None
}

/// The names in folder `dir` when it is on a case-sensitive volume (`name`, a file in it, doesn't answer to its
/// name in another case), else `None`; also `None` when it can't be listed or is too big. Answered from
/// [`CASE_FOLDERS`] while fresh, unless `fresh` (a save or an import: what another app wrote a moment ago counts).
#[cfg(not(target_arch = "wasm32"))]
fn case_sensitive_listing(dir: &Path, name: &str, fresh: bool) -> Option<std::sync::Arc<Vec<String>>> {
    let now = std::time::Instant::now();
    {
        let cache = CASE_FOLDERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match cache.as_ref().and_then(|c| c.get(dir)) {
            Some((false, _)) => return None,
            Some((true, Some((at, names)))) if !fresh && now.saturating_duration_since(*at) < CASE_LISTING_FOR => return Some(names.clone()),
            _ => {}
        }
    }
    let known = CASE_FOLDERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().and_then(|c| c.get(dir)).map(|e| e.0);
    let sensitive = match known {
        Some(s) => s,
        None => {
            let swapped: String =
                name.chars().map(|c| if c.is_ascii_uppercase() { c.to_ascii_lowercase() } else { c.to_ascii_uppercase() }).collect();
            // a name with no letters to swap, or a photo that isn't there, tells nothing: asked again next time
            if swapped == name || !dir.join(name).is_file() {
                return None;
            }
            !dir.join(&swapped).is_file()
        }
    };
    let names = if sensitive {
        let listing = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
        let mut names = Vec::new();
        let mut ok = true;
        match std::fs::read_dir(listing) {
            Ok(rd) => {
                for entry in rd {
                    let Ok(entry) = entry else {
                        ok = false;
                        break;
                    };
                    if names.len() >= MAX_CASE_LISTING {
                        ok = false;
                        break;
                    }
                    if let Some(n) = entry.file_name().to_str() {
                        names.push(n.to_string());
                    }
                }
            }
            Err(_) => ok = false,
        }
        ok.then(|| std::sync::Arc::new(names))
    } else {
        None
    };
    let mut cache = CASE_FOLDERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let c = cache.get_or_insert_with(HashMap::new);
    if c.len() >= 1024 {
        c.clear();
    }
    c.insert(dir.to_path_buf(), (sensitive, names.clone().map(|n| (now, n))));
    names
}

/// Find the sidecar for a file an import is adding, by the ownership [`ImportStems`] worked out
/// (issue #1905): [`find_sidecar`] with the library's naming, except that a file which does not
/// own its stem sidecar reads its own `<file>.xmp` (the name it writes) and never the packet of
/// the sibling that owns the stem one.
pub(crate) fn find_sidecar_for_import(stems: &ImportStems, naming: SidecarNaming, original: &str, listing: &mut FolderListing) -> Option<PathBuf> {
    // a sidecar spelled in another letter case on a case-sensitive volume (`img_1.xmp` beside `IMG_1.PNG`) is read
    // too, as a save would merge into it (issue #1588)
    // (`stems` ranks the library's files and the arriving ones; a raw beside it that is neither owns the stem sidecar too)
    if stems.owns(original) && !crate::sidecar_owner::raw_owns_stem_at(Path::new(original)) {
        return sidecar_candidates(original, naming)
            .find(|p| listing.is_file(p))
            .or_else(|| find_in_another_case(Path::new(original), sidecar_candidates(original, naming), false));
    }
    let shared = xmp_cases(sidecar_path(original, SidecarNaming::Stem));
    let own = || sidecar_candidates(original, SidecarNaming::Full).filter(|p| !shared.contains(p));
    own().find(|p| listing.is_file(p)).or_else(|| find_in_another_case(Path::new(original), own(), false))
}

/// The folders an import has listed, so a sidecar name it looks for is answered from one listing
/// per folder instead of one round trip per name (each one costs on a network share, found or
/// not). A listing vouches only for a name it lacks in every case: a name it holds, or holds in
/// another case (a case-insensitive volume answers to that too), is asked of the disk as before,
/// and so is every name in a folder that can't be listed.
#[derive(Default)]
pub(crate) struct FolderListing {
    /// Folder → the lower-cased names in it (`None`: it could not be listed).
    folders: HashMap<PathBuf, Option<HashSet<String>>>,
}

/// The most folders an import keeps listed (a big import walks folder by folder).
const MAX_LISTED_FOLDERS: usize = 256;

/// The most names one folder listing holds; a bigger folder is asked name by name.
const MAX_LISTED_NAMES: usize = 200_000;

impl FolderListing {
    /// Whether `p` is a file, from the listing of its folder where that says it can't be.
    pub(crate) fn is_file(&mut self, p: &Path) -> bool {
        let (Some(dir), Some(name)) = (p.parent(), p.file_name().and_then(|n| n.to_str())) else { return p.is_file() };
        if !self.folders.contains_key(dir) {
            if self.folders.len() >= MAX_LISTED_FOLDERS {
                self.folders.clear();
            }
            let names = std::fs::read_dir(if dir.as_os_str().is_empty() { Path::new(".") } else { dir }).ok().and_then(|rd| {
                let mut names = HashSet::new();
                for entry in rd {
                    let entry = entry.ok()?;
                    // a name that isn't Unicode can't be told apart: the folder is asked name by name
                    names.insert(entry.file_name().to_str()?.to_lowercase());
                    if names.len() > MAX_LISTED_NAMES {
                        return None;
                    }
                }
                Some(names)
            });
            self.folders.insert(dir.to_path_buf(), names);
        }
        match self.folders.get(dir) {
            Some(Some(names)) if !names.contains(&name.to_lowercase()) => false,
            _ => p.is_file(),
        }
    }
}

/// The names `original`'s sidecar can have, in the order they are looked for: under `naming`,
/// then under the other naming (the full name also with the photo extension in the other case),
/// each as `.xmp`, `.XMP` and `.Xmp`.
pub(crate) fn sidecar_candidates(original: &str, naming: SidecarNaming) -> impl Iterator<Item = PathBuf> {
    let other = if naming == SidecarNaming::Stem { SidecarNaming::Full } else { SidecarNaming::Stem };
    let ext = Path::new(original).extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
    let base = Path::new(original).with_extension("");
    let recased = |e: String| (e != ext).then(|| format!("{}.{e}", base.to_string_lossy()));
    let full_variants: Vec<String> = [recased(ext.to_lowercase()), recased(ext.to_uppercase())].into_iter().flatten().collect();
    [naming, other]
        .into_iter()
        .flat_map(move |n| {
            let mut v = vec![sidecar_path(original, n)];
            if n == SidecarNaming::Full {
                v.extend(full_variants.iter().map(|o| sidecar_path(o, n)));
            }
            v
        })
        .flat_map(xmp_cases)
}

/// The three ways one sidecar name can be written: `.xmp`, `.XMP` and `.Xmp`.
fn xmp_cases(p: PathBuf) -> [PathBuf; 3] {
    [p.clone(), p.with_extension("XMP"), p.with_extension("Xmp")]
}

/// What a sidecar (or embedded XMP packet) says about a photo. `None` = not stated.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SidecarData {
    pub rating: Option<u8>,
    pub flag: Option<Flag>,
    pub label: Option<Option<ColorLabel>>,
    /// The label's text as written (`xmp:Label`), for [`SidecarData::resolve_label`].
    pub label_text: Option<String>,
    pub title: Option<String>,
    pub caption: Option<String>,
    pub copyright: Option<String>,
    /// `xmpRights:Marked`: `Some(true)` copyrighted, `Some(false)` public domain.
    pub copyright_marked: Option<bool>,
    pub usage_terms: Option<String>,
    pub copyright_url: Option<String>,
    pub creator: Option<String>,
    /// The creator's contact details, when the sidecar states any.
    pub contact: Option<lcc_meta::CreatorContact>,
    pub location: Option<String>,
    pub city: Option<String>,
    pub state: Option<String>,
    pub country: Option<String>,
    /// The ISO 3166-1 alpha-2 country code (`Iptc4xmpCore:CountryCode`).
    pub country_code: Option<String>,
    pub alt_text: Option<String>,
    pub extended_description: Option<String>,
    /// The IPTC Content fields other editors write (headline, description writer, legacy category).
    pub headline: Option<String>,
    pub description_writer: Option<String>,
    pub category: Option<String>,
    /// The supplemental (other) categories (`photoshop:SupplementalCategories`).
    pub supplemental_categories: Vec<String>,
    /// The IPTC subject codes (`Iptc4xmpCore:SubjectCode`).
    pub subject_code: Vec<String>,
    /// `exif:GPSLatitude` / `exif:GPSLongitude` (latitude, longitude): wins over a position embedded in the file.
    pub gps: Option<(f64, f64)>,
    pub keywords: Option<Vec<String>>,
    pub regions: Option<Vec<lcc_meta::Region>>,
    /// The size the regions were drawn on, when they don't say how the photo was turned
    /// ([`lcc_meta::XmpData::regions_drawn_on`]), and how the photo's stored pixels turn upright: the
    /// sidecar's `tiff:Orientation`, or the file's own Exif orientation where the caller knows it. With both,
    /// [`merge_into`] puts boxes drawn on the photo as stored where the upright photo has them (#2674).
    pub regions_drawn_on: Option<(f64, f64)>,
    pub orientation: Option<lcc_meta::Orientation>,
    /// How to turn the regions when the photo's pixels were turned after they were drawn (no quarter turn stated, a
    /// frame of the other shape): [`lcc_meta::XmpData::regions_turn`].
    pub regions_turn: Option<lcc_meta::Orientation>,
    /// The packet's `tiff:Orientation` when it carries another editor's develop settings (`crs:`): how that editor
    /// turns the stored pixels upright, the file's own orientation and the user's rotation together. The import
    /// turns the photo by what it adds to the file's orientation ([`SidecarData::turn_from`]).
    pub turned_to: Option<lcc_meta::Orientation>,
    /// Capture time (ISO 8601) from `exif:DateTimeOriginal`, `photoshop:DateCreated` or
    /// `xmp:CreateDate` (first found). Used only when the file itself has no capture time.
    pub captured: Option<String>,
    pub develop: Option<DevelopPatch>,
    /// The flat-field map our own settings (`lc:settings`, portable) carried; whoever applies the settings stores it
    /// first ([`SidecarData::vignetting_calibration_ops`]).
    pub vignetting_maps: Vec<(lcc_develop::VignettingMapId, lcc_develop::EmbeddedVignettingMap)>,
    /// A video clip's trim (`lcvid:trimIn`, `lcvid:trimOut`; seconds, `None` out = the end), when stated.
    pub video_trim: Option<(f64, Option<f64>)>,
    /// A video clip's poster frame time (`lcvid:posterTime`), when stated.
    pub video_poster: Option<f64>,
    /// Actionable diagnostics for foreign develop settings that were not fully carried over.
    /// These are surfaced in the photo import report and never persisted in the catalog.
    pub warnings: Vec<crate::import::ImportWarning>,
    /// Plug-in custom metadata fields (`lcpf:fields`): `(plug-in id, key, value as text)`. They go back
    /// to the plug-ins' own data ([`crate::cmd::plugins::restore_fields`]), not into the photo record.
    pub plugin_fields: Vec<(String, String, String)>,
    /// Quality and culling scores the sidecar carries (`lc:quality*`, `lc:cull*`; [`analysis_from_lc`]), `None` when it
    /// has none.
    pub analysis: Option<lcc_catalog::Analysis>,
    /// The pixel-filter plug-in stack (`lcpx:filters`), checked, uids reassigned; `None` when the sidecar has none
    /// (then `lc:settings`, if any, decides).
    pub plugin_filters: Option<Vec<lcc_develop::PluginFilter>>,
    /// Why the packet's own `lc:settings` block was not (fully) used, when it was present but could not be read whole
    /// (not JSON, or a key of the wrong type): what serde said, with the name of each key that was dropped. A block that
    /// is JSON reads key by key ([`DevelopPatch::Readable`]); one that is not reads as nothing, and the reader then falls
    /// back to the other develop fields the packet carries, if any. [`SidecarData::settings_warning`] reports it.
    pub settings_error: Option<String>,
    /// Properties the photo's own sidecar stated when the library was last in step with it and states no longer
    /// ([`SidecarData::cleared_since`]): another app cleared them, and [`merge_into`] clears them here. One bit each
    /// of [`CLEARABLE`]. 0 for anything that is not the photo's sidecar file.
    pub cleared: u32,
    /// The sidecar file this was read from ([`lcc_catalog::XmpStamp::sidecar_key`], set by [`SidecarData::read_from`]);
    /// 0 for anything else, such as XMP embedded in a photo, of which nothing is ever cleared.
    pub file: u32,
    /// The packet held more properties than are read: one left out is not one removed.
    pub truncated: bool,
    /// The packet's end is missing: what was read is only as far as it goes.
    pub cut_off: bool,
    /// The parts of the `lc:settings` block that were dropped, by name (the closed form of `settings_error`):
    /// `lc:settings` when the whole block was refused, else `lc:settings.<key>` for each key of it that could not be read.
    pub settings_dropped: Vec<String>,
}

/// The name [`SidecarData::settings_dropped`] and the warning built from it use for the whole `lc:settings` block.
const SETTINGS_BLOCK: &str = "lc:settings";

impl SidecarData {
    /// Whether the sidecar's develop settings turn lens corrections on themselves.
    pub(crate) fn turns_lens_on(&self) -> bool {
        match &self.develop {
            Some(DevelopPatch::Full(d)) => d.optics.lens_profile,
            Some(DevelopPatch::Readable { kept: v, .. } | DevelopPatch::Partial(v)) => crate::crs::turns_lens_on(v),
            None => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum DevelopPatch {
    /// Our own complete settings (`lc:settings`).
    Full(Box<DevelopSettings>),
    /// Our own settings (`lc:settings`) of which only some top-level keys could be read: the JSON of those keys, and the
    /// names of the keys that could not. Applied to a photo ([`lcc_develop::DevelopSettings::merged_readable`]) every key
    /// that read takes the sidecar's value (the default when the sidecar leaves it out: serialization omits a group at its
    /// default), and only the unreadable keys stay as the photo has them.
    Readable { kept: Value, dropped: Vec<String> },
    /// Mapped `crs:` fields (partial JSON, merged like a preset).
    Partial(Value),
}

/// Parse a sidecar / XMP packet. `target` selects how a `crs:` white balance is read
/// ([`crate::crs::Target`]: absolute Kelvin for raws with a measured illuminant, a shift from the
/// as-shot white for everything developed relative to it).
pub fn parse_sidecar(xmp: &str, target: crate::crs::Target) -> std::result::Result<SidecarData, String> {
    let d = lcc_meta::parse_xmp(xmp).map_err(|e| e.to_string())?;
    Ok(SidecarData { cut_off: !packet_is_whole(xmp), ..sidecar_from_xmp(&d, target) })
}

/// [`parse_sidecar`] of a packet already parsed, for a caller that adjusts the packet first (a Lightroom catalog's
/// cached XMP, whose "not set" values are removed before they are read).
pub(crate) fn sidecar_from_xmp(d: &lcc_meta::XmpData, target: crate::crs::Target) -> SidecarData {
    let m = &d.metadata;
    let lc = |k: &str| d.properties.get(&format!("lc:{k}")).and_then(|v| v.first()).cloned();
    let mut out = SidecarData {
        plugin_fields: lcc_meta::plugin_fields(d),
        truncated: d.properties_truncated,
        // (a caller that has the text says: [`parse_sidecar`])
        cut_off: false,
        // read a few more than fit, so skipped malformed entries don't hide good ones after them
        plugin_filters: lcc_meta::plugin_filters(d, lcc_develop::MAX_PLUGIN_FILTERS.saturating_mul(4))
            .map(|e| crate::cmd::plugin_filters::stack_from_xmp(&e)),
        title: m.title.clone(),
        caption: m.caption.clone(),
        copyright: m.copyright.clone(),
        copyright_marked: m.copyright_marked,
        usage_terms: m.usage_terms.clone(),
        copyright_url: m.copyright_url.clone(),
        creator: m.artist.clone(),
        contact: (!m.contact.is_empty()).then(|| m.contact.clone()),
        // the standard field first: another app's edit wins over the app's older private copy (issue #1589, entry 2)
        location: m.sublocation.clone().or_else(|| lc("location")),
        city: m.city.clone(),
        state: m.state.clone(),
        country: m.country.clone(),
        country_code: m.country_code.clone(),
        alt_text: m.alt_text.clone(),
        extended_description: m.extended_description.clone(),
        headline: m.headline.clone(),
        description_writer: m.description_writer.clone(),
        category: m.category.clone(),
        supplemental_categories: m.supplemental_categories.clone(),
        subject_code: m.subject_code.clone(),
        gps: m.gps.map(|g| (g.latitude, g.longitude)),
        keywords: (!m.keywords.is_empty() || !m.hierarchical_keywords.is_empty())
            .then(|| lcc_catalog::keywords::from_file(&m.keywords, &m.hierarchical_keywords)),
        // A sidecar that has `mwg-rs:Regions` at all (even an empty list) was written by an app that
        // knows about regions, so it's authoritative: its list, empty or not, replaces the catalog's.
        // One without it (most writers) says nothing about regions, and the photo's are kept. The
        // app writes the photo's own list ([`REGIONS`]); faces ignored here that a list leaves out
        // are kept on read ([`keep_own_faces`]).
        // A list whose every entry is malformed (a pixel unit with no image size, say) isn't "no regions": it says
        // nothing readable, so the photo's are kept rather than wiped (issue #1589, entry 6).
        regions: d
            .values
            .get("mwg-rs:Regions")
            .filter(|r| !m.regions.is_empty() || r.field("mwg-rs:RegionList").is_none_or(|l| l.items().is_empty()))
            .map(|_| m.regions.clone()),
        regions_drawn_on: d.regions_drawn_on(),
        regions_turn: d.regions_drawn_on().map(|_| d.regions_turn()),
        // (only what the regions need: a packet that says nothing else still says nothing)
        orientation: d.regions_drawn_on().and(m.orientation),
        captured: m.capture_time.map(|d| d.to_iso()),
        ..Default::default()
    };
    let vid = |k: &str| {
        d.properties
            .get(&format!("{}:{k}", lcc_meta::VIDEO_PREFIX))
            .and_then(|v| v.first())
            .and_then(|t| t.trim().parse::<f64>().ok())
            .filter(|t| t.is_finite())
    };
    if let Some(t_in) = vid("trimIn") {
        out.video_trim = Some((t_in, vid("trimOut")));
    }
    out.video_poster = vid("posterTime");
    // The standard `xmp:Rating` decides reject or not, as Lightroom and other apps read and write it; the app's own
    // `lc:flag` adds what the standard can't say (a pick) and `lc:rating` the stars of a reject the app wrote as -1.
    // A reject another app set (-1) wins over an older `lc:flag`, and a reject the app wrote that another app took
    // back (a rating of 0 or more beside `lc:rating`) is taken back here too (issue #1589, entry 2). A sidecar the
    // app wrote before rejects were written as -1 has `lc:flag` reject beside the stars and no `lc:rating`: a reject.
    let lc_stars = lc("rating").and_then(|r| r.trim().parse::<u8>().ok()).map(|r| r.min(5));
    if let Some(r) = m.rating {
        if r < 0 {
            out.flag = Some(Flag::Reject);
            out.rating = Some(lc_stars.unwrap_or(0));
        } else {
            out.rating = Some(r.clamp(0, 5) as u8);
        }
    }
    if let Some(f) = lc("flag").and_then(|f| Flag::parse(&f)) {
        let rejected_elsewhere = m.rating.is_some_and(|r| r < 0);
        let reject_taken_back = f == Flag::Reject && lc_stars.is_some() && m.rating.is_some_and(|r| r >= 0);
        if reject_taken_back {
            out.flag = Some(Flag::None);
        } else if !rejected_elsewhere {
            out.flag = Some(f);
        }
    }
    out.analysis = analysis_from_lc(&lc);
    if let Some(l) = &m.label {
        out.label = Some(ColorLabel::parse(l.trim()));
        out.label_text = Some(l.trim().to_string());
    }
    // (a block that can't be read whole is not silent, nor lost whole: a key that does not read costs that key, and
    // `settings_error` / `settings_dropped` say which and why, so the caller can name the file)
    let full = d.lc_settings.as_deref().and_then(|j| {
        let mut v = match serde_json::from_str::<Value>(j) {
            Ok(v) => v,
            Err(e) => {
                out.settings_error = Some(e.to_string());
                out.settings_dropped = vec![SETTINGS_BLOCK.to_string()];
                return None;
            }
        };
        // (a flat-field map comes with them: taken out, the settings reference it. It is stored when the block gives any
        // settings that read, and not from a block refused whole, which leaves no map behind; a block whose `optics` key is
        // the one dropped stores a map nothing references: a harmless extra row)
        let maps = lcc_develop::absorb_portable(&mut v);
        let read = match DevelopSettings::from_untrusted_json_keeping_readable(&v) {
            Ok(r) => r,
            Err(e) => {
                out.settings_error = Some(e.to_string());
                out.settings_dropped = vec![SETTINGS_BLOCK.to_string()];
                return None;
            }
        };
        if read.dropped.is_empty() {
            out.vignetting_maps.extend(maps);
            return Some(DevelopPatch::Full(Box::new(read.settings)));
        }
        out.settings_error = Some(read.dropped.iter().map(|(k, why)| format!("{k}: {why}")).collect::<Vec<_>>().join("; "));
        out.settings_dropped = read.dropped.iter().map(|(k, _)| format!("{SETTINGS_BLOCK}.{k}")).collect();
        let any = read.kept.as_object().is_some_and(|o| !o.is_empty());
        if any {
            out.vignetting_maps.extend(maps);
        }
        any.then_some(DevelopPatch::Readable { kept: read.kept, dropped: read.dropped.into_iter().map(|(k, _)| k).collect() })
    });
    out.develop = match full {
        Some(patch) => Some(patch),
        None if crate::crs::has_adjustments(&d.properties) => {
            let (partial, unmapped) = crate::crs::to_partial_report(&d.properties, Some(&d.values), target, crate::crs_masks::DEFAULT_ASPECT);
            // Lightroom's default profiles are named by nearly every sidecar; our own starting look stands
            // in for them, so only another profile is worth a warning, and not one an installed calibration
            // has a look for (the photo picks it up through `profile.camera`)
            let profile = crate::crs::lightroom_profile_name(&d.properties)
                .filter(|name| !matches!(name.trim(), "Adobe Standard" | "Adobe Color"))
                .filter(|name| !calibrated_look_for(&d.properties, name))
                .map(str::to_string);
            if let Some(name) = profile {
                out.warnings.push(crate::import::ImportWarning {
                    path: String::new(),
                    code: crate::import::ImportWarningCode::CameraProfile,
                    profile: Some(name),
                    mode: None,
                    fields: Vec::new(),
                    photo: None,
                });
            }
            let upright = crate::crs::has_saved_upright_transform(&d.properties);
            if upright {
                let mode = d
                    .properties
                    .get("crs:PerspectiveUpright")
                    .and_then(|values| values.first())
                    .map(String::as_str)
                    .map(|mode| match mode {
                        "0" => crate::import::ImportUprightMode::Off,
                        "1" => crate::import::ImportUprightMode::Auto,
                        "2" => crate::import::ImportUprightMode::Level,
                        "3" => crate::import::ImportUprightMode::Vertical,
                        "4" => crate::import::ImportUprightMode::Full,
                        "5" => crate::import::ImportUprightMode::Guided,
                        _ => crate::import::ImportUprightMode::Unknown,
                    })
                    .unwrap_or(crate::import::ImportUprightMode::Unknown);
                // Lightroom keeps its Upright analysis when Upright is Off but doesn't apply it:
                // nothing is lost then; Auto, Level, Vertical and Full apply Lightroom's own matrix
                // (`geometry.lrc_upright`), so only a mode without a usable one is redone here
                let applied = partial.pointer("/geometry/lrc_upright").is_some_and(|v| !v.is_null());
                if mode != crate::import::ImportUprightMode::Off && !applied {
                    out.warnings.push(crate::import::ImportWarning {
                        path: String::new(),
                        code: crate::import::ImportWarningCode::UprightGeometry,
                        profile: None,
                        mode: Some(mode),
                        fields: Vec::new(),
                        photo: None,
                    });
                }
            }
            let other: Vec<&str> = unmapped
                .iter()
                .map(String::as_str)
                .filter(|name| {
                    *name != "CameraProfile"
                        && !name.starts_with("UprightTransform_")
                        && !matches!(*name, "UprightTransformCount" | "UprightCenterNormX" | "UprightCenterNormY" | "UprightVersion")
                })
                .collect();
            if !other.is_empty() {
                out.warnings.push(crate::import::ImportWarning {
                    path: String::new(),
                    code: crate::import::ImportWarningCode::UnmappedXmp,
                    profile: None,
                    mode: None,
                    fields: other.into_iter().map(str::to_string).collect(),
                    photo: None,
                });
            }
            Some(DevelopPatch::Partial(partial))
        }
        None => None,
    };
    if matches!(out.develop, Some(DevelopPatch::Partial(_))) {
        out.turned_to = m.orientation;
    }
    out
}

/// Whether the photo's camera has a calibrated look for Lightroom profile `name`: the packet's own camera
/// (`tiff:Make` / `tiff:Model`) when it names one, else any installed calibration (a sidecar is parsed
/// before its photo's camera is known).
fn calibrated_look_for(props: &crate::crs::Props, name: &str) -> bool {
    let id = lcc_camdb::calibration::look_id(name);
    let field = |k: &str| props.get(k).and_then(|v| v.first()).map(|s| s.trim()).filter(|s| !s.is_empty());
    match field("tiff:Model") {
        Some(model) => lcc_raw::dcp::calibrated_for(field("tiff:Make"), model).is_some_and(|c| c.looks.iter().any(|(i, _)| *i == id)),
        None => lcc_raw::dcp::calibrated_look_exists(&id),
    }
}

/// A sidecar's `regions`, drawn on a frame of `drawn_on` size, as the photo has them: the one rule a read ([`merge_into`])
/// and the write side's "do they differ" test ([`regions_differ`]) both follow, so they can't drift apart. `photo` is the
/// photo's upright size; a quarter-turn `orientation` stored in the file turns the boxes upright, and with none the
/// pixels are as shown and boxes drawn on a frame of the other shape were drawn before the pixels themselves were turned
/// (`turn`).
fn regions_onto_photo(
    regions: &mut [lcc_meta::Region],
    drawn_on: (f64, f64),
    orientation: Option<lcc_meta::Orientation>,
    turn: lcc_meta::Orientation,
    photo: (u32, u32),
) {
    // (whether the boxes were turned is of no use to a caller: the photo takes them as they come out)
    match orientation {
        Some(o) if o.swaps_axes() => {
            lcc_meta::upright_regions(regions, drawn_on, o, (photo.1, photo.0));
        }
        _ => {
            lcc_meta::regions_onto_turned_pixels(regions, drawn_on, photo, turn);
        }
    }
}

/// Whether two region boxes are at the same place: half of the smaller one is shared.
fn same_place(a: &lcc_meta::Rect, b: &lcc_meta::Rect) -> bool {
    let shared = a.intersect(b);
    let smaller = a.area().min(b.area());
    !shared.is_empty() && smaller > 0.0 && shared.area() >= smaller * 0.5
}

/// Whether writing photo `p`'s list ([`written_regions`]) over `file`'s would lose a box without a name: the list is
/// written whole, and boxes without a name are not compared, so one another app added or moved is not in the
/// catalog. Each box of the file, put on the photo as a read puts it (`orientation`: the file's own), needs a region
/// of its own kind at the same place; named boxes take theirs first, whatever the name says now.
pub(crate) fn drops_unnamed_boxes(file: &SidecarData, orientation: Option<lcc_meta::Orientation>, p: &Photo) -> bool {
    let Some(mut theirs) = file.regions.clone() else { return false };
    if let Some(drawn_on) = file.regions_drawn_on {
        let turn = file.regions_turn.unwrap_or(lcc_meta::Orientation::Rotate90);
        regions_onto_photo(&mut theirs, drawn_on, orientation.or(file.orientation), turn, (p.width, p.height));
    }
    let unnamed = |r: &lcc_meta::Region| r.name.as_deref().is_none_or(|name| name.trim().is_empty());
    // (a face ignored here is still that face)
    let face = |k: &lcc_meta::RegionKind| matches!(k, lcc_meta::RegionKind::Face | lcc_meta::RegionKind::IgnoredFace);
    theirs.sort_by_key(unnamed);
    let mut ours = written_regions(p);
    theirs.iter().any(|t| {
        let at = ours.iter().position(|o| (o.kind == t.kind || face(&o.kind) && face(&t.kind)) && same_place(&o.rect, &t.rect));
        if let Some(i) = at {
            ours.swap_remove(i);
        }
        at.is_none() && unnamed(t)
    })
}

/// The faces the user ignored here and the unnamed ones Detect Faces found (`before`) that the sidecar's list leaves
/// out, added back to it (`regions`): both are the app's own, and a sidecar another app wrote, or one written before the
/// app wrote faces, doesn't know them (the app doesn't write detections: [`written_regions`]), so reading one must not
/// lose that work and bring an ignored face back to detection (issue #1799). A face the list has a region for at the
/// same place (half of the smaller box shared) is the list's, whatever it says of it.
fn keep_own_faces(regions: &mut Vec<lcc_meta::Region>, before: Vec<lcc_meta::Region>) {
    let kept: Vec<lcc_meta::Region> = before
        .into_iter()
        .filter(|o| o.kind == lcc_meta::RegionKind::IgnoredFace || crate::cmd::face_detect::is_detected(o))
        .filter(|o| !regions.iter().any(|n| same_place(&n.rect, &o.rect)))
        .collect();
    regions.extend(kept);
}

/// A property another app can clear by leaving it out of the sidecar.
struct Clearable {
    stated: fn(&SidecarData) -> bool,
    held: fn(&Photo) -> bool,
    clear: fn(&mut Photo),
}

macro_rules! text {
    ($from:ident, $to:ident) => {
        Clearable { stated: |s| s.$from.is_some(), held: |p| !p.meta.$to.is_empty(), clear: |p| p.meta.$to.clear() }
    };
}

/// Every such property. A property's place here is its bit in [`lcc_catalog::XmpStamp::stated`], stored in catalogs:
/// add at the end only. Not here: what the file itself also states (GPS, capture time, regions, which have their own
/// rules) and the app's own properties.
const CLEARABLE: &[Clearable] = &[
    Clearable { stated: |s| s.rating.is_some(), held: |p| p.rating != 0, clear: |p| p.rating = 0 },
    Clearable { stated: |s| s.label.is_some() || s.label_text.is_some(), held: |p| p.label.is_some(), clear: |p| p.label = None },
    text!(title, title),
    text!(caption, caption),
    text!(copyright, copyright),
    text!(usage_terms, usage_terms),
    text!(copyright_url, copyright_url),
    text!(creator, creator),
    text!(location, location),
    text!(city, city),
    text!(state, state),
    text!(country, country),
    text!(country_code, country_code),
    text!(alt_text, alt_text),
    text!(extended_description, extended_description),
    text!(headline, headline),
    text!(description_writer, description_writer),
    text!(category, category),
    Clearable { stated: |s| s.contact.is_some(), held: |p| !p.meta.contact.is_empty(), clear: |p| p.meta.contact = Default::default() },
    Clearable {
        stated: |s| !s.supplemental_categories.is_empty(),
        held: |p| !p.meta.supplemental_categories.is_empty(),
        clear: |p| p.meta.supplemental_categories.clear(),
    },
    Clearable { stated: |s| !s.subject_code.is_empty(), held: |p| !p.meta.subject_code.is_empty(), clear: |p| p.meta.subject_code.clear() },
    Clearable { stated: |s| s.keywords.is_some(), held: |p| !p.meta.keywords.is_empty(), clear: |p| p.meta.keywords.clear() },
    Clearable {
        stated: |s| s.copyright_marked.is_some(),
        held: |p| p.meta.copyright_status != lcc_catalog::CopyrightStatus::from_marked(None),
        clear: |p| p.meta.copyright_status = lcc_catalog::CopyrightStatus::from_marked(None),
    },
    // not a property of its own: the label was stated by a name the library reads as its colour without being told
    // (Lightroom's in another language), so a photo without a label had it taken off here ([`DEFAULT_LABEL_NAME`])
    Clearable { stated: |s| s.label_text.as_deref().is_some_and(lcc_catalog::is_lightroom_label_name), held: |p| p.label.is_some(), clear: |_| {} },
];

/// The bit of the last entry of [`CLEARABLE`] above.
const DEFAULT_LABEL_NAME: u32 = 1 << 23;

/// The bits of [`CLEARABLE`] that `is` says yes to.
fn clearable_bits(is: impl Fn(&Clearable) -> bool) -> u32 {
    CLEARABLE.iter().zip(0u32..).filter(|(c, _)| is(c)).fold(0, |bits, (_, at)| bits | 1u32.checked_shl(at).unwrap_or(0))
}

/// What a sidecar states of [`CLEARABLE`], and which sidecar file that is ([`lcc_catalog::XmpStamp::stated_in`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Stated {
    pub bits: u32,
    pub file: u32,
}

impl Stated {
    /// What the sidecar at `path`, just written from `p`, states.
    fn written(p: &Photo, path: &Path) -> Stated {
        Stated { bits: stated_by(p), file: lcc_catalog::XmpStamp::sidecar_key(path) }
    }

    /// What `stamp` records.
    fn of_stamp(stamp: Option<lcc_catalog::XmpStamp>) -> Stated {
        stamp.map_or_else(Stated::default, |x| Stated { bits: x.stated, file: x.stated_in })
    }

    /// `stamp` recording this.
    fn on(self, stamp: lcc_catalog::XmpStamp) -> lcc_catalog::XmpStamp {
        lcc_catalog::XmpStamp { stated: self.bits, stated_in: self.file, ..stamp }
    }
}

/// What a sidecar just written from `p` states of [`CLEARABLE`]: what the photo holds.
pub(crate) fn stated_by(p: &Photo) -> u32 {
    clearable_bits(|c| (c.held)(p))
}

impl SidecarData {
    /// What this sidecar states of [`CLEARABLE`].
    pub(crate) fn stated(&self) -> Stated {
        Stated { bits: clearable_bits(|c| (c.stated)(self)), file: self.file }
    }

    /// This data as read from the sidecar file at `path`.
    pub(crate) fn read_from(mut self, path: &Path) -> Self {
        self.file = lcc_catalog::XmpStamp::sidecar_key(path);
        self
    }

    /// This data, read from the photo's own sidecar file, as it applies to a photo last in step with it at `stamp`:
    /// what the sidecar stated then and states no longer is marked cleared. Only for a whole packet: one cut off
    /// states less than its writer meant to.
    pub(crate) fn cleared_since(mut self, stamp: Option<lcc_catalog::XmpStamp>) -> Self {
        let same = stamp.filter(|x| self.file != 0 && x.stated_in == self.file && !self.truncated);
        self.cleared = same.map_or(0, |x| x.stated & !self.stated().bits);
        self
    }
}

/// Apply sidecar data to a photo record (the sidecar wins, except that a capture time embedded in
/// the file is kept). Returns true if develop changed.
pub fn merge_into(p: &mut Photo, sc: &SidecarData, now: &str) -> bool {
    // A capture time the sidecar states wins over a date guessed from the file's modification time, and for a raw
    // over the camera's Exif time too: a raw's sidecar is where another app (Lightroom's Edit Capture Time) puts a
    // corrected time (issue #1589, entry 8). Another image's own embedded time still wins over its sidecar's.
    if let Some(t) = &sc.captured
        && p.captured.as_ref() != Some(t)
        && (p.captured_stated().is_none() || p.kind == lcc_catalog::MediaKind::Raw)
    {
        if p.captured_stated().is_some() {
            log::info!("{}: the sidecar's capture time {t} replaces {}", p.file_name, p.captured.as_deref().unwrap_or_default());
        }
        p.captured = Some(t.clone());
    }
    if let Some(r) = sc.rating {
        p.rating = r;
    }
    if let Some(f) = sc.flag {
        p.flag = f;
    }
    if let Some(a) = sc.analysis {
        // the scores travel; what a scan wrote here (its own flag and rating) is this catalog's record, kept
        let here = p.analysis.and_then(|h| h.quality);
        let quality = a.quality.map(|q| lcc_catalog::QualityScan {
            flag_written: here.and_then(|h| h.flag_written),
            rating_written: here.and_then(|h| h.rating_written),
            ..q
        });
        p.analysis = Some(lcc_catalog::Analysis { group: p.analysis.and_then(|h| h.group), best: p.analysis.is_some_and(|h| h.best), quality, ..a });
    }
    if let Some(l) = sc.label {
        p.label = l;
    }
    for (_, c) in (0u32..).zip(CLEARABLE).filter(|(at, _)| sc.cleared & 1u32.checked_shl(*at).unwrap_or(0) != 0) {
        (c.clear)(p);
    }
    let m = &mut p.meta;
    if let Some(c) = &sc.contact {
        m.contact.clone_from(c);
    }
    for (src, dst) in [
        (&sc.title, &mut m.title),
        (&sc.caption, &mut m.caption),
        (&sc.copyright, &mut m.copyright),
        (&sc.usage_terms, &mut m.usage_terms),
        (&sc.copyright_url, &mut m.copyright_url),
        (&sc.creator, &mut m.creator),
        (&sc.location, &mut m.location),
        (&sc.city, &mut m.city),
        (&sc.state, &mut m.state),
        (&sc.country, &mut m.country),
        (&sc.country_code, &mut m.country_code),
        (&sc.alt_text, &mut m.alt_text),
        (&sc.extended_description, &mut m.extended_description),
        (&sc.headline, &mut m.headline),
        (&sc.description_writer, &mut m.description_writer),
        (&sc.category, &mut m.category),
    ] {
        if let Some(v) = src {
            *dst = v.clone();
        }
    }
    if !sc.supplemental_categories.is_empty() {
        m.supplemental_categories = sc.supplemental_categories.clone();
    }
    if !sc.subject_code.is_empty() {
        m.subject_code = sc.subject_code.clone();
    }
    if let Some(gps) = sc.gps {
        m.gps = Some(gps);
    }
    if let Some(marked) = sc.copyright_marked {
        m.copyright_status = lcc_catalog::CopyrightStatus::from_marked(Some(marked));
    }
    if let Some(k) = &sc.keywords {
        m.keywords = k.clone();
    }
    if let Some(r) = &sc.regions {
        let before = std::mem::replace(&mut m.regions, r.clone());
        if let Some(drawn_on) = sc.regions_drawn_on {
            regions_onto_photo(
                &mut m.regions,
                drawn_on,
                sc.orientation,
                sc.regions_turn.unwrap_or(lcc_meta::Orientation::Rotate90),
                (p.width, p.height),
            );
        }
        keep_own_faces(&mut m.regions, before);
    }
    // a clip's trim and poster, when the photo is a probed clip and the values fit it (bad ones are ignored)
    if let Some(v) = p.video.as_mut() {
        if let Some((t_in, t_out)) = sc.video_trim
            && lcc_catalog::validate_trim(v.duration, t_in, t_out).is_ok()
        {
            (v.trim_in, v.trim_out) = (t_in, t_out);
        }
        if let Some(t) = sc.video_poster
            && lcc_catalog::validate_poster(v.duration, Some(t)).is_ok()
        {
            v.poster_time = Some(t);
        }
    }
    let mut develop = match &sc.develop {
        Some(DevelopPatch::Full(s)) => (**s).clone(),
        // (every key that read takes the sidecar's value, only the unreadable ones stay the photo's; the settings are our
        // own, so no Lightroom frame fitting). A merge that is refused leaves the photo as it is and says so
        Some(DevelopPatch::Readable { kept, dropped }) => match p.develop.merged_readable(kept, dropped) {
            Ok(s) => s,
            Err(e) => {
                log::warn!(
                    "the readable part of a sidecar's develop settings could not be merged ({e}); the photo's develop settings are left as they are"
                );
                (*p.develop).clone()
            }
        },
        Some(DevelopPatch::Partial(v)) => {
            let mut v = v.clone();
            crate::crs::keep_own_lens_correction(&mut v, crate::files::photo_corrects_lens(p));
            if p.width > 0 && p.height > 0 {
                crate::crs_masks::refit_radials(&mut v, crate::crs_masks::DEFAULT_ASPECT, p.width as f64 / p.height as f64);
            }
            let mut out = lcc_develop::apply_partial(&p.develop, &v, 1.0);
            crate::crs::keep_chosen_dcp(&p.develop, &mut out);
            out
        }
        None if sc.plugin_filters.is_some() => (*p.develop).clone(),
        None => return false,
    };
    if let Some(f) = &sc.plugin_filters {
        develop.plugin_filters = f.clone();
    }
    if develop == *p.develop {
        return false;
    }
    p.develop = Arc::new(develop);
    p.edited = Some(now.to_string());
    true
}

/// The photos whose stored quality or culling scores `op` changes (what [`XmpPrefs::write_analysis`] puts in sidecars).
fn analysis_photos(op: &Op, out: &mut Vec<PhotoId>) {
    match op {
        Op::SetAnalysis { id, .. } if !out.contains(id) => out.push(*id),
        Op::Batch { ops } => ops.iter().for_each(|o| analysis_photos(o, out)),
        _ => {}
    }
}

/// A score as a sidecar writes it: one decimal is all the Info panel and the rules read.
fn score_text(v: f32) -> Option<String> {
    v.is_finite().then(|| format!("{}", (v * 10.0).round() / 10.0))
}

/// A photo's quality and culling scores as `lc:` properties (issue #1769). Catalog-only facts stay out: the burst group
/// (a number of this catalog's run) and what a scan wrote onto the photo (its record of its own flag and rating).
fn analysis_to_lc(a: &lcc_catalog::Analysis) -> Vec<(&'static str, String)> {
    let mut out: Vec<(&'static str, Option<String>)> = vec![
        ("sharpness", score_text(a.sharpness)),
        ("clipped", a.clipped.is_finite().then(|| format!("{}", (a.clipped * 1000.0).round() / 1000.0))),
        ("eyesOpen", a.eyes_open.filter(|v| v.is_finite()).map(|v| format!("{}", (v * 1000.0).round() / 1000.0))),
        ("aesthetic", a.aesthetic.and_then(score_text)),
        ("cullScore", a.cull_score.filter(|v| v.is_finite()).map(|v| format!("{}", (v * 1000.0).round() / 1000.0))),
        ("suggestedStars", a.suggested.map(|v| v.min(5).to_string())),
        ("aiAesthetic", a.ai_aesthetic.and_then(score_text)),
    ];
    if let Some(q) = a.quality {
        out.extend([
            ("qualityScore", score_text(q.score)),
            ("qualityVerdict", Some(q.verdict.as_str().to_string())),
            ("qualitySharpness", score_text(q.sharpness)),
            ("qualityNoise", score_text(q.noise)),
            ("qualityExposure", score_text(q.exposure)),
            ("qualityCompression", q.compression.and_then(score_text)),
        ]);
    }
    out.into_iter().filter_map(|(k, v)| v.map(|v| (k, v))).collect()
}

/// The scores [`analysis_to_lc`] wrote, read back from a sidecar's `lc:` properties (`lc` looks one up). Hostile values
/// are clamped to their ranges or dropped; `None` when the sidecar carries no score at all (`lc:sharpness` alone, or
/// `lc:qualityScore`, is enough).
fn analysis_from_lc(lc: &dyn Fn(&str) -> Option<String>) -> Option<lcc_catalog::Analysis> {
    let num = |k: &str, max: f32| lc(k).and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite()).map(|v| v.clamp(0.0, max));
    let quality = num("qualityScore", 100.0).map(|score| {
        let verdict = match lc("qualityVerdict").as_deref().map(str::trim) {
            Some("accepted") => lcc_catalog::QualityVerdict::Accepted,
            Some("rejected") => lcc_catalog::QualityVerdict::Rejected,
            _ => lcc_catalog::QualityVerdict::Pending,
        };
        lcc_catalog::QualityScan {
            sharpness: num("qualitySharpness", 100.0).unwrap_or(0.0),
            noise: num("qualityNoise", 100.0).unwrap_or(0.0),
            exposure: num("qualityExposure", 100.0).unwrap_or(0.0),
            compression: num("qualityCompression", 100.0),
            score,
            verdict,
            flag_written: None,
            rating_written: None,
        }
    });
    let sharpness = num("sharpness", 100.0);
    if sharpness.is_none() && quality.is_none() && lc("aiAesthetic").is_none() {
        return None;
    }
    Some(lcc_catalog::Analysis {
        sharpness: sharpness.or(quality.map(|q| q.sharpness)).unwrap_or(0.0),
        clipped: num("clipped", 1.0).unwrap_or(0.0),
        group: None,
        best: false,
        eyes_open: num("eyesOpen", 1.0),
        aesthetic: lc("aesthetic").and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite()).map(|v| v.clamp(1.0, 10.0)),
        cull_score: num("cullScore", 1.0),
        ai_aesthetic: lc("aiAesthetic").and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite()).map(|v| v.clamp(1.0, 10.0)),
        suggested: lc("suggestedStars").and_then(|v| v.trim().parse::<u8>().ok()).map(|v| v.clamp(1, 5)),
        quality,
    })
}

/// Whether two stated capture times are one moment as far as both say: an offset or a fraction of a second on one side
/// only is no difference, nor is how either is written (`.52` and `.520`, `Z` and `+00:00`).
fn same_capture_time(a: Option<&str>, b: Option<&str>) -> bool {
    if a == b {
        return true;
    }
    let (Some(a), Some(b)) = (a.and_then(lcc_meta::DateTime::parse_iso), b.and_then(lcc_meta::DateTime::parse_iso)) else { return false };
    a.precision == b.precision
        && (a.year, a.month, a.day, a.hour, a.minute, a.second) == (b.year, b.month, b.day, b.hour, b.minute, b.second)
        && (a.millis == 0 || b.millis == 0 || a.millis == b.millis)
        && a.offset_minutes.zip(b.offset_minutes).is_none_or(|(x, y)| x == y)
}

/// Whether the library's capture time says all the sidecar's does: the same moment, with every fraction and offset the
/// sidecar states. What a write puts over it then loses nothing.
fn keeps_capture_time(library: &str, sidecar: &str) -> bool {
    if library == sidecar {
        return true;
    }
    let parse = lcc_meta::DateTime::parse_iso;
    let (Some(a), Some(b)) = (parse(library), parse(sidecar)) else { return false };
    same_capture_time(Some(library), Some(sidecar))
        && (b.millis == 0 || a.millis == b.millis)
        && (b.offset_minutes.is_none() || a.offset_minutes.is_some())
}

/// Whether two regions say the same, to the decimals a sidecar writes a rectangle with.
fn same_region(a: &lcc_meta::Region, b: &lcc_meta::Region) -> bool {
    let (r, s) = (&a.rect, &b.rect);
    a.kind == b.kind
        && a.name == b.name
        && a.description == b.description
        && [r.x0 - s.x0, r.y0 - s.y0, r.x1 - s.x1, r.y1 - s.y1].iter().all(|v| v.abs() < 1.0e-5)
}

/// Whether two region lists say the same, in whatever order.
fn same_regions(a: &[lcc_meta::Region], b: &[lcc_meta::Region]) -> bool {
    let mut left: Vec<&lcc_meta::Region> = b.iter().collect();
    a.len() == b.len() && a.iter().all(|x| left.iter().position(|y| same_region(x, y)).map(|at| left.swap_remove(at)).is_some())
}

/// Whether two states of a photo carry the same values to XMP (what [`Photo::xmp_fingerprint`] covers), with keywords
/// compared as a set: the order a sidecar lists them in is no change.
fn same_xmp_values(a: &Photo, b: &Photo) -> bool {
    fn keywords(p: &Photo) -> Vec<&str> {
        let mut k: Vec<&str> = p.meta.keywords.iter().map(String::as_str).collect();
        k.sort_unstable();
        k.dedup();
        k
    }
    let rest = |p: &Photo| lcc_catalog::Meta { keywords: Vec::new(), ..p.meta.clone() };
    let video = |p: &Photo| p.video.as_ref().map(|v| (v.trim_in, v.trim_out, v.poster_time));
    a.rating == b.rating
        && a.flag == b.flag
        && a.label == b.label
        && same_capture_time(a.captured.as_deref(), b.captured.as_deref())
        && video(a) == video(b)
        && a.develop == b.develop
        && keywords(a) == keywords(b)
        && rest(a) == rest(b)
}

/// The parts of a photo that reading a sidecar ([`merge_into`]) can replace, as one value to compare: the single list that
/// the news check (does the sidecar say something the library doesn't: [`read_changes`]), the staleness guard of a scan
/// ([`crate::sync`]: has the photo changed in what a read would go over) and the read's own ops ([`Session::sidecar_applied`])
/// are all held to. A field `merge_into` learns to carry goes in here, or none of them sees it. The scores are compared as a
/// sidecar writes them ([`analysis_to_lc`]: a decimal for most, three for the 0..1 ones), so the library's own sidecar, which
/// rounds, does not differ from the exact scores it was written from, and no tolerance picked by hand hides a change a sidecar
/// can show; the burst group and what a scan wrote here (this catalog's own) are no part of it. `regions` are left out when
/// asked: the faces and pets found in the background meanwhile are no change of the person's.
#[derive(PartialEq)]
pub(crate) struct Carried<'a> {
    rating: u8,
    flag: Flag,
    label: Option<ColorLabel>,
    captured: &'a Option<String>,
    develop: &'a DevelopSettings,
    meta: lcc_catalog::Meta,
    scores: Option<Vec<(&'static str, String)>>,
    /// A clip's trim in and out, and poster frame.
    video: Option<(f64, Option<f64>, Option<f64>)>,
}

pub(crate) fn carried(p: &Photo, with_regions: bool) -> Carried<'_> {
    let meta = if with_regions { p.meta.clone() } else { lcc_catalog::Meta { regions: Vec::new(), ..p.meta.clone() } };
    Carried {
        rating: p.rating,
        flag: p.flag,
        label: p.label,
        captured: &p.captured,
        develop: &p.develop,
        meta,
        scores: p.analysis.as_ref().map(analysis_to_lc),
        video: p.video.as_ref().map(|v| (v.trim_in, v.trim_out, v.poster_time)),
    }
}

/// Whether a write from `p` over the sidecar `sc` was read from would replace something it states: reading it would
/// change the photo in a property the write owns. Keywords and regions the photo has beyond the sidecar's lose nothing
/// (a write keeps the sidecar's extra keywords, [`Session::adopt_sidecar_keywords`]), and neither does a position or a
/// capture time the photo lacks, which a write leaves as the file has them.
fn write_would_replace(p: &Photo, sc: &SidecarData, now: &str) -> bool {
    // settings from a newer version, or partly unreadable: a write would put only what was read in their place
    if sc.settings_error.is_some() {
        return true;
    }
    // plug-in fields: a save writes the library's in place of the file's
    let held = |plugin: &str, key: &str| p.plugin_fields.get(&format!("{plugin}/{key}")).map(lcc_catalog::rules::plugin_value_text);
    if sc.plugin_fields.iter().any(|(plugin, key, text)| held(plugin, key).as_ref() != Some(text)) {
        return true;
    }
    // a save by a photo with no capture time at all takes the file's out
    if p.captured.is_none() && sc.captured.is_some() {
        return true;
    }
    // a save writes the library's capture time over the file's, whichever a read would keep
    if p.captured_stated().zip(sc.captured.as_deref()).is_some_and(|(ours, theirs)| !keeps_capture_time(ours, theirs)) {
        return true;
    }
    let mut q = p.clone();
    merge_into(&mut q, sc, now);
    q.meta.keywords.clone_from(&p.meta.keywords);
    if p.meta.gps.is_none() {
        q.meta.gps = None;
        q.meta.gps_removed = p.meta.gps_removed;
    }
    // what a sidecar rounds, or another app writes its own way, is no difference
    if p.meta.gps.zip(q.meta.gps).is_some_and(|(a, b)| !another_place(a, b)) {
        q.meta.gps = p.meta.gps;
    }
    // (decided above; a photo with no capture time writes none)
    q.captured.clone_from(&p.captured);
    if sc.regions.as_ref().is_some_and(Vec::is_empty) || same_regions(&p.meta.regions, &q.meta.regions) {
        q.meta.regions.clone_from(&p.meta.regions);
    }
    carried(&q, true) != carried(p, true)
}

/// Whether reading `sc` (resolved against the library's label names) onto `p` would change what the photo carries
/// ([`carried`]), or bring a flat-field map the library lacks: what the news check asks, by the very merge the read makes.
pub(crate) fn read_changes(p: &Photo, sc: &SidecarData, cat: &lcc_catalog::Catalog) -> bool {
    let mut q = p.clone();
    merge_into(&mut q, sc, "");
    carried(&q, true) != carried(p, true) || !sc.vignetting_calibration_ops(cat, "").is_empty()
}

/// One sidecar's file read onto a photo: [`Session::read_sidecar_op_named`].
pub(crate) struct FileRead {
    pub op: Op,
    /// The file the settings came from (a sidecar, or the photo itself for XMP embedded in it).
    pub from: PathBuf,
    /// What the sidecar says that could not be carried over whole, typed and naming the photo.
    pub warnings: Vec<crate::import::ImportWarning>,
    pub fields: Vec<(String, String, String)>,
    /// The sidecar as it was when it was read (before it): `None` when there was no sidecar file (embedded XMP).
    pub stat: Option<SidecarStat>,
    /// What the sidecar states that a later read can find cleared ([`SidecarData::stated`]); 0 for embedded XMP.
    pub stated: Stated,
}

/// What [`Session::sidecar_applied`] makes of a sidecar.
pub(crate) struct Applied {
    pub op: Op,
    /// Reading it changes something the photo carries ([`carried`]).
    pub differs: bool,
}

/// One sidecar read, ready for [`Session::commit_sidecar_reads`].
pub(crate) struct ReadItem {
    pub id: PhotoId,
    pub op: Op,
    pub fields: Vec<(String, String, String)>,
    /// The sidecar's stat from when it was read (see [`FileRead::stat`]).
    pub stat: Option<SidecarStat>,
    /// See [`FileRead::stated`].
    pub stated: Stated,
}

impl Session {
    /// What every read of sidecars into the catalog does, in one place (Read Metadata from File, the folder-wide read,
    /// Synchronize's explicit read): commit the ops as one undo step `label`; record each photo in step with the sidecar
    /// as it was when it was read (not as it is now: one another app saved meanwhile is read at the next sync); leave
    /// those photos' sidecars out of the automatic write that ends the command (it would add our `lc:settings` to one that
    /// had only another app's `crs:` settings, and later reads prefer `lc:settings`, so that app's next edits would be
    /// ignored: issue #934); and hand the plug-in fields back to the plug-ins. Returns how many plug-in values changed.
    pub(crate) fn commit_sidecar_reads(&mut self, label: &str, items: Vec<ReadItem>) -> Result<usize> {
        if items.is_empty() {
            return Ok(0);
        }
        let mut ops = Vec::with_capacity(items.len());
        let mut stats = Vec::with_capacity(items.len());
        let mut fields = Vec::with_capacity(items.len());
        for i in items {
            ops.push(i.op);
            stats.push((i.id, i.stat, i.stated));
            if !i.fields.is_empty() {
                fields.push((i.id, i.fields));
            }
        }
        self.commit(label, Op::Batch { ops })?;
        self.record_xmp_stamps_at(&stats);
        // Only inside a command: its automatic write is what this leaves them out of. Committed outside one (a host
        // driving a synchronize's steps itself) the ops are already logged before the next command starts, which never
        // writes them, so the list would only outlive this read and swallow that command's own write for the same photos.
        if self.depth > 0 {
            self.skip_auto_write_of.extend(stats.iter().map(|(id, ..)| *id));
        }
        Ok(crate::cmd::plugins::restore_fields(self, &fields))
    }
}

impl SidecarData {
    /// The typed warning for this sidecar's `lc:settings` block, when it was not (fully) used ([`SidecarData::settings_error`]):
    /// code [`crate::import::ImportWarningCode::SettingsUnreadable`] naming what was dropped, with no path or photo (the
    /// reader that holds them fills them in). The one producer of it: every reader of a sidecar calls it and puts what it
    /// returns in its own report, in this shape. It also says it in the log, once per call, with `file`, which is made only
    /// when there is something to say. `None` (and `file` unused) when the block read whole or there was none.
    pub fn settings_warning(&self, file: impl FnOnce() -> String) -> Option<crate::import::ImportWarning> {
        self.settings_error.as_ref()?;
        if let Some(m) = self.settings_problem(&file()) {
            log::warn!("{m}");
        }
        Some(crate::import::ImportWarning {
            path: String::new(),
            code: crate::import::ImportWarningCode::SettingsUnreadable,
            profile: None,
            mode: None,
            fields: self.settings_dropped.clone(),
            photo: None,
        })
    }

    /// The plain line for [`Self::settings_warning`]: the file, why its settings block was not (fully) used, and what is used
    /// instead (said from what the reader actually took, not assumed).
    pub fn settings_problem(&self, file: &str) -> Option<String> {
        let why = self.settings_error.as_ref()?;
        // (`Full` is only produced when nothing was dropped, so there is no error to say it for)
        let instead = match &self.develop {
            Some(DevelopPatch::Readable { .. }) => "the keys that could be read are used and the others are left as they are",
            Some(DevelopPatch::Partial(_)) => "only the other adjustment fields the file carries are used",
            Some(DevelopPatch::Full(_)) | None => "the photo's develop settings are left as they are",
        };
        Some(format!("{file}: the saved develop settings can't be read ({why}); {instead}"))
    }

    /// Whether the sidecar says nothing a photo could take (the same as `SidecarData::default()`), not counting what it says
    /// about itself: the unreadable-settings diagnostics. An import drops such a sidecar rather than carry it.
    pub fn is_blank(&self) -> bool {
        if self.develop.is_some() {
            return false;
        }
        let mut bare = self.clone();
        (bare.file, bare.truncated, bare.cut_off) = (0, false, false);
        bare.settings_error = None;
        bare.settings_dropped.clear();
        bare.warnings.retain(|w| w.code != crate::import::ImportWarningCode::SettingsUnreadable);
        bare == SidecarData::default()
    }

    /// The ops that store the flat-field map these settings carried in `cat` (none when it has it already): ahead of
    /// the ops that apply them. The map links to no photo; the catalog finds its reference by the raw's SHA-1.
    pub fn vignetting_calibration_ops(&self, cat: &lcc_catalog::Catalog, now: &str) -> Vec<Op> {
        crate::vignetting_calibration_io::add_ops(cat, &self.vignetting_maps, now)
    }

    /// The patch with the rotation [`SidecarData::turned_to`] adds to `file` (the orientation the photo file states,
    /// which the decode applies): Lightroom writes a photo turned in it as the whole orientation. Only another
    /// editor's settings take it; the app's own (`lc:settings`) carry their rotation already.
    pub fn turn_from(mut self, file: Option<lcc_meta::Orientation>) -> Self {
        if let (Some(to), Some(DevelopPatch::Partial(v))) = (self.turned_to, self.develop.as_mut())
            && let Some(o) = v.as_object_mut()
            && let Ok(turn) = serde_json::to_value(file.unwrap_or_default().inverse().then(to))
        {
            o.insert("orientation".into(), turn);
        }
        self
    }

    /// The patch with a Lightroom crop, spots and mask shapes put in the app's frame: `crs:CropLeft` … `CropBottom` are two opposite corners
    /// of the straightened crop on the stored image, before its orientation (the sidecar's whole orientation, else
    /// the file's) and the straighten turn, as in a Lightroom catalog
    /// ([`crate::lightroom_catalog::catalog_crop`]). `upright` is the photo's size turned by the file's orientation.
    /// Only another editor's settings take it; the app's own (`lc:settings`) are in its frame already.
    pub fn crop_from(mut self, file: Option<lcc_meta::Orientation>, upright: (u32, u32)) -> Self {
        let file = file.unwrap_or_default();
        let (w, h) = if file.swaps_axes() { (upright.1, upright.0) } else { upright };
        if let Some(DevelopPatch::Partial(v)) = self.develop.as_mut()
            && w > 0
            && h > 0
        {
            let o = self.turned_to.unwrap_or(file);
            orient_lightroom_patch(v, o, f64::from(w) / f64::from(h), f64::from(upright.0) / f64::from(upright.1));
        }
        self
    }
}

/// Put a Lightroom patch's crop, spots and mask shapes (on the stored image, of aspect `stored`) in the app's frame
/// for orientation `o`. `photo_aspect` is the photo record's width / height: [`merge_into`] refits radials from
/// [`crate::crs_masks::DEFAULT_ASPECT`] to it, so they are left in those terms, fitted to the turned image once it has.
pub(crate) fn orient_lightroom_patch(v: &mut Value, o: lcc_meta::Orientation, stored: f64, photo_aspect: f64) {
    if !(stored.is_finite() && stored > 0.0) {
        return;
    }
    crate::lightroom_catalog::catalog_crop(v, o, stored);
    if o != lcc_meta::Orientation::Normal {
        use crate::crs_masks::{DEFAULT_ASPECT, orient_geometry, refit_radials};
        refit_radials(v, DEFAULT_ASPECT, stored);
        orient_geometry(v, o, stored);
        if photo_aspect.is_finite() && photo_aspect > 0.0 {
            refit_radials(v, photo_aspect, DEFAULT_ASPECT);
        }
    }
}

impl SidecarData {
    /// Read the label through the catalog's label names: other editors write the label's name
    /// (a custom set's "To Do" as well as "Red"). A name the library doesn't know ("To Print", Lightroom's
    /// "Approved") changes nothing: the photo keeps its label, and a save leaves the name in the file
    /// ([`Packets::keeps_label`], issue #1589, entry 3).
    pub fn resolve_label(mut self, cat: &lcc_catalog::Catalog) -> Self {
        if let Some(t) = &self.label_text {
            self.label = if t.is_empty() { Some(None) } else { cat.label_from_file(t).map(Some) };
        }
        self
    }

    /// Take the orientation of the photo file at `original` (the app shows the photo turned by it, and the packet
    /// may not repeat it) when the regions need it: they were drawn on a stated size ([`SidecarData::regions_drawn_on`]).
    /// Only then is the file read ([`file_orientation`]).
    pub fn with_file_orientation(self, original: &str) -> Self {
        if self.regions_drawn_on.is_none() {
            return self;
        }
        SidecarData { orientation: file_orientation(original).or(self.orientation), ..self }
    }

    /// The sidecar as it applies to photo `p` (file `original`), for every reader of one: the import's frame. A
    /// sidecar with regions takes the file's orientation ([`SidecarData::with_file_orientation`]); another editor's develop
    /// settings (`crs:`) are turned by what the sidecar's orientation adds to the file's and put in the app's frame
    /// ([`SidecarData::turn_from`], [`SidecarData::crop_from`]: `crs:CropLeft`…`CropBottom` are corners of the straightened
    /// crop on the stored image, not an upright box), as the import puts them, so a sidecar read after the import lands as
    /// it did then. The file is looked at only when one of those needs it.
    pub fn for_photo(self, p: &Photo, original: &str) -> Self {
        if self.regions_drawn_on.is_none() && !matches!(self.develop, Some(DevelopPatch::Partial(_))) {
            return self;
        }
        let file = file_orientation(original);
        let sc = self.turn_from(file).crop_from(file, (p.width, p.height));
        SidecarData { orientation: file.or(sc.orientation), ..sc }
    }

    /// The sidecar in the frame an import puts it in, for a file probed as `info`: the file's orientation, and another
    /// editor's turn and crop put in the app's frame ([`SidecarData::turn_from`], [`SidecarData::crop_from`]).
    pub(crate) fn in_frame_of(self, info: &crate::media::ProbeInfo) -> Self {
        SidecarData {
            orientation: info.orientation.or(self.orientation),
            ..self.turn_from(info.orientation).crop_from(info.orientation, (info.width, info.height))
        }
    }

    /// What reading this sidecar onto photo `id` (file `original`) could not carry over whole: its own warnings and the
    /// unreadable-settings one ([`SidecarData::settings_warning`]; `file` names the sidecar for the log), each typed as an
    /// import's are, with `path` the photo's file and `photo` its id. The one list every reader reports.
    pub fn read_warnings(&self, id: PhotoId, original: &str, file: impl FnOnce() -> String) -> Vec<crate::import::ImportWarning> {
        let mut out = self.warnings.clone();
        out.extend(self.settings_warning(file));
        for w in &mut out {
            w.path = original.to_string();
            w.photo = Some(id.0);
        }
        out
    }
}

/// The orientation the photo file at `path` states, as [`lcc_meta::extract`] reads it from the whole file (the
/// import's): Exif's, else XMP's. A file shorter than [`ORIENTATION_SPAN`] is read whole. Most others state it in the
/// Exif of their first [`ORIENTATION_SPAN`]; when that part doesn't, the Exif may come later ([`late_orientation`]).
/// A WebP's chunks are always walked, since its last EXIF chunk is the one that counts ([`webp_orientation`]).
fn file_orientation(path: &str) -> Option<lcc_meta::Orientation> {
    // (a FIFO or a device named like a photo is not opened)
    let (mut file, _) = lcc_readcap::open_read(Path::new(path), lcc_readcap::Follow::Links).ok()?;
    let mut head = Vec::new();
    (&mut file).take(ORIENTATION_SPAN).read_to_end(&mut head).ok()?;
    if (head.len() as u64) < ORIENTATION_SPAN {
        return lcc_meta::extract(&head).orientation;
    }
    if head.get(..4) == Some(b"RIFF") && head.get(8..12) == Some(b"WEBP") {
        return webp_orientation(&mut file);
    }
    if let Some(o) = exif_orientation(&head) {
        return Some(o);
    }
    late_orientation(&mut file, &head).or_else(|| lcc_meta::extract(&head).orientation)
}

/// The orientation the Exif in `bytes` (a file, or the start of one) states, leaving out a separate XMP packet (the
/// one the Exif holds in tag 700 counts, as in [`lcc_meta::read_exif`]).
fn exif_orientation(bytes: &[u8]) -> Option<lcc_meta::Orientation> {
    lcc_meta::embedded(bytes).exif.as_deref().map(lcc_meta::read_exif).and_then(|m| m.orientation)
}

/// The orientation of a JPEG or TIFF whose `head` has no Exif stating it, found by the file's structure without reading
/// its image data (a JPEG's Exif can follow other long segments, and many TIFF writers put the first IFD after the
/// strips). As the import does, a JPEG takes its first Exif segment, else its first XMP segment.
fn late_orientation(file: &mut (impl Read + Seek), head: &[u8]) -> Option<lcc_meta::Orientation> {
    let len = file.seek(SeekFrom::End(0)).ok()?;
    file.rewind().ok()?;
    match head.get(..4)? {
        [0xff, 0xd8, ..] => {
            let (mut exif_seen, mut xmp) = (false, None);
            let exif = read_jpeg_app1(file, JPEG_XMP_HEADER_SPAN, JPEG_XMP_HEADER_STEPS, |segment| {
                let embedded = lcc_meta::embedded(segment);
                if let Some(exif) = embedded.exif
                    && !exif_seen
                {
                    // the first Exif segment ends the walk if it states one; later ones don't count
                    exif_seen = true;
                    return lcc_meta::read_exif(&exif).orientation;
                }
                if xmp.is_none() {
                    xmp = embedded.xmp.map(|x| lcc_meta::parse_xmp(&x).ok().and_then(|x| x.metadata.orientation));
                }
                None
            });
            exif.or(xmp.flatten())
        }
        b"II*\0" | b"MM\0*" => tiff_orientation(file, 0, len),
        _ => None,
    }
}

/// A WebP's orientation as the import takes it: from its last `EXIF` chunk, else its last `XMP ` chunk, in whichever
/// order they come. The chunk headers are walked from the start of `file` (at most [`WEBP_CHUNK_STEPS`], ending at a
/// chunk that runs past the end of the file); then only the first IFD of the EXIF chunk is read, whatever its size
/// ([`tiff_orientation`]), and the XMP chunk if it is at most [`ORIENTATION_SPAN`].
fn webp_orientation(file: &mut (impl Read + Seek)) -> Option<lcc_meta::Orientation> {
    let len = file.seek(SeekFrom::End(0)).ok()?;
    let (mut exif, mut xmp) = (None, None);
    let mut at = 12u64;
    for _ in 0..WEBP_CHUNK_STEPS {
        let mut header = [0; 8];
        if file.seek(SeekFrom::Start(at)).is_err() || file.read_exact(&mut header).is_err() {
            break;
        }
        let [a, b, c, d, s0, s1, s2, s3] = header;
        let size = u64::from(u32::from_le_bytes([s0, s1, s2, s3]));
        let Some(end) = at.checked_add(8 + size).filter(|&end| end <= len) else { break };
        match &[a, b, c, d] {
            b"EXIF" => exif = Some((at + 8, end)),
            b"XMP " => xmp = Some((at + 8, size)),
            _ => {}
        }
        // chunks are padded to an even size
        at = end + (size & 1);
    }
    if let Some((start, end)) = exif {
        // the TIFF stream, after an `Exif\0\0` if the chunk starts with one (as `strip_exif_header` takes it)
        let mut prefix = [0; 5];
        file.seek(SeekFrom::Start(start)).ok()?;
        let prefixed = start + 6 <= end && file.read_exact(&mut prefix).is_ok() && &prefix == b"Exif\0";
        if let Some(o) = tiff_orientation(file, if prefixed { start + 6 } else { start }, end) {
            return Some(o);
        }
    }
    let (start, size) = xmp?;
    xmp_orientation(file, start, size)
}

/// How many chunks [`webp_orientation`] passes over (an animated WebP has one per frame).
const WEBP_CHUNK_STEPS: usize = 4096;

/// The orientation the TIFF stream from `start` to `end` in `file` states in its first IFD (a TIFF file, or the Exif
/// block of a WebP's EXIF chunk; its offsets count from `start`, and nothing past `end` is read). Only the IFD's 12-byte
/// entries are read (at most 65535 of them, under 1 MiB): its orientation tag, else (as [`lcc_meta::read_exif`]
/// does) the XMP packet its tag 700 holds, read if it is at most [`ORIENTATION_SPAN`].
fn tiff_orientation(file: &mut (impl Read + Seek), start: u64, end: u64) -> Option<lcc_meta::Orientation> {
    // where the `len` bytes at `offset` in the stream are in the file, when all of them are in the stream
    let within = |offset: u32, len: u64| {
        let at = start.checked_add(u64::from(offset))?;
        (at.checked_add(len)? <= end).then_some(at)
    };
    file.seek(SeekFrom::Start(within(0, 8)?)).ok()?;
    let mut header = [0; 8];
    file.read_exact(&mut header).ok()?;
    let [b0, b1, b2, b3, i0, i1, i2, i3] = header;
    let le = match &[b0, b1, b2, b3] {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let u16_of = |b: [u8; 2]| if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) };
    let u32_of = |b: [u8; 4]| if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) };
    let ifd = u32_of([i0, i1, i2, i3]);
    file.seek(SeekFrom::Start(within(ifd, 2)?)).ok()?;
    let mut count = [0; 2];
    file.read_exact(&mut count).ok()?;
    let count = u16_of(count);
    within(ifd, 2 + 12 * u64::from(count))?;
    let mut entries = vec![0; usize::from(count) * 12];
    file.read_exact(&mut entries).ok()?;
    let mut xmp = None;
    for &[t0, t1, y0, y1, c0, c1, c2, c3, v0, v1, v2, v3] in entries.as_chunks::<12>().0 {
        let (tag, kind, count) = (u16_of([t0, t1]), u16_of([y0, y1]), u32_of([c0, c1, c2, c3]));
        match (tag, kind) {
            // exactly one SHORT (with more, the field also holds a second value, or an offset to them all)
            (274, 3) if count == 1 => {
                let v = u16_of([v0, v1]);
                if (1..=8).contains(&v) {
                    return Some(lcc_meta::Orientation::from_exif(v));
                }
            }
            // BYTE or UNDEFINED, at an offset (a packet longer than the field's four bytes)
            (700, 1 | 7) if count > 4 => xmp = Some((u32_of([v0, v1, v2, v3]), u64::from(count))),
            _ => {}
        }
    }
    let (offset, len) = xmp?;
    xmp_orientation(file, within(offset, len)?, len)
}

/// The orientation the XMP packet of `len` bytes at `at` in `file` states, read if it is at most [`ORIENTATION_SPAN`].
fn xmp_orientation(file: &mut (impl Read + Seek), at: u64, len: u64) -> Option<lcc_meta::Orientation> {
    if len > ORIENTATION_SPAN {
        return None;
    }
    file.seek(SeekFrom::Start(at)).ok()?;
    let mut packet = Vec::new();
    (&mut *file).take(len).read_to_end(&mut packet).ok()?;
    lcc_meta::parse_xmp(&String::from_utf8_lossy(&packet)).ok()?.metadata.orientation
}

/// How much of a photo file [`file_orientation`] reads first.
const ORIENTATION_SPAN: u64 = 1 << 20;

/// The sidecar packet for a photo; the colour label is written by its name in `cat` (custom
/// label names included, as other editors do).
pub fn sidecar_packet(p: &Photo, cat: &lcc_catalog::Catalog) -> String {
    sidecar_packet_with(p, cat, false)
}

/// [`sidecar_packet`], without any location (GPS, sublocation, city, state, country) when
/// `remove_location` is set (an export with "Remove location info").
pub fn sidecar_packet_with(p: &Photo, cat: &lcc_catalog::Catalog, remove_location: bool) -> String {
    packet(p, cat, remove_location, true, None, false)
}

/// The packet an export writes beside an Original (its `.xmp`) or into a raw DNG: the photo's
/// edits (develop settings, video trim, pixel filters) always, and its metadata as the export's
/// choices say, as a rendered file gets it (FX-137): the Metadata choice (`o.metadata`), the
/// keywords' "include on export" options ([`lcc_catalog::Catalog::export_keywords`]) and Remove
/// Location. Under All the rest of a sidecar goes too (rating, label, flag, plug-in fields);
/// under the copyright choices only those fields; under None none.
pub fn export_packet(p: &Photo, cat: &lcc_catalog::Catalog, o: &crate::export::ExportOptions) -> String {
    packet(p, cat, crate::export::removes_location(p, cat, o), true, Some(o), false)
}

/// The photo's own metadata as its sidecar states it.
fn sidecar_record(p: &Photo, cat: &lcc_catalog::Catalog, remove_location: bool, gps: bool) -> lcc_meta::Metadata {
    let nz = |s: &str| (!s.trim().is_empty()).then(|| s.to_string());
    // Names in `dc:subject`, paths in `lr:hierarchicalSubject` (`keywords::to_file`)
    let keywords = lcc_catalog::keywords::to_file(&p.meta.keywords);
    let mut meta = lcc_meta::Metadata {
        software: Some(lcc_brand::DISPLAY_NAME.into()),
        title: nz(&p.meta.title),
        headline: nz(&p.meta.headline),
        caption: nz(&p.meta.caption),
        description_writer: nz(&p.meta.description_writer),
        category: nz(&p.meta.category),
        supplemental_categories: p.meta.supplemental_categories.clone(),
        subject_code: p.meta.subject_code.clone(),
        alt_text: nz(&p.meta.alt_text),
        extended_description: nz(&p.meta.extended_description),
        copyright: nz(&p.meta.copyright),
        copyright_marked: p.meta.copyright_status.marked(),
        usage_terms: nz(&p.meta.usage_terms),
        copyright_url: nz(&p.meta.copyright_url),
        artist: nz(&p.meta.creator),
        contact: p.meta.contact.clone(),
        keywords: keywords.flat,
        hierarchical_keywords: keywords.hierarchical,
        // a reject as other apps write and read it (Lightroom's -1), its stars kept in `lc:rating` (issue #1589,
        // entry 2)
        rating: Some(if p.flag == Flag::Reject { -1 } else { file_rating(p.rating) }),
        label: p.label.map(|l| cat.label_name(l)),
        // (never the file's modification time standing in for a capture time nobody stated)
        capture_time: p.captured_stated().and_then(lcc_meta::DateTime::parse_iso),
        ..Default::default()
    };
    // the location fields as every writer takes them; the position only where the caller wants one
    p.meta.write_location(&mut meta);
    if !gps {
        meta.gps = None;
    }
    if remove_location {
        // the one definition of a location, shared with the rendered export and the Original check (FX-138)
        meta.clear_location();
    }
    meta
}

/// The metadata an export under `o` puts beside an Original or into a raw DNG: what a rendered file gets
/// ([`crate::export::export_metadata`], the one reading of the Metadata choice, keywords and Remove Location), without
/// what is the file's own (the camera's facts, the orientation of its pixels), plus, under All, the rating (an export
/// states the stars, also none) and the colour label.
fn export_record(p: &Photo, cat: &lcc_catalog::Catalog, o: &crate::export::ExportOptions) -> lcc_meta::Metadata {
    use crate::export::{ExportOptions, MetadataPolicy};
    let without_camera = match o.metadata {
        MetadataPolicy::All => &ExportOptions { metadata: MetadataPolicy::AllExceptCamera, ..o.clone() },
        _ => o,
    };
    let mut meta = crate::export::export_metadata(p, cat, without_camera)
        .unwrap_or_else(|| lcc_meta::Metadata { software: Some(lcc_brand::DISPLAY_NAME.into()), ..Default::default() });
    meta.orientation = None;
    if matches!(o.metadata, MetadataPolicy::All | MetadataPolicy::AllExceptCamera) {
        meta.rating = Some(file_rating(p.rating));
        meta.label = p.label.map(|l| cat.label_name(l));
    }
    meta
}

/// [`sidecar_packet_with`]; the GPS position is left out unless `gps` is set. With `export`, the
/// metadata follows that export's choices ([`export_packet`]).
fn packet(
    p: &Photo,
    cat: &lcc_catalog::Catalog,
    remove_location: bool,
    gps: bool,
    export: Option<&crate::export::ExportOptions>,
    analysis: bool,
) -> String {
    use crate::export::MetadataPolicy;
    if let Some(o) = export.filter(|o| o.metadata == MetadataPolicy::Custom) {
        return custom_packet(p, cat, o);
    }
    let meta = match export {
        None => sidecar_record(p, cat, remove_location, gps),
        Some(o) => export_record(p, cat, o),
    };
    // an export's Metadata choice: under All the rest of a sidecar goes too
    let all = matches!(export.map_or(MetadataPolicy::All, |o| o.metadata), MetadataPolicy::All | MetadataPolicy::AllExceptCamera);
    let (settings, filters) = develop_parts(p, cat);
    let flag = match p.flag {
        Flag::None => "none",
        Flag::Pick => "pick",
        Flag::Reject => "reject",
    };
    let stars = file_rating(p.rating).to_string();
    let mut lc: Vec<(&str, &str)> = settings.as_deref().map(|j| ("settings", j)).into_iter().collect();
    if all {
        lc.push(("flag", flag));
        if p.flag == Flag::Reject && export.is_none() {
            lc.push(("rating", stars.as_str()));
        }
    }
    if all && !remove_location && !p.meta.location.trim().is_empty() {
        lc.push(("location", p.meta.location.as_str()));
    }
    // quality and culling scores, when the library asks for them (sidecars only: an export never carries them)
    let scores = match (analysis, export, p.analysis) {
        (true, None, Some(a)) => analysis_to_lc(&a),
        _ => Vec::new(),
    };
    lc.extend(scores.iter().map(|(k, v)| (*k, v.as_str())));
    // plug-in custom metadata fields, under their own namespace (metadata: under All only)
    let fields: Vec<(String, String, String)> = p
        .plugin_fields
        .iter()
        .filter(|_| all)
        .filter_map(|(k, v)| k.split_once('/').map(|(plugin, key)| (plugin.to_string(), key.to_string(), lcc_catalog::rules::plugin_value_text(v))))
        .collect();
    let fields: Vec<(&str, &str, &str)> = fields.iter().map(|(a, b, c)| (a.as_str(), b.as_str(), c.as_str())).collect();
    // a video clip's trim and poster, in the fork's video namespace
    let mut video: Vec<(&str, String)> = Vec::new();
    if let Some(v) = &p.video {
        video.push(("trimIn", v.trim_in.to_string()));
        if let Some(o) = v.trim_out {
            video.push(("trimOut", o.to_string()));
        }
        if let Some(t) = v.poster_time {
            video.push(("posterTime", t.to_string()));
        }
    }
    let video: Vec<(&str, &str)> = video.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let x = lcc_meta::write_xmp_filters(&meta, &lc, &fields, &video, &filters);
    // the photo's regions (named and ignored faces too) go in its sidecar, so they outlive the catalog (issue #1799);
    // an export writes no people
    match export {
        None => with_regions(x, p),
        Some(_) => x,
    }
}

/// The develop settings of a packet (`lc:settings`, `None` when they can't be written as JSON) and its pixel-filter
/// stack.
fn develop_parts(p: &Photo, cat: &lcc_catalog::Catalog) -> (Option<String>, Vec<lcc_meta::XmpPluginFilter>) {
    // the pixel-filter stack goes in its own namespace, not in `lc:settings`
    let filters: Vec<lcc_meta::XmpPluginFilter> = p.develop.plugin_filters.iter().map(crate::cmd::plugin_filters::to_xmp).collect();
    // (a lens picked from the lens database goes with the settings as `optics.lens`, issue #307)
    // (`None`: the settings can't be written as JSON, so the packet carries no `lc:settings` rather than an empty one)
    let settings = if filters.is_empty() {
        settings_json(&*p.develop)
    } else {
        let mut d = (*p.develop).clone();
        d.plugin_filters.clear();
        settings_json(&d)
    };
    // portable: the flat-field map goes with the settings (another catalog reads it back); settings without one are
    // written exactly as before
    let settings = match (settings, p.develop.optics.vignetting_calibration.as_ref().and_then(|id| cat.vignetting_map(id))) {
        (Some(settings), Some(r)) => {
            let mut v: Value = serde_json::from_str(&settings).unwrap_or(Value::Null);
            lcc_develop::embed_portable(&mut v, |_| Some(r.map.clone()));
            Some(serde_json::to_string(&v).unwrap_or(settings))
        }
        (settings, _) => settings,
    };
    (settings, filters)
}

/// The packet of a DNG export under a custom metadata selection (an Original refuses one): the ticked groups of
/// [`crate::export::custom_metadata`], with the rating group the colour label and pick flag, with the place names the
/// library's location, the develop settings only when ticked; the app's name only with the software group, and no
/// packet at all (empty) when nothing is left.
fn custom_packet(p: &Photo, cat: &lcc_catalog::Catalog, o: &crate::export::ExportOptions) -> String {
    use crate::export::MetadataGroup as G;
    let has = |g: G| o.metadata_fields.has(g);
    let mut meta = crate::export::custom_metadata(p, cat, o);
    if has(G::Rating) {
        meta.label = p.label.map(|l| cat.label_name(l));
    }
    let (settings, filters) = if has(G::DevelopSettings) { develop_parts(p, cat) } else { (None, Vec::new()) };
    let flag = match p.flag {
        Flag::None => "none",
        Flag::Pick => "pick",
        Flag::Reject => "reject",
    };
    let mut lc: Vec<(&str, &str)> = settings.as_deref().map(|j| ("settings", j)).into_iter().collect();
    if has(G::Rating) {
        lc.push(("flag", flag));
    }
    if has(G::PlaceNames) && !crate::export::removes_location(p, cat, o) && !p.meta.location.trim().is_empty() {
        lc.push(("location", p.meta.location.as_str()));
    }
    if meta == lcc_meta::Metadata::default() && lc.is_empty() && filters.is_empty() {
        return String::new();
    }
    match o.names_the_app() {
        true => lcc_meta::write_xmp_filters(&meta, &lc, &[], &[], &filters),
        false => lcc_meta::write_xmp_anonymous(&meta, &lc, &filters),
    }
}

/// `packet` with the photo's regions (`mwg-rs:Regions`) at the end of its description; unchanged when there are none.
pub(crate) fn with_regions(packet: String, p: &Photo) -> String {
    let Some(el) = lcc_meta::regions_element(&written_regions(p), Some((p.width, p.height))) else { return packet };
    match packet.rfind("  </rdf:Description>") {
        Some(at) => {
            let mut out = packet;
            out.insert_str(at, &el);
            out
        }
        // the writer's layout changed under this splice: say so, rather than quietly writing a sidecar without its faces
        None => {
            log::warn!("the sidecar packet has no place for its regions (no closing rdf:Description at the expected indent); they were not written");
            packet
        }
    }
}

/// The regions a sidecar gets: all of the photo's but the unnamed faces Detect Faces found, which it finds again and
/// which would otherwise put a box in the sidecar of every photo with a face; named and ignored faces, boxes drawn by
/// hand or read from a file, pets and focus areas all go.
pub(crate) fn written_regions(p: &Photo) -> Vec<lcc_meta::Region> {
    p.meta.regions.iter().filter(|r| !crate::cmd::face_detect::is_detected(r)).cloned().collect()
}

/// Whether the photo's regions differ from those `old` (a sidecar's packet) states: only then does a save write
/// `mwg-rs:Regions`, so another app's list that says the same (its extensions and rotations included) stays byte for
/// byte. A packet without the property and a photo without regions agree.
fn regions_differ(old: &str, p: &Photo) -> bool {
    let Ok(d) = lcc_meta::parse_xmp(old.strip_prefix('\u{feff}').unwrap_or(old)) else { return true };
    let ours = written_regions(p);
    if !d.values.contains_key("mwg-rs:Regions") {
        return !ours.is_empty();
    }
    // the list as a read puts it on the photo ([`merge_into`]): one drawn on the pixels as stored is turned upright
    let mut theirs = d.metadata.regions.clone();
    if let Some(drawn_on) = d.regions_drawn_on() {
        regions_onto_photo(&mut theirs, drawn_on, d.metadata.orientation, d.regions_turn(), (p.width, p.height));
    }
    !same_regions(&theirs, &ours)
}

/// `settings` as the JSON a sidecar's `lc:settings` carries. A value that can't be serialised (a map keyed by
/// something other than a string, a failing `Serialize`) is logged and left out, not written as an empty string that
/// reads back as "no settings" without a word.
fn settings_json<T: Serialize + ?Sized>(settings: &T) -> Option<String> {
    serde_json::to_string(settings).map_err(|e| log::warn!("the develop settings can't be written to the sidecar ({e}); it carries none")).ok()
}

/// A photo's star rating as a file stores it: 0 to 5 (a larger stored value is five, as the reader's `clamp(0, 5)`
/// takes it; a bare `as i8` made 128 and up negative, which the reader takes for Reject). The one place that
/// narrows a rating for a sidecar or an export.
pub(crate) fn file_rating(rating: u8) -> i8 {
    i8::try_from(rating.min(5)).unwrap_or(5)
}

/// The properties the app writes and owns in a sidecar: replaced on every save (removed when
/// The app has no value, so clearing a field clears it in the file too). All of them are read
/// back on import and by Read Metadata from File.
pub const OWNED: &[&str] = &[
    "xmp:Rating",
    "xmp:Label",
    "dc:title",
    "dc:description",
    "dc:rights",
    "dc:creator",
    "dc:subject",
    "lr:hierarchicalSubject",
    "Iptc4xmpCore:Location",
    "Iptc4xmpCore:AltTextAccessibility",
    "Iptc4xmpCore:ExtDescrAccessibility",
    "photoshop:City",
    "photoshop:State",
    "photoshop:Country",
    "xmpRights:Marked",
    "xmpRights:UsageTerms",
    "xmpRights:WebStatement",
    "photoshop:AuthorsPosition",
    "Iptc4xmpCore:CreatorContactInfo",
    // the IPTC fields the app edits beyond the core ones (photo.setMeta, metadata presets): without them here an edit
    // reached only a new sidecar, and the next read put the old value back
    "photoshop:Headline",
    "photoshop:CaptionWriter",
    "photoshop:Category",
    "photoshop:SupplementalCategories",
    "Iptc4xmpCore:SubjectCode",
    "Iptc4xmpCore:CountryCode",
    "lc:*",
    "lcvid:*",
    "lcpx:*",
    // plug-in custom metadata fields (`lcc_meta::plugin_fields_ns`): the app writes them all, so a save replaces them
    "lcpf:*",
];

/// The photo's regions (faces named and ignored, pets, focus): owned, but replaced only when the photo's differ from
/// the sidecar's ([`regions_differ`]), so a list another app wrote that says the same is kept as it wrote it.
pub const REGIONS: &str = "mwg-rs:Regions";

/// Properties replaced only when the app has a value (capture time, GPS): otherwise the
/// sidecar's own value stays. Anything else the app
/// writes (`xmp:CreatorTool`) goes only into new sidecars.
pub const OWNED_IF_STATED: &[&str] = &["exif:DateTimeOriginal", "photoshop:DateCreated", "exif:GPSLatitude", "exif:GPSLongitude"];

/// The app's side of a merge into an XMP packet another writer produced: the photo (whose capture time and cleared
/// position decide the rules) and its fresh packets. Update DNG Metadata and Immich sidecar sync merge through it, so
/// they follow the same rules as a sidecar save ([`merge_save`]): a year-only capture time removes the file's older
/// full `exif:DateTimeOriginal`, and a position cleared here removes the GPS tags still stating it (FX-13).
#[derive(Clone, Debug)]
pub(crate) struct SavePacket {
    pub(crate) photo: Arc<Photo>,
    pub(crate) packets: Packets,
}

impl SavePacket {
    pub(crate) fn of(p: &Arc<Photo>, cat: &lcc_catalog::Catalog) -> SavePacket {
        SavePacket { photo: p.clone(), packets: Packets::of(p, cat) }
    }

    /// The packet to write over `existing`: the app's properties ([`OWNED`], [`OWNED_IF_STATED`] and the photo's own
    /// rules) replace theirs, everything else — another editor's `crs:` settings, history, unknown namespaces — is
    /// kept. An empty `existing` takes the whole fresh packet; an unreadable one is an error, never a silent
    /// replacement (the caller leaves the other side as it is).
    pub(crate) fn merge_into(&self, existing: &str) -> std::result::Result<String, String> {
        if existing.trim().is_empty() {
            return Ok(self.packets.with_gps.clone());
        }
        merge_save(existing, &self.photo, &self.packets).map_err(|e| e.to_string())
    }

    /// `fresh` as both packets of a photo with a full capture time and no position cleared: only the always-owned
    /// rules apply.
    #[cfg(test)]
    pub(crate) fn plain(fresh: &str) -> SavePacket {
        let photo =
            Photo::new(lcc_catalog::PhotoId(1), lcc_catalog::Source::File { path: "/x/a.jpg".into() }, "a.jpg", "JPEG", 1, 1, "2026-01-01T00:00:00");
        SavePacket { photo: Arc::new(photo), packets: Packets::plain(fresh.into(), fresh.into()) }
    }
}

/// The one set of rules for writing photo `p`'s packets over a packet another writer made (`old`): the app's
/// properties replace theirs; a position the sidecar already states the same stays in its own form, and one cleared
/// here goes ([`GpsOnSave`]); a capture time of a year or a month alone is stated in `photoshop:DateCreated` only, so
/// an `exif:DateTimeOriginal` already there (an earlier full time) is removed rather than left to outrank it on the
/// next read. Sidecar saves, Update DNG Metadata and Immich sidecar sync all merge through this.
fn merge_save(old: &str, p: &Photo, packets: &Packets) -> std::result::Result<String, lcc_meta::XmpError> {
    let gps = GpsOnSave::of(p, old);
    let partial_capture = p.captured.as_deref().and_then(lcc_catalog::dates::partial_capture).is_some();
    let owned: Vec<&str> = OWNED
        .iter()
        .chain(gps.owned_tags())
        .copied()
        .chain(partial_capture.then_some("exif:DateTimeOriginal"))
        // a capture time cleared here goes from the file too, or the next read would put it back (#1589, entry 8)
        .chain(p.captured.is_none().then_some(["exif:DateTimeOriginal", "photoshop:DateCreated"]).into_iter().flatten())
        .chain(regions_differ(old, p).then_some(REGIONS))
        .filter(|tag| *tag != "xmp:Label" || !keeps_foreign_label(old, p, packets))
        .collect();
    let rules = lcc_meta::MergeRules { owned: &owned, owned_if_present: OWNED_IF_STATED };
    let fresh = if gps.write() { &packets.with_gps } else { &packets.without_gps };
    lcc_meta::merge_xmp(old, fresh, rules)
}

/// Whether the sidecar's label name stays in a save: a name the library doesn't know under a photo without a label, or
/// Lightroom's name in another language for the colour the photo has.
fn keeps_foreign_label(old: &str, p: &Photo, packets: &Packets) -> bool {
    let Some(keeps) = &packets.keeps_label else { return false };
    lcc_meta::parse_xmp(old).ok().and_then(|d| d.metadata.label).is_some_and(|l| !l.trim().is_empty() && keeps(&l, p.label))
}

#[cfg(test)]
thread_local! {
    /// Test seam: what runs, once and on this thread, between the stat a save takes of the sidecar and the read that
    /// merges into it ([`Session::save_sidecar_with`], [`write_job`]): another app saving the file in that window.
    static AFTER_STAT: std::cell::RefCell<Option<Box<dyn FnOnce(&Path)>>> = const { std::cell::RefCell::new(None) };
}

/// Runs [`AFTER_STAT`]'s hook, if one is set.
#[cfg(test)]
fn after_stat(path: &Path) {
    let hook = AFTER_STAT.with(|h| h.borrow_mut().take());
    if let Some(hook) = hook {
        hook(path);
    }
}

/// Write `data` over the sidecar at `path` atomically (a temp file next to it, synced and read back, then renamed over
/// it), unless the file is no longer as `seen` (its [`SidecarStat`] taken before it was read to be merged, `None`: it
/// wasn't there) just before the rename: another app wrote it between our read and our write, and `data` was made
/// from the older bytes, so it would silently undo that write. Refused then, the file left as the other app made it.
/// Two limits: the check and the rename are two steps, and a [`SidecarStat`] is a whole-second time and a length, so a
/// rewrite that keeps the length within the same second (or on a volume with coarser times: FAT, a network cache) is not seen.
fn write_sidecar_unless_changed(path: &Path, data: &[u8], seen: Option<SidecarStat>) -> std::io::Result<()> {
    lcc_catalog::safe_file::replace_verified_if(path, data, &mut |now| Ok(stat_file(now) == seen))
}

/// Copy `path` to a new `<name>.bak-<stamp>` (`-1`, `-2`… if taken; never overwriting).
///
/// Made by [`lcc_catalog::safe_file::write_new_unique`]: the copy is written to a temporary file, read back, published
/// under the first free name and the folder synced, so the replacement that follows can't become durable while the copy
/// is not, and a failed write leaves no partial `.bak-*` behind.
fn backup(path: &Path, stamp: &str) -> std::io::Result<PathBuf> {
    // never a link's target: a sidecar linked to a private file would be copied next to the photo (issue #2122)
    let bytes = lcc_catalog::safe_file::read_no_follow_max(path, SIDECAR_READ_MAX)?;
    let stamp: String = stamp.chars().filter(char::is_ascii_alphanumeric).collect();
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let mut names = (0..1000).map(|k| path.with_file_name(if k == 0 { format!("{name}.bak-{stamp}") } else { format!("{name}.bak-{stamp}-{k}") }));
    lcc_catalog::safe_file::write_new_unique(&mut names, &bytes)
}

/// What [`Session::save_sidecar`] did.
#[derive(Clone, Debug, PartialEq)]
pub struct SidecarSaved {
    pub path: PathBuf,
    /// An existing sidecar was merged into (its other contents kept).
    pub merged: bool,
    /// An existing sidecar that couldn't be read as XMP was copied here before being replaced.
    pub backup: Option<PathBuf>,
}

/// What a save does with a sidecar another app changed that the library has not read ([`Session::save_sidecar_recorded`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ForeignChange {
    /// The person asked for this file (Save Metadata to File): it is merged into whatever is there, guarded only by the
    /// check at the rename ([`write_sidecar_unless_changed`]).
    Overwrite,
    /// Not asked for by the person, as every automatic write: the sidecar is left as it is and the photo marked as a
    /// conflict for the person to settle with Read or Save Metadata (issue #1589).
    Respect,
}

/// How a save that did not fail ended ([`Session::save_sidecar_recorded`]).
#[derive(Debug)]
pub(crate) enum SidecarSaveOutcome {
    Written(SidecarSaved),
    /// Another app changed the sidecar and the library has not read it ([`ForeignChange::Respect`]): left as it is.
    LeftAsIs,
}

/// What a result says for a sidecar [`SidecarSaveOutcome::LeftAsIs`], where a caller reports it.
pub(crate) const LEFT_AS_IS_REASON: &str =
    "the sidecar was changed by another app and not read yet: it was left as it is (Read Metadata from File, or Save Metadata to File, settles it)";

/// A `<stem>.xmp` that is a raw's by the folder's listing is left to it, whatever the catalog says (a raw the
/// library never took in, beside the JPEG it did): a photo's places to save into then hold its full name only. The read
/// side's [`StemClaim`].
fn leave_stem_to_its_owner(original: &Path, preferred: &mut PathBuf, candidates: &mut Vec<PathBuf>) {
    let original_text = original.to_string_lossy();
    let stem = xmp_cases(sidecar_path(&original_text, SidecarNaming::Stem));
    if !stem.contains(preferred) && !candidates.iter().any(|c| stem.contains(c)) {
        return;
    }
    if !crate::sidecar_owner::raw_owns_stem_at(original) {
        return;
    }
    candidates.retain(|c| !stem.contains(c));
    if stem.contains(preferred) {
        *preferred = sidecar_path(&original_text, SidecarNaming::Full);
    }
}

/// The sidecar to write among `candidates` (the spellings an existing packet may have), else `preferred`. An existing
/// packet keeps its spelling and style, so foreign properties survive the save and later Undo / Redo writes. On a
/// case-insensitive volume `a.xmp` also answers for `a.XMP`: the spelling the folder lists comes first, so the atomic
/// write doesn't rename the packet.
fn sidecar_target(candidates: Vec<PathBuf>, preferred: PathBuf, original: &Path) -> PathBuf {
    use crate::rename::MoveFs;
    let existing: Vec<PathBuf> = candidates.iter().filter(|path| path.is_file()).cloned().collect();
    let listed = existing.iter().find(|path| crate::rename::RealFs.listed(path)).cloned();
    listed.or_else(|| existing.into_iter().next()).or_else(|| find_in_another_case(original, candidates.into_iter(), true)).unwrap_or(preferred)
}

/// Most keywords a sidecar may add to a photo the library has no sync record for (issue #1310).
const MAX_ADOPTED_KEYWORDS: usize = 4096;

/// The keywords sidecar packet `xmp` holds that photo `p` lacks (as `from_file` reads them; a flat
/// name counts as held when it is a level of one of the photo's paths). Empty for an unreadable
/// packet.
/// Adds `extra` (case-insensitively missing ones) to every metadata snapshot of photo `id` in
/// `op`, nested batches included (bounded depth).
fn keep_keywords_in(op: &mut Op, id: PhotoId, extra: &[String], depth: u32) {
    match op {
        Op::SetMeta { id: of, meta } if *of == id => {
            for k in extra {
                let low = k.trim().to_lowercase();
                if !meta.keywords.iter().any(|m| m.trim().to_lowercase() == low) {
                    meta.keywords.push(k.clone());
                }
            }
        }
        Op::Batch { ops } if depth < 16 => {
            for o in ops {
                keep_keywords_in(o, id, extra, depth + 1);
            }
        }
        _ => {}
    }
}

pub(crate) fn sidecar_only_keywords(p: &Photo, xmp: &str) -> Vec<String> {
    let Ok(data) = lcc_meta::parse_xmp(xmp.strip_prefix('\u{feff}').unwrap_or(xmp)) else { return Vec::new() };
    let md = &data.metadata;
    let theirs = lcc_catalog::keywords::from_file(&md.keywords, &md.hierarchical_keywords);
    let mine = lcc_catalog::keywords::to_file(&p.meta.keywords);
    let held: std::collections::HashSet<String> =
        p.meta.keywords.iter().chain(&mine.flat).chain(&mine.hierarchical).map(|k| k.trim().to_lowercase()).collect();
    let mut extra: Vec<String> = theirs.into_iter().filter(|k| !held.contains(&k.trim().to_lowercase())).collect();
    if extra.len() > MAX_ADOPTED_KEYWORDS {
        // the save after adoption replaces the file's keyword list, so the ones past the cap leave the file: say so
        log::warn!(
            "{} keywords in the sidecar are not on the photo; only the first {MAX_ADOPTED_KEYWORDS} are kept, the other {} will not be in the sidecar after it is saved",
            extra.len(),
            extra.len().saturating_sub(MAX_ADOPTED_KEYWORDS)
        );
        extra.truncate(MAX_ADOPTED_KEYWORDS);
    }
    extra
}

/// The new contents for photo `p`'s sidecar at `path`: its packet merged into the existing file,
/// if any. Returns (contents, merged, backup).
fn sidecar_contents(
    path: &Path,
    p: &Photo,
    cat: &lcc_catalog::Catalog,
    stamp: &str,
    analysis: bool,
) -> std::io::Result<(String, bool, Option<PathBuf>)> {
    merged_contents(path, p, &Packets::with_analysis(p, cat, analysis), stamp)
}

/// A photo's fresh packets: the whole one, and the one without its GPS position (merged into a sidecar that already
/// states that position, or one cleared here). Made from the catalog, so a background write needs no catalog.
#[derive(Clone)]
pub(crate) struct Packets {
    pub(crate) with_gps: String,
    pub(crate) without_gps: String,
    /// Whether a save leaves the label name it finds in the sidecar, given the photo's label. Without a label that is
    /// a name the library doesn't know, its label set and the colour words aside ("To Print", Lightroom's "Approved"),
    /// rather than deleting it (issue #1589, entry 3), unless it is Lightroom's name in another language and the photo
    /// had that label here; with one, [`lcc_catalog::Catalog::keeps_label_name`].
    /// `None`: the photo's label is always written.
    pub(crate) keeps_label: Option<Arc<dyn Fn(&str, Option<lcc_catalog::ColorLabel>) -> bool + Send + Sync>>,
}

impl std::fmt::Debug for Packets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Packets").field("with_gps", &self.with_gps).field("without_gps", &self.without_gps).finish_non_exhaustive()
    }
}

impl Packets {
    pub(crate) fn of(p: &Photo, cat: &lcc_catalog::Catalog) -> Packets {
        Packets::with_analysis(p, cat, false)
    }

    /// [`Packets::of`], with the photo's quality and culling scores when `analysis` ([`XmpPrefs::write_analysis`]).
    pub(crate) fn with_analysis(p: &Photo, cat: &lcc_catalog::Catalog, analysis: bool) -> Packets {
        let names: Vec<String> = lcc_catalog::ColorLabel::ALL.iter().map(|l| cat.label_name(*l).trim().to_lowercase()).collect();
        let labels = cat.label_names();
        // the library has had the label as Lightroom's name gave it: none now means it was taken off
        let had_by_name = p.xmp.is_some_and(|x| x.stated & DEFAULT_LABEL_NAME != 0);
        let keeps = move |name: &str, label: Option<lcc_catalog::ColorLabel>| match label {
            Some(label) => labels.keeps(name, label),
            None => {
                !names.contains(&name.trim().to_lowercase())
                    && lcc_catalog::ColorLabel::parse(name.trim()).is_none()
                    && !(had_by_name && lcc_catalog::is_lightroom_label_name(name))
            }
        };
        Packets {
            with_gps: packet(p, cat, false, true, None, analysis),
            without_gps: packet(p, cat, false, false, None, analysis),
            keeps_label: Some(Arc::new(keeps)),
        }
    }

    /// Packets made elsewhere (tests, a sidecar writer's job): every label name counts as known.
    #[cfg(test)]
    pub(crate) fn plain(with_gps: String, without_gps: String) -> Packets {
        Packets { with_gps, without_gps, keeps_label: None }
    }
}

/// [`sidecar_contents`] from the photo's packets already made, merged by [`merge_save`].
fn merged_contents(path: &Path, p: &Photo, packets: &Packets, stamp: &str) -> std::io::Result<(String, bool, Option<PathBuf>)> {
    let bytes = match read_capped(path, SIDECAR_READ_MAX) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((packets.with_gps.clone(), false, None)),
        // can't see what is there: never overwrite it blindly
        Err(e) => return Err(e),
    };
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok((packets.with_gps.clone(), false, None));
    }
    let why = match std::str::from_utf8(&bytes) {
        Ok(old) => {
            match merge_save(old, p, packets) {
                Ok(merged) => return Ok((merged, true, None)),
                // a readable sidecar whose merge fails (e.g. the merged packet exceeds the XMP limits), or one
                // that is valid but over the parser's complexity limits: fail the save and keep the file as it
                // is, rather than replace metadata that could be read (upstream #3696). Text with no `rdf:RDF`
                // element parses as empty metadata but holds nothing to keep: it is replaced after a backup,
                // as any sidecar that is not XMP.
                Err(why)
                    if why == lcc_meta::XmpError::TooComplex
                        || (lcc_meta::parse_xmp(old.strip_prefix('\u{feff}').unwrap_or(old)).is_ok() && why != lcc_meta::XmpError::NoRdf) =>
                {
                    return Err(std::io::Error::other(format!("the sidecar is readable but could not be merged ({why}); it was left unchanged")));
                }
                Err(why) => why.to_string(),
            }
        }
        Err(why) => why.to_string(),
    };
    let b = backup(path, stamp)?;
    log::warn!("{}: not readable as XMP ({why}); kept a copy as {} before replacing it", path.display(), b.display());
    Ok((packets.with_gps.clone(), false, Some(b)))
}

/// What refuses an operation while a sidecar write to `folder` has not returned.
#[cfg(not(target_arch = "wasm32"))]
fn still_writing(folder: Option<PathBuf>) -> EngineError {
    let folder = folder.map_or_else(|| "the photos' folder".to_string(), |f| f.display().to_string());
    EngineError::Other(format!("XMP writes to {folder} are still running; try again in a moment"))
}

/// Make a background sidecar write ([`crate::sidecar_writer`]): the packet merged into an existing one and written
/// atomically. `own` is the sidecar this writer's last write for the photo left. A sidecar another app changed since
/// the library was last in step with it ([`crate::sidecar_writer::Job::expect`]) is left as it is (issue #1589).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn write_job(job: &crate::sidecar_writer::Job, own: Option<SidecarStat>) -> std::result::Result<crate::sidecar_writer::Written, String> {
    use crate::sidecar_writer::Written;
    // the photo's file moved or went after this was queued: its sidecar is written where it is now, by the auto-write
    // the move itself makes
    if !job.original.exists() {
        return Ok(Written::Gone);
    }
    // (here, on the writer's thread: the folder is looked at, and an edit must not wait for a slow share)
    let (mut preferred, mut candidates) = (job.preferred.clone(), job.candidates.clone());
    leave_stem_to_its_owner(&job.original, &mut preferred, &mut candidates);
    let path = sidecar_target(candidates, preferred, &job.original);
    // (before the sidecar is read to be merged: see [`Session::save_sidecar_with`])
    let seen = stat_file(&path);
    if let Some(expect) = job.expect
        && changed_by_another_app(seen, expect, own)
    {
        return Ok(Written::ChangedOnDisk(path));
    }
    #[cfg(test)]
    after_stat(&path);
    let err = |e: std::io::Error| format!("{}: {e}", path.display());
    let (data, _, _) = merged_contents(&path, &job.photo, &job.packets, &job.stamp).map_err(err)?;
    write_sidecar_unless_changed(&path, data.as_bytes(), seen).map_err(err)?;
    let stamp = Stated::written(&job.photo, &path).on(job.photo.xmp_stamp_now(stat_file(&path)));
    Ok(Written::Wrote { stamp, bytes: data.into_bytes(), path })
}

/// Whether the sidecar there `now` holds a change the library hasn't read: it isn't the one the library was last in
/// step with (`expect`) nor one this app wrote since (`own`). A sidecar that went has nothing to lose to a write.
fn changed_by_another_app(now: Option<SidecarStat>, expect: Option<SidecarStat>, own: Option<SidecarStat>) -> bool {
    now.is_some() && !SidecarStat::same(now, expect) && !SidecarStat::same(now, own)
}

/// The size and modification time of the file at `path`, if there is one.
pub(crate) fn stat_file(path: &Path) -> Option<SidecarStat> {
    SidecarStat::at(path)
}

/// The size and modification time in `m` (the file's metadata), as a stamp holds them: [`SidecarStat::of`], the one
/// definition the library's own stamps and the grid's badges are taken with.
pub(crate) fn stat_of(m: &std::fs::Metadata) -> SidecarStat {
    SidecarStat::of(m)
}

/// The GPS tags a sidecar can state, all removed together when a cleared position is saved.
const GPS_TAGS: &[&str] = &["exif:GPSLatitude", "exif:GPSLongitude", "exif:GPSAltitude", "exif:GPSAltitudeRef"];

/// The altitude tags: the app neither reads nor writes them into a sidecar, so they can only be left or removed.
pub(crate) const ALTITUDE_TAGS: &[&str] = &["exif:GPSAltitude", "exif:GPSAltitudeRef"];

/// How far (in degrees of latitude or longitude, about a metre) a position must be from the one a file states to be
/// another place, whose altitude the old one says nothing about. Closer is the same place written with fewer decimals.
const ANOTHER_PLACE_DEGREES: f64 = 1e-5;

/// Whether positions `a` and `b` (latitude, longitude) are more than [`ANOTHER_PLACE_DEGREES`] apart (longitude
/// measured the short way round, so the two sides of the date line are neighbours).
pub(crate) fn another_place(a: (f64, f64), b: (f64, f64)) -> bool {
    let longitude = (a.1 - b.1).abs();
    (a.0 - b.0).abs() > ANOTHER_PLACE_DEGREES || longitude.min((360.0 - longitude).abs()) > ANOTHER_PLACE_DEGREES
}

/// What saving does with the position of a photo whose existing sidecar is `old`.
enum GpsOnSave {
    /// The library's position is written, or none is stated by either.
    Write,
    /// The sidecar already states the library's position (to about a centimetre): it stays as the file writes it, in its
    /// own precision and form, rather than being rewritten from the library's copy, so GPS read from a sidecar goes
    /// back unchanged unless it was changed here.
    Keep,
    /// The library's position is another place than the sidecar states ([`another_place`]): it is written, and the
    /// altitude stated for the old place goes with the old position.
    Move,
    /// The position was cleared here and the sidecar still states exactly that one: its GPS tags go. A different position
    /// there was written by another application after the clear, and stays (so does one the library never had).
    Remove,
}

impl GpsOnSave {
    fn of(p: &Photo, old: &str) -> GpsOnSave {
        let stated = lcc_meta::parse_xmp(old).ok().and_then(|d| d.metadata.gps).map(|g| (g.latitude, g.longitude));
        let same = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).abs() < 1e-7 && (a.1 - b.1).abs() < 1e-7;
        match (p.meta.gps, p.meta.gps_removed, stated) {
            (Some(own), _, Some(theirs)) if same(own, theirs) => GpsOnSave::Keep,
            (None, Some(removed), Some(theirs)) if same(removed, theirs) => GpsOnSave::Remove,
            (Some(own), _, Some(theirs)) if another_place(own, theirs) => GpsOnSave::Move,
            _ => GpsOnSave::Write,
        }
    }

    /// Whether the fresh packet states the library's position.
    fn write(&self) -> bool {
        matches!(self, GpsOnSave::Write | GpsOnSave::Move)
    }

    /// The tags the merge replaces from the fresh packet (which states none) on top of the always-owned ones.
    fn owned_tags(&self) -> &'static [&'static str] {
        match self {
            GpsOnSave::Remove => GPS_TAGS,
            GpsOnSave::Move => ALTITUDE_TAGS,
            GpsOnSave::Write | GpsOnSave::Keep => &[],
        }
    }
}

/// Key of the stem sidecar a file maps to: case-insensitive, and with a Windows path's separators made one
/// ([`one_separator`]), so files of one stem share a key however their folder is spelled.
fn stem_key(original: &str) -> String {
    sidecar_path(&one_separator(original), SidecarNaming::Stem).to_string_lossy().to_lowercase()
}

/// Whether `path` is spelled as a Windows path: it starts with a drive (`C:\`, `C:/`), or with two separators and
/// has a `\` somewhere (a UNC share, `\\server\share`, which a sync tool may also write as `//server\share`).
/// Only in such a path is `\` a separator; on Linux and macOS it is a character of a file name.
fn windows_spelled(path: &str) -> bool {
    let is_sep = |c: &u8| matches!(c, b'\\' | b'/');
    let b = path.as_bytes();
    let drive = matches!(b, [d, b':', s, ..] if d.is_ascii_alphabetic() && is_sep(s));
    let share = matches!(b, [a, b2, ..] if is_sep(a) && is_sep(b2)) && path.contains('\\');
    drive || share
}

/// `path` with `\` written `/` when it is a Windows path ([`windows_spelled`]), else as it is. One library can hold
/// a folder under both spellings (imported on Windows, then reached through a sync tool or a share), and its files
/// must still agree on whose stem sidecar is whose. Idea from upstream #5125 (issue #4466).
fn one_separator(path: &str) -> std::borrow::Cow<'_, str> {
    if path.contains('\\') && windows_spelled(path) { path.replace('\\', "/").into() } else { path.into() }
}

/// A file's identity when an import tells an arriving file from the library's record of it: [`one_separator`], and in
/// a Windows path the drive letter in lower case (`C:` and `c:` are the same drive).
fn file_identity(path: &str) -> String {
    let mut id = one_separator(path).into_owned();
    if windows_spelled(&id)
        && let Some(drive) = id.get_mut(..1)
    {
        drive.make_ascii_lowercase();
    }
    id
}

/// Where a plain path is cut to make its [`stem_key`]: at the dot of its extension, which is
/// what `with_extension` replaces. A plain path is ASCII and ends in its file's name with an
/// extension, which is what a library's paths are; `None` for any other shape.
fn plain_cut(original: &str) -> Option<usize> {
    let path = Path::new(original);
    let (name, stem, ext) = (path.file_name()?.to_str()?, path.file_stem()?.to_str()?, path.extension()?.to_str()?);
    // (the path ends in its file's name, as it stands: no `/.` or separator after it; and the
    // name has a stem and an extension of its own, which `..jpg` and `a.` have not)
    let plain = original.is_ascii() && original.ends_with(name) && !ext.is_empty() && !stem.is_empty() && stem != "." && stem != "..";
    let cut = original.len().checked_sub(ext.len().saturating_add(1))?;
    (plain && original.as_bytes().get(cut) == Some(&b'.')).then_some(cut)
}

/// [`stem_key`] written into `key`, which is reused: nothing is allocated for a plain path
/// ([`plain_cut`]). Any other shape goes the long way.
fn stem_key_into(key: &mut String, original: &str) {
    key.clear();
    let folded = one_separator(original);
    match plain_cut(&folded) {
        Some(cut) => {
            key.push_str(folded.get(..cut).unwrap_or_default());
            key.make_ascii_lowercase();
            key.push_str(".xmp");
        }
        None => key.push_str(&stem_key(original)),
    }
}

/// Whether automatic writing leaves photo `p` alone for now: its original was never read (a catalog import added it
/// from the catalog alone) and it has never been in step with a sidecar. A sidecar beside it may say something the
/// catalog doesn't; reading the original compares the two ([`crate::cmd::read_originals`]), and an edit made until then
/// shows as a conflict if the sidecar differs. Written at the next edit after the read. Save Metadata to File still writes.
/// A photo that is only browsed never waits: no later read is made for it.
fn held_until_read(p: &Photo) -> bool {
    !p.local && p.xmp.is_none() && crate::cmd::read_originals::is_unread(p)
}

/// Whether automatic writing writes a sidecar for `p`: a master with a file, in the library (`browsed_too`: or only
/// browsed), and not waiting for its original to be read. The one rule for both ways of writing.
fn auto_writable(p: &Photo, browsed_too: bool) -> bool {
    file_path(p).is_some() && p.copy_of.is_none() && (browsed_too || !p.local) && !held_until_read(p)
}

pub(crate) fn file_path(p: &Photo) -> Option<&str> {
    match &p.source {
        Source::File { path } => Some(path),
        Source::Demo { .. } => None,
    }
}

/// The XMP packet embedded in a JPEG's header, read as [`read_packet`] reads it from the file.
pub(crate) fn jpeg_header_xmp(bytes: &[u8]) -> Option<String> {
    read_jpeg_xmp(&mut std::io::Cursor::new(bytes), JPEG_XMP_HEADER_SPAN, JPEG_XMP_HEADER_STEPS)
}

/// Read only the standard XMP packet embedded in a JPEG, ignoring adjacent sidecars.
/// This is deliberately bounded and does not fall back to another file or format.
pub(crate) fn read_embedded_jpeg_xmp(original: &str) -> std::io::Result<Option<String>> {
    let Some(mut file) = lcc_catalog::safe_file::open_regular(Path::new(original), std::fs::OpenOptions::new().read(true))? else {
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "original image not found"));
    };
    Ok(read_jpeg_xmp(&mut file, JPEG_XMP_HEADER_SPAN, JPEG_XMP_HEADER_STEPS))
}

/// Most bytes of a sidecar read whole (it must be a regular file).
const SIDECAR_READ_MAX: u64 = 256 << 20;

/// [`crate::bounded_read::read_bounded`] as an `io::Result`, keeping `NotFound` distinguishable.
fn read_capped(path: &Path, max: u64) -> std::io::Result<Vec<u8>> {
    use crate::bounded_read::ReadError;
    crate::bounded_read::read_bounded(path, max).map_err(|e| match e {
        ReadError::Io(e) => e,
        other => std::io::Error::other(other.to_string()),
    })
}

/// The text of the sidecar at `path`, read to at most `max` bytes: an error that says why it can't be had.
pub(crate) fn read_sidecar_text(path: &Path, max: u64) -> std::io::Result<String> {
    String::from_utf8(read_capped(path, max)?)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "not UTF-8 text (a UTF-16 XMP file is not read)"))
}

/// Whether `text` holds a whole XMP packet: its closing `rdf:RDF` or `x:xmpmeta` tag is there. The parser is lenient,
/// so a file cut off in the middle would otherwise be read as far as it goes.
pub(crate) fn packet_is_whole(text: &str) -> bool {
    text.contains("</rdf:RDF>") || text.contains("</x:xmpmeta>") || is_empty_packet(text)
}

/// Whether `text` is a packet of one self-closing `x:xmpmeta` or `rdf:RDF` element: it says nothing, and all of it is
/// there.
fn is_empty_packet(text: &str) -> bool {
    ["<x:xmpmeta", "<rdf:RDF"].iter().any(|open| {
        let Some((tag, rest)) = text.split_once(open).and_then(|(_, after)| after.split_once('>')) else { return false };
        let rest = rest.trim();
        tag.ends_with('/') && (rest.is_empty() || (rest.starts_with("<?") && rest.ends_with("?>")))
    })
}

/// The XMP packet that describes a photo on disk: its sidecar, else embedded raw/DNG or JPEG XMP.
pub fn read_packet(original: &str, kind: MediaKind, naming: SidecarNaming) -> Option<(String, PathBuf)> {
    read_packet_at(original, kind, find_sidecar(original, naming))
}

/// [`read_packet`] with the photo's sidecar already found (`None`: it has none), for a caller that looks at the file
/// before it reads it ([`Session::read_sidecar_op_named`] takes its stat first).
fn read_packet_at(original: &str, kind: MediaKind, sidecar: Option<PathBuf>) -> Option<(String, PathBuf)> {
    if let Some(sc) = sidecar {
        // A discovered sidecar keeps precedence even when reading it fails.
        return read_sidecar_text(&sc, SIDECAR_READ_MAX).ok().map(|s| (s, sc));
    }
    if kind == MediaKind::Raw {
        let mut file = lcc_readcap::open_read(Path::new(original), lcc_readcap::Follow::Links).ok().map(|(f, _)| f);
        let x = raw_embedded_xmp(file.as_mut(), || match read_capped(original.as_ref(), crate::bounded_read::MAX_MEDIA_BYTES) {
            Ok(b) => Some(b),
            Err(e) => {
                log::warn!("read metadata: {original}: {e}; its embedded XMP was not read");
                None
            }
        })?;
        return Some((x, PathBuf::from(original)));
    }
    if kind == MediaKind::Image {
        let (mut file, _) = lcc_readcap::open_read(Path::new(original), lcc_readcap::Follow::Links).ok()?;
        let mut soi = [0; 2];
        file.read_exact(&mut soi).ok()?;
        file.seek(SeekFrom::Start(0)).ok()?;
        // A JPEG is read only up to its first XMP segment, a TIFF only its first IFD and XMP, a PNG
        // only its XMP chunk (issue #1589, entry 12: a multi-GB scan was read whole to find its XMP);
        // other images (PSD, WebP, HEIF, ...) whole, up to a cap.
        let x = if soi == [0xff, 0xd8] {
            read_jpeg_xmp(&mut file, JPEG_XMP_HEADER_SPAN, JPEG_XMP_HEADER_STEPS)?
        } else {
            match image_xmp_streamed(&mut file) {
                Streamed::Found(x) => x,
                Streamed::Absent => return None,
                Streamed::NotStreamable => {
                    drop(file);
                    let bytes = match read_capped(original.as_ref(), IMAGE_XMP_WHOLE_READ_MAX) {
                        Ok(b) => b,
                        Err(e) => {
                            log::warn!("read metadata: {original}: {e}; its embedded XMP was not read");
                            return None;
                        }
                    };
                    lcc_meta::embedded(&bytes).xmp?
                }
            }
        };
        return Some((x, PathBuf::from(original)));
    }
    None
}

/// The sidecar beside `original` for a read of the original that was made without the library at hand (the read
/// that follows a catalog import): its stat, taken before the file is read, and what it says in the import's frame
/// (`None`: it could not be read or parsed). `None` when there is no sidecar file, which includes XMP embedded in the
/// original. Reads files: call it off the thread that owns the library.
pub(crate) fn read_beside(original: &str, naming: SidecarNaming, info: &crate::media::ProbeInfo) -> Option<(SidecarStat, Option<SidecarData>)> {
    let found = find_sidecar(original, naming)?;
    let Some(stat) = stat_file(&found) else {
        log::warn!("read originals: {}: the sidecar could not be looked at; it is not compared", found.display());
        return None;
    };
    let data = match read_sidecar_text(&found, SIDECAR_READ_MAX) {
        Ok(packet) => {
            let target = crate::crs::Target::for_file(info.kind, &info.format, info.preview_only.is_some(), &info.meta.camera);
            match parse_sidecar(&packet, target) {
                Ok(sc) => Some(sc.in_frame_of(info).read_from(&found)),
                Err(e) => {
                    log::warn!("read originals: {}: {e}", found.display());
                    None
                }
            }
        }
        Err(e) => {
            log::warn!("read originals: {}: the sidecar could not be read: {e}", found.display());
            None
        }
    };
    Some((stat, data))
}

/// A raw's embedded XMP. A TIFF-based raw (DNG, NEF, CR2, ARW, ORF...) keeps it in IFD0, so only that is read from `file`
/// (a folder of 100 MB raws read for Read Metadata from File was 100 MB of I/O each); any other raw container (CR3, RAF,
/// MRW...), or a `file` that couldn't be opened, takes `whole` (the file's bytes) and the shared reader, as before.
fn raw_embedded_xmp<F: Read + Seek>(file: Option<&mut F>, whole: impl FnOnce() -> Option<Vec<u8>>) -> Option<String> {
    if let Some(file) = file {
        match image_xmp_streamed(file) {
            Streamed::Found(x) => return Some(x),
            Streamed::Absent => return None,
            Streamed::NotStreamable => {}
        }
    }
    lcc_meta::embedded(&whole()?).xmp
}

/// The largest image read whole to find its embedded XMP (formats [`image_xmp_streamed`] can't
/// walk: PSD/PSB, WebP, HEIF, ...).
const IMAGE_XMP_WHOLE_READ_MAX: u64 = 1 << 30;
/// The largest embedded XMP packet read from a TIFF or PNG.
const EMBEDDED_XMP_MAX: u64 = 64 << 20;
/// The most PNG chunks walked looking for the XMP chunk.
const PNG_CHUNK_STEPS: usize = 100_000;
/// The most IFD0 entries read from a TIFF.
const TIFF_IFD_ENTRIES_MAX: u64 = 4096;

/// What [`image_xmp_streamed`] found.
#[derive(Debug, PartialEq, Eq)]
enum Streamed {
    Found(String),
    /// A TIFF or PNG with no (readable) XMP.
    Absent,
    /// Not a TIFF or PNG: read the file whole.
    NotStreamable,
}

/// The XMP packet of a TIFF (IFD0's tag 700, classic or BigTIFF) or a PNG (its uncompressed
/// `iTXt` `XML:com.adobe.xmp` chunk), read from `r` without reading the image data.
fn image_xmp_streamed(r: &mut (impl Read + Seek)) -> Streamed {
    let mut head = [0u8; 8];
    if r.seek(SeekFrom::Start(0)).is_err() || r.read_exact(&mut head).is_err() {
        return Streamed::NotStreamable;
    }
    let found = |x: Option<String>| x.map_or(Streamed::Absent, Streamed::Found);
    if head == *b"\x89PNG\r\n\x1a\n" {
        return found(png_xmp(r));
    }
    let le = match head.get(..2) {
        Some(b"II") => true,
        Some(b"MM") => false,
        _ => return Streamed::NotStreamable,
    };
    let u16_at = |b: &[u8], i: usize| -> Option<u16> {
        let a: [u8; 2] = b.get(i..i.checked_add(2)?)?.try_into().ok()?;
        Some(if le { u16::from_le_bytes(a) } else { u16::from_be_bytes(a) })
    };
    match u16_at(&head, 2) {
        Some(42) => found(tiff_xmp(r, &head, le, false)),
        Some(43) => found(tiff_xmp(r, &head, le, true)),
        _ => Streamed::NotStreamable,
    }
}

fn tiff_xmp(r: &mut (impl Read + Seek), head: &[u8; 8], le: bool, big: bool) -> Option<String> {
    let num = |b: &[u8]| -> Option<u64> {
        Some(match b.len() {
            2 => {
                let a: [u8; 2] = b.try_into().ok()?;
                u64::from(if le { u16::from_le_bytes(a) } else { u16::from_be_bytes(a) })
            }
            4 => {
                let a: [u8; 4] = b.try_into().ok()?;
                u64::from(if le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) })
            }
            8 => {
                let a: [u8; 8] = b.try_into().ok()?;
                if le { u64::from_le_bytes(a) } else { u64::from_be_bytes(a) }
            }
            _ => return None,
        })
    };
    let ifd0 = if big {
        // BigTIFF: bytesize 8, reserved 0, then an 8-byte offset
        let mut rest = [0u8; 8];
        r.read_exact(&mut rest).ok()?;
        num(&rest)?
    } else {
        num(head.get(4..8)?)?
    };
    r.seek(SeekFrom::Start(ifd0)).ok()?;
    let (count_len, entry_len, value_len) = if big { (8usize, 20usize, 8usize) } else { (2, 12, 4) };
    let mut count = vec![0u8; count_len];
    r.read_exact(&mut count).ok()?;
    let count = num(&count)?.min(TIFF_IFD_ENTRIES_MAX);
    let mut entries = vec![0u8; usize::try_from(count).ok()?.checked_mul(entry_len)?];
    r.read_exact(&mut entries).ok()?;
    for e in entries.chunks_exact(entry_len) {
        if num(e.get(..2)?)? != 700 {
            continue;
        }
        let typ = num(e.get(2..4)?)?;
        // BYTE or UNDEFINED, one byte per value, or ASCII (cut at its first NUL, as the whole-file reader took it)
        if !matches!(typ, 1 | 2 | 7) {
            return None;
        }
        let n = num(e.get(4..4 + value_len)?)?;
        if n > EMBEDDED_XMP_MAX {
            log::warn!("read metadata: an embedded XMP packet of {n} bytes is over the limit; not read");
            return None;
        }
        let value = e.get(4 + value_len..entry_len)?;
        let bytes = if n <= value_len as u64 {
            value.get(..usize::try_from(n).ok()?)?.to_vec()
        } else {
            r.seek(SeekFrom::Start(num(value)?)).ok()?;
            let mut b = vec![0u8; usize::try_from(n).ok()?];
            r.read_exact(&mut b).ok()?;
            b
        };
        let packet = if typ == 2 { bytes.split(|b| *b == 0).next().unwrap_or_default() } else { &bytes };
        return Some(String::from_utf8_lossy(packet).into_owned());
    }
    None
}

fn png_xmp(r: &mut (impl Read + Seek)) -> Option<String> {
    let mut at = 8u64;
    for _ in 0..PNG_CHUNK_STEPS {
        r.seek(SeekFrom::Start(at)).ok()?;
        let mut header = [0u8; 8];
        r.read_exact(&mut header).ok()?;
        let len = u64::from(u32::from_be_bytes(header.get(..4)?.try_into().ok()?));
        let typ = header.get(4..8)?;
        if typ == b"IEND" {
            return None;
        }
        if typ == b"iTXt" && len <= EMBEDDED_XMP_MAX {
            let mut data = vec![0u8; usize::try_from(len).ok()?];
            r.read_exact(&mut data).ok()?;
            if data.starts_with(b"XML:com.adobe.xmp\0") {
                // the chunk alone in a PNG of its own: the shared reader parses it
                let mut png = Vec::with_capacity(data.len().saturating_add(32));
                png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
                png.extend_from_slice(header.get(..)?);
                png.extend_from_slice(&data);
                png.extend_from_slice(&[0; 4]);
                return lcc_meta::png_chunks(&png).xmp;
            }
        }
        // length, type, data, CRC
        at = at.checked_add(12)?.checked_add(len)?;
    }
    None
}

const JPEG_XMP_HEADER_SPAN: u64 = 16 * 1024 * 1024;
const JPEG_XMP_HEADER_STEPS: usize = 4096;

/// Read from SOI at the current position, stopping at the first standard XMP packet or SOS/EOI.
/// The span includes SOI, segment headers and skipped payloads; each marker/fill step after SOI
/// consumes one iteration. Only a complete APP1 payload (at most 65533 bytes) reaches the shared
/// parser, in a single SOI+APP1 wrapper (at most 65539 bytes). This does not validate the whole JPEG.
fn read_jpeg_xmp(reader: &mut (impl Read + Seek), header_span: u64, marker_steps: usize) -> Option<String> {
    read_jpeg_app1(reader, header_span, marker_steps, |segment| lcc_meta::jpeg_segments(segment).xmp)
}

/// Like [`read_jpeg_xmp`], stopping at the first APP1 segment (in its SOI+APP1 wrapper) that `pick` finds something in.
fn read_jpeg_app1<T>(reader: &mut (impl Read + Seek), header_span: u64, marker_steps: usize, mut pick: impl FnMut(&[u8]) -> Option<T>) -> Option<T> {
    let mut header = reader.take(header_span);
    let mut soi = [0; 2];
    header.read_exact(&mut soi).ok()?;
    if soi != [0xff, 0xd8] {
        return None;
    }
    let mut filled = false;
    for _ in 0..marker_steps {
        if !filled {
            let mut prefix = [0];
            header.read_exact(&mut prefix).ok()?;
            if prefix != [0xff] {
                return None;
            }
        }
        let mut code = [0];
        header.read_exact(&mut code).ok()?;
        let [marker] = code;
        filled = marker == 0xff;
        match marker {
            0xff | 0xd8 | 0xd0..=0xd7 | 0x01 => continue,
            0xd9 | 0xda => return None,
            _ => {}
        }
        let mut length = [0; 2];
        header.read_exact(&mut length).ok()?;
        let payload_len = u16::from_be_bytes(length).checked_sub(2)?;
        let remaining = header.limit().checked_sub(u64::from(payload_len))?;
        if marker != 0xe1 {
            // Seeking must spend the same span budget as reading, before the seek is attempted.
            header.set_limit(remaining);
            header.get_mut().seek(SeekFrom::Current(i64::from(payload_len))).ok()?;
            continue;
        }
        let segment_len = 6usize.checked_add(usize::from(payload_len))?;
        let [hi, lo] = length;
        let mut segment = Vec::with_capacity(segment_len);
        segment.extend_from_slice(&[0xff, 0xd8, 0xff, 0xe1, hi, lo]);
        segment.resize(segment_len, 0);
        header.read_exact(segment.get_mut(6..)?).ok()?;
        if let Some(found) = pick(&segment) {
            return Some(found);
        }
    }
    None
}

/// Photo ids touched by an op (for auto-write).
pub(crate) fn op_photos(op: &Op, out: &mut Vec<PhotoId>) {
    // no `_` arm: a new kind of op does not compile until it is put on one side or the other. A kind wrongly left
    // out keeps its old value in the sidecar, and a later folder sync would read that back over the edit.
    match op {
        // every edit the sidecar carries
        Op::SetRating { id, .. }
        | Op::SetFlag { id, .. }
        | Op::SetLabel { id, .. }
        | Op::SetDevelop { id, .. }
        | Op::SetMeta { id, .. }
        | Op::SetCaptured { id, .. }
        | Op::SetVideoTrim { id, .. }
        | Op::SetVideoPoster { id, .. } => {
            if !out.contains(id) {
                out.push(*id);
            }
        }
        Op::Batch { ops } => ops.iter().for_each(|o| op_photos(o, out)),
        // scores go in a sidecar only when the library asks for them: see `analysis_photos`
        Op::SetAnalysis { .. } => {}
        // nothing here writes a sidecar
        Op::AddPhoto { .. }
        | Op::RemovePhoto { .. }
        | Op::SetDeleted { .. }
        | Op::SetLocal { .. }
        | Op::SetVersions { .. }
        | Op::SetHistory { .. }
        | Op::PushHistory { .. }
        | Op::SetBefore { .. }
        | Op::SetExported { .. }
        | Op::SetMergeSources { .. }
        | Op::SetCompanion { .. }
        | Op::SetHistoryCursor { .. }
        | Op::AddAlbum { .. }
        | Op::RemoveAlbum { .. }
        | Op::RenameAlbum { .. }
        | Op::MoveAlbum { .. }
        | Op::SetAlbumOrder { .. }
        | Op::SetAlbumLabel { .. }
        | Op::SetAlbumPhotos { .. }
        | Op::SetAlbumPhotoOrder { .. }
        | Op::SetAlbumCover { .. }
        | Op::SetAlbumCreation { .. }
        | Op::SetAlbumRules { .. }
        | Op::AddStack { .. }
        | Op::RemoveStack { .. }
        | Op::SetStack { .. }
        | Op::SetCullReport { .. }
        | Op::SetFile { .. }
        | Op::Relink { .. }
        | Op::SetContent { .. }
        | Op::SetEmbeddedLens { .. }
        | Op::SetSensorNoise { .. }
        | Op::SetAsShotWb { .. }
        | Op::SetVideoMeta { .. }
        | Op::SetLabelName { .. }
        | Op::SetBrowsed { .. }
        | Op::SetKind { .. }
        | Op::SetSha1 { .. }
        | Op::SetXmpStamp { .. }
        | Op::SetEmbeddedStamp { .. }
        | Op::SetRewritten { .. }
        | Op::SetRemote { .. }
        | Op::SetPreview { .. }
        | Op::SetKeyword { .. }
        | Op::SetFolderRecord { .. }
        | Op::SetSavedLocation { .. }
        | Op::AddVignettingMap { .. }
        | Op::SetVignettingMapState { .. }
        | Op::ImportChunk { .. }
        | Op::ImportUnchunk { .. }
        | Op::ImportStatus { .. }
        | Op::ImportDrop { .. } => {}
    }
}

/// Where a file stands in the order a shared stem sidecar is owned by: a raw first, then the file
/// name in lower case, then the catalog id (a file an import is adding has no id yet, and ranks
/// last among files of its kind and name: see [`ImportStems`]).
type Rank = (bool, String, u64);

/// The rank of the file at `path`, of kind `kind`, catalogued as `id`.
fn rank_of(path: &str, kind: MediaKind, id: u64) -> Rank {
    // spelled as the stem key is, so a file ranks the same whichever separators its path was written with
    (kind != MediaKind::Raw, one_separator(path).to_lowercase(), id)
}

/// Which photo owns each stem sidecar that several catalogued files map to (see
/// [`Session::sidecar_naming`]).
pub(crate) struct StemOwners(HashMap<String, PhotoId>);

impl StemOwners {
    /// The owners of every shared stem in the library: what [`Session::stem_owners`] keeps built,
    /// so naming one photo is a hash lookup. The library is passed over once; each file's key is
    /// made the long way (only [`StemOwners::where_wanted`] can reuse one buffer, filtering as it
    /// goes). What [`StemOwners::among`] must agree with for the photos it is asked about.
    pub(crate) fn of(cat: &lcc_catalog::Catalog) -> StemOwners {
        let mut best: HashMap<String, (Rank, PhotoId, usize)> = HashMap::new();
        for p in cat.photos().filter(|p| p.copy_of.is_none()) {
            let Some(path) = file_path(p) else { continue };
            let rank = rank_of(path, p.kind, p.id.0);
            let e = best.entry(stem_key(path)).or_insert_with(|| (rank.clone(), p.id, 0));
            e.2 += 1;
            if rank < e.0 {
                (e.0, e.1) = (rank, p.id);
            }
        }
        StemOwners(best.into_iter().filter(|(_, v)| v.2 > 1).map(|(k, v)| (k, v.1)).collect())
    }

    /// The owners of the stems photos `ids` map to: all that naming those photos needs. The
    /// library is passed over once, and only files of those stems are looked at closer, so a
    /// sidecar written for one photo does not cost a table of the whole library.
    pub(crate) fn among(cat: &lcc_catalog::Catalog, ids: &[PhotoId]) -> StemOwners {
        let wanted: std::collections::HashSet<String> =
            ids.iter().filter_map(|id| cat.photo(*id)).filter_map(|p| file_path(p)).map(stem_key).collect();
        if wanted.is_empty() {
            return StemOwners(HashMap::new());
        }
        Self::where_wanted(cat, &wanted)
    }

    /// The owners of the shared stems in `wanted`.
    fn where_wanted(cat: &lcc_catalog::Catalog, wanted: &std::collections::HashSet<String>) -> StemOwners {
        // per stem: (raw first, then file name, then id) of the best candidate; and how many
        let mut best: HashMap<String, (Rank, PhotoId, usize)> = HashMap::new();
        let mut key = String::new();
        for p in cat.photos().filter(|p| p.copy_of.is_none()) {
            let Some(path) = file_path(p) else { continue };
            stem_key_into(&mut key, path);
            if !wanted.contains(key.as_str()) {
                continue;
            }
            let rank = rank_of(path, p.kind, p.id.0);
            let e = best.entry(key.clone()).or_insert_with(|| (rank.clone(), p.id, 0));
            e.2 += 1;
            if rank < e.0 {
                (e.0, e.1) = (rank, p.id);
            }
        }
        StemOwners(best.into_iter().filter(|(_, v)| v.2 > 1).map(|(k, v)| (k, v.1)).collect())
    }

    /// `naming` for photo `p`, except that a stem sidecar another file owns becomes Full.
    fn naming(&self, p: &Photo, naming: SidecarNaming) -> SidecarNaming {
        match (naming, file_path(p)) {
            (SidecarNaming::Stem, Some(path)) if self.0.get(&stem_key(path)).is_some_and(|owner| *owner != p.id) => SidecarNaming::Full,
            _ => naming,
        }
    }
}

/// Which of the files an import is adding may read the shared stem sidecar (`IMG_0001.xmp`) of
/// their stem, and which read their own `<file>.xmp` (`IMG_0001.TIF.xmp`) instead (issue #1905:
/// before, a JPEG or a TIFF imported beside its raw read the raw's packet and took its rating,
/// metadata and develop settings). The order is the one [`StemOwners`] applies to writing, with
/// the arriving files ranked against the library and against each other: a raw first, then the
/// file name in lower case. A file that is not catalogued yet has no id, and the id it draws when
/// the import commits is above every id in the library, so it loses a tie against a catalogued
/// file; between arriving files the order they arrive in stands for it.
pub(crate) struct ImportStems {
    /// The arriving files that own the stem sidecar of their stem, by path as it arrives.
    owners: HashSet<String>,
}

impl ImportStems {
    /// Work out [`ImportStems`] for the files `incoming`, in the order they arrive. `None` for a
    /// library already looked over (a job prepared twice): there is nothing to rank against, so
    /// every arriving file reads as it did before. The library is passed over once, and only the
    /// stems the arriving files map to are looked at closer.
    pub(crate) fn for_import<'a>(cat: Option<&lcc_catalog::Catalog>, incoming: impl Iterator<Item = (&'a str, MediaKind)>) -> ImportStems {
        // per stem: the best of the library's files, and the best arriving file with its path
        let mut best: HashMap<String, (Option<Rank>, Option<(Rank, &'a str)>)> = HashMap::new();
        // (by [`file_identity`]: the library's record of an arriving file may spell its path otherwise)
        let mut arriving_paths: HashSet<String> = HashSet::new();
        for (arriving, (path, kind)) in incoming.enumerate() {
            arriving_paths.insert(file_identity(path));
            let e = best.entry(stem_key(path)).or_default();
            let rank = rank_of(path, kind, arriving as u64);
            if e.1.as_ref().is_none_or(|(b, _)| rank < *b) {
                e.1 = Some((rank, path));
            }
        }
        if let Some(cat) = cat {
            let mut key = String::new();
            for p in cat.photos().filter(|p| p.copy_of.is_none()) {
                let Some(path) = file_path(p) else { continue };
                stem_key_into(&mut key, path);
                let Some(e) = best.get_mut(key.as_str()) else { continue };
                // the arriving file's own record (a trashed photo imported again) is not a rival, whatever
                // separators or drive-letter case either is spelled with (looked up only for a shared stem)
                if arriving_paths.contains(&file_identity(path)) {
                    continue;
                }
                let rank = rank_of(path, p.kind, p.id.0);
                if e.0.as_ref().is_none_or(|b| rank < *b) {
                    e.0 = Some(rank);
                }
            }
        }
        let owners = best
            .into_values()
            .filter_map(|(in_library, arriving)| {
                let (rank, path) = arriving?;
                let wins = in_library.as_ref().is_none_or(|b| (rank.0, rank.1.as_str()) < (b.0, b.1.as_str()));
                wins.then(|| path.to_string())
            })
            .collect();
        ImportStems { owners }
    }

    /// Whether the arriving file at `original` owns the stem sidecar of its stem.
    pub(crate) fn owns(&self, original: &str) -> bool {
        self.owners.contains(original)
    }
}

/// How the sidecar of each of photos `ids` is named in library `cat`, whose naming is `naming`
/// ([`Session::sidecar_namings`], for a thread that has the library and not the session).
pub(crate) fn namings_in(cat: &lcc_catalog::Catalog, naming: SidecarNaming, ids: &[PhotoId]) -> Vec<SidecarNaming> {
    let owners = (naming == SidecarNaming::Stem).then(|| StemOwners::among(cat, ids));
    ids.iter()
        .map(|id| match (cat.photo(*id), &owners) {
            (Some(p), Some(o)) => o.naming(p, naming),
            _ => naming,
        })
        .collect()
}

impl Session {
    /// The sidecar naming for many photos, their stems' owners worked out in one pass over the
    /// catalog. For a photo asked about often — the grid's badges name a sidecar for every
    /// visible cell, every frame — [`Session::sidecar_naming`] keeps the whole table built
    /// instead.
    pub fn sidecar_namings(&self, ids: &[PhotoId]) -> Vec<SidecarNaming> {
        namings_in(&self.catalog, self.xmp.naming, ids)
    }

    /// The sidecar naming for photo `id`: the library's, except under Stem naming when another
    /// catalogued file shares the stem (`IMG_0001.CR3` + `IMG_0001.JPG`) and owns the stem
    /// sidecar — a raw first, else the first by file name. The others use Full naming
    /// (`IMG_0001.JPG.xmp`), so their metadata never overwrites each other.
    pub fn sidecar_naming(&self, id: PhotoId) -> SidecarNaming {
        match self.catalog.photo(id) {
            Some(p) if self.xmp.naming == SidecarNaming::Stem => self.stem_owners().naming(p, self.xmp.naming),
            _ => self.xmp.naming,
        }
    }

    /// The owners of every shared stem in the library, as the catalog stands at its current
    /// revision: built in one pass the first time, kept until the next applied op bumps the
    /// revision (a library loaded in this process takes a revision range of its own, so nothing
    /// of the last one's survives). Working the owners out is that whole-library pass — the grid's
    /// thumbnail badges made it per visible cell, per frame, which froze the UI on large libraries
    /// (issue #742).
    pub(crate) fn stem_owners(&self) -> std::sync::Arc<StemOwners> {
        let mut cached = self.stems.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((rev, owners)) = cached.as_ref()
            && *rev == self.catalog.revision
        {
            return owners.clone();
        }
        let owners = std::sync::Arc::new(StemOwners::of(&self.catalog));
        *cached = Some((self.catalog.revision, owners.clone()));
        owners
    }

    /// Write the photo's XMP sidecar, merged into an existing one (see the module docs).
    pub fn save_sidecar(&mut self, id: PhotoId) -> Result<SidecarSaved> {
        let owners = self.stem_owners();
        self.save_sidecar_with(id, &owners)
    }

    /// Where photo `id`'s sidecar goes: the preferred path and the spellings an existing packet may have (a shared stem
    /// owned by another file left out, by the catalog's rule and, for a raw beside the photo, the folder's).
    fn sidecar_places(&self, id: PhotoId, owners: &StemOwners) -> Result<(PathBuf, Vec<PathBuf>)> {
        let (mut preferred, mut candidates) = self.sidecar_paths(id, owners)?;
        let p = self.catalog.photo(id).ok_or(lcc_catalog::CatalogError::NoPhoto(id))?;
        let orig = file_path(p).unwrap_or_default();
        if !Path::new(orig).is_file() {
            return Err(EngineError::Other(format!("{}: the original {orig} is missing; no XMP sidecar is written", p.file_name)));
        }
        leave_stem_to_its_owner(Path::new(orig), &mut preferred, &mut candidates);
        Ok((preferred, candidates))
    }

    /// [`Self::sidecar_places`] from the catalog alone, without looking at the disk: a background write checks the
    /// original on its own thread, so an edit doesn't wait for a slow share.
    fn sidecar_paths(&self, id: PhotoId, owners: &StemOwners) -> Result<(PathBuf, Vec<PathBuf>)> {
        let p = self.catalog.photo(id).ok_or(lcc_catalog::CatalogError::NoPhoto(id))?;
        if p.copy_of.is_some() {
            return Err(EngineError::Other(format!("{} is a virtual copy: its settings live only in the catalog", p.file_name)));
        }
        let orig = file_path(p).ok_or_else(|| EngineError::Other(format!("{} is not a file on disk", p.file_name)))?;
        // A relative path would be taken from the working directory.
        if Path::new(orig).is_relative() {
            return Err(EngineError::Other(format!("{}: the original {orig} is missing; no XMP sidecar is written", p.file_name)));
        }
        let naming = owners.naming(p, self.xmp.naming);
        let preferred = sidecar_path(orig, naming);
        // the spellings the read side looks at ([`sidecar_candidates`]: `.xmp`/`.XMP`/`.Xmp`, and a full name with the photo's
        // extension in the other case), so a save merges into the file a read finds; a shared stem sidecar another photo owns
        // is left out
        let stem_is_ours = owners.naming(p, SidecarNaming::Stem) == SidecarNaming::Stem;
        let stem_spellings = xmp_cases(sidecar_path(orig, SidecarNaming::Stem));
        let candidates: Vec<PathBuf> = sidecar_candidates(orig, naming).filter(|c| stem_is_ours || !stem_spellings.contains(c)).collect();
        Ok((preferred, candidates))
    }

    /// A separated packet is still the photo's metadata: repair it before a fresh write occupies its destination. A
    /// failure preserves the queue and both existing packets.
    fn repair_before_save(&mut self, preferred: &Path, candidates: &[PathBuf]) -> Result<()> {
        self.repair_sidecars_for_paths(candidates, &crate::rename::RealFs)
            .map_err(|e| EngineError::Other(format!("{}: unfinished XMP repair: {e}", preferred.display())))
    }

    pub(crate) fn save_sidecar_with(&mut self, id: PhotoId, owners: &StemOwners) -> Result<SidecarSaved> {
        let (preferred, candidates) = self.sidecar_places(id, owners)?;
        self.repair_before_save(&preferred, &candidates)?;
        let original = PathBuf::from(self.catalog.photo(id).and_then(|p| file_path(p)).unwrap_or_default());
        let path = sidecar_target(candidates, preferred, &original);
        self.validate_sidecar_packets_for_paths(std::slice::from_ref(&path), &crate::rename::RealFs)?;
        // taken BEFORE the sidecar is read, by the keyword adoption or the merge: the file we hold bytes of is then never
        // older than the file `seen` describes, and the write is refused at the rename if another app saved it since
        let seen = stat_file(&path);
        self.adopt_sidecar_keywords(id, &path);
        #[cfg(test)]
        after_stat(&path);
        let p = self.catalog.photo(id).ok_or(lcc_catalog::CatalogError::NoPhoto(id))?;
        let err = |e: std::io::Error| EngineError::Other(format!("{}: {e}", path.display()));
        let (data, merged, backup) = sidecar_contents(&path, p, &self.catalog, &(self.clock)(), self.xmp.write_analysis).map_err(err)?;
        write_sidecar_unless_changed(&path, data.as_bytes(), seen).map_err(err)?;
        self.note_sidecar_write(&path, data.as_bytes());
        Ok(SidecarSaved { path, merged, backup })
    }

    /// Before photo `id`'s sidecar at `path` is written: when the library has no record of ever
    /// being in step with it (the XMP status is unknown, e.g. the photo was imported while the
    /// sidecar wasn't there, or its keyword table was skipped), the keywords the sidecar holds
    /// that the photo lacks are added to the photo first, so the save keeps them rather than
    /// replacing the file's keyword list with the library's (issue #1310). Keywords removed here
    /// after the photo was in step with its sidecar are not brought back: by then it has a record.
    /// Says whether any were added.
    pub(crate) fn adopt_sidecar_keywords(&mut self, id: PhotoId, path: &Path) -> bool {
        let Some(p) = self.catalog.photo(id) else { return false };
        if p.xmp.is_some() || p.copy_of.is_some() {
            return false;
        }
        let Ok(bytes) = read_capped(path, SIDECAR_READ_MAX) else { return false };
        let Ok(text) = std::str::from_utf8(&bytes) else { return false };
        let extra = sidecar_only_keywords(p, text);
        if extra.is_empty() {
            return false;
        }
        let mut meta = p.meta.clone();
        meta.keywords.extend(extra.iter().cloned());
        let op = Op::SetMeta { id, meta: Box::new(meta) };
        match self.catalog.apply(op.clone()) {
            Ok(_) => {
                // The adopted keywords were the photo's all along: an undo or redo of an earlier
                // metadata step must not take them away again (the photo is now in step with the
                // sidecar, so the next write would remove them from the file too).
                for entry in self.undo.iter_mut().chain(self.redo.iter_mut()) {
                    keep_keywords_in(&mut entry.op, id, &extra, 0);
                }
                log::info!("{}: kept the keywords only its sidecar had before saving it", path.display());
                self.pending_log.push(op);
                true
            }
            Err(e) => {
                log::warn!("{}: {e}", path.display());
                false
            }
        }
    }

    /// The op that applies a photo's sidecar (or embedded XMP) to the catalog, if there is one.
    pub fn read_sidecar_op(&self, id: PhotoId) -> Result<Option<(Op, PathBuf)>> {
        self.read_sidecar_op_with_warnings(id).map(|result| result.map(|(op, from, _, _)| (op, from)))
    }

    /// Like [`Session::read_sidecar_op`], retaining transient diagnostics for the command report.
    /// The sidecar's plug-in fields come back too (see [`SidecarData::plugin_fields`]).
    #[allow(clippy::type_complexity)]
    pub fn read_sidecar_op_with_warnings(
        &self,
        id: PhotoId,
    ) -> Result<Option<(Op, PathBuf, Vec<crate::import::ImportWarning>, Vec<(String, String, String)>)>> {
        let read = self.read_sidecar_op_named(id, self.sidecar_naming(id))?;
        Ok(read.map(|r| (r.op, r.from, r.warnings, r.fields)))
    }

    /// [`Session::read_sidecar_op_with_warnings`] with the photo's sidecar naming already worked
    /// out ([`Session::sidecar_namings`] once for many photos: per photo it is quadratic).
    ///
    /// The sidecar's size and time are taken BEFORE the file is read ([`FileRead::stat`]): what is stamped as "in step"
    /// is then never newer than what was read, so a file another app saves meanwhile is read at the next sync, not
    /// taken for read.
    pub(crate) fn read_sidecar_op_named(&self, id: PhotoId, naming: SidecarNaming) -> Result<Option<FileRead>> {
        let p = self.catalog.photo(id).ok_or(lcc_catalog::CatalogError::NoPhoto(id))?;
        // a virtual copy has no sidecar of its own (the write side refuses it, the status is Unknown): reading its
        // master's would put the master's metadata and develop settings over the copy's own
        if p.copy_of.is_some() {
            return Err(EngineError::Other(format!("{} is a virtual copy: its settings live only in the catalog, not in a sidecar", p.file_name)));
        }
        let Some(orig) = file_path(p) else { return Ok(None) };
        let found = find_sidecar(orig, naming);
        let stat = found.as_deref().and_then(stat_file);
        let (packet, from) = match found {
            // a sidecar that is there and can't be read is said so: it is not the same as a photo with no XMP
            Some(sidecar) => match read_sidecar_text(&sidecar, SIDECAR_READ_MAX) {
                Ok(packet) => (packet, sidecar),
                Err(e) => return Err(EngineError::Other(format!("{}: {e}", sidecar.display()))),
            },
            None => match read_packet_at(orig, p.kind, None) {
                Some(found) => found,
                None => return Ok(None),
            },
        };
        let sc = parse_sidecar(&packet, crate::crs::Target::for_photo(p)).map_err(|e| EngineError::Other(format!("{}: {e}", from.display())))?;
        let mut sc = sc.for_photo(p, orig);
        // (a sidecar file, not XMP embedded in the photo, and all of it)
        if stat.is_some() {
            sc = sc.read_from(&from);
            if packet_is_whole(&packet) {
                sc = sc.cleared_since(p.xmp);
            }
        }
        let stated = sc.stated();
        let warnings = sc.read_warnings(id, orig, || from.display().to_string());
        let fields = sc.plugin_fields.clone();
        let applied = self.sidecar_applied(id, sc)?;
        Ok(Some(FileRead { op: applied.op, from, warnings, fields, stat, stated }))
    }

    /// The op that applies what a sidecar says (already read and parsed, e.g. on a worker
    /// thread) to photo `id`: the sidecar wins. No file is read.
    pub fn sidecar_op(&self, id: PhotoId, sc: SidecarData) -> Result<Op> {
        self.sidecar_applied(id, sc).map(|a| a.op)
    }

    /// [`Session::sidecar_op`], and whether it changes any part of the photo a sidecar carries ([`carried`]).
    pub(crate) fn sidecar_applied(&self, id: PhotoId, sc: SidecarData) -> Result<Applied> {
        let p = self.catalog.photo(id).ok_or(lcc_catalog::CatalogError::NoPhoto(id))?;
        let sc = sc.resolve_label(&self.catalog);
        let mut q = (**p).clone();
        let develop_changed = merge_into(&mut q, &sc, &(self.clock)());
        let mut ops = sc.vignetting_calibration_ops(&self.catalog, &(self.clock)());
        ops.extend([
            Op::SetRating { id, rating: q.rating },
            Op::SetFlag { id, flag: q.flag },
            Op::SetLabel { id, label: q.label },
            Op::SetMeta { id, meta: Box::new(q.meta.clone()) },
        ]);
        if q.captured != p.captured {
            ops.push(Op::SetCaptured { id, captured: q.captured.clone() });
        }
        if q.analysis != p.analysis {
            ops.push(Op::SetAnalysis { id, analysis: q.analysis });
        }
        // a clip's trim and poster (the sidecar states them: `lcvid:`), as the news check ([`carried`]) counts them
        if let (Some(was), Some(now)) = (&p.video, &q.video) {
            if (was.trim_in, was.trim_out) != (now.trim_in, now.trim_out) {
                ops.push(Op::SetVideoTrim { id, trim_in: now.trim_in, trim_out: now.trim_out });
            }
            if was.poster_time != now.poster_time {
                ops.push(Op::SetVideoPoster { id, time: now.poster_time });
            }
        }
        if develop_changed {
            ops.extend(self.develop_op(id, (*q.develop).clone(), "Read Metadata from File"));
        }
        Ok(Applied { op: Op::Batch { ops }, differs: carried(&q, true) != carried(p, true) })
    }

    /// What the file system says about photo `id`'s sidecar now (`None`: it has none, or isn't a file).
    pub fn sidecar_stat(&self, id: PhotoId) -> Option<SidecarStat> {
        self.sidecar_stat_named(id, self.sidecar_naming(id))
    }

    /// Whether the photo's sidecar holds a whole XMP packet (its closing `rdf:RDF` or
    /// `x:xmpmeta` tag is there). An empty or cut-off file, such as one another app is still
    /// writing, is not: automatic reads leave it for a later check rather than take it as "no
    /// metadata".
    pub(crate) fn sidecar_complete(&self, id: PhotoId) -> bool {
        const MAX: u64 = 16 << 20;
        let Some(f) = self.catalog.photo(id).and_then(|p| file_path(p)).and_then(|o| find_sidecar(o, self.sidecar_naming(id))) else {
            return false;
        };
        // (a regular file only, read bounded and counted; over the cap or empty reads as incomplete: an empty file has no
        // closing tag)
        let Ok(bytes) = read_capped(&f, MAX) else { return false };
        packet_is_whole(&String::from_utf8_lossy(&bytes))
    }

    /// [`Session::sidecar_stat`] with the photo's sidecar naming already worked out (working it
    /// out is a pass over the whole catalog: per photo of a large import it is quadratic).
    fn sidecar_stat_named(&self, id: PhotoId, naming: SidecarNaming) -> Option<SidecarStat> {
        stat_file(&self.sidecar_path_named(id, naming)?)
    }

    fn sidecar_path_named(&self, id: PhotoId, naming: SidecarNaming) -> Option<PathBuf> {
        let p = self.catalog.photo(id)?;
        find_sidecar(file_path(p)?, naming)
    }

    /// Whether the sidecar found for photo `id` is a leftover rather than a change: not known to be the file the photo
    /// was in step with, and older than that one (a `<file>.xmp` from long ago, or a raw's `<stem>.xmp` that is its
    /// JPEG's again once the raw is gone). An automatic read must not put it over the library.
    pub(crate) fn sidecar_is_a_leftover(&self, id: PhotoId) -> bool {
        let Some(p) = self.catalog.photo(id) else { return false };
        let Some((x, was)) = p.xmp.and_then(|x| x.file.map(|was| (x, was))) else { return false };
        let Some(original) = file_path(p) else { return false };
        let Some(path) = find_sidecar(original, self.sidecar_naming(id)) else { return false };
        // only where two files may have been its sidecar: a raw beside it, or both spellings there. A lone sidecar
        // put back with an older date is a change like any other.
        x.stated_in != lcc_catalog::XmpStamp::sidecar_key(&path)
            && stat_file(&path).is_some_and(|now| now.mtime < was.mtime)
            && (crate::sidecar_owner::raw_owns_stem_at(Path::new(original))
                || [SidecarNaming::Stem, SidecarNaming::Full].iter().all(|n| xmp_cases(sidecar_path(original, *n)).iter().any(|c| c.is_file())))
    }

    /// The metadata-vs-XMP state of photo `id` (see [`lcc_catalog::xmp_state`]).
    pub fn xmp_status(&self, id: PhotoId) -> XmpStatus {
        match self.catalog.photo(id) {
            Some(p) => p.xmp_status(self.sidecar_stat(id)),
            None => XmpStatus::Unknown,
        }
    }

    /// Record that the photos' catalog state and their sidecars are in step now (right after a
    /// read from or write to the sidecar): app bookkeeping, journaled but not an undo step.
    /// With `only_with_sidecar`, photos without a sidecar file are skipped.
    pub(crate) fn record_xmp_stamps(&mut self, ids: &[PhotoId], only_with_sidecar: bool) {
        self.record_xmp_stamps_stating(ids, only_with_sidecar, None);
    }

    /// [`Session::record_xmp_stamps`] where the sidecars were not written from the photos: `stated` holds what each
    /// one read states ([`SidecarData::stated`]); one not in it was not read, and nothing is known of it. `None`: the
    /// sidecars were just written from the photos, and state what the photos hold.
    pub(crate) fn record_xmp_stamps_stating(
        &mut self,
        ids: &[PhotoId],
        only_with_sidecar: bool,
        stated: Option<&std::collections::HashMap<PhotoId, Stated>>,
    ) {
        let namings = self.sidecar_namings(ids);
        let stats: Vec<(PhotoId, Option<SidecarStat>, Stated)> = ids
            .iter()
            .zip(namings)
            .map(|(id, naming)| {
                let path = self.sidecar_path_named(*id, naming);
                let stat = path.as_deref().and_then(stat_file);
                let says = match stated {
                    Some(read) => read.get(id).copied().unwrap_or_default(),
                    None => path.zip(self.catalog.photo(*id)).map_or_else(Stated::default, |(path, p)| Stated::written(p, &path)),
                };
                (*id, stat, says)
            })
            .filter(|(_, stat, _)| !only_with_sidecar || stat.is_some())
            .collect();
        self.record_xmp_stamps_at(&stats);
    }

    /// [`Session::record_xmp_stamps`] with each photo's sidecar stat already taken and what it states: for a read, the
    /// stat of the file as it was when it was read ([`FileRead::stat`]), whatever it has become since.
    pub(crate) fn record_xmp_stamps_at(&mut self, stats: &[(PhotoId, Option<SidecarStat>, Stated)]) {
        for (id, stat, stated) in stats {
            let Some(p) = self.catalog.photo(*id) else { continue };
            let stamp = Some(stated.on(p.xmp_stamp_now(*stat)));
            if p.xmp == stamp {
                continue;
            }
            self.apply_stamp_op(Op::SetXmpStamp { id: *id, stamp });
        }
    }

    /// After an import that put another catalog's values over what each photo's sidecar said (a Lightroom catalog
    /// import, issue #1312): each photo's metadata status, from comparing the two. `read` is what each sidecar said,
    /// as the import merged it ([`crate::import::ImportOptions::keep_sidecars`]). A photo whose sidecar would change
    /// nothing on Read Metadata from File (keywords compared as a set) starts in step with it; one whose sidecar
    /// says something else starts as a conflict ([`lcc_catalog::XmpStamp::disagrees`]): the badge and the Metadata
    /// Status filter show it, nothing reads it automatically, and Read Metadata from File or Save Metadata to File
    /// settles it. Embedded XMP (no sidecar file) is left unstamped, as an import leaves it. Returns how many
    /// disagree. App bookkeeping, journaled but not an undo step.
    pub(crate) fn stamp_against_sidecars(&mut self, read: Vec<(PhotoId, SidecarData)>) -> usize {
        let ids: Vec<PhotoId> = read.iter().map(|(id, _)| *id).collect();
        let namings = self.sidecar_namings(&ids);
        // (the stat is taken here, on the thread that owns the library, as the import has always taken it)
        let items = read
            .into_iter()
            .zip(namings)
            .filter(|((id, _), _)| self.catalog.photo(*id).is_some_and(|p| p.copy_of.is_none() && !p.local))
            .filter_map(|((id, sc), naming)| Some((id, self.sidecar_stat_named(id, naming)?, Some(sc))))
            .collect();
        self.stamp_compared(items)
    }

    /// [`Session::stamp_against_sidecars`] with each sidecar's stat already taken, as it was when the sidecar was read
    /// (a sidecar saved since is then seen as changed on disk, not taken for read), and a sidecar that could not be read
    /// (`None`) shown as changed in the catalog, as an import leaves one it could not read. Returns how many disagree.
    pub(crate) fn stamp_compared(&mut self, items: Vec<(PhotoId, SidecarStat, Option<SidecarData>)>) -> usize {
        let now = (self.clock)();
        let mut disagree = 0usize;
        for (id, stat, sc) in items {
            let Some(p) = self.catalog.photo(id).filter(|p| p.copy_of.is_none() && !p.local) else { continue };
            let unread = sc.is_none();
            let stated = sc.as_ref().map_or_else(Stated::default, SidecarData::stated);
            let disagrees = sc.is_some_and(|sc| {
                let mut read_back = (**p).clone();
                merge_into(&mut read_back, &sc.cleared_since(p.xmp).resolve_label(&self.catalog), &now);
                !same_xmp_values(p, &read_back)
            });
            disagree = disagree.saturating_add(usize::from(disagrees));
            // (what a sidecar states counts as cleared later only once the library has been in step with it)
            let stated = if disagrees { Stated::of_stamp(p.xmp) } else { stated };
            let mut stamp = stated.on(lcc_catalog::XmpStamp { disagrees, ..p.xmp_stamp_now(Some(stat)) });
            if unread {
                // (not in step with what could not be read: the photo shows as changed in the catalog, as after an import)
                stamp.fingerprint = !stamp.fingerprint;
            }
            let stamp = Some(stamp);
            if p.xmp == stamp {
                continue;
            }
            self.apply_stamp_op(Op::SetXmpStamp { id, stamp });
        }
        disagree
    }

    /// Auto-write: sidecars for photos changed by `ops` (errors are logged, not returned).
    pub(crate) fn auto_write_sidecars(&mut self, ops: &[Op]) {
        let mut ids = Vec::new();
        ops.iter().for_each(|o| op_photos(o, &mut ids));
        self.auto_write_sidecars_of(ids);
    }

    /// Gather changed IDs before the saves mutate retained physical repair queues.
    ///
    /// `skip`: photos left out (a sidecar was just read onto them: [`Session::commit_sidecar_reads`]).
    pub(crate) fn auto_write_sidecars_since(&mut self, log_start: usize, skip: &[PhotoId]) {
        let mut ids = Vec::new();
        if let Some(ops) = self.pending_log.get(log_start..) {
            ops.iter().for_each(|o| op_photos(o, &mut ids));
            // the scores are in the sidecar only when the library writes them there
            if self.xmp.write_analysis {
                ops.iter().for_each(|o| analysis_photos(o, &mut ids));
            }
        }
        if !skip.is_empty() {
            // a folder-wide read puts every photo in both lists: a set keeps this linear
            let skip: std::collections::HashSet<PhotoId> = skip.iter().copied().collect();
            ids.retain(|id| !skip.contains(id));
        }
        self.auto_write_sidecars_of(ids);
    }

    /// [`Session::auto_write_sidecars`] for photos changed outside ops (plug-in fields).
    pub(crate) fn auto_write_sidecars_of(&mut self, ids: Vec<PhotoId>) {
        // (a file with a stuck write gets no other until that one has ended)
        #[cfg(not(target_arch = "wasm32"))]
        let ids = self.hold_back_stuck_sidecars(ids);
        if ids.is_empty() {
            return;
        }
        let owners = StemOwners::among(&self.catalog, &ids);
        // photos only browsed (not added) get no sidecar unless asked: looking at a folder changes nothing in it
        let browsed_too = self.xmp.write_browsed;
        #[cfg(not(target_arch = "wasm32"))]
        if self.sidecar_writer.is_some() && self.no_sidecar_repairs() {
            let stamp = (self.clock)();
            for id in ids {
                let Some(p) = self.catalog.photo(id).filter(|p| auto_writable(p, browsed_too)) else {
                    continue;
                };
                // a conflict already marked waits for the person to settle it (Read or Save Metadata)
                if p.xmp.is_some_and(|x| x.disagrees) {
                    log::warn!("auto-write XMP: photo {} has a metadata conflict; its sidecar is left as it is", id.0);
                    continue;
                }
                // a photo never in step with its sidecar: only these have their sidecar looked at here, once
                if p.xmp.is_none()
                    && let Ok((mut preferred, mut candidates)) = self.sidecar_paths(id, &owners)
                {
                    let original = PathBuf::from(file_path(p).unwrap_or_default());
                    // (a photo that is away says nothing about its sidecar: it is judged once it is back)
                    if !original.is_file() {
                        self.unsaved_sidecars.insert(id);
                        continue;
                    }
                    leave_stem_to_its_owner(&original, &mut preferred, &mut candidates);
                    let path = sidecar_target(candidates, preferred, &original);
                    if !self.before_first_write(id, &path) {
                        continue;
                    }
                }
                let Some(p) = self.catalog.photo(id) else { continue };
                let original = PathBuf::from(file_path(p).unwrap_or_default());
                let packets = Packets::with_analysis(p, &self.catalog, self.xmp.write_analysis);
                let expect = p.xmp.map(|x| x.file);
                let photo = Box::new((**p).clone());
                match self.sidecar_paths(id, &owners) {
                    Ok((preferred, candidates)) => {
                        if let Some(w) = &self.sidecar_writer {
                            w.submit(crate::sidecar_writer::Job {
                                id,
                                original,
                                preferred,
                                candidates,
                                photo,
                                packets,
                                stamp: stamp.clone(),
                                expect,
                            });
                        }
                    }
                    Err(e) => {
                        // the original is away (a share that dropped out): retried once it is back, as a failed write is
                        log::warn!("auto-write XMP: {e}");
                        self.unsaved_sidecars.insert(id);
                    }
                }
            }
            return;
        }
        for id in ids {
            if self.catalog.photo(id).is_some_and(|p| auto_writable(p, browsed_too)) {
                // a failure is kept for a retry once the file is reachable: a network share that dropped out mustn't
                // leave the sidecar silently behind the edit
                if let Err(e) = self.auto_save_sidecar(id, &owners) {
                    log::warn!("auto-write XMP: {e}");
                    self.unsaved_sidecars.insert(id);
                }
            }
        }
    }

    /// One automatic sidecar write made here (not on the writer thread), for an edit or a retry: the sidecar is saved
    /// and the photo recorded in step with it, unless another app changed it since the library was last in step with
    /// it (or a conflict is already marked): then it is left as it is and the photo marked as a conflict, for the
    /// person to settle with Read or Save Metadata (issue #1589). Whether it was written.
    fn auto_save_sidecar(&mut self, id: PhotoId, owners: &StemOwners) -> Result<bool> {
        let outcome = self.save_sidecar_recorded(id, owners, ForeignChange::Respect)?;
        self.unsaved_sidecars.remove(&id);
        Ok(matches!(outcome, SidecarSaveOutcome::Written(_)))
    }

    /// Photo `id`'s sidecar saved as every writer here saves it, in one place: what `foreign` says about a sidecar
    /// another app changed ([`ForeignChange`]), the save, and the photo recorded in step with the file just written (without
    /// that stamp it shows as changed on disk, and a queued automatic write finds our own file changed by another app).
    /// It does not wait for the automatic writes still queued: a run of saves settles them once first
    /// ([`Session::save_sidecars_settled`], [`Session::save_sidecar_settled`]).
    pub(crate) fn save_sidecar_recorded(&mut self, id: PhotoId, owners: &StemOwners, foreign: ForeignChange) -> Result<SidecarSaveOutcome> {
        let outcome = self.save_sidecar_guarded(id, owners, foreign)?;
        if matches!(outcome, SidecarSaveOutcome::Written(_)) {
            self.record_xmp_stamps(&[id], false);
        }
        Ok(outcome)
    }

    /// [`Session::save_sidecar_recorded`] after waiting for the queued automatic writes ([`Session::settle_sidecar_writes`]):
    /// they would land after this one. A wait that fails (a write is stuck) fails the save.
    pub(crate) fn save_sidecar_settled(&mut self, id: PhotoId, owners: &StemOwners, foreign: ForeignChange) -> Result<SidecarSaveOutcome> {
        self.settle_sidecar_writes()?;
        self.save_sidecar_recorded(id, owners, foreign)
    }

    /// [`Session::save_sidecar_recorded`] for each of `ids`, the queued automatic writes settled once before the first and
    /// the photos written recorded in step after the last (one pass over the catalog for them all). An `Err` is the wait
    /// that failed, nothing saved; each photo's own result is in the list, in the order of `ids`.
    pub(crate) fn save_sidecars_settled(
        &mut self,
        ids: &[PhotoId],
        owners: &StemOwners,
        foreign: ForeignChange,
    ) -> Result<Vec<(PhotoId, Result<SidecarSaveOutcome>)>> {
        self.settle_sidecar_writes()?;
        let results: Vec<(PhotoId, Result<SidecarSaveOutcome>)> =
            ids.iter().map(|id| (*id, self.save_sidecar_guarded(*id, owners, foreign))).collect();
        let written: Vec<PhotoId> = results.iter().filter(|(_, r)| matches!(r, Ok(SidecarSaveOutcome::Written(_)))).map(|(id, _)| *id).collect();
        self.record_xmp_stamps(&written, false);
        Ok(results)
    }

    /// The save of [`Session::save_sidecar_recorded`] without its stamp: the guard `foreign` asks for, then the write.
    fn save_sidecar_guarded(&mut self, id: PhotoId, owners: &StemOwners, foreign: ForeignChange) -> Result<SidecarSaveOutcome> {
        if foreign == ForeignChange::Respect {
            // A photo with no sidecar file on record is judged by what is on disk, so a packet a rename left behind is put
            // in place first: without it the photo looks as if it had none, and the write that moves it there would replace
            // what it states unchecked. A photo in step with a file takes an empty destination as no change, and a repair
            // that copies gives the packet a new time: judged after it, the library's own packet would look changed. A repair
            // that fails ends the write here, with nothing recorded: what stands at the new name is not the photo's packet.
            if self.catalog.photo(id).is_some_and(|p| p.xmp.is_none_or(|x| x.file.is_none() && !x.disagrees))
                && !self.no_sidecar_repairs()
                && let Ok((preferred, candidates)) = self.sidecar_places(id, owners)
            {
                self.repair_before_save(&preferred, &candidates)?;
            }
            match self.catalog.photo(id).and_then(|p| p.xmp) {
                Some(x) if x.disagrees || changed_by_another_app(self.sidecar_stat(id), x.file, None) => {
                    self.mark_xmp_conflict(id, &format!("photo {}'s sidecar", id.0));
                    return Ok(SidecarSaveOutcome::LeftAsIs);
                }
                Some(_) => {}
                None => {
                    let (preferred, candidates) = self.sidecar_places(id, owners)?;
                    let original = PathBuf::from(self.catalog.photo(id).and_then(|p| file_path(p)).unwrap_or_default());
                    let path = sidecar_target(candidates, preferred, &original);
                    if !self.before_first_write(id, &path) {
                        return Ok(SidecarSaveOutcome::LeftAsIs);
                    }
                }
            }
        }
        self.save_sidecar_with(id, owners).map(SidecarSaveOutcome::Written)
    }

    /// Before the first automatic write for a photo the library has no record of being in step with: what is at `path`
    /// is looked at once. A sidecar that states something the write would replace is left for the person, and the photo
    /// shows as a conflict. Otherwise its extra keywords are kept (issue #1310) and the photo is recorded as changed in
    /// the catalog against the file as it is, so a write that then fails or never runs still shows. Whether to write.
    fn before_first_write(&mut self, id: PhotoId, path: &Path) -> bool {
        // (looked at before the file is read: one saved meanwhile is then newer than the record, and left. Only a file
        // has an identity, as the status queries take it)
        let file = stat_file(path).filter(|_| path.is_file());
        let Some(p) = self.catalog.photo(id).filter(|p| p.xmp.is_none() && p.copy_of.is_none()) else { return true };
        // why the file is left: it can't be understood (so nothing says it agrees), or it says something else. One that
        // is not there or not reachable is neither: the write finds out, and never replaces what it can't read.
        let held = match read_sidecar_text(path, SIDECAR_READ_MAX) {
            Ok(text) if text.trim().is_empty() => None,
            Ok(text) if !packet_is_whole(&text) => Some("is cut off".to_string()),
            Ok(text) => match parse_sidecar(&text, crate::crs::Target::for_photo(p)) {
                Ok(sc) => {
                    let sc = sc.for_photo(p, file_path(p).unwrap_or_default()).resolve_label(&self.catalog);
                    write_would_replace(p, &sc, &(self.clock)()).then(|| "says something else than the library".to_string())
                }
                Err(why) => Some(format!("can't be read as XMP ({why})")),
            },
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => Some(format!("can't be read ({e})")),
            Err(_) => None,
        };
        if let Some(why) = held {
            log::warn!("auto-write XMP: {} {why} and has not been read; it is left as it is", path.display());
            let stamp = lcc_catalog::XmpStamp { disagrees: true, ..p.xmp_stamp_now(file) };
            self.apply_stamp_op(Op::SetXmpStamp { id, stamp: Some(stamp) });
            return false;
        }
        self.adopt_sidecar_keywords(id, path);
        if let Some(p) = self.catalog.photo(id) {
            let mut stamp = p.xmp_stamp_now(file);
            stamp.fingerprint = !stamp.fingerprint;
            self.apply_stamp_op(Op::SetXmpStamp { id, stamp: Some(stamp) });
        }
        true
    }

    /// An automatic write left photo `id`'s sidecar alone because another app changed it: the photo shows as a
    /// conflict (its stamp otherwise as it was), and the skip is logged. App bookkeeping, journaled but not an undo step.
    pub(crate) fn mark_xmp_conflict(&mut self, id: PhotoId, sidecar: &str) {
        let Some(x) = self.catalog.photo(id).and_then(|p| p.xmp) else { return };
        log::warn!("auto-write XMP: {sidecar} was changed by another app and not read yet; it is left as it is");
        if x.disagrees {
            return;
        }
        // (a stamp the catalog refuses is logged there: the photo is then not marked as a conflict)
        self.apply_stamp_op(Op::SetXmpStamp { id, stamp: Some(lcc_catalog::XmpStamp { disagrees: true, ..x }) });
    }

    /// Apply a `SetXmpStamp` (app bookkeeping) and keep it for the journal; a stamp the catalog refuses is logged, not
    /// dropped without a word, since the photo then keeps showing its old status.
    fn apply_stamp_op(&mut self, op: Op) {
        match self.catalog.apply(op.clone()) {
            Ok(_) => self.pending_log.push(op),
            Err(e) => log::warn!("the XMP status of a photo could not be recorded ({e}); it may keep showing its earlier status"),
        }
    }

    /// Record that photo `id` is in step with the sidecar a background write left: `stamp` was made from the photo's
    /// state the packet was made from, so an edit made while the write ran still shows as changed in the catalog.
    #[cfg(not(target_arch = "wasm32"))]
    fn record_written_stamp(&mut self, id: PhotoId, stamp: lcc_catalog::XmpStamp) {
        let Some(p) = self.catalog.photo(id) else { return };
        let stamp = Some(stamp);
        if p.xmp == stamp {
            return;
        }
        self.apply_stamp_op(Op::SetXmpStamp { id, stamp });
    }

    /// No sidecar move is waiting to be repaired: what a background write needs, since only the command path keeps the
    /// repairs' bookkeeping in step with a write.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn no_sidecar_repairs(&self) -> bool {
        self.pending_sidecar_repairs.is_empty() && self.undo.iter().chain(&self.redo).all(|e| e.retry_sidecars.is_empty())
    }

    /// Make automatic sidecar writes on a thread of their own (`on`), or in the command that changed the photo, as by
    /// default. The desktop app turns this on: on a network share a write is many round trips. Turning it off makes
    /// the writes still queued first.
    pub fn set_background_sidecar_writes(&mut self, on: bool) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if on && self.sidecar_writer.is_none() {
                self.sidecar_writer = crate::sidecar_writer::Writer::start(self.activity.clone());
            } else if !on && self.sidecar_writer.is_some() {
                self.flush_sidecar_writes();
                self.sidecar_writer = None;
            }
        }
        #[cfg(target_arch = "wasm32")]
        let _ = on;
    }

    /// Background sidecar writes queued or being made.
    pub fn sidecar_writes_pending(&self) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        return self.sidecar_writer.as_ref().map_or(0, crate::sidecar_writer::Writer::pending);
        #[cfg(target_arch = "wasm32")]
        0
    }

    /// Take in the background sidecar writes that finished: a failed one waits for a retry, as a failed write in a
    /// command does. Returns how many were written.
    pub fn poll_sidecar_writes(&mut self) -> usize {
        // (nothing is recorded in a catalog an internal error left half changed: the results wait for the reopen)
        if self.catalog.is_suspect() {
            return 0;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.release_stuck_sidecars();
            self.take_in_finished_sidecars()
        }
        #[cfg(target_arch = "wasm32")]
        0
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn take_in_finished_sidecars(&mut self) -> usize {
        if self.catalog.is_suspect() {
            return 0;
        }
        let Some(w) = &self.sidecar_writer else { return 0 };
        let done = w.take_done();
        self.take_in_sidecar_results(done)
    }

    /// What finished background writes mean for the library ([`Self::poll_sidecar_writes`]). Returns how many were
    /// written.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn take_in_sidecar_results(&mut self, done: Vec<crate::sidecar_writer::Done>) -> usize {
        let mut written = 0;
        for (id, original, result) in done {
            match result {
                Ok(crate::sidecar_writer::Written::Wrote { path, bytes, stamp }) => {
                    self.note_sidecar_write(&path, &bytes);
                    self.unsaved_sidecars.remove(&id);
                    self.record_written_stamp(id, stamp);
                    written += 1;
                }
                Ok(crate::sidecar_writer::Written::ChangedOnDisk(path)) => {
                    self.unsaved_sidecars.remove(&id);
                    self.mark_xmp_conflict(id, &path.display().to_string());
                }
                // the original wasn't there: when the photo is still at that path (a share that dropped out, not a
                // move or a removal made here) the write waits for a retry, as a write made in the command does
                Ok(crate::sidecar_writer::Written::Gone) => {
                    let same =
                        self.catalog.photo(id).filter(|p| p.copy_of.is_none()).and_then(|p| file_path(p)).is_some_and(|f| Path::new(f) == original);
                    if same {
                        self.unsaved_sidecars.insert(id);
                    }
                }
                Err(e) => {
                    log::warn!("auto-write XMP: {e}");
                    self.unsaved_sidecars.insert(id);
                }
            }
        }
        written
    }

    /// Wait for the background sidecar writes queued so far (at most 30 s) and take them in: when the library closes
    /// or another opens, and before a retry. A write still stuck then is logged and left to finish.
    pub fn flush_sidecar_writes(&mut self) {
        if let Err(e) = self.settle_sidecar_writes() {
            log::warn!("{e}");
        }
    }

    /// [`Self::flush_sidecar_writes`] for a file operation the queued writes could race (a photo's file moving, a
    /// sidecar read or saved on request, a change of the sidecar preferences): a write still stuck after the wait (a
    /// network share that stopped answering), or set aside at a tear and not ended, fails it, so nothing lands at an old
    /// path or under an older write.
    pub(crate) fn settle_sidecar_writes(&mut self) -> Result<()> {
        self.settle_queued_sidecar_writes()?;
        // (a write set aside at a tear is waited for no longer: it has had its wait)
        #[cfg(not(target_arch = "wasm32"))]
        if !self.stuck_sidecars.is_empty() {
            return Err(still_writing(self.stuck_sidecar_folder()));
        }
        Ok(())
    }

    /// [`Self::settle_sidecar_writes`] for opening a library: only the queued writes are of the open one. A write set
    /// aside at a tear records in its own library or nowhere, so it doesn't keep another, or a reopen, from being opened.
    pub(crate) fn settle_queued_sidecar_writes(&mut self) -> Result<()> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            // (first: it queues writes, which the wait below is then for)
            self.release_stuck_sidecars();
            let limit = self.sidecar_flush_limit;
            let stuck = self.sidecar_writer.as_ref().filter(|w| w.pending() > 0 && !w.wait_idle(limit)).map(|w| w.stuck_folder());
            self.take_in_finished_sidecars();
            if let Some(folder) = stuck {
                return Err(still_writing(folder));
            }
        }
        Ok(())
    }

    /// How long [`Self::settle_sidecar_writes`] waits (tests make it short).
    #[cfg(all(test, unix))]
    pub(crate) fn set_sidecar_flush_limit(&mut self, limit: std::time::Duration) {
        self.sidecar_flush_limit = limit;
    }

    /// How many photos have an automatic sidecar write waiting (it failed: the folder offline, read-only or full).
    pub fn unsaved_sidecars(&self) -> usize {
        self.unsaved_sidecars.len()
    }

    /// Write the waiting sidecars whose originals are reachable again (the availability cache answers without
    /// touching the disk for the others); photos that are gone, or with auto-write off, are dropped from the wait.
    /// Returns how many were written.
    pub fn retry_unsaved_sidecars(&mut self) -> usize {
        // (nothing of a catalog an internal error left half changed is written beside the originals: they wait for the
        // reopen, which makes them from what is on disk)
        if self.catalog.is_suspect() {
            return 0;
        }
        if !self.xmp.auto_write {
            self.unsaved_sidecars.clear();
            return 0;
        }
        let mut ready = Vec::new();
        for id in self.unsaved_sidecars.clone() {
            match self.catalog.photo(id).filter(|p| p.copy_of.is_none()).and_then(|p| file_path(p).map(str::to_owned)) {
                None => {
                    self.unsaved_sidecars.remove(&id);
                }
                Some(path) if self.media.availability.exists(&path) == Some(true) => ready.push(id),
                Some(_) => {}
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        let ready = self.hold_back_stuck_sidecars(ready);
        if ready.is_empty() {
            return 0;
        }
        let owners = StemOwners::among(&self.catalog, &ready);
        let mut written = 0;
        for id in ready {
            match self.auto_save_sidecar(id, &owners) {
                Ok(true) => written += 1,
                Ok(false) => {}
                Err(e) => log::warn!("retry XMP: {e}"),
            }
        }
        written
    }
}

#[cfg(test)]
mod tests {
    /// Settings that can't be written as JSON are left out of the packet (and logged), not written as an empty
    /// string; ones that can, including a non-finite number (JSON has `null` for it), are written whole.
    #[test]
    fn settings_that_cant_be_serialised_are_left_out_not_written_empty() {
        use std::collections::BTreeMap;
        struct Failing;
        impl serde::Serialize for Failing {
            fn serialize<S: serde::Serializer>(&self, _: S) -> std::result::Result<S::Ok, S::Error> {
                Err(serde::ser::Error::custom("refuses"))
            }
        }
        // a map keyed by a pair has no JSON form
        let pair_keys: BTreeMap<(u8, u8), u8> = BTreeMap::from([((1, 2), 3)]);
        assert_eq!(super::settings_json(&Failing), None);
        assert_eq!(super::settings_json(&pair_keys), None);
        assert_eq!(super::settings_json(&BTreeMap::from([("a", 1)])).as_deref(), Some(r#"{"a":1}"#));
        assert_eq!(super::settings_json(&[f64::NAN, f64::INFINITY, 1.5]).as_deref(), Some("[null,null,1.5]"));
        assert_eq!(super::settings_json(&()).as_deref(), Some("null"));
        // the photo's own settings are written, and the packet carries them
        let p = photo();
        let packet = super::sidecar_packet(&p, &lcc_catalog::Catalog::new());
        assert!(packet.contains("<lc:settings>"), "{packet}");
        assert!(matches!(super::parse_sidecar(&packet, crate::crs::Target::Rendered).unwrap().develop, Some(DevelopPatch::Full(_))));
    }

    /// A saved settings block with one wrong-typed field is read in part (`Readable`: the sections that read are used, the
    /// one that did not is named, and the packet's other develop fields do not stand in), and it is not silent: the reader
    /// says why, so the caller can name the file. A good block, and a packet without one, say nothing.
    #[test]
    fn a_settings_block_that_cant_be_read_says_why() {
        let p = photo();
        let good = super::sidecar_packet(&p, &lcc_catalog::Catalog::new());
        let sc = super::parse_sidecar(&good, crate::crs::Target::Rendered).unwrap();
        assert!(sc.settings_error.is_none() && matches!(sc.develop, Some(DevelopPatch::Full(_))));
        // the block, with the exposure written as text
        let (a, b) = (good.find("<lc:settings>").unwrap() + "<lc:settings>".len(), good.find("</lc:settings>").unwrap());
        let json = &good[a..b];
        let mut v: serde_json::Value =
            serde_json::from_str(&json.replace("&quot;", "\"").replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">")).unwrap();
        v["light"]["exposure"] = serde_json::json!("a lot");
        let wrong = good.replacen(json, &v.to_string().replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;"), 1);
        let sc = super::parse_sidecar(&wrong, crate::crs::Target::Rendered).unwrap();
        let Some(DevelopPatch::Readable { kept, dropped }) = &sc.develop else { panic!("read in part, not whole or not at all: {:?}", sc.develop) };
        assert_eq!(dropped, &["light".to_string()]);
        assert!(kept.get("light").is_none(), "the unreadable section is not among those kept: {kept}");
        let why = sc.settings_error.clone().expect("it says why");
        assert!(why.contains("exposure") || why.contains("invalid type"), "{why}");
        // the warning names the file and says why
        let line = sc.settings_problem("/shots/a.xmp").expect("a warning");
        assert!(line.contains("/shots/a.xmp") && line.contains(&why), "{line}");
        assert_eq!(super::parse_sidecar(&good, crate::crs::Target::Rendered).unwrap().settings_problem("/shots/a.xmp"), None);
        // a block that is not JSON at all says so too
        let garbled = good.replacen(json, "{not json", 1);
        assert!(super::parse_sidecar(&garbled, crate::crs::Target::Rendered).unwrap().settings_error.is_some());
        // and a packet that carries no block has nothing to say
        let none = good.replacen(&good[good.find("<lc:settings>").unwrap()..good.find("</lc:settings>").unwrap() + "</lc:settings>".len()], "", 1);
        assert!(!none.contains("lc:settings"));
        assert!(super::parse_sidecar(&none, crate::crs::Target::Rendered).unwrap().settings_error.is_none());
    }

    /// The packet `good` with its `lc:settings` block changed by `edit` (the JSON the block holds).
    fn packet_with_settings(good: &str, edit: impl FnOnce(&mut serde_json::Value)) -> String {
        let (a, b) = (good.find("<lc:settings>").unwrap() + "<lc:settings>".len(), good.find("</lc:settings>").unwrap());
        let json = &good[a..b];
        let mut v: serde_json::Value =
            serde_json::from_str(&json.replace("&quot;", "\"").replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">")).unwrap();
        edit(&mut v);
        good.replacen(json, &v.to_string().replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;"), 1)
    }

    /// One key the reader cannot read costs that key, not the saved settings (REVIEW2-156): the others are taken, and what is
    /// left as the photo has it is not reset; the sidecar names what was dropped, by key, in a typed list and in the text.
    /// A block that is not JSON is still refused whole, a block that reads says nothing, and the warning is made once.
    #[test]
    fn one_unreadable_settings_key_costs_only_that_key() {
        let mut p = photo();
        let good = super::sidecar_packet(&p, &lcc_catalog::Catalog::new());
        let wrong = packet_with_settings(&good, |v| {
            v["light"]["exposure"] = serde_json::json!("a lot");
            v["effects"]["clarity"] = serde_json::json!(40.0);
        });
        let sc = super::parse_sidecar(&wrong, crate::crs::Target::Rendered).unwrap();
        assert!(matches!(sc.develop, Some(DevelopPatch::Readable { .. })), "{:?}", sc.develop);
        assert_eq!(sc.settings_dropped, ["lc:settings.light"]);
        let why = sc.settings_error.clone().expect("it says why");
        assert!(why.starts_with("light:"), "the key is named: {why}");
        // applied to a photo that has its own exposure, the exposure stays and the readable key lands
        let mut d = (*p.develop).clone();
        d.light.exposure = 1.25;
        p.develop = std::sync::Arc::new(d);
        assert!(super::merge_into(&mut p, &sc, "now"));
        assert_eq!((p.develop.light.exposure, p.develop.effects.clarity), (1.25, 40.0));
        // the one typed warning names the dropped key, under its own code (not another editor's unmapped fields), and the
        // file's name is made only when there is something to say
        let w = sc.settings_warning(|| "/shots/a.xmp".to_string()).expect("a warning");
        assert_eq!(w.fields, ["lc:settings.light"]);
        assert_eq!(w.code, crate::import::ImportWarningCode::SettingsUnreadable);
        assert_eq!((w.path.as_str(), w.photo), ("", None), "the reader that holds them fills them in");
        let line = sc.settings_problem("/shots/a.xmp").unwrap();
        assert!(line.contains("/shots/a.xmp") && line.contains("keys that could be read are used"), "{line}");
        // a block that reads whole: no error, no warning, nothing dropped
        let whole = super::parse_sidecar(&good, crate::crs::Target::Rendered).unwrap();
        let made = std::cell::Cell::new(false);
        assert_eq!(
            whole.settings_warning(|| {
                made.set(true);
                String::new()
            }),
            None
        );
        assert!(!made.get(), "the context is made only when there is something to say");
        assert!(whole.settings_error.is_none() && whole.settings_dropped.is_empty() && whole.warnings.is_empty(), "{:?}", whole.warnings);
        // JSON that is not settings at all (a number) is refused whole, and the line says the photo's settings stay
        let number = packet_with_settings(&good, |v| *v = serde_json::json!(7));
        let refused = super::parse_sidecar(&number, crate::crs::Target::Rendered).unwrap();
        assert_eq!(refused.settings_dropped, ["lc:settings"]);
        assert!(refused.develop.is_none());
        assert_eq!(refused.settings_warning(|| "/shots/b.xmp".to_string()).unwrap().fields, ["lc:settings"]);
        assert!(refused.settings_problem("/shots/b.xmp").unwrap().contains("left as they are"));
        // text that is not JSON: the same, whole
        let garbled = good.replacen(&good[good.find("<lc:settings>").unwrap() + 13..good.find("</lc:settings>").unwrap()], "{not json", 1);
        let sc = super::parse_sidecar(&garbled, crate::crs::Target::Rendered).unwrap();
        assert_eq!((sc.settings_dropped, sc.develop), (vec!["lc:settings".to_string()], None));
    }

    /// A sidecar written after the user reset a group (serialization leaves a group at its default out), with one key that cannot
    /// be read, resets that group on the photo as the same sidecar read whole would, and leaves only the unreadable key as the
    /// photo has it: not the photo's old value of the reset group (REVIEW3-06).
    #[test]
    fn a_sidecar_with_an_unreadable_key_still_resets_the_groups_it_leaves_out() {
        let written = photo();
        assert_eq!(written.develop.glow, lcc_develop::DevelopSettings::default().glow, "the sidecar's photo has Glow at its default");
        let good = super::sidecar_packet(&written, &lcc_catalog::Catalog::new());
        let wrong = packet_with_settings(&good, |v| {
            assert!(v.get("glow").is_none(), "the block leaves a default group out");
            v["light"] = serde_json::json!("a lot");
            v["effects"]["clarity"] = serde_json::json!(40.0);
        });
        let sc = super::parse_sidecar(&wrong, crate::crs::Target::Rendered).unwrap();
        // this machine's photo has its own Glow and exposure
        let mut p = photo();
        let mut d = (*p.develop).clone();
        d.glow.amount = 35.0;
        d.light.exposure = 1.25;
        d.effects.clarity = 5.0;
        p.develop = std::sync::Arc::new(d);
        assert!(super::merge_into(&mut p, &sc, "now"));
        assert_eq!(p.develop.glow, lcc_develop::DevelopSettings::default().glow, "Glow is reset, as the sidecar says");
        assert_eq!(p.develop.light.exposure, 1.25, "the unreadable key stays the photo's own");
        assert_eq!(p.develop.effects.clarity, 40.0, "a key that read lands");
        // the same sidecar when everything reads: also reset
        let whole = super::parse_sidecar(&good, crate::crs::Target::Rendered).unwrap();
        let mut q = photo();
        let mut d = (*q.develop).clone();
        d.glow.amount = 35.0;
        q.develop = std::sync::Arc::new(d);
        assert!(super::merge_into(&mut q, &whole, "now"));
        assert_eq!(q.develop.glow, lcc_develop::DevelopSettings::default().glow);
    }

    /// The flat-field map a block carries is stored with settings that reference it, and not from a block that is refused whole.
    #[test]
    fn a_settings_blocks_flat_field_map_is_kept_only_with_settings_that_read() {
        let mut p = photo();
        let evs: Vec<f64> = (0..12).map(|i| 0.5 * f64::from(i) / 11.0).collect();
        let map = lcc_develop::EmbeddedVignettingMap::from_ev([6000, 4000], [4, 3], None, Default::default(), &evs).unwrap();
        let mut d = (*p.develop).clone();
        d.optics.vignetting_calibration = Some(lcc_develop::VignettingMapId::of(&map));
        p.develop = std::sync::Arc::new(d);
        let good = super::sidecar_packet(&p, &lcc_catalog::Catalog::new());
        let with_map = packet_with_settings(&good, |v| lcc_develop::embed_portable(v, |_| Some(map.clone())));
        assert!(with_map.contains("vignetting_calibration_map"), "the fixture carries a map");
        assert_eq!(super::parse_sidecar(&with_map, crate::crs::Target::Rendered).unwrap().vignetting_maps.len(), 1, "settings that read");
        let one_key_wrong = packet_with_settings(&with_map, |v| v["light"]["exposure"] = serde_json::json!("x"));
        let sc = super::parse_sidecar(&one_key_wrong, crate::crs::Target::Rendered).unwrap();
        assert_eq!(sc.vignetting_maps.len(), 1, "settings that read in part keep theirs");
        // every key unreadable: the block is refused, and no map is left behind
        let none_read = packet_with_settings(&with_map, |v| {
            // (`process` reads whatever it is given, so it is left out: every other key holds something it cannot read)
            v.as_object_mut().unwrap().remove("process");
            let keys: Vec<String> = v.as_object().unwrap().keys().filter(|k| *k != "optics").cloned().collect();
            for k in keys {
                v[k] = serde_json::json!(true);
            }
            // (the optics carry the map, and one field of them that does not read: the section is dropped with the rest)
            v["optics"]["vignetting_calibration_amount"] = serde_json::json!("x");
        });
        let sc = super::parse_sidecar(&none_read, crate::crs::Target::Rendered).unwrap();
        assert!(sc.develop.is_none() && sc.vignetting_maps.is_empty(), "{:?}", sc.develop);
        assert!(!sc.settings_dropped.is_empty());
    }

    /// `is_blank` leaves out what a sidecar says about itself, and decides on every other field by equality with the default: a
    /// field added to [`SidecarData`] later must be placed here, as one a photo could take (nothing to do: it makes the sidecar
    /// not blank) or as a diagnostic (reset in `is_blank` and listed in `diagnostics` below), before this compiles.
    #[test]
    fn every_field_of_a_sidecar_is_either_taken_or_a_diagnostic() {
        let SidecarData {
            rating: _,
            flag: _,
            label: _,
            label_text: _,
            title: _,
            caption: _,
            copyright: _,
            copyright_marked: _,
            usage_terms: _,
            copyright_url: _,
            creator: _,
            contact: _,
            location: _,
            city: _,
            state: _,
            country: _,
            country_code: _,
            alt_text: _,
            extended_description: _,
            headline: _,
            description_writer: _,
            category: _,
            supplemental_categories: _,
            subject_code: _,
            gps: _,
            keywords: _,
            regions: _,
            regions_drawn_on: _,
            orientation: _,
            regions_turn: _,
            turned_to: _,
            captured: _,
            develop: _,
            vignetting_maps: _,
            video_trim: _,
            video_poster: _,
            warnings: _,
            plugin_fields: _,
            analysis: _,
            plugin_filters: _,
            // the diagnostics
            settings_error: _,
            settings_dropped: _,
            cleared: _,
            file: _,
            truncated: _,
            cut_off: _,
        } = SidecarData::default();
        let diagnostics: [fn(&mut SidecarData); 3] = [
            |sc| sc.settings_error = Some("light: invalid type".into()),
            |sc| sc.settings_dropped = vec!["lc:settings.light".into()],
            |sc| {
                sc.warnings.extend(Some(crate::import::ImportWarning {
                    path: String::new(),
                    code: crate::import::ImportWarningCode::SettingsUnreadable,
                    profile: None,
                    mode: None,
                    fields: vec!["lc:settings.light".into()],
                    photo: None,
                }))
            },
        ];
        for (i, set) in diagnostics.iter().enumerate() {
            let mut sc = SidecarData::default();
            set(&mut sc);
            assert!(sc.is_blank(), "diagnostic {i} alone leaves the sidecar blank");
        }
    }

    /// A sidecar that holds nothing but an unreadable settings block says nothing a photo could take: it is blank, as one
    /// without the block would be, whatever it says about itself (the error text, the dropped names, their warning), while
    /// any one real field makes it not blank.
    #[test]
    fn an_unreadable_settings_block_alone_leaves_a_blank_sidecar() {
        let mut sc = SidecarData::default();
        assert!(sc.is_blank());
        sc.settings_error = Some("light: invalid type".into());
        sc.settings_dropped = vec!["lc:settings".into()];
        sc.warnings.extend(sc.settings_warning(|| "/shots/a.xmp".to_string()));
        assert!(!sc.warnings.is_empty(), "the diagnostics are there");
        assert!(sc.is_blank(), "and do not make the sidecar something to carry");
        assert_ne!(sc, SidecarData::default(), "(the plain equality that used to decide it said otherwise)");
        // anything a photo could take makes it not blank: a rating, a develop patch, another warning
        let mut rated = sc.clone();
        rated.rating = Some(3);
        assert!(!rated.is_blank());
        let mut patched = sc.clone();
        patched.develop = Some(DevelopPatch::Readable { kept: serde_json::json!({}), dropped: Vec::new() });
        assert!(!patched.is_blank());
        let mut other = sc.clone();
        other.warnings.push(crate::import::ImportWarning {
            path: String::new(),
            code: crate::import::ImportWarningCode::CameraProfile,
            profile: Some("Adobe Vivid".into()),
            mode: None,
            fields: Vec::new(),
            photo: None,
        });
        assert!(!other.is_blank(), "a warning of another kind is something to report");
    }

    /// Issue #2674: a WebP keeps its EXIF and XMP chunks after the image data, a TIFF's first IFD can follow its strips
    /// and a JPEG's Exif other long segments, so the orientation can be past the first [`super::ORIENTATION_SPAN`] of
    /// the file. Every file gives what the import gives reading it whole: Exif over XMP wherever each is, a WebP's last
    /// EXIF chunk and a JPEG's first Exif segment, and none for a file that states none.
    #[test]
    fn the_file_orientation_is_found_after_the_image_data() {
        let dir = std::env::temp_dir().join(format!("lcc-file-orientation-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exif = lcc_meta::write_exif(&lcc_meta::Metadata { orientation: Some(lcc_meta::Orientation::Rotate90), ..Default::default() }).unwrap();
        let span = super::ORIENTATION_SPAN as usize;
        let (o6, o8) = (Some(lcc_meta::Orientation::Rotate90), Some(lcc_meta::Orientation::Rotate270));
        // a WebP: VP8X, then `chunks`
        let webp = |chunks: &[(&[u8], Vec<u8>)]| {
            let mut w = b"RIFF\0\0\0\0WEBP".to_vec();
            for (id, data) in [(&b"VP8X"[..], vec![0; 10])].iter().chain(chunks) {
                w.extend_from_slice(id);
                w.extend_from_slice(&(data.len() as u32).to_le_bytes());
                w.extend_from_slice(data);
                if data.len() % 2 == 1 {
                    w.push(0);
                }
            }
            w
        };
        let image = |len: usize| (&b"VP8L"[..], vec![0; len]);
        let exif_chunk = (&b"EXIF"[..], [&b"Exif\0\0"[..], &exif].concat());
        // an EXIF chunk over the span (orientation 6 too), one stating no orientation, and an XMP packet stating 8
        let huge_exif = (&b"EXIF"[..], [&b"Exif\0\0"[..], &exif, &vec![0; span]].concat());
        let plain = lcc_meta::write_exif(&lcc_meta::Metadata::default()).unwrap();
        let plain_chunk = (&b"EXIF"[..], [&b"Exif\0\0"[..], &plain].concat());
        let packet = lcc_meta::write_xmp(&lcc_meta::Metadata { orientation: o8, ..Default::default() }, None);
        let xmp_chunk = (&b"XMP "[..], packet.clone().into_bytes());
        // the XMP packet padded with whitespace to `len` bytes
        let padded_xmp = |len: usize| {
            let mut p = packet.clone().into_bytes();
            p.resize(len, b' ');
            (&b"XMP "[..], p)
        };
        // an EXIF chunk holding only a TIFF header, whose IFD offset (16) points past the chunk's end into the next
        // chunk's data, where an IFD stating orientation 6 sits
        let stray_exif = (&b"EXIF"[..], b"II*\0\x10\0\0\0".to_vec());
        let stray_ifd = (&b"JUNK"[..], vec![1, 0, 0x12, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0]);
        // a TIFF whose first IFD follows more than the first MiB of image data: an orientation tag of `values` values
        // whose field starts with `value` (with more than two, it is an offset), a tag pointing elsewhere, and an XMP
        // packet (tag 700) stored after the IFD
        let tiff = |le: bool, orientation: Option<(u32, u16)>, xmp: Option<&str>| {
            let (u16_of, u32_of): (fn(u16) -> [u8; 2], fn(u32) -> [u8; 4]) =
                if le { (u16::to_le_bytes, u32::to_le_bytes) } else { (u16::to_be_bytes, u32::to_be_bytes) };
            let strips = span + 64;
            let mut entries = Vec::new();
            if let Some((values, value)) = orientation {
                entries.push((274u16, 3u16, values, [u16_of(value), [0, 0]].concat()));
            }
            entries.push((305, 2, 64, u32_of(4).to_vec()));
            let packet_at = 8 + strips + 2 + 12 * (entries.len() + usize::from(xmp.is_some())) + 4;
            if let Some(x) = xmp {
                entries.push((700, 7, x.len() as u32, u32_of(packet_at as u32).to_vec()));
            }
            let mut t = if le { b"II*\0".to_vec() } else { b"MM\0*".to_vec() };
            t.extend_from_slice(&u32_of(8 + strips as u32));
            t.resize(8 + strips, 0);
            t.extend_from_slice(&u16_of(entries.len() as u16));
            for (tag, kind, count, value) in entries {
                t.extend_from_slice(&u16_of(tag));
                t.extend_from_slice(&u16_of(kind));
                t.extend_from_slice(&u32_of(count));
                t.extend_from_slice(&value);
            }
            t.extend_from_slice(&[0; 4]);
            t.extend_from_slice(xmp.unwrap_or_default().as_bytes());
            t
        };
        // a JPEG: the APP1 payloads `early`, more than the first MiB of other segments, `late`, the image data
        let jpeg = |early: &[Vec<u8>], late: &[Vec<u8>]| {
            let app1 = |j: &mut Vec<u8>, payload: &Vec<u8>| {
                j.extend_from_slice(&[0xff, 0xe1]);
                j.extend_from_slice(&(payload.len() as u16 + 2).to_be_bytes());
                j.extend_from_slice(payload);
            };
            let mut j = vec![0xff, 0xd8];
            early.iter().for_each(|p| app1(&mut j, p));
            for _ in 0..17 {
                j.extend_from_slice(&[0xff, 0xef, 0xff, 0xff]);
                j.resize(j.len() + 0xfffd, 0);
            }
            late.iter().for_each(|p| app1(&mut j, p));
            j.extend_from_slice(&[0xff, 0xda, 0, 2, 0xff, 0xd9]);
            j
        };
        let exif_app1 = [&b"Exif\0\0"[..], &exif].concat();
        let plain_app1 = [&b"Exif\0\0"[..], &plain].concat();
        let xmp_app1 = [&b"http://ns.adobe.com/xap/1.0/\0"[..], packet.as_bytes()].concat();
        for (name, bytes, want) in [
            ("small.webp", webp(&[image(64), exif_chunk.clone()]), o6),
            ("large.webp", webp(&[image(span + 64), exif_chunk.clone(), xmp_chunk.clone()]), o6),
            // EXIF wins in whichever order the chunks come, and an XMP in the first MiB doesn't stop the search
            ("reversed.webp", webp(&[image(span + 64), xmp_chunk.clone(), exif_chunk.clone()]), o6),
            ("xmp-first.webp", webp(&[xmp_chunk.clone(), image(span + 64), exif_chunk.clone()]), o6),
            ("none.webp", webp(&[image(span + 64), exif_chunk.clone()])[..span + 100].to_vec(), None),
            ("xmp.webp", webp(&[image(span + 64), xmp_chunk.clone()]), o8),
            // an EXIF chunk of any size is read by its IFD: one over the span, one (without `Exif\0\0`, big-endian)
            // whose IFD is more than the span into it
            ("huge.webp", webp(&[image(span + 64), huge_exif, xmp_chunk.clone()]), o6),
            ("late-ifd.webp", webp(&[image(span + 64), (&b"EXIF"[..], tiff(false, Some((1, 6)), None)), xmp_chunk.clone()]), o6),
            // nothing outside the EXIF chunk is read for its IFD
            ("outside.webp", webp(&[image(span + 64), stray_exif, stray_ifd, xmp_chunk.clone()]), o8),
            // the last EXIF chunk counts, here a late one stating no orientation after one in the first MiB
            ("last-exif.webp", webp(&[exif_chunk, image(span + 64), plain_chunk, xmp_chunk]), o8),
            // an XMP chunk of the span is read
            ("span-xmp.webp", webp(&[image(64), padded_xmp(span)]), o8),
            ("le.tif", tiff(true, Some((1, 8)), None), o8),
            ("be.tif", tiff(false, Some((1, 8)), None), o8),
            ("offset.tif", tiff(true, Some((3, 8)), None), None),
            // the tag wins over the IFD's XMP; XMP fills in for no tag or an invalid one
            ("both.tif", tiff(true, Some((1, 6)), Some(&packet)), o6),
            ("xmp.tif", tiff(false, None, Some(&packet)), o8),
            ("invalid.tif", tiff(true, Some((1, 0)), Some(&packet)), o8),
            ("none.jpg", jpeg(&[], &[]), None),
            ("xmp-first.jpg", jpeg(std::slice::from_ref(&xmp_app1), std::slice::from_ref(&exif_app1)), o6),
            ("xmp-only.jpg", jpeg(&[], std::slice::from_ref(&xmp_app1)), o8),
            // the first Exif segment counts, though it states no orientation
            ("two-exif.jpg", jpeg(&[plain_app1], &[exif_app1, xmp_app1]), o8),
        ] {
            assert_eq!(lcc_meta::extract(&bytes).orientation, want, "import: {name}");
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(super::file_orientation(&path.to_string_lossy()), want, "{name}");
        }
        // a larger XMP chunk isn't read, where the import (reading the whole file) takes its orientation
        let over = webp(&[image(64), padded_xmp(span + 1)]);
        assert_eq!(lcc_meta::extract(&over).orientation, o8);
        std::fs::write(dir.join("over-xmp.webp"), over).unwrap();
        assert_eq!(super::file_orientation(&dir.join("over-xmp.webp").to_string_lossy()), None);
        assert_eq!(super::file_orientation(&dir.join("missing.webp").to_string_lossy()), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A folder listing answers as asking the disk does: present names (in any case the volume
    /// answers to) are found, absent ones are not, and an unlisted folder is asked name by name.
    #[test]
    fn folder_listing_answers_as_the_disk() {
        let dir = std::env::temp_dir().join(format!("sidecar-listing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub.xmp")).unwrap();
        std::fs::write(dir.join("IMG_1.XMP"), b"x").unwrap();
        std::fs::write(dir.join("img_2.xmp"), b"x").unwrap();
        let mut listing = FolderListing::default();
        for name in ["IMG_1.XMP", "IMG_1.xmp", "img_1.xmp", "img_2.xmp", "IMG_2.XMP", "IMG_3.xmp", "sub.xmp", "none"] {
            let p = dir.join(name);
            assert_eq!(listing.is_file(&p), p.is_file(), "{name}");
        }
        let missing = dir.join("gone").join("a.xmp");
        assert!(!listing.is_file(&missing));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sidecars_are_written_only_beside_an_existing_original() {
        let dir = std::env::temp_dir().join(format!("app-sidecar-local-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("IMG_1.jpg"), b"original").unwrap();
        let originals = [
            (r"\\192.0.2.1\share\IMG_1.jpg".to_string(), false),
            (dir.join("IMG_2.jpg").to_string_lossy().to_string(), false),
            (dir.join("IMG_1.jpg").to_string_lossy().to_string(), true),
        ];
        for (original, written) in originals {
            let _ = std::fs::remove_file(dir.join("IMG_1.xmp"));
            let mut s = Session::new();
            let p = Photo::new(PhotoId(1), Source::File { path: original.clone() }, "IMG_1.jpg", "JPEG", 4, 3, "2026-01-01T00:00:00");
            s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            assert_eq!(s.save_sidecar(PhotoId(1)).is_ok(), written, "{original}");
            assert_eq!(dir.join("IMG_1.xmp").is_file(), written, "{original}");
            assert!(!dir.join("IMG_2.xmp").exists(), "{original}");
            assert!(!Path::new(r"\\192.0.2.1\share\IMG_1.xmp").exists(), "{original}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A sidecar written by Lightroom Classic (names flat, paths in `lr:hierarchicalSubject`)
    /// gives the photo its keywords as paths.
    #[test]
    fn sidecar_keywords_keep_their_hierarchy() {
        let m = lcc_meta::Metadata {
            keywords: vec!["Lisbon".into(), "Places".into()],
            hierarchical_keywords: vec!["Places|Lisbon".into()],
            ..Default::default()
        };
        let sc = super::parse_sidecar(&lcc_meta::write_xmp(&m, None), crate::crs::Target::Rendered).unwrap();
        assert_eq!(sc.keywords, Some(vec!["Places|Lisbon".to_string()]));
    }

    use super::*;
    use lcc_catalog::Meta;

    #[test]
    fn a_profile_with_a_calibrated_look_is_not_warned_about() {
        let xmp = |model: &str| {
            format!(
                r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
                <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" xmlns:tiff="http://ns.adobe.com/tiff/1.0/"
                  tiff:Make="LOOKTEST" tiff:Model="{model}" crs:Exposure2012="+0.5" crs:CameraProfile="Adobe Standard">
                <crs:Look rdf:parseType="Resource"><crs:Name>Adobe Vivid</crs:Name><crs:Amount>1</crs:Amount></crs:Look>
                </rdf:Description></rdf:RDF></x:xmpmeta>"#
            )
        };
        let warned = |model: &str| {
            parse_sidecar(&xmp(model), crate::crs::Target::RawAbsolute)
                .unwrap()
                .warnings
                .iter()
                .any(|w| w.code == crate::import::ImportWarningCode::CameraProfile && w.profile.as_deref() == Some("Adobe Vivid"))
        };
        // add a calibrated camera to whatever is installed (the registry is process-wide), and take it out again
        // (under the lock: another test's save-and-restore of the registry would otherwise drop or revive this entry)
        let _lock = crate::camera_profiles::test_library_lock();
        let dcp = std::sync::Arc::new(lcc_raw::dcp::Dcp {
            model: "LOOKTEST ONE".into(),
            name: "Adobe Vivid".into(),
            copyright: String::new(),
            color: lcc_raw::ColorData::default(),
        });
        let others = || lcc_raw::dcp::calibrated().iter().filter(|c| c.make != "LOOKTEST").map(|c| (**c).clone()).collect::<Vec<_>>();
        let mut list = others();
        list.push(lcc_raw::dcp::Calibrated {
            make: "LOOKTEST".into(),
            names: vec!["LOOKTEST ONE".into()],
            lens: None,
            looks: vec![("cal:adobe-vivid".into(), dcp)],
            gated: Vec::new(),
            default: Some("cal:adobe-vivid".into()),
            own_matrix_only: false,
        });
        lcc_raw::dcp::install_calibrated(list);
        let (calibrated, other_camera) = (warned("ONE"), warned("TWO"));
        lcc_raw::dcp::install_calibrated(others());
        assert!(!calibrated, "the camera has a calibrated Adobe Vivid");
        assert!(other_camera, "another camera has none: the stand-in is reported as before");
    }

    fn photo() -> Photo {
        let mut p = Photo::new(PhotoId(7), Source::File { path: "/x/IMG_1.jpg".into() }, "IMG_1.jpg", "JPEG", 40, 30, "2026-01-01T00:00:00");
        p.rating = 4;
        p.flag = Flag::Pick;
        p.label = Some(ColorLabel::Purple);
        p.captured = Some("2025-06-07T08:09:10".into());
        p.meta = Meta {
            title: "Dune & sky".into(),
            caption: "Line <one>\nline two".into(),
            copyright: "© 2026 Me".into(),
            creator: "Ann Lee".into(),
            location: "Namib".into(),
            keywords: vec!["desert".into(), "red".into()],
            gps: Some((-24.75, 15.3)),
            ..Default::default()
        };
        let mut d = DevelopSettings::default();
        d.light.exposure = 0.75;
        d.effects.clarity = 22.0;
        d.crop.geometry.angle = 2.5;
        d.masks.push(lcc_develop::Mask { id: 1, ..Default::default() });
        p.develop = Arc::new(d);
        p
    }

    /// Issue #1769: with `writeAnalysis` a sidecar carries the photo's quality and culling scores in `lc:` and a read
    /// brings them back (keeping this catalog's own record of what a scan wrote); without it, and in exports, they are
    /// left out; hostile values are clamped or dropped.
    #[test]
    fn analysis_scores_travel_in_sidecars_only_when_asked() {
        use lcc_catalog::{Analysis, QualityScan, QualityVerdict};
        let cat = lcc_catalog::Catalog::new();
        let scan = QualityScan {
            sharpness: 28.4,
            noise: 84.2,
            exposure: 96.9,
            compression: Some(100.0),
            score: 71.9,
            verdict: QualityVerdict::Accepted,
            flag_written: Some(Flag::Pick),
            rating_written: None,
        };
        let a = Analysis {
            sharpness: 40.0,
            clipped: 0.012,
            cull_score: Some(0.734),
            suggested: Some(4),
            aesthetic: Some(6.5),
            ai_aesthetic: Some(7.2),
            group: Some(3),
            quality: Some(scan),
            ..Default::default()
        };
        let mut p = photo();
        p.analysis = Some(a);

        let off = super::Packets::of(&p, &cat).with_gps;
        assert!(!off.contains("qualityScore") && !off.contains("cullScore"), "off by default");
        assert!(!super::export_packet(&p, &cat, &crate::export::ExportOptions::default()).contains("qualityScore"), "never in an export");

        let on = super::Packets::with_analysis(&p, &cat, true).with_gps;
        let sc = parse_sidecar(&on, crate::crs::Target::Rendered).unwrap();
        let read = sc.analysis.expect("the scores are read back");
        let q = read.quality.unwrap();
        assert_eq!((q.score, q.verdict, q.noise, q.compression, q.flag_written), (71.9, QualityVerdict::Accepted, 84.2, Some(100.0), None));
        assert_eq!(
            (read.cull_score, read.suggested, read.aesthetic, read.ai_aesthetic, read.group),
            (Some(0.734), Some(4), Some(6.5), Some(7.2), None)
        );

        // read into a photo that a scan flagged here: the scores come in, this catalog's record of its flag stays
        let mut q2 = photo();
        q2.analysis =
            Some(Analysis { group: Some(9), quality: Some(QualityScan { flag_written: Some(Flag::Reject), ..scan }), ..Default::default() });
        merge_into(&mut q2, &sc, "now");
        let got = q2.analysis.unwrap();
        assert_eq!((got.group, got.quality.unwrap().flag_written, got.suggested), (Some(9), Some(Flag::Reject), Some(4)));

        // a sidecar with none of them changes nothing; hostile ones are clamped or dropped
        assert!(parse_sidecar(&off, crate::crs::Target::Rendered).unwrap().analysis.is_none());
        let lc = |k: &str| match k {
            "qualityScore" => Some("1e9".to_string()),
            "qualityNoise" => Some("NaN".to_string()),
            "suggestedStars" => Some("200".to_string()),
            "aesthetic" => Some("-4".to_string()),
            "cullScore" => Some("x".to_string()),
            _ => None,
        };
        let h = super::analysis_from_lc(&lc).unwrap();
        let hq = h.quality.unwrap();
        assert_eq!(
            (hq.score, hq.noise, hq.verdict, h.suggested, h.aesthetic, h.cull_score),
            (100.0, 0.0, QualityVerdict::Pending, Some(5), Some(1.0), None)
        );
    }

    /// A clip's trim and poster go out under the fork's video namespace and come back; values that don't
    /// fit the clip are ignored on read; a still photo writes none.
    #[test]
    fn video_trim_and_poster_roundtrip() {
        let mut p = Photo::new(PhotoId(3), Source::File { path: "/v/c.mp4".into() }, "c.mp4", "MP4", 1, 1, "2026-01-01T00:00:00");
        p.kind = lcc_catalog::MediaKind::Video;
        let v = lcc_catalog::VideoMeta {
            duration: 12.0,
            fps_num: 25,
            fps_den: 1,
            width: 1280,
            height: 720,
            codec: "h264".into(),
            has_audio: false,
            trim_in: 1.25,
            trim_out: Some(9.5),
            poster_time: Some(3.0),
        };
        p.video = Some(v.clone());
        let x = sidecar_packet(&p, &lcc_catalog::Catalog::new());
        assert!(x.contains(&lcc_meta::video_ns()) && x.contains("<lcvid:trimIn>1.25</lcvid:trimIn>"), "{x}");
        let sc = parse_sidecar(&x, crate::crs::Target::Rendered).unwrap();
        assert_eq!((sc.video_trim, sc.video_poster), (Some((1.25, Some(9.5))), Some(3.0)));
        let mut q = p.clone();
        q.video = Some(lcc_catalog::VideoMeta { trim_in: 0.0, trim_out: None, poster_time: None, ..v.clone() });
        merge_into(&mut q, &sc, "now");
        assert_eq!(q.video, Some(v.clone()));
        // a sidecar written for a longer clip: out of range, ignored
        let other = x.replace("9.5</lcvid:trimOut>", "99</lcvid:trimOut>").replace(">3</lcvid:posterTime>", ">-4</lcvid:posterTime>");
        let mut r = p.clone();
        merge_into(&mut r, &parse_sidecar(&other, crate::crs::Target::Rendered).unwrap(), "now");
        assert_eq!(r.video, Some(v));
        // a still photo has no video properties
        assert!(!sidecar_packet(&photo(), &lcc_catalog::Catalog::new()).contains("lcvid"));
    }

    fn filter(plugin: &str, stage: lcc_develop::FilterStage) -> lcc_develop::PluginFilter {
        let mut params = serde_json::Map::new();
        params.insert("strength".into(), serde_json::json!(0.5));
        params.insert("mode".into(), serde_json::json!("a<b & \"c\""));
        lcc_develop::PluginFilter {
            uid: 40,
            plugin: plugin.into(),
            module_hash: "abc123".into(),
            name: "Neg & <Pos>".into(),
            params,
            enabled: false,
            stage,
            analysis: Some(serde_json::json!({"base": [0.1, 0.2, 0.3]})),
            mask: Some(lcc_develop::FilterMask { id: 7, invert: true }),
        }
    }

    /// The pixel-filter stack goes out under its own namespace (not in `lc:settings`), in order, and comes back
    /// with fresh uids, through a merge into another writer's sidecar too.
    #[test]
    fn plugin_filter_stack_roundtrip() {
        let mut p = photo();
        let mut d = (*p.develop).clone();
        d.plugin_filters = vec![filter("x.neg", lcc_develop::FilterStage::Source), filter("x.sharp", lcc_develop::FilterStage::Display)];
        d.plugin_filters[1].enabled = true;
        d.plugin_filters[1].analysis = None;
        p.develop = Arc::new(d);
        let x = sidecar_packet(&p, &lcc_catalog::Catalog::new());
        assert!(x.contains(&lcc_meta::plugin_filters_ns()) && x.contains("<lcpx:filters>"), "{x}");
        let sc = parse_sidecar(&x, crate::crs::Target::Rendered).unwrap();
        let Some(DevelopPatch::Full(full)) = &sc.develop else { panic!("no lc:settings") };
        assert!(full.plugin_filters.is_empty(), "the stack is not duplicated in lc:settings");
        let got = sc.plugin_filters.clone().unwrap();
        let plugins: Vec<&str> = got.iter().map(|f| f.plugin.as_str()).collect();
        assert_eq!(plugins, ["x.neg", "x.sharp"]);
        assert_eq!(got.iter().map(|f| f.uid).collect::<Vec<_>>(), [1, 2]);
        let mut q = photo();
        merge_into(&mut q, &sc, "now");
        let strip = |v: &[lcc_develop::PluginFilter]| v.iter().map(|f| lcc_develop::PluginFilter { uid: 0, ..f.clone() }).collect::<Vec<_>>();
        assert_eq!(strip(&q.develop.plugin_filters), strip(&p.develop.plugin_filters));
        // merged into a sidecar another app wrote, the stack survives and a later empty stack removes it
        let foreign = "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description rdf:about=\"\" xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" xmp:Rating=\"2\"/></rdf:RDF></x:xmpmeta>";
        let rules = lcc_meta::MergeRules { owned: OWNED, owned_if_present: OWNED_IF_STATED };
        let merged = lcc_meta::merge_xmp(foreign, &x, rules).unwrap();
        let back = parse_sidecar(&merged, crate::crs::Target::Rendered).unwrap().plugin_filters.unwrap();
        assert_eq!(strip(&back), strip(&p.develop.plugin_filters));
        let cleared = lcc_meta::merge_xmp(&merged, &sidecar_packet(&photo(), &lcc_catalog::Catalog::new()), rules).unwrap();
        assert!(!cleared.contains("lcpx:filters"), "{cleared}");
        let mut r = p.clone();
        merge_into(&mut r, &parse_sidecar(&cleared, crate::crs::Target::Rendered).unwrap(), "now");
        assert!(r.develop.plugin_filters.is_empty());
    }

    /// No stack: nothing of the namespace is written and `lc:settings` is the settings JSON as before.
    #[test]
    fn empty_plugin_filter_stack_writes_nothing() {
        let p = photo();
        let x = sidecar_packet(&p, &lcc_catalog::Catalog::new());
        assert!(!x.contains("lcpx") && !x.contains(&lcc_meta::plugin_filters_ns()), "{x}");
        let d = lcc_meta::parse_xmp(&x).unwrap();
        assert_eq!(d.lc_settings.as_deref(), Some(serde_json::to_string(&*p.develop).unwrap().as_str()));
        assert_eq!(parse_sidecar(&x, crate::crs::Target::Rendered).unwrap().plugin_filters, None);
    }

    /// Hostile stack entries are skipped (never a panic); the good ones around them are kept, and the count is capped.
    #[test]
    fn hostile_plugin_filter_entries_are_skipped() {
        let ns = lcc_meta::plugin_filters_ns();
        let li = |body: &str| format!("<rdf:li rdf:parseType=\"Resource\">{body}</rdf:li>");
        let good = li("<p:plugin>ok.one</p:plugin><p:moduleHash>h</p:moduleHash><p:name>One</p:name>");
        let big = "x".repeat(300);
        let huge = "y".repeat(lcc_meta::MAX_FILTER_PART + 1);
        let bad: Vec<String> = vec![
            li("<p:moduleHash>h</p:moduleHash><p:name>no plugin</p:name>"),
            li("<p:plugin>a</p:plugin><p:name>no hash</p:name>"),
            li("<p:plugin>a</p:plugin><p:moduleHash>h</p:moduleHash>"),
            li(&format!("<p:plugin>{big}</p:plugin><p:moduleHash>h</p:moduleHash><p:name>n</p:name>")),
            li(&format!("<p:plugin>a</p:plugin><p:moduleHash>h</p:moduleHash><p:name>{huge}</p:name>")),
            li("<p:plugin>a</p:plugin><p:moduleHash>h</p:moduleHash><p:name>n</p:name><p:stage>middle</p:stage>"),
            li("<p:plugin>a</p:plugin><p:moduleHash>h</p:moduleHash><p:name>n</p:name><p:enabled>maybe</p:enabled>"),
            li("<p:plugin>a</p:plugin><p:moduleHash>h</p:moduleHash><p:name>n</p:name><p:params>{not json</p:params>"),
            li("<p:plugin>a</p:plugin><p:moduleHash>h</p:moduleHash><p:name>n</p:name><p:params>[1,2]</p:params>"),
            li("<p:plugin>a</p:plugin><p:moduleHash>h</p:moduleHash><p:name>n</p:name><p:params>{\"k\":{\"nested\":1}}</p:params>"),
            li("<p:plugin>a</p:plugin><p:moduleHash>h</p:moduleHash><p:name>n</p:name><p:params>{\"k\":1e999}</p:params>"),
            li(&format!("<p:plugin>a</p:plugin><p:moduleHash>h</p:moduleHash><p:name>n</p:name><p:analysis>{}</p:analysis>", "[".repeat(5000))),
            li("<p:plugin>a</p:plugin><p:moduleHash>h</p:moduleHash><p:name>n</p:name><p:analysis>nope</p:analysis>"),
            li("<p:plugin><rdf:Bag><rdf:li>a</rdf:li></rdf:Bag></p:plugin>"),
            "<rdf:li>just text</rdf:li>".into(),
        ];
        for b in &bad {
            let x = format!(
                "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description xmlns:p=\"{ns}\"><p:filters><rdf:Seq>{good}{b}{good}</rdf:Seq></p:filters></rdf:Description></rdf:RDF></x:xmpmeta>"
            );
            let got = parse_sidecar(&x, crate::crs::Target::Rendered).unwrap().plugin_filters.unwrap();
            assert_eq!(got.len(), 2, "{b}");
            assert_eq!(got.iter().map(|f| f.uid).collect::<Vec<_>>(), [1, 2]);
        }
        // a lone value instead of a seq, and far too many entries
        let many = good.repeat(lcc_develop::MAX_PLUGIN_FILTERS * 10);
        for body in ["<p:filters>text</p:filters>".to_string(), format!("<p:filters><rdf:Seq>{many}</rdf:Seq></p:filters>")] {
            let x = format!(
                "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description xmlns:p=\"{ns}\">{body}</rdf:Description></rdf:RDF></x:xmpmeta>"
            );
            let got = parse_sidecar(&x, crate::crs::Target::Rendered).unwrap().plugin_filters.unwrap_or_default();
            assert!(got.len() <= lcc_develop::MAX_PLUGIN_FILTERS);
        }
    }

    #[test]
    fn naming() {
        assert_eq!(sidecar_path("/a/b/IMG_1.CR3", SidecarNaming::Stem), PathBuf::from("/a/b/IMG_1.xmp"));
        assert_eq!(sidecar_path("/a/b/IMG_1.CR3", SidecarNaming::Full), PathBuf::from("/a/b/IMG_1.CR3.xmp"));
    }

    #[test]
    fn packet_roundtrip_restores_everything() {
        let p = photo();
        let x = sidecar_packet(&p, &lcc_catalog::Catalog::new());
        let sc = parse_sidecar(&x, crate::crs::Target::Rendered).unwrap();
        assert_eq!(sc.rating, Some(4));
        assert_eq!(sc.flag, Some(Flag::Pick));
        assert_eq!(sc.label, Some(Some(ColorLabel::Purple)));
        let mut q = Photo::new(PhotoId(7), p.source.clone(), "IMG_1.jpg", "JPEG", 40, 30, "2026-01-01T00:00:00");
        q.captured = p.captured.clone();
        q.meta.gps = p.meta.gps;
        assert!(merge_into(&mut q, &sc, "now"));
        assert_eq!(q.develop, p.develop);
        assert_eq!(q.meta, p.meta);
        assert_eq!((q.rating, q.flag, q.label), (p.rating, p.flag, p.label));
        assert_eq!(q.edited.as_deref(), Some("now"));
    }

    #[test]
    fn foreign_sidecar_rating_reject_label_and_crs() {
        let x = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
          <rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
            xmp:Rating="-1" xmp:Label="Green" crs:Exposure2012="-0.40" crs:Vibrance="+12"/></rdf:RDF></x:xmpmeta>"#;
        let sc = parse_sidecar(x, crate::crs::Target::RawAbsolute).unwrap();
        assert_eq!((sc.rating, sc.flag, sc.label), (Some(0), Some(Flag::Reject), Some(Some(ColorLabel::Green))));
        let mut p = photo();
        let before = p.develop.clone();
        assert!(merge_into(&mut p, &sc, "t"));
        assert_eq!(p.develop.light.exposure, -0.4);
        assert_eq!(p.develop.color.vibrance, 12.0);
        assert_eq!(p.develop.effects.clarity, before.effects.clarity, "crs partial keeps unrelated settings");
        assert_eq!(p.meta.title, "Dune & sky", "fields the sidecar doesn't state are kept");
    }

    /// Sidecars as other apps write them (issue #43): the rating and crop arrive whatever the
    /// writer's prefixes, attribute/element form, `True`/`true` spelling or Description split.
    #[test]
    fn rating_and_crop_from_sidecars_of_other_writers() {
        const RDF: &str = r#"xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#""#;
        const XMP: &str = r#"xmlns:xmp="http://ns.adobe.com/xap/1.0/""#;
        const CRS: &str = r#"xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/""#;
        let wrap = |body: &str| {
            format!(
                r#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?><x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF {RDF}>{body}</rdf:RDF></x:xmpmeta><?xpacket end="w"?>"#
            )
        };
        let crop = r#"crs:HasCrop="true" crs:CropTop="0.1" crs:CropLeft="0.2" crs:CropBottom="0.9" crs:CropRight="0.8" crs:CropAngle="-3.5" crs:CropConstrainToWarp="1""#;
        let cases: Vec<(&str, String, u8, bool)> = vec![
            // darktable: `photo.NEF.xmp`, its own history namespace (crop lives there, not in crs)
            (
                "darktable",
                wrap(&format!(
                    r#"<rdf:Description rdf:about="" {XMP} xmlns:darktable="http://darktable.sf.net/" xmp:Rating="3" darktable:xmp_version="5" darktable:history_end="2"><darktable:history><rdf:Seq><rdf:li darktable:operation="clipping" darktable:enabled="1"/></rdf:Seq></darktable:history></rdf:Description>"#
                )),
                3,
                false,
            ),
            // element-form rating, lower-case `true`, older `xap` prefix
            (
                "element",
                wrap(&format!(
                    r#"<rdf:Description rdf:about="" xmlns:xap="http://ns.adobe.com/xap/1.0/" {CRS} {crop}><xap:Rating>4</xap:Rating></rdf:Description>"#
                )),
                4,
                true,
            ),
            // ExifTool / Capture One / digiKam: one Description per namespace, rating as `5.0`
            (
                "split",
                wrap(&format!(
                    r#"<rdf:Description rdf:about="" xmlns:MicrosoftPhoto="http://ns.microsoft.com/photo/1.0/" MicrosoftPhoto:Rating="99"/><rdf:Description rdf:about="" {XMP} xmp:Rating=" 5.0 "/><rdf:Description rdf:about="" {CRS} {crop}/>"#
                )),
                5,
                true,
            ),
            // Bridge / Camera Raw from Photoshop: crs elements rather than attributes
            (
                "acr-elements",
                wrap(&format!(
                    r#"<rdf:Description rdf:about="" {XMP} {CRS}><xmp:Rating>2</xmp:Rating><crs:HasCrop>True</crs:HasCrop><crs:CropLeft>0.2</crs:CropLeft><crs:CropTop>0.1</crs:CropTop><crs:CropRight>0.8</crs:CropRight><crs:CropBottom>0.9</crs:CropBottom><crs:CropAngle>-3.5</crs:CropAngle></rdf:Description>"#
                )),
                2,
                true,
            ),
        ];
        for (name, x, rating, has_crop) in cases {
            let sc = parse_sidecar(&x, crate::crs::Target::RawAbsolute).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(sc.rating, Some(rating), "{name}");
            let mut p = photo();
            merge_into(&mut p, &sc, "t");
            assert_eq!(p.rating, rating, "{name}");
            let g = p.develop.to_json()["crop"]["geometry"].clone();
            if has_crop {
                assert!((g["rect"]["x0"].as_f64().unwrap_or(0.0) - 0.2).abs() < 1e-6, "{name}: {g}");
                assert!((g["angle"].as_f64().unwrap_or(0.0) + 3.5).abs() < 1e-6, "{name}: {g}");
            }
        }
    }

    #[test]
    fn op_photo_collection() {
        let mut v = Vec::new();
        op_photos(
            &Op::Batch {
                ops: vec![
                    Op::SetRating { id: PhotoId(1), rating: 2 },
                    Op::SetFlag { id: PhotoId(1), flag: Flag::Pick },
                    Op::SetLabel { id: PhotoId(3), label: None },
                ],
            },
            &mut v,
        );
        assert_eq!(v, vec![PhotoId(1), PhotoId(3)]);
    }

    /// A sidecar that is a link to a private file is not copied into a `.bak` next to the photo
    /// (issue #2122); a real sidecar is.
    #[cfg(unix)]
    #[test]
    fn a_linked_sidecar_is_never_backed_up() {
        let dir = std::env::temp_dir().join(format!("lcc-sidecar-backup-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let secret = dir.join("secret");
        std::fs::write(&secret, b"private").unwrap();
        let linked = dir.join("IMG_1.xmp");
        std::os::unix::fs::symlink(&secret, &linked).unwrap();
        assert!(super::backup(&linked, "20261017").is_err());
        let copies = std::fs::read_dir(&dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().contains(".bak-")).count();
        assert_eq!(copies, 0);
        let real = dir.join("IMG_2.xmp");
        std::fs::write(&real, b"<x/>").unwrap();
        let b = super::backup(&real, "20261017").unwrap();
        assert_eq!(std::fs::read(b).unwrap(), b"<x/>");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Photos on an SMB share mounted by macOS (issue #1407), where the full flush fails with
    /// ENOTSUP: an import copy, a move to another volume and a sidecar backup flush with a plain
    /// `fsync` instead of failing.
    #[test]
    fn durable_writes_reach_a_share_without_a_full_flush() {
        use crate::rename::MoveFs;
        use lcc_catalog::safe_file::{full_sync_unsupported, plain_fsyncs_on_this_thread};
        let d = crate::tests_xmp::temp_dir("no-full-flush");
        let src = d.join("DSC_0001.NEF");
        std::fs::write(&src, b"raw bytes").unwrap();
        let before = plain_fsyncs_on_this_thread();
        {
            let _smb = full_sync_unsupported();
            crate::import_move::copy_verified(&src, &d.join("imported.NEF"), None).unwrap();
            crate::rename::RealFs.copy_no_replace(&src, &d.join("moved.NEF")).unwrap();
            let b = backup(&src, "20261015").unwrap();
            assert_eq!(std::fs::read(b).unwrap(), b"raw bytes");
        }
        // an import copy and a move to another volume flush their file; a sidecar backup flushes its file and its
        // folder (the folder flush is the point of [`backup`] going through `write_new_unique`: the replacement that
        // follows must not become durable while the copy's directory entry is not); Windows can't open a folder to flush it
        let expected = if cfg!(windows) { 3 } else { 4 };
        assert_eq!(plain_fsyncs_on_this_thread() - before, expected, "each write falls back to fsync");
        assert_eq!(std::fs::read(d.join("imported.NEF")).unwrap(), b"raw bytes");
        assert_eq!(std::fs::read(d.join("moved.NEF")).unwrap(), b"raw bytes");
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
#[path = "sidecar/tests_repair_saves.rs"]
mod tests_repair_saves;

#[cfg(test)]
#[path = "sidecar/tests_repair_companions.rs"]
mod tests_repair_companions;

#[cfg(test)]
#[path = "sidecar/tests_repair_provenance.rs"]
mod tests_repair_provenance;

#[cfg(test)]
#[path = "sidecar/tests_stem_owners.rs"]
mod tests_stem_owners;

#[cfg(test)]
mod jpeg_header_tests {
    use super::{JPEG_XMP_HEADER_SPAN, JPEG_XMP_HEADER_STEPS, read_jpeg_xmp};
    use std::io::{self, Cursor, Read, Seek, SeekFrom};

    struct CountedReader {
        cursor: Cursor<Vec<u8>>,
        bytes_read: usize,
        largest_read: usize,
        seeks: usize,
        chunk: usize,
        read_error_at: Option<u64>,
        seek_error: bool,
    }

    impl CountedReader {
        fn new(bytes: Vec<u8>) -> Self {
            Self { cursor: Cursor::new(bytes), bytes_read: 0, largest_read: 0, seeks: 0, chunk: usize::MAX, read_error_at: None, seek_error: false }
        }
    }

    impl Read for CountedReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.largest_read = self.largest_read.max(buf.len());
            if self.read_error_at.is_some_and(|at| self.cursor.position() >= at) {
                return Err(io::Error::other("injected header read failure"));
            }
            let len = buf.len().min(self.chunk);
            let read = self.cursor.read(&mut buf[..len])?;
            self.bytes_read += read;
            Ok(read)
        }
    }

    impl Seek for CountedReader {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.seeks += 1;
            if self.seek_error {
                return Err(io::Error::other("injected header seek failure"));
            }
            self.cursor.seek(pos)
        }
    }

    fn segment(marker: u8, payload: &[u8]) -> Vec<u8> {
        let len = u16::try_from(payload.len() + 2).unwrap();
        let mut bytes = vec![0xff, marker];
        bytes.extend_from_slice(&len.to_be_bytes());
        bytes.extend_from_slice(payload);
        bytes
    }

    fn packet(rating: i8) -> String {
        lcc_meta::write_xmp(&lcc_meta::Metadata { rating: Some(rating), ..Default::default() }, None)
    }

    fn xmp_segment(packet: &str) -> Vec<u8> {
        let mut payload = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
        payload.extend_from_slice(packet.as_bytes());
        segment(0xe1, &payload)
    }

    fn jpeg(packet: &str) -> Vec<u8> {
        let mut bytes = vec![0xff, 0xd8];
        bytes.extend(xmp_segment(packet));
        bytes
    }

    #[test]
    fn first_standard_packet_skips_other_segments_and_stops_before_tail() {
        let first = packet(2);
        let first_payload_len = xmp_segment(&first).len() - 4;
        let mut bytes = vec![0xff, 0xd8];
        bytes.extend(segment(0xe0, &[7; 17]));
        bytes.extend(segment(0xe1, b"Exif\0\0tiny"));
        let mut extended = b"http://ns.adobe.com/xmp/extension/\0".to_vec();
        extended.extend_from_slice(&[0; 40]);
        extended.extend_from_slice(b"not a standard packet");
        bytes.extend(segment(0xe1, &extended));
        bytes.extend(xmp_segment(&first));
        let end = bytes.len();
        bytes.extend(xmp_segment(&packet(5)));
        bytes.extend_from_slice(&[0xff, 0xda, 0, 2]);
        bytes.extend_from_slice(&[3; 128]);
        let mut reader = CountedReader::new(bytes);
        reader.read_error_at = Some(end as u64);
        assert_eq!(read_jpeg_xmp(&mut reader, JPEG_XMP_HEADER_SPAN, JPEG_XMP_HEADER_STEPS), Some(first));
        assert_eq!(reader.cursor.position(), end as u64, "later packets and image bytes are not read");
        assert_eq!(reader.bytes_read, end - 17, "APP0 payload is skipped, not buffered");
        assert_eq!(reader.seeks, 1);
        assert_eq!(reader.largest_read, first_payload_len, "reads at most one complete APP1 payload at a time");
    }

    #[test]
    fn stops_at_sos_or_eoi_without_reading_later_xmp() {
        for stop in [0xda, 0xd9] {
            let mut bytes = vec![0xff, 0xd8, 0xff, stop];
            bytes.extend(xmp_segment(&packet(3)));
            let mut reader = CountedReader::new(bytes);
            reader.read_error_at = Some(4);
            assert_eq!(read_jpeg_xmp(&mut reader, JPEG_XMP_HEADER_SPAN, JPEG_XMP_HEADER_STEPS), None);
            assert_eq!((reader.bytes_read, reader.cursor.position(), reader.seeks), (4, 4, 0));
        }
    }

    #[test]
    fn rejects_incomplete_app1_even_when_partial_xmp_parses() {
        let expected = packet(4);
        let mut bytes = jpeg(&expected);
        let declared = u16::from_be_bytes([bytes[4], bytes[5]]) + 7;
        bytes[4..6].copy_from_slice(&declared.to_be_bytes());
        let partial = lcc_meta::jpeg_segments(&bytes).xmp.unwrap();
        assert_eq!(partial, expected, "the shared extractor tolerates a truncated declared payload");
        assert_eq!(super::parse_sidecar(&partial, crate::crs::Target::Rendered).unwrap().rating, Some(4));
        let len = bytes.len();
        let mut reader = CountedReader::new(bytes);
        assert_eq!(read_jpeg_xmp(&mut reader, JPEG_XMP_HEADER_SPAN, JPEG_XMP_HEADER_STEPS), None);
        assert_eq!(reader.bytes_read, len);
    }

    #[test]
    fn span_budget_counts_soi_headers_and_skipped_payloads() {
        let expected = packet(3);
        let mut bytes = vec![0xff, 0xd8];
        bytes.extend(segment(0xe0, &[9; 23]));
        bytes.extend(xmp_segment(&expected));
        let end = bytes.len();
        let mut exact = CountedReader::new(bytes.clone());
        assert_eq!(read_jpeg_xmp(&mut exact, end as u64, JPEG_XMP_HEADER_STEPS), Some(expected));
        assert_eq!(exact.cursor.position(), end as u64, "a complete early APP1 does not require EOI");
        assert_eq!(exact.bytes_read, end - 23);
        let mut short = CountedReader::new(bytes);
        assert_eq!(read_jpeg_xmp(&mut short, (end - 1) as u64, JPEG_XMP_HEADER_STEPS), None);
        assert_eq!((short.bytes_read, short.cursor.position(), short.seeks), (10, 33, 1), "reject before APP1 payload read");
        assert_eq!(short.largest_read, 2);
    }

    #[test]
    fn span_budget_rejects_skip_before_seeking() {
        let mut bytes = vec![0xff, 0xd8];
        bytes.extend(segment(0xe0, &[8; 18]));
        bytes.extend(xmp_segment(&packet(1)));
        let mut reader = CountedReader::new(bytes);
        assert_eq!(read_jpeg_xmp(&mut reader, 6, JPEG_XMP_HEADER_STEPS), None);
        assert_eq!((reader.bytes_read, reader.cursor.position(), reader.seeks), (6, 6, 0));
    }

    #[test]
    fn marker_budget_counts_fill_and_standalone_markers() {
        let expected = packet(1);
        // Two fill steps, SOI, TEM, RST3, then APP1: six steps after the initial SOI.
        let mut bytes = vec![0xff, 0xd8, 0xff, 0xff, 0xff, 0xd8, 0xff, 0x01, 0xff, 0xd3];
        bytes.extend(xmp_segment(&expected));
        for (steps, end) in [(0, 2), (5, 10)] {
            let mut reader = CountedReader::new(bytes.clone());
            assert_eq!(read_jpeg_xmp(&mut reader, JPEG_XMP_HEADER_SPAN, steps), None);
            assert_eq!((reader.bytes_read, reader.cursor.position()), (end, end as u64));
        }
        let mut reader = CountedReader::new(bytes);
        assert_eq!(read_jpeg_xmp(&mut reader, JPEG_XMP_HEADER_SPAN, 6), Some(expected));
    }

    #[test]
    fn rejects_invalid_headers_and_segment_lengths() {
        for bytes in [
            vec![],
            vec![0xff],
            b"\x89PNG\r\n\x1a\n".to_vec(),
            vec![0xff, 0xd8, 0, 0xe1, 0, 2],
            vec![0xff, 0xd8, 0xff, 0xe1, 0],
            vec![0xff, 0xd8, 0xff, 0xe1, 0, 0],
            vec![0xff, 0xd8, 0xff, 0xe1, 0, 1],
            vec![0xff, 0xd8, 0xff, 0xe1, 0, 3],
        ] {
            let len = bytes.len();
            let mut reader = CountedReader::new(bytes);
            assert_eq!(read_jpeg_xmp(&mut reader, JPEG_XMP_HEADER_SPAN, JPEG_XMP_HEADER_STEPS), None);
            assert!(reader.bytes_read <= len);
        }
    }

    #[test]
    fn propagates_read_and_seek_failures() {
        for at in [0, 6] {
            let mut reader = CountedReader::new(jpeg(&packet(4)));
            reader.read_error_at = Some(at);
            assert_eq!(read_jpeg_xmp(&mut reader, JPEG_XMP_HEADER_SPAN, JPEG_XMP_HEADER_STEPS), None);
            assert_eq!(reader.bytes_read as u64, at);
        }
        let mut bytes = vec![0xff, 0xd8];
        bytes.extend(segment(0xe0, &[1]));
        bytes.extend(xmp_segment(&packet(4)));
        let mut reader = CountedReader::new(bytes);
        reader.seek_error = true;
        assert_eq!(read_jpeg_xmp(&mut reader, JPEG_XMP_HEADER_SPAN, JPEG_XMP_HEADER_STEPS), None);
        assert_eq!((reader.bytes_read, reader.seeks), (6, 1));
    }

    #[test]
    fn handles_short_reads_without_bypassing_span_limit() {
        let expected = packet(2);
        let bytes = jpeg(&expected);
        let end = bytes.len();
        let mut exact = CountedReader::new(bytes.clone());
        exact.chunk = 1;
        assert_eq!(read_jpeg_xmp(&mut exact, end as u64, JPEG_XMP_HEADER_STEPS), Some(expected));
        assert_eq!(exact.bytes_read, end);
        for (span, read) in [(0, 0), (1, 1), (end - 1, 6)] {
            let mut reader = CountedReader::new(bytes.clone());
            reader.chunk = 1;
            assert_eq!(read_jpeg_xmp(&mut reader, span as u64, JPEG_XMP_HEADER_STEPS), None);
            assert_eq!(reader.bytes_read, read);
            assert!(reader.cursor.position() <= span as u64);
        }
    }

    /// Capture-time, trim and poster edits reach the auto-write, alone and inside a batch, so the
    /// sidecar doesn't keep the old value for a later folder sync to read back over the edit.
    #[test]
    fn capture_time_trim_and_poster_edits_are_auto_written() {
        use super::{Op, PhotoId, op_photos};
        let (a, b, c) = (PhotoId(1), PhotoId(2), PhotoId(3));
        let ops = [
            Op::SetCaptured { id: a, captured: Some("2024-05-01T10:00:00".into()) },
            Op::Batch { ops: vec![Op::SetVideoTrim { id: b, trim_in: 1.0, trim_out: Some(2.0) }, Op::SetVideoPoster { id: c, time: Some(1.5) }] },
            Op::SetCaptured { id: a, captured: None },
        ];
        let mut ids = Vec::new();
        ops.iter().for_each(|o| op_photos(o, &mut ids));
        assert_eq!(ids, vec![a, b, c]);
    }

    /// IMM-SIDECARS: filling Immich's sidecar keeps what another writer put there, while the
    /// app's properties and develop settings replace theirs.
    #[test]
    fn merge_packet_keeps_foreign_xmp_and_takes_ours() {
        let existing = r#"<x:xmpmeta xmlns:x='adobe:ns:meta/'><rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>
<rdf:Description rdf:about='' xmlns:dc='http://purl.org/dc/elements/1.1/' xmlns:xmp='http://ns.adobe.com/xap/1.0/'
 xmlns:crs='http://ns.adobe.com/camera-raw-settings/1.0/' xmlns:other='http://example.invalid/ns/'>
<dc:description><rdf:Alt><rdf:li xml:lang='x-default'>Immich copy</rdf:li></rdf:Alt></dc:description>
<xmp:Rating>2</xmp:Rating><crs:Exposure2012>+0.60</crs:Exposure2012><other:Secret>keep me</other:Secret></rdf:Description></rdf:RDF></x:xmpmeta>"#;
        let fresh = format!(
            r#"<x:xmpmeta xmlns:x='adobe:ns:meta/'><rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>
<rdf:Description rdf:about='' xmlns:dc='http://purl.org/dc/elements/1.1/' xmlns:xmp='http://ns.adobe.com/xap/1.0/'
 xmlns:lc='{}'>
<dc:description><rdf:Alt><rdf:li xml:lang='x-default'>From the catalog</rdf:li></rdf:Alt></dc:description>
<xmp:Rating>5</xmp:Rating><lc:settings>{{"version":1}}</lc:settings></rdf:Description></rdf:RDF></x:xmpmeta>"#,
            lcc_meta::LC_NS
        );
        let out = super::SavePacket::plain(&fresh).merge_into(existing).unwrap();
        let d = lcc_meta::parse_xmp(&out).unwrap();
        assert_eq!(d.metadata.rating, Some(5), "ours replaces theirs");
        assert_eq!(d.metadata.caption.as_deref(), Some("From the catalog"));
        assert!(out.contains("<crs:Exposure2012>+0.60</crs:Exposure2012>"), "another app's settings stay:\n{out}");
        assert!(out.contains("<other:Secret>keep me</other:Secret>"), "unknown namespaces stay:\n{out}");
        assert!(d.lc_settings.is_some(), "the develop settings are there");
        // an empty sidecar takes the fresh packet; an unreadable one is refused, not replaced
        assert_eq!(super::SavePacket::plain(&fresh).merge_into("").unwrap(), fresh);
        assert!(super::SavePacket::plain(&fresh).merge_into("<not xmp").is_err());
    }

    /// Update DNG Metadata and Immich sidecar sync merge by the sidecar save's rules (FX-13): a capture time of a year
    /// alone removes the full `exif:DateTimeOriginal` another writer left (it would outrank the year on the next
    /// read), and a position cleared here removes the GPS tags still stating it. A different position stays.
    #[test]
    fn a_merged_packet_drops_an_older_full_date_and_a_cleared_position() {
        use lcc_catalog::{Photo, PhotoId, Source};
        use std::sync::Arc;
        let old = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:exif="http://ns.adobe.com/exif/1.0/" xmlns:other="http://example.invalid/ns/"
 exif:DateTimeOriginal="2026-01-14T05:58:48" exif:GPSLatitude="48,51.5N" exif:GPSLongitude="2,17.4E" other:Keep="precious"/>
</rdf:RDF></x:xmpmeta>"#;
        let stated = lcc_meta::parse_xmp(old).unwrap().metadata.gps.map(|g| (g.latitude, g.longitude)).unwrap();
        let mut p = Photo::new(PhotoId(1), Source::File { path: "/x/IMG_1.dng".into() }, "IMG_1.dng", "DNG", 4, 3, "2026-01-01T00:00:00");
        p.captured = Some("1974".into());
        p.meta.gps_removed = Some(stated);
        let cat = lcc_catalog::Catalog::default();
        let save = |p: &Photo| super::SavePacket::of(&Arc::new(p.clone()), &cat).merge_into(old).unwrap();
        let merged = save(&p);
        let props = lcc_meta::parse_xmp(&merged).unwrap().properties;
        assert_eq!(props.get("photoshop:DateCreated"), Some(&vec!["1974".to_string()]), "{merged}");
        assert_eq!(props.get("exif:DateTimeOriginal"), None, "the older full time is gone: {merged}");
        assert_eq!(lcc_meta::parse_xmp(&merged).unwrap().metadata.gps, None, "the cleared position is gone: {merged}");
        assert!(merged.contains("precious"), "another writer's data stays: {merged}");
        // a position another app wrote after the clear stays, as a full capture time replaces theirs
        p.meta.gps_removed = Some((stated.0 + 1.0, stated.1));
        p.captured = Some("1983-04-12T10:00:00".into());
        let merged = save(&p);
        let props = lcc_meta::parse_xmp(&merged).unwrap().properties;
        assert_eq!(props.get("exif:DateTimeOriginal"), Some(&vec!["1983-04-12T10:00:00".to_string()]), "{merged}");
        assert!(lcc_meta::parse_xmp(&merged).unwrap().metadata.gps.is_some(), "{merged}");
    }
}

/// Issue #1589 (entry 12): the XMP of a TIFF or PNG is found without reading the image data.
#[cfg(test)]
mod tests_streamed_image_xmp {
    use super::{Streamed, image_xmp_streamed};
    use std::io::{Cursor, Read, Seek, SeekFrom};

    const XMP: &str = "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">rated</x:xmpmeta>";

    /// A reader that counts the bytes read from it.
    struct Counted {
        inner: Cursor<Vec<u8>>,
        read: u64,
    }
    impl Read for Counted {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.read += n as u64;
            Ok(n)
        }
    }
    impl Seek for Counted {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            self.inner.seek(pos)
        }
    }
    fn counted(b: Vec<u8>) -> Counted {
        Counted { inner: Cursor::new(b), read: 0 }
    }

    /// A TIFF whose IFD0 holds one other tag and the XMP (tag 700) stored after `pad` bytes of
    /// "image data".
    fn tiff(le: bool, big: bool, pad: usize, xmp: &[u8], typ: u16) -> Vec<u8> {
        let w16 = |v: u16| if le { v.to_le_bytes().to_vec() } else { v.to_be_bytes().to_vec() };
        let w32 = |v: u32| if le { v.to_le_bytes().to_vec() } else { v.to_be_bytes().to_vec() };
        let w64 = |v: u64| if le { v.to_le_bytes().to_vec() } else { v.to_be_bytes().to_vec() };
        let mut b = if le { b"II".to_vec() } else { b"MM".to_vec() };
        let (header, count, entry) = if big { (16usize, 8usize, 20usize) } else { (8, 2, 12) };
        let ifd_len = count + 2 * entry + if big { 8 } else { 4 };
        let xmp_at = (header + ifd_len + pad) as u64;
        if big {
            b.extend(w16(43));
            b.extend(w16(8));
            b.extend(w16(0));
            b.extend(w64(16));
            b.extend(w64(2));
            for (tag, t, n, v) in [(256u16, 3u16, 1u64, 64u64), (700, typ, xmp.len() as u64, xmp_at)] {
                b.extend(w16(tag));
                b.extend(w16(t));
                b.extend(w64(n));
                b.extend(w64(v));
            }
            b.extend(w64(0));
        } else {
            b.extend(w16(42));
            b.extend(w32(8));
            b.extend(w16(2));
            for (tag, t, n, v) in [(256u16, 3u16, 1u32, 64u32), (700, typ, xmp.len() as u32, xmp_at as u32)] {
                b.extend(w16(tag));
                b.extend(w16(t));
                b.extend(w32(n));
                b.extend(w32(v));
            }
            b.extend(w32(0));
        }
        b.resize(b.len() + pad, 0x55);
        b.extend_from_slice(xmp);
        b
    }

    fn png(xmp_after_pad: usize) -> Vec<u8> {
        let chunk = |b: &mut Vec<u8>, t: &[u8], d: &[u8]| {
            b.extend((d.len() as u32).to_be_bytes());
            b.extend_from_slice(t);
            b.extend_from_slice(d);
            b.extend([0u8; 4]);
        };
        let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
        chunk(&mut b, b"IHDR", &[0; 13]);
        chunk(&mut b, b"IDAT", &vec![0x55; xmp_after_pad]);
        let mut itxt = b"XML:com.adobe.xmp\0\0\0\0\0".to_vec();
        itxt.extend_from_slice(XMP.as_bytes());
        chunk(&mut b, b"iTXt", &itxt);
        chunk(&mut b, b"IEND", &[]);
        b
    }

    #[test]
    fn a_tiffs_xmp_is_read_without_its_image_data() {
        const PAD: usize = 32 << 20;
        for (le, big) in [(true, false), (false, false), (true, true), (false, true)] {
            let mut r = counted(tiff(le, big, PAD, XMP.as_bytes(), 7));
            assert_eq!(image_xmp_streamed(&mut r), Streamed::Found(XMP.into()), "le {le} big {big}");
            assert!(r.read < 64 << 10, "read {} bytes (le {le} big {big})", r.read);
            // BYTE as well as UNDEFINED
            let mut r = counted(tiff(le, big, 16, XMP.as_bytes(), 1));
            assert_eq!(image_xmp_streamed(&mut r), Streamed::Found(XMP.into()));
        }
        // a short packet stored in the entry itself
        let mut r = counted(tiff(true, false, 0, b"abc", 7));
        assert!(matches!(image_xmp_streamed(&mut r), Streamed::Found(_)));
    }

    #[test]
    fn a_pngs_xmp_after_its_image_data_is_read_without_it() {
        let mut r = counted(png(32 << 20));
        assert_eq!(image_xmp_streamed(&mut r), Streamed::Found(XMP.into()));
        assert!(r.read < 64 << 10, "read {} bytes", r.read);
    }

    /// A classic little-endian TIFF whose IFD0 has `entries` entries: `entries - 1` of an ordinary tag, then the XMP.
    fn tiff_with_entries(entries: usize) -> Vec<u8> {
        let xmp_at = 8 + 2 + 12 * entries + 4;
        let mut b = b"II".to_vec();
        b.extend(42u16.to_le_bytes());
        b.extend(8u32.to_le_bytes());
        b.extend((entries as u16).to_le_bytes());
        for _ in 1..entries {
            for v in [256u16.to_le_bytes().to_vec(), 3u16.to_le_bytes().to_vec(), 1u32.to_le_bytes().to_vec(), 64u32.to_le_bytes().to_vec()] {
                b.extend(v);
            }
        }
        for v in [
            700u16.to_le_bytes().to_vec(),
            7u16.to_le_bytes().to_vec(),
            (XMP.len() as u32).to_le_bytes().to_vec(),
            (xmp_at as u32).to_le_bytes().to_vec(),
        ] {
            b.extend(v);
        }
        b.extend(0u32.to_le_bytes());
        b.extend_from_slice(XMP.as_bytes());
        b
    }

    /// `TIFF_IFD_ENTRIES_MAX` (4096): the XMP entry as the 4096th is read, as the 4097th it is not seen. Pins which side
    /// the boundary is on (a longer IFD0 is hostile; the cap bounds the allocation).
    #[test]
    fn the_xmp_entry_of_a_tiff_is_read_up_to_the_ifd_entry_cap() {
        let cap = super::TIFF_IFD_ENTRIES_MAX as usize;
        assert_eq!(image_xmp_streamed(&mut counted(tiff_with_entries(cap - 1))), Streamed::Found(XMP.into()), "just below");
        assert_eq!(image_xmp_streamed(&mut counted(tiff_with_entries(cap))), Streamed::Found(XMP.into()), "at the cap");
        assert_eq!(image_xmp_streamed(&mut counted(tiff_with_entries(cap + 1))), Streamed::Absent, "just above");
    }

    /// `EMBEDDED_XMP_MAX` (64 MiB): a packet of exactly the cap is read, one byte more is refused (and logged).
    #[test]
    fn an_embedded_xmp_packet_is_read_up_to_its_size_cap() {
        let cap = usize::try_from(super::EMBEDDED_XMP_MAX).unwrap();
        let at_cap = vec![b'a'; cap];
        assert!(matches!(image_xmp_streamed(&mut counted(tiff(true, false, 0, &at_cap, 7))), Streamed::Found(x) if x.len() == cap), "at the cap");
        let over = vec![b'a'; cap + 1];
        assert_eq!(image_xmp_streamed(&mut counted(tiff(true, false, 0, &over, 7))), Streamed::Absent, "one byte over");
    }

    /// `PNG_CHUNK_STEPS` (100,000): the XMP chunk as the last chunk walked is found, one further it is not.
    #[test]
    fn the_xmp_chunk_of_a_png_is_read_up_to_the_chunk_step_cap() {
        let with_chunks_before_xmp = |n: usize| {
            let chunk = |b: &mut Vec<u8>, t: &[u8], d: &[u8]| {
                b.extend((d.len() as u32).to_be_bytes());
                b.extend_from_slice(t);
                b.extend_from_slice(d);
                b.extend([0u8; 4]);
            };
            let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
            for _ in 0..n {
                chunk(&mut b, b"tEXt", &[]);
            }
            let mut itxt = b"XML:com.adobe.xmp\0\0\0\0\0".to_vec();
            itxt.extend_from_slice(XMP.as_bytes());
            chunk(&mut b, b"iTXt", &itxt);
            chunk(&mut b, b"IEND", &[]);
            b
        };
        let cap = super::PNG_CHUNK_STEPS;
        assert_eq!(image_xmp_streamed(&mut counted(with_chunks_before_xmp(cap - 2))), Streamed::Found(XMP.into()), "just below");
        assert_eq!(image_xmp_streamed(&mut counted(with_chunks_before_xmp(cap - 1))), Streamed::Found(XMP.into()), "the last step");
        assert_eq!(image_xmp_streamed(&mut counted(with_chunks_before_xmp(cap))), Streamed::Absent, "one past");
    }

    /// A TIFF-based raw (DNG, NEF...) gives its XMP from IFD0 without the image data being read (the bytes of the whole
    /// file are asked for only when the container isn't one that can be walked, or the file couldn't be opened), and a
    /// TIFF raw with none is not read whole to find that out.
    #[test]
    fn a_tiff_raw_gives_its_xmp_without_being_read_whole() {
        let whole_asked = std::cell::Cell::new(0);
        let whole = || {
            whole_asked.set(whole_asked.get() + 1);
            None
        };
        for (le, big) in [(true, false), (false, false), (true, true), (false, true)] {
            let mut r = counted(tiff(le, big, 8 << 20, XMP.as_bytes(), 7));
            assert_eq!(super::raw_embedded_xmp(Some(&mut r), whole).as_deref(), Some(XMP), "le {le} big {big}");
            assert!(r.read < 64 << 10, "read {} bytes (le {le} big {big})", r.read);
        }
        // no XMP in IFD0: none, and no whole read for it
        let none = tiff(true, false, 0, XMP.as_bytes(), 4);
        assert_eq!(super::raw_embedded_xmp(Some(&mut counted(none)), whole), None);
        assert_eq!(whole_asked.get(), 0, "a walkable container is never read whole");
        // a container that can't be walked (a CR3-style ISO box file) takes the whole file, and so does a failed open
        assert_eq!(super::raw_embedded_xmp(Some(&mut counted(vec![0, 0, 0, 8, b'f', b't', b'y', b'p', 9])), whole), None);
        assert_eq!(whole_asked.get(), 1);
        assert_eq!(super::raw_embedded_xmp::<Counted>(None, whole), None);
        assert_eq!(whole_asked.get(), 2);
        assert_eq!(super::raw_embedded_xmp::<Counted>(None, || Some(tiff(true, false, 0, XMP.as_bytes(), 7))).as_deref(), Some(XMP));
    }

    /// IFD0 tag 700 stored as ASCII (type 2: the packet then ends at its first NUL, as the whole-file reader that raws used
    /// before took it) reads like BYTE and UNDEFINED; a SHORT (3) is no packet.
    #[test]
    fn an_xmp_packet_stored_as_ascii_is_read_up_to_its_first_nul() {
        let mut terminated = XMP.as_bytes().to_vec();
        terminated.extend(b"\0trailing bytes after the NUL");
        for (le, big) in [(true, false), (false, false), (true, true), (false, true)] {
            assert_eq!(image_xmp_streamed(&mut counted(tiff(le, big, 0, &terminated, 2))), Streamed::Found(XMP.into()), "ascii, le {le} big {big}");
            assert_eq!(image_xmp_streamed(&mut counted(tiff(le, big, 0, XMP.as_bytes(), 3))), Streamed::Absent, "short, le {le} big {big}");
        }
    }

    #[test]
    fn other_formats_are_read_whole_and_damaged_files_have_no_xmp() {
        for other in [b"8BPS\0\0\0\0".to_vec(), b"RIFF\0\0\0\0WEBP".to_vec(), vec![1, 2, 3, 4, 5, 6, 7, 8, 9]] {
            assert_eq!(image_xmp_streamed(&mut counted(other)), Streamed::NotStreamable);
        }
        assert_eq!(image_xmp_streamed(&mut counted(vec![1, 2])), Streamed::NotStreamable);
        // hostile numbers: an IFD past the end, a packet longer than the file, a huge one, a cut PNG
        let mut past = tiff(true, false, 0, XMP.as_bytes(), 7);
        past[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        let mut long = tiff(true, false, 0, XMP.as_bytes(), 7);
        long.truncate(long.len() - 10);
        let mut huge = tiff(true, false, 0, XMP.as_bytes(), 7);
        // tag 700's count: second entry, after the count (2), the first entry (12), tag and type (4)
        huge[8 + 2 + 12 + 4..8 + 2 + 12 + 8].copy_from_slice(&u32::MAX.to_le_bytes());
        let mut cut = png(10);
        cut.truncate(cut.len() - 30);
        let wrong_type = tiff(true, false, 0, XMP.as_bytes(), 4);
        for bad in [past, long, huge, cut, wrong_type] {
            assert_eq!(image_xmp_streamed(&mut counted(bad)), Streamed::Absent);
        }
        // an IFD that claims 65535 entries reads at most the cap
        let mut many = tiff(true, false, 0, XMP.as_bytes(), 7);
        many[8..10].copy_from_slice(&u16::MAX.to_le_bytes());
        let _ = image_xmp_streamed(&mut counted(many));
    }
}

/// Issue #1589 (entries 2, 3, 6, 8): what another app changed in a sidecar is read, and a save keeps what the app
/// can't hold.
#[cfg(test)]
mod tests_foreign_edits {
    use super::*;
    use lcc_catalog::{Catalog, Flag, PhotoId, Source};

    fn photo() -> Photo {
        Photo::new(PhotoId(1), Source::File { path: "/x/a.jpg".into() }, "a.jpg", "JPEG", 4, 4, "2020-01-01T00:00:00")
    }
    fn read(x: &str) -> SidecarData {
        parse_sidecar(x, crate::crs::Target::Rendered).unwrap()
    }
    const RDF: &str = r#"xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#""#;
    fn packet(attrs: &str, body: &str) -> String {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF {RDF}><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:lc="{}" xmlns:Iptc4xmpCore="http://iptc.org/std/Iptc4xmpCore/1.0/xmlns/" xmlns:exif="http://ns.adobe.com/exif/1.0/" xmlns:mwg-rs="http://www.metadataworkinggroup.com/schemas/regions/" xmlns:stArea="http://ns.adobe.com/xmp/sType/Area#" xmlns:stDim="http://ns.adobe.com/xap/1.0/sType/Dimensions#" {attrs}>{body}</rdf:Description></rdf:RDF></x:xmpmeta>"#,
            lcc_meta::LC_NS
        )
    }

    #[test]
    fn a_reject_is_written_as_other_apps_read_it_and_keeps_its_stars() {
        let cat = Catalog::new();
        let mut p = photo();
        p.rating = 3;
        p.flag = Flag::Reject;
        let x = sidecar_packet(&p, &cat);
        let d = lcc_meta::parse_xmp(&x).unwrap();
        assert_eq!(d.metadata.rating, Some(-1), "{x}");
        let sc = read(&x);
        assert_eq!((sc.flag, sc.rating), (Some(Flag::Reject), Some(3)));
        // another app takes the reject back (gives it two stars): it is no longer rejected here either
        let taken_back =
            read(&x.replace("xmp:Rating=\"-1\"", "xmp:Rating=\"2\"").replace("<xmp:Rating>-1</xmp:Rating>", "<xmp:Rating>2</xmp:Rating>"));
        assert_eq!((taken_back.flag, taken_back.rating), (Some(Flag::None), Some(2)));
        // an export states the stars
        let export = crate::export::ExportOptions::default();
        let e = export_packet(&p, &cat, &export);
        assert_ne!(lcc_meta::parse_xmp(&e).unwrap().metadata.rating, Some(-1), "{e}");
    }

    #[test]
    fn a_reject_another_app_set_wins_over_the_apps_older_flag() {
        let sc = read(&packet(r#"xmp:Rating="-1" lc:flag="none""#, ""));
        assert_eq!(sc.flag, Some(Flag::Reject));
        let sc = read(&packet(r#"xmp:Rating="-1" lc:flag="pick""#, ""));
        assert_eq!(sc.flag, Some(Flag::Reject));
        // a sidecar the app wrote before rejects were -1: lc:flag reject beside the stars, no lc:rating
        let sc = read(&packet(r#"xmp:Rating="3" lc:flag="reject""#, ""));
        assert_eq!((sc.flag, sc.rating), (Some(Flag::Reject), Some(3)));
        let sc = read(&packet(r#"xmp:Rating="4" lc:flag="pick""#, ""));
        assert_eq!((sc.flag, sc.rating), (Some(Flag::Pick), Some(4)));
    }

    #[test]
    fn a_location_another_app_changed_wins_over_the_apps_copy() {
        let sc = read(&packet(r#"Iptc4xmpCore:Location="Harbour" lc:location="Old""#, ""));
        assert_eq!(sc.location.as_deref(), Some("Harbour"));
        let sc = read(&packet(r#"lc:location="Only ours""#, ""));
        assert_eq!(sc.location.as_deref(), Some("Only ours"));
    }

    #[test]
    fn the_sidecars_capture_time_wins_and_a_cleared_one_leaves_the_file() {
        let mut p = photo();
        p.kind = lcc_catalog::MediaKind::Raw;
        p.captured = Some("2020-01-01T00:00:00".into());
        let sc = SidecarData { captured: Some("2021-05-05T10:00:00".into()), ..Default::default() };
        merge_into(&mut p, &sc, "2026-01-01T00:00:00");
        assert_eq!(p.captured.as_deref(), Some("2021-05-05T10:00:00"), "Lightroom's corrected time wins over the raw's Exif");
        // a JPEG's own embedded time still wins over its sidecar's
        let mut jpeg = photo();
        jpeg.captured = Some("2020-01-01T00:00:00".into());
        merge_into(&mut jpeg, &sc, "2026-01-01T00:00:00");
        assert_eq!(jpeg.captured.as_deref(), Some("2020-01-01T00:00:00"));
        // cleared here: the save removes the time from the sidecar
        let cat = Catalog::new();
        let mut cleared = photo();
        cleared.captured = None;
        let old = packet(r#"exif:DateTimeOriginal="2021-05-05T10:00:00""#, "");
        let merged = merge_save(&old, &cleared, &Packets::of(&cleared, &cat)).unwrap();
        assert!(read(&merged).captured.is_none(), "{merged}");
    }

    #[test]
    fn a_label_the_library_doesnt_know_is_kept_in_the_file() {
        let cat = Catalog::new();
        let p = photo();
        let sc = read(&packet(r#"xmp:Label="To Print""#, "")).resolve_label(&cat);
        assert_eq!(sc.label, None, "an unknown name changes nothing");
        let old = packet(r#"xmp:Label="To Print""#, "");
        let merged = merge_save(&old, &p, &Packets::of(&p, &cat)).unwrap();
        assert!(merged.contains("To Print"), "{merged}");
        // a known label cleared here goes
        let old = packet(r#"xmp:Label="Red""#, "");
        let merged = merge_save(&old, &p, &Packets::of(&p, &cat)).unwrap();
        assert!(!merged.contains("Red"), "{merged}");
        // a label set here replaces the unknown one
        let mut green = photo();
        green.label = Some(lcc_catalog::ColorLabel::Green);
        let merged = merge_save(&packet(r#"xmp:Label="To Print""#, ""), &green, &Packets::of(&green, &cat)).unwrap();
        assert!(!merged.contains("To Print") && merged.contains("Green"), "{merged}");
    }

    #[test]
    fn lightrooms_default_label_name_in_another_language_reads_as_its_colour() {
        use lcc_catalog::ColorLabel::{Green, Purple, Red};
        let mut cat = Catalog::new();
        let label = |cat: &Catalog, name: &str| read(&packet(&format!(r#"xmp:Label="{name}""#), "")).resolve_label(cat).label;
        assert_eq!(label(&cat, "Lila"), Some(Some(Purple)));
        // a name the library gave a colour wins over the built-in one, and so does an English colour word
        cat.apply(lcc_catalog::Op::SetLabelName { label: Red, name: Some("Lila".into()) }).unwrap();
        assert_eq!(label(&cat, "Lila"), Some(Some(Red)));
        assert_eq!(label(&cat, "Green"), Some(Some(Green)));
    }

    #[test]
    fn a_save_leaves_lightrooms_default_label_name_in_the_file() {
        use lcc_catalog::ColorLabel::{Purple, Red};
        let mut cat = Catalog::new();
        let old = packet(r#"xmp:Label="Lila""#, "");
        let saved = |cat: &Catalog, label| {
            let mut p = photo();
            p.label = label;
            merge_save(&old, &p, &Packets::of(&p, cat)).unwrap()
        };
        // the same colour, and no label at all (the photo may never have been given the file's)
        for label in [Some(Purple), None] {
            let merged = saved(&cat, label);
            assert!(merged.contains("Lila"), "{label:?}: {merged}");
        }
        let merged = saved(&cat, Some(Red));
        assert!(!merged.contains("Lila") && merged.contains("Red"), "another colour: {merged}");
        cat.apply(lcc_catalog::Op::SetLabelName { label: Purple, name: Some("Urlaub".into()) }).unwrap();
        let merged = saved(&cat, Some(Purple));
        assert!(!merged.contains("Lila") && merged.contains("Urlaub"), "the library's own name: {merged}");
    }

    #[test]
    fn a_region_list_with_nothing_readable_keeps_the_photos_regions() {
        // pixel units without the image's size: unreadable
        let bad = r#"<mwg-rs:Regions rdf:parseType="Resource"><mwg-rs:RegionList><rdf:Bag><rdf:li rdf:parseType="Resource"><mwg-rs:Name>Anna</mwg-rs:Name><mwg-rs:Type>Face</mwg-rs:Type><mwg-rs:Area stArea:x="10" stArea:y="10" stArea:w="5" stArea:h="5" stArea:unit="pixel"/></rdf:li></rdf:Bag></mwg-rs:RegionList></mwg-rs:Regions>"#;
        assert!(read(&packet("", bad)).regions.is_none());
        let empty = r#"<mwg-rs:Regions rdf:parseType="Resource"><mwg-rs:RegionList><rdf:Bag/></mwg-rs:RegionList></mwg-rs:Regions>"#;
        assert_eq!(read(&packet("", empty)).regions.map(|r| r.len()), Some(0), "an empty list still says there are none");
    }
}

/// The guards around writing a sidecar over another app's file, and the caps on what is adopted from one.
#[cfg(test)]
mod tests_write_guards {
    use super::*;
    use lcc_catalog::{Catalog, Meta, PhotoId, Source};

    fn dir(tag: &str) -> lcc_testkit::TempDir {
        lcc_testkit::TempDir::new(&format!("lc-sidecar-guard-{tag}"))
    }

    fn set_time(path: &Path, secs: u64) {
        let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs)).unwrap();
    }

    /// A write made from the bytes read earlier is refused when the file is not as it was seen at the rename: another
    /// app wrote it in between, and the merge would undo that (issue #1589's guard checks before the read only).
    #[test]
    fn a_write_made_from_older_bytes_is_refused_when_the_file_changed_since() {
        let d = dir("changed");
        let f = d.join("a.xmp");
        std::fs::write(&f, b"as read").unwrap();
        set_time(&f, 5_000);
        let seen = stat_file(&f);
        // still as seen: replaced, and no temp file is left
        write_sidecar_unless_changed(&f, b"merged from it", seen).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"merged from it");
        assert_eq!(std::fs::read_dir(&*d).unwrap().count(), 1, "only the sidecar is in the folder");
        // another app wrote it after we looked (a different length, and another second): refused, theirs stays
        let seen = stat_file(&f);
        std::fs::write(&f, b"another app wrote a longer packet").unwrap();
        set_time(&f, 5_001);
        let e = write_sidecar_unless_changed(&f, b"merged from the older bytes", seen).unwrap_err();
        assert!(e.to_string().contains("changed"), "{e}");
        assert_eq!(std::fs::read(&f).unwrap(), b"another app wrote a longer packet");
        assert_eq!(std::fs::read_dir(&*d).unwrap().count(), 1, "the refused write left nothing behind");
        // no sidecar when we looked: created when there is still none, refused when another app made one meanwhile
        let g = d.join("b.xmp");
        write_sidecar_unless_changed(&g, b"new", None).unwrap();
        assert_eq!(std::fs::read(&g).unwrap(), b"new");
        assert!(write_sidecar_unless_changed(&g, b"newer", None).is_err(), "it appeared since");
        assert_eq!(std::fs::read(&g).unwrap(), b"new");
    }

    fn at(lat: f64, lon: f64) -> Photo {
        let mut p = Photo::new(PhotoId(1), Source::File { path: "/x/a.jpg".into() }, "a.jpg", "JPEG", 4, 4, "2020-01-01T00:00:00");
        p.meta = Meta { gps: Some((lat, lon)), ..Default::default() };
        p
    }

    /// `GpsOnSave`'s tolerance is 1e-7 degrees on each axis, compared with `<`: a stated position within it is the
    /// library's (kept in the file's own form), outside it is another one. Probed on both sides, on each axis, and for the
    /// cleared-position case, with margin either side (the packet text rounds its minutes).
    #[test]
    fn a_stated_position_is_the_libraries_only_within_a_tenth_of_a_microdegree() {
        let cat = Catalog::new();
        let (lat, lon) = (-24.75, 15.3);
        let stated = |dlat: f64, dlon: f64| sidecar_packet(&at(lat + dlat, lon + dlon), &cat);
        let kept = |dlat: f64, dlon: f64| matches!(GpsOnSave::of(&at(lat, lon), &stated(dlat, dlon)), GpsOnSave::Keep);
        assert!(kept(0.0, 0.0), "the same position");
        assert!(kept(0.5e-7, -0.5e-7), "just inside on both axes");
        assert!(!kept(1.6e-7, 0.0), "just outside on latitude");
        assert!(!kept(0.0, -1.6e-7), "just outside on longitude");
        // a position cleared here: the sidecar still stating exactly it loses its GPS tags, one a little off stays
        let mut cleared = at(lat, lon);
        cleared.meta.gps = None;
        cleared.meta.gps_removed = Some((lat, lon));
        assert!(matches!(GpsOnSave::of(&cleared, &stated(0.5e-7, 0.0)), GpsOnSave::Remove), "inside: removed");
        assert!(matches!(GpsOnSave::of(&cleared, &stated(0.0, 1.6e-7)), GpsOnSave::Write), "outside: another app's, left");
    }

    /// `MAX_ADOPTED_KEYWORDS` (4096): all of a sidecar's keywords up to the cap are adopted, and past it the first 4096.
    #[test]
    fn keywords_are_adopted_from_a_sidecar_up_to_the_cap_and_the_cut_is_the_first_4096() {
        let p = at(0.0, 0.0);
        let packet_of = |n: usize| {
            let m = lcc_meta::Metadata { keywords: (0..n).map(|i| format!("kw{i:05}")).collect(), ..Default::default() };
            lcc_meta::write_xmp(&m, None)
        };
        assert_eq!(sidecar_only_keywords(&p, &packet_of(MAX_ADOPTED_KEYWORDS - 1)).len(), MAX_ADOPTED_KEYWORDS - 1, "just below");
        assert_eq!(sidecar_only_keywords(&p, &packet_of(MAX_ADOPTED_KEYWORDS)).len(), MAX_ADOPTED_KEYWORDS, "at the cap");
        let over = sidecar_only_keywords(&p, &packet_of(MAX_ADOPTED_KEYWORDS + 1));
        assert_eq!(over.len(), MAX_ADOPTED_KEYWORDS, "just above: cut to the cap");
        assert_eq!(over.first().map(String::as_str), Some("kw00000"), "the first ones are kept");
    }

    /// Reading a virtual copy's sidecar would put the master's metadata and develop settings over the copy's own: it is
    /// refused (the write side refuses a copy too, and its status is Unknown).
    #[test]
    fn a_virtual_copy_does_not_read_its_masters_sidecar() {
        let dir = dir("copy-read");
        crate::tests_xmp::write_png(&dir.join("a.png"), 3);
        let mut s = Session::new().with_fs();
        s.execute("library.import", &serde_json::json!({"paths": [dir.to_string_lossy()]})).unwrap();
        let master = s.catalog.photos().next().unwrap().id;
        s.execute("photo.rate", &serde_json::json!({"ids": [master.0], "rating": 4})).unwrap();
        s.execute("photo.saveMetadataToFile", &serde_json::json!({"ids": [master.0]})).unwrap();
        assert!(s.read_sidecar_op(master).unwrap().is_some(), "the master reads its sidecar");
        s.execute("photo.virtualCopy", &serde_json::json!({"ids": [master.0]})).unwrap();
        let copy = s.catalog.photos().map(|p| p.id).find(|id| *id != master).unwrap();
        assert!(s.catalog.photo(copy).unwrap().copy_of.is_some());
        let e = s.read_sidecar_op(copy).unwrap_err().to_string();
        assert!(e.contains("virtual copy"), "{e}");
        // and the command reports the copy as one that failed, leaving its settings alone
        s.execute("photo.rate", &serde_json::json!({"ids": [copy.0], "rating": 1})).unwrap();
        let r = s.execute("photo.readMetadataFromFile", &serde_json::json!({"ids": [copy.0]})).unwrap();
        assert_eq!(r["read"], serde_json::json!([]), "{r}");
        assert_eq!(r["failed"][0]["id"], serde_json::json!(copy.0), "the copy is reported as one that failed: {r}");
        assert!(r["failed"][0]["error"].as_str().is_some_and(|e| e.contains("virtual copy")), "{r}");
        assert_eq!(s.catalog.photo(copy).unwrap().rating, 1, "the master's rating did not come over the copy's");
    }

    /// A stamp the catalog refuses is not recorded in the journal's pending list (and is logged), where a stamp it takes
    /// is.
    #[test]
    fn a_stamp_is_kept_for_the_journal_only_when_the_catalog_took_it() {
        let dir = dir("stamp-op");
        crate::tests_xmp::write_png(&dir.join("a.png"), 3);
        let mut s = Session::new().with_fs();
        s.execute("library.import", &serde_json::json!({"paths": [dir.to_string_lossy()]})).unwrap();
        let id = s.catalog.photos().next().unwrap().id;
        let before = s.pending_log.len();
        s.apply_stamp_op(Op::SetXmpStamp { id: PhotoId(id.0 + 1000), stamp: None });
        assert_eq!(s.pending_log.len(), before, "a stamp for a photo that isn't there is not journaled");
        let stamp = Some(s.catalog.photo(id).unwrap().xmp_stamp_now(None));
        s.apply_stamp_op(Op::SetXmpStamp { id, stamp });
        assert_eq!(s.pending_log.len(), before + 1);
        assert_eq!(s.catalog.photo(id).unwrap().xmp, stamp);
    }

    /// Another app's sidecar (the marker is a property of its own, which a save keeps).
    fn foreign_xmp(rating: u8, marker: &str) -> String {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:fixture="urn:example:guard" xmp:Rating="{rating}" fixture:Marker="{marker}"/></rdf:RDF></x:xmpmeta>"#
        )
    }

    /// The hook of [`AFTER_STAT`]: another app saves `file` (a different length and another second).
    fn another_app_saves_later(file: &Path, text: String) {
        let file = file.to_path_buf();
        AFTER_STAT.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |_| {
                std::fs::write(&file, &text).unwrap();
                set_time(&file, 9_000);
            }))
        });
    }

    /// The photo `a.png` of a library of one, and its first sidecar spelling.
    fn one_photo(tag: &str) -> (lcc_testkit::TempDir, Session, PhotoId, PathBuf) {
        let d = dir(tag);
        crate::tests_xmp::write_png(&d.join("a.png"), 3);
        let mut s = Session::new().with_fs();
        s.execute("library.import", &serde_json::json!({"paths": [d.to_string_lossy()]})).unwrap();
        let id = s.catalog.photos().next().unwrap().id;
        let side = d.join("a.xmp");
        (d, s, id, side)
    }

    /// Issue #173 and #114: the stat a save guards with is taken BEFORE anything reads the sidecar (the keyword adoption of a
    /// photo the library has no record for, then the merge): another app saving the file in between is seen at the rename,
    /// and the save is refused, where a stat taken after the read would take the newer file for the one that was read.
    #[test]
    fn a_save_is_refused_when_another_app_saves_the_sidecar_after_the_stat_the_save_took() {
        let (_d, mut s, id, side) = one_photo("after-stat");
        // no record of ever being in step with it: the adoption reads it too
        std::fs::write(&side, foreign_xmp(2, "first")).unwrap();
        set_time(&side, 5_000);
        assert!(s.catalog.photo(id).unwrap().xmp.is_none());
        let newer = foreign_xmp(4, "saved after the stat");
        another_app_saves_later(&side, newer.clone());
        let e = s.save_sidecar(id).unwrap_err().to_string();
        assert!(e.contains("changed"), "{e}");
        assert!(AFTER_STAT.with(|h| h.borrow().is_none()), "the save reached the point between its stat and its merge");
        assert_eq!(std::fs::read_to_string(&side).unwrap(), newer, "the other app's write is left as it made it");
        // nothing in the way now: the same save goes through, merged into what the other app wrote
        let saved = s.save_sidecar(id).unwrap();
        assert!(saved.merged);
        assert!(std::fs::read_to_string(&side).unwrap().contains("saved after the stat"), "their property is kept");
    }

    /// The same guard on the background writer's write ([`write_job`]).
    #[test]
    fn a_background_write_is_refused_when_another_app_saves_the_sidecar_after_the_stat_it_took() {
        let (_d, s, id, side) = one_photo("after-stat-job");
        std::fs::write(&side, foreign_xmp(2, "first")).unwrap();
        set_time(&side, 5_000);
        let (preferred, candidates) = s.sidecar_paths(id, &s.stem_owners()).unwrap();
        let p = s.catalog.photo(id).unwrap();
        let job = crate::sidecar_writer::Job {
            id,
            original: PathBuf::from(file_path(p).unwrap()),
            preferred,
            candidates,
            photo: Box::new((**p).clone()),
            packets: Packets::of(p, &s.catalog),
            stamp: "t".into(),
            expect: None,
        };
        let newer = foreign_xmp(4, "saved after the stat");
        another_app_saves_later(&side, newer.clone());
        let e = write_job(&job, None).unwrap_err();
        assert!(e.contains("changed"), "{e}");
        assert!(AFTER_STAT.with(|h| h.borrow().is_none()), "the write reached the point between its stat and its merge");
        assert_eq!(std::fs::read_to_string(&side).unwrap(), newer, "the other app's write is left as it made it");
        // nothing in the way: the job writes, merged into what is there
        assert!(matches!(write_job(&job, None), Ok(crate::sidecar_writer::Written::Wrote { .. })));
        assert!(std::fs::read_to_string(&side).unwrap().contains("saved after the stat"));
    }

    /// A photo the library saved its sidecar for and is in step with, whose sidecar another app then saved (`theirs`).
    fn saved_then_changed_by_another_app(tag: &str) -> (lcc_testkit::TempDir, Session, PhotoId, PathBuf, String, std::sync::Arc<StemOwners>) {
        let (d, mut s, id, side) = one_photo(tag);
        let owners = s.stem_owners();
        assert!(matches!(s.save_sidecar_recorded(id, &owners, ForeignChange::Overwrite), Ok(SidecarSaveOutcome::Written(_))));
        assert_eq!(s.xmp_status(id), XmpStatus::InSync);
        let late = "<fixture:Late xmlns:fixture=\"urn:example:guard\">x</fixture:Late></rdf:Description>";
        let theirs = std::fs::read_to_string(&side).unwrap().replace("</rdf:Description>", late);
        assert!(theirs.contains("fixture:Late"));
        std::fs::write(&side, &theirs).unwrap();
        set_time(&side, 9_000);
        (d, s, id, side, theirs, owners)
    }

    /// Issue #018: a save that respects another app's change decides it as the automatic writer does ([`ForeignChange`]):
    /// a sidecar the library was in step with that another app saved is left as it is...
    #[test]
    fn a_save_that_respects_another_apps_change_leaves_its_file() {
        let (_d, mut s, id, side, theirs, owners) = saved_then_changed_by_another_app("respect-left");
        let out = s.save_sidecar_recorded(id, &owners, ForeignChange::Respect).unwrap();
        assert!(matches!(out, SidecarSaveOutcome::LeftAsIs), "{out:?}");
        assert_eq!(std::fs::read_to_string(&side).unwrap(), theirs, "left as the other app saved it");
    }

    /// ... and the photo is marked as a conflict, for the person to settle with Read or Save Metadata.
    #[test]
    fn a_save_that_respects_another_apps_change_marks_the_photo_as_a_conflict() {
        let (_d, mut s, id, _side, _theirs, owners) = saved_then_changed_by_another_app("respect-marks");
        s.save_sidecar_recorded(id, &owners, ForeignChange::Respect).unwrap();
        assert!(s.catalog.photo(id).unwrap().xmp.is_some_and(|x| x.disagrees), "marked as a conflict");
        assert_eq!(s.xmp_status(id), XmpStatus::Conflict);
    }

    /// Saved on request the same photo is written (merged, their property kept) and recorded in step.
    #[test]
    fn a_save_asked_for_overwrites_another_apps_change_and_records_the_photo_in_step() {
        let (_d, mut s, id, side, _theirs, owners) = saved_then_changed_by_another_app("respect-overwrite");
        let out = s.save_sidecar_recorded(id, &owners, ForeignChange::Overwrite).unwrap();
        assert!(matches!(out, SidecarSaveOutcome::Written(ref w) if w.merged), "{out:?}");
        assert!(std::fs::read_to_string(&side).unwrap().contains("fixture:Late"), "their property is kept");
        assert_eq!(s.xmp_status(id), XmpStatus::InSync, "recorded in step with the file written");
    }

    /// A sidecar that went has nothing to lose to a write: written again, as the automatic writer does (the AI keywords'
    /// own copy of the check refused it).
    #[test]
    fn a_save_that_respects_another_apps_change_writes_a_sidecar_that_went() {
        let (_d, mut s, id, side, _theirs, owners) = saved_then_changed_by_another_app("respect-went");
        std::fs::remove_file(&side).unwrap();
        let out = s.save_sidecar_recorded(id, &owners, ForeignChange::Respect).unwrap();
        assert!(matches!(out, SidecarSaveOutcome::Written(_)), "{out:?}");
        assert!(side.is_file());
        assert_eq!(s.xmp_status(id), XmpStatus::InSync);
    }

    /// A library of one photo whose automatic sidecar write is stuck (a share that stopped answering; here a held write),
    /// with a limit of a tenth of a second on the wait for it.
    #[cfg(unix)]
    fn with_a_stuck_write(tag: &str) -> (lcc_testkit::TempDir, Session, PhotoId, PathBuf) {
        let (d, mut s, id, side) = one_photo(tag);
        s.execute("library.xmpPreferences", &serde_json::json!({"autoWrite": true})).unwrap();
        s.set_background_sidecar_writes(true);
        s.flush_sidecar_writes();
        s.set_sidecar_flush_limit(std::time::Duration::from_millis(100));
        let _ = std::fs::remove_file(&side);
        crate::sidecar_writer::stall::hold(&side);
        s.execute("photo.rate", &serde_json::json!({"ids": [id.0], "rating": 3})).unwrap();
        (d, s, id, side)
    }

    /// Issue #021: a run of saves waits for the automatic writes queued before it: a stuck one fails the run, nothing is
    /// saved, and once it lands the run goes ahead.
    #[cfg(unix)]
    #[test]
    fn a_run_of_saves_waits_for_a_stuck_queued_write() {
        let (_d, mut s, id, side) = with_a_stuck_write("settled-run");
        let owners = s.stem_owners();
        let e = s.save_sidecars_settled(&[id], &owners, ForeignChange::Overwrite).map(|_| ()).unwrap_err().to_string();
        assert!(e.contains("still running"), "{e}");
        crate::sidecar_writer::stall::release(&side);
        s.set_sidecar_flush_limit(std::time::Duration::from_secs(10));
        let results = s.save_sidecars_settled(&[id], &owners, ForeignChange::Overwrite).unwrap();
        assert!(matches!(results.as_slice(), [(i, Ok(SidecarSaveOutcome::Written(_)))] if *i == id), "{results:?}");
        s.set_background_sidecar_writes(false);
    }

    /// [`Session::save_sidecar_settled`], the same for one photo.
    #[cfg(unix)]
    #[test]
    fn a_single_save_waits_for_a_stuck_queued_write() {
        let (_d, mut s, id, side) = with_a_stuck_write("settled-single");
        let owners = s.stem_owners();
        let e = s.save_sidecar_settled(id, &owners, ForeignChange::Overwrite).map(|_| ()).unwrap_err().to_string();
        assert!(e.contains("still running"), "{e}");
        crate::sidecar_writer::stall::release(&side);
        s.set_sidecar_flush_limit(std::time::Duration::from_secs(10));
        assert!(matches!(s.save_sidecar_settled(id, &owners, ForeignChange::Overwrite), Ok(SidecarSaveOutcome::Written(_))));
        s.set_background_sidecar_writes(false);
    }

    /// Issue #021: a run of saves leaves each photo it wrote in step with its file (without the stamp it shows as
    /// changed on disk, and the grid's automatic read would read our own file back).
    #[test]
    fn a_run_of_saves_records_the_photos_in_step_with_their_files() {
        let (_d, mut s, id, side) = one_photo("settled-stamps");
        s.execute("photo.rate", &serde_json::json!({"ids": [id.0], "rating": 5})).unwrap();
        assert_ne!(s.xmp_status(id), XmpStatus::InSync);
        let owners = s.stem_owners();
        let results = s.save_sidecars_settled(&[id], &owners, ForeignChange::Overwrite).unwrap();
        assert!(matches!(results.as_slice(), [(i, Ok(SidecarSaveOutcome::Written(_)))] if *i == id), "{results:?}");
        assert!(std::fs::read_to_string(&side).unwrap().contains("<xmp:Rating>5</xmp:Rating>"));
        assert_eq!(s.xmp_status(id), XmpStatus::InSync);
    }

    /// Reader and writer agree on which file is a photo's sidecar: for every spelling [`sidecar_candidates`] lists, with only
    /// that file in the folder, the file a read finds ([`find_sidecar`]) is the one a save merges into ([`sidecar_target`]
    /// over the candidates [`Session::sidecar_paths`] gives it), for each of two files sharing a stem and either naming.
    /// Case is compared without regard to the volume: where a name answers to its other case, one file has both.
    #[test]
    fn a_save_merges_into_the_file_a_read_finds_for_every_spelling_of_every_candidate() {
        let low = |p: &Path| p.to_string_lossy().to_lowercase();
        for naming in [SidecarNaming::Stem, SidecarNaming::Full] {
            let base = dir(&format!("parity-{naming:?}"));
            // two files of one stem, both catalogued: `Shot.jpg` owns `Shot.xmp` (a raw first, then the first by name)
            crate::tests_xmp::write_png(&base.join("Shot.PNG"), 5);
            let jpg = lcc_raster::Rgba8::from_fn(24, 16, |x, y| [(x * 9) as u8, (y * 9) as u8, 7, 255]);
            let bytes =
                crate::export::encode_image(&jpg, &crate::export::ExportOptions { format: crate::export::ExportFormat::Jpeg, ..Default::default() })
                    .unwrap();
            std::fs::write(base.join("Shot.jpg"), bytes).unwrap();
            let mut s = Session::new().with_fs();
            s.execute("library.import", &serde_json::json!({"paths": [base.to_string_lossy()]})).unwrap();
            s.xmp.naming = naming;
            let photos: Vec<(PhotoId, String)> = s.catalog.photos().filter_map(|p| Some((p.id, file_path(p)?.to_string()))).collect();
            assert_eq!(photos.len(), 2);
            let owners = s.stem_owners();
            // every spelling any of them is looked for under
            let mut spellings: Vec<PathBuf> = Vec::new();
            for (id, orig) in &photos {
                spellings.extend(sidecar_candidates(orig, s.sidecar_naming(*id)));
                spellings.extend(s.sidecar_paths(*id, &owners).unwrap().1);
            }
            spellings.sort();
            spellings.dedup();
            assert!(spellings.len() >= 6, "{naming:?}: {spellings:?}");
            let mut found_by_someone = 0;
            for spelling in spellings {
                // (only this one file beside the photos)
                for entry in std::fs::read_dir(&*base).unwrap().flatten() {
                    if entry.file_name().to_string_lossy().to_lowercase().ends_with(".xmp") {
                        std::fs::remove_file(entry.path()).unwrap();
                    }
                }
                std::fs::write(&spelling, foreign_xmp(2, "x")).unwrap();
                for (id, orig) in &photos {
                    let read = find_sidecar(orig, s.sidecar_naming(*id));
                    let (preferred, candidates) = s.sidecar_paths(*id, &owners).unwrap();
                    let target = sidecar_target(candidates, preferred, Path::new(orig));
                    let what = format!("{naming:?}: {orig} with only {}: a read finds {read:?}, a save writes {target:?}", spelling.display());
                    assert_eq!(read.is_some(), target.is_file(), "{what}");
                    if let Some(read) = read {
                        assert_eq!(low(&read), low(&target), "{what}");
                        found_by_someone += 1;
                    }
                }
            }
            assert!(found_by_someone >= 6, "{naming:?}: reads found {found_by_someone} of the spellings");
        }
    }

    /// The library's rule gives a catalogued JPEG `IMG_1.xmp`; the raw beside it, which the library never held, takes it
    /// from both the read and the save.
    #[test]
    fn a_catalogued_jpeg_beside_an_uncatalogued_raw_reads_and_saves_past_the_raws_sidecar() {
        let base = dir("owner-split");
        let jpg = lcc_raster::Rgba8::from_fn(24, 16, |x, y| [(x * 9) as u8, (y * 9) as u8, 7, 255]);
        let bytes =
            crate::export::encode_image(&jpg, &crate::export::ExportOptions { format: crate::export::ExportFormat::Jpeg, ..Default::default() })
                .unwrap();
        std::fs::write(base.join("IMG_1.jpg"), bytes).unwrap();
        // the raw is a file of the folder the library doesn't hold
        std::fs::write(base.join("IMG_1.cr3"), b"not catalogued").unwrap();
        let mut s = Session::new().with_fs();
        s.execute("library.import", &serde_json::json!({"paths": [base.join("IMG_1.jpg").to_string_lossy()]})).unwrap();
        s.xmp.naming = SidecarNaming::Full;
        let id = s.catalog.photos().next().unwrap().id;
        let orig = file_path(s.catalog.photo(id).unwrap()).unwrap().to_string();
        std::fs::write(base.join("IMG_1.xmp"), foreign_xmp(2, "the raw's")).unwrap();
        let owners = s.stem_owners();
        let (preferred, candidates) = s.sidecar_places(id, &owners).unwrap();
        let target = sidecar_target(candidates, preferred, Path::new(&orig));
        assert_eq!(find_sidecar(&orig, SidecarNaming::Full), None, "a read leaves the raw's sidecar to the raw");
        assert_eq!(target, base.join("IMG_1.jpg.xmp"), "nor does a save write it");
    }

    /// Lightroom writes "Enable Profile Corrections" off for a camera whose own correction it applies anyway, so that
    /// "off" is ignored there; its "on" carries over, and the app's own sidecar is applied as written.
    #[test]
    fn an_adobe_sidecar_does_not_turn_off_a_cameras_own_correction() {
        let adobe = |switch: u8| {
            format!(
                r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about=""
                xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Version="15.0" crs:ProcessVersion="11.0" crs:HasSettings="True"
                crs:Exposure2012="+0.50" crs:LensProfileEnable="{switch}"/></rdf:RDF></x:xmpmeta>"#
            )
        };
        let photo = |marked: bool, model: &str, on: bool| {
            let source = lcc_catalog::Source::File { path: "/x.nef".into() };
            let mut p = lcc_catalog::Photo::new(lcc_catalog::PhotoId(1), source, "x.nef", "NEF", 8, 6, "2026-10-06T00:00:00");
            p.embedded_lens = Some(Box::new(lcc_develop::EmbeddedLens { on_by_default: marked, ..Default::default() }));
            p.meta.camera_model = model.into();
            std::sync::Arc::make_mut(&mut p.develop).optics.lens_profile = on;
            p
        };
        let merge = |mut p: lcc_catalog::Photo, xmp: &str| {
            let sc = super::parse_sidecar(xmp, crate::crs::Target::RawAbsolute).unwrap();
            super::merge_into(&mut p, &sc, "2026-10-07T00:00:00");
            p
        };
        // a catalog import's unread original (marked, no model), a photo already in the library (the model, unmarked),
        // and a camera that doesn't correct its own
        for (marked, model, own) in [(true, "", true), (false, "NIKON Z 6_2", true), (false, "NIKON D850", false)] {
            let p = merge(photo(marked, model, true), &adobe(0));
            assert_eq!(p.develop.light.exposure, 0.5);
            assert_eq!(p.develop.optics.lens_profile, own, "{marked} {model}");
            assert!(merge(photo(marked, model, false), &adobe(1)).develop.optics.lens_profile, "on carries over: {model}");
        }
        let ours = super::sidecar_packet(&photo(true, "NIKON Z 9", false), &lcc_catalog::Catalog::default());
        assert!(!merge(photo(true, "NIKON Z 9", true), &ours).develop.optics.lens_profile, "{ours}");
    }
}

#[cfg(test)]
mod tests_export_record {
    use super::*;
    use crate::export::{ExportOptions, MetadataPolicy};

    /// The metadata beside an exported Original is the export's own reading of the Metadata choice: under All, what the
    /// photo's sidecar states (the stars as they are, also for a reject); under any other choice, what a rendered file
    /// gets.
    #[test]
    fn an_exports_packet_record_follows_the_one_metadata_rule() {
        let s = crate::Session::with_demo();
        let mut p = lcc_catalog::Photo::clone(s.catalog.photos().next().unwrap());
        let m = &mut p.meta;
        for (k, field) in [
            &mut m.title,
            &mut m.headline,
            &mut m.caption,
            &mut m.description_writer,
            &mut m.category,
            &mut m.alt_text,
            &mut m.extended_description,
            &mut m.location,
            &mut m.city,
            &mut m.state,
            &mut m.country,
            &mut m.country_code,
            &mut m.copyright,
            &mut m.usage_terms,
            &mut m.copyright_url,
            &mut m.creator,
        ]
        .into_iter()
        .enumerate()
        {
            *field = format!("field {k}");
        }
        m.supplemental_categories = vec!["more".into()];
        m.subject_code = vec!["04000000".into()];
        m.keywords = vec!["harbour".into(), "Boats|Sail".into()];
        m.gps = Some((48.8, 2.3));
        p.rating = 4;
        p.flag = Flag::Reject;
        p.label = Some(lcc_catalog::ColorLabel::Red);
        let all = ExportOptions::default();
        let mut sidecar = sidecar_record(&p, &s.catalog, false, true);
        assert_eq!(sidecar.rating, Some(-1));
        sidecar.rating = Some(4);
        let mut beside = export_record(&p, &s.catalog, &all);
        // (an export lists the same keywords in its own order)
        beside.keywords.sort();
        sidecar.keywords.sort();
        assert_eq!(beside, sidecar);
        for metadata in [MetadataPolicy::Copyright, MetadataPolicy::CopyrightContact, MetadataPolicy::AllExceptCamera] {
            let o = ExportOptions { metadata, ..all.clone() };
            let rendered = crate::export::export_metadata(&p, &s.catalog, &o).unwrap();
            let beside = export_record(&p, &s.catalog, &o);
            assert_eq!(beside.copyright, rendered.copyright, "{metadata:?}");
            assert_eq!(beside.title, rendered.title, "{metadata:?}");
            assert_eq!(beside.gps, rendered.gps, "{metadata:?}");
            assert_eq!(beside.contact, rendered.contact, "{metadata:?}");
            assert_eq!(beside.orientation, None);
        }
        let none = export_record(&p, &s.catalog, &ExportOptions { metadata: MetadataPolicy::None, ..all });
        assert_eq!(none, lcc_meta::Metadata { software: Some(lcc_brand::DISPLAY_NAME.into()), ..Default::default() });
    }

    /// The library's location reaches a sidecar, a rendered export and a pixel-shift merge as the same record
    /// (`lcc_catalog::Meta::write_location` is the one mapping): every field `has_location` looks at, a blank name none, and
    /// a photo with no location none.
    #[test]
    fn a_sidecar_an_export_and_a_merge_state_the_same_location() {
        let s = crate::Session::with_demo();
        let base = lcc_catalog::Photo::clone(s.catalog.photos().next().unwrap());
        let location = |m: &lcc_meta::Metadata| (m.place_names().map(|n| n.clone()), m.gps);
        let mut photos = Vec::new();
        let mut full = base.clone();
        (full.meta.location, full.meta.city, full.meta.state) = ("Mill".into(), "Lyon".into(), "Rhone".into());
        (full.meta.country, full.meta.country_code, full.meta.gps) = ("France".into(), "FR".into(), Some((45.75, 4.85)));
        photos.push(full);
        let mut blank = base.clone();
        (blank.meta.location, blank.meta.city, blank.meta.gps) = (" \t".into(), "Paris".into(), None);
        photos.push(blank);
        let mut none = base;
        (none.meta.location, none.meta.city, none.meta.state, none.meta.country, none.meta.country_code, none.meta.gps) =
            (String::new(), String::new(), String::new(), String::new(), String::new(), None);
        photos.push(none);
        for (n, photo) in photos.into_iter().enumerate() {
            let mut catalog = lcc_catalog::Catalog::new();
            let id = photo.id;
            catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(photo.clone()) }).unwrap();
            let sidecar = location(&sidecar_record(&photo, &catalog, false, true));
            let exported = location(&crate::export::export_metadata(&photo, &catalog, &ExportOptions::default()).unwrap());
            let merged = location(&crate::merge::pixel_shift_metadata(&catalog, &[id]));
            assert_eq!(sidecar, exported, "photo {n}: a sidecar and an export");
            assert_eq!(sidecar, merged, "photo {n}: a sidecar and a merge");
            if n == 0 {
                assert!(sidecar.0.iter().all(Option::is_some) && sidecar.1.is_some(), "every field arrives");
            }
        }
    }
}

#[cfg(test)]
mod another_place_tests {
    use super::another_place;

    /// The threshold itself is still the same place, on either axis; past it is another; the date line is no distance.
    #[test]
    fn another_place_is_more_than_the_threshold_away() {
        for (b, moved) in [(9e-6, false), (1e-5, false), (1.1e-5, true)] {
            assert_eq!(another_place((0.0, 0.0), (b, 0.0)), moved, "latitude {b}");
            assert_eq!(another_place((0.0, 0.0), (0.0, -b)), moved, "longitude {b}");
        }
        assert!(!another_place((0.0, 179.999_999), (0.0, -179.999_999)));
        assert!(another_place((0.0, 179.0), (0.0, -179.0)));
        assert!(!another_place((f64::NAN, 0.0), (0.0, 0.0)), "not a number says nothing moved");
    }
}

#[cfg(test)]
mod comparison_tests {
    use super::*;

    fn photo() -> Photo {
        Photo::new(PhotoId(1), lcc_catalog::Source::Demo { scene: 0 }, "a.dng", "DNG", 10, 10, "2026-01-01T00:00:00")
    }

    /// The same moment written two ways is one time; a second apart, or two offsets that differ, is not.
    #[test]
    fn a_capture_time_is_compared_as_far_as_both_sides_state_it() {
        let base = "2020-05-01T10:00:00.52";
        for same in ["2020-05-01T10:00:00.520", "2020-05-01T10:00:00.520+00:00", "2020-05-01T10:00:00", "2020-05-01T10:00:00Z"] {
            assert!(same_capture_time(Some(base), Some(same)), "{same}");
        }
        for other in ["2020-05-01T10:00:00.521", "2020-05-01T10:00:01", "2020-05-02T10:00:00", "2020-05", "garbage", ""] {
            assert!(!same_capture_time(Some(base), Some(other)), "{other}");
        }
        assert!(!same_capture_time(Some("2020-05-01T10:00:00Z"), Some("2020-05-01T10:00:00+01:00")));
        assert!(same_capture_time(None, None) && !same_capture_time(None, Some(base)));
    }

    /// The library may say more than the sidecar, never less: a write would drop what only the sidecar states.
    #[test]
    fn a_write_keeps_a_capture_time_only_when_the_library_says_all_of_it() {
        let full = "2020-05-01T10:00:00.520+02:00";
        for sidecar in [full, "2020-05-01T10:00:00.52+02:00", "2020-05-01T10:00:00", "2020-05-01T10:00:00+02:00", "2020-05-01T10:00:00.520"] {
            assert!(keeps_capture_time(full, sidecar), "{sidecar}");
        }
        for library in ["2020-05-01T10:00:00", "2020-05-01T10:00:00.520", "2020-05-01T10:00:00+02:00", "2020-05-01T10:00:00.520+01:00"] {
            assert!(!keeps_capture_time(library, full), "{library}");
        }
    }

    /// What another app rounds or reorders is nothing a write would lose; a newer version's settings and a plug-in field
    /// the library doesn't hold are.
    #[test]
    fn a_first_write_is_held_back_only_for_what_it_would_lose() {
        let face = |name: &str, x: f64| lcc_meta::Region {
            rect: lcc_meta::Rect { x0: x, y0: 0.1, x1: x + 0.1, y1: 0.2 },
            kind: lcc_meta::RegionKind::Face,
            name: Some(name.into()),
            description: None,
        };
        let mut p = photo();
        p.captured = Some("2020-05-01T10:00:00.520+02:00".into());
        p.meta.gps = Some((47.123_456_789, -122.000_000_4));
        p.meta.regions = vec![face("Ana", 0.1), face("Bo", 0.5)];
        let rounded = SidecarData {
            captured: Some("2020-05-01T10:00:00".into()),
            gps: Some((47.123_457, -122.0)),
            regions: Some(vec![face("Bo", 0.500_000_4), face("Ana", 0.1)]),
            ..Default::default()
        };
        assert!(!write_would_replace(&p, &rounded, ""), "rounded and reordered");
        // the sidecar states an offset the library lacks: a write would drop it
        let mut plain = p.clone();
        plain.captured = Some("2020-05-01T10:00:00".into());
        let offset = SidecarData { captured: Some("2020-05-01T10:00:00+02:00".into()), ..Default::default() };
        assert!(write_would_replace(&plain, &offset, ""));
        let elsewhere = SidecarData { gps: Some((47.2, -122.0)), ..rounded.clone() };
        assert!(write_would_replace(&p, &elsewhere, ""));
        let newer = SidecarData { settings_error: Some("a key of a newer version".into()), ..Default::default() };
        assert!(write_would_replace(&p, &newer, ""));
        let field = SidecarData { plugin_fields: vec![("com.example".into(), "client".into(), "Acme".into())], ..Default::default() };
        assert!(write_would_replace(&p, &field, ""));
        // a save by a photo with no capture time takes the file's out
        let dated = SidecarData { captured: Some("2020-05-01T10:00:00".into()), ..Default::default() };
        p.captured = None;
        assert!(write_would_replace(&p, &dated, ""));
        assert!(!write_would_replace(&p, &SidecarData::default(), ""));
    }

    /// A packet is whole with its closing tag, or when it is one empty element; one cut off anywhere else is not.
    #[test]
    fn a_packet_is_whole_when_all_of_it_is_there() {
        for whole in ["<x:xmpmeta></x:xmpmeta>", "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"/>", "<?xpacket begin?><rdf:RDF a=\"1\"/> <?xpacket end?>"] {
            assert!(packet_is_whole(whole), "{whole}");
        }
        for cut in ["<x:xmpmeta", "<x:xmpmeta><rdf:RDF><rdf:Description a=\"1\"/>", "<x:xmpmeta><dc:title/>", "text", ""] {
            assert!(!packet_is_whole(cut), "{cut}");
        }
    }

    /// Nothing is cleared on the word of another file than the one the record was made from, or of a packet read only
    /// in part.
    #[test]
    fn only_the_same_sidecar_read_whole_can_say_something_was_removed() {
        let read = SidecarData { title: Some("Dune".into()), ..Default::default() }.read_from(Path::new("/x/IMG.xmp"));
        let stamp = Stated::on(read.stated(), lcc_catalog::XmpStamp::default());
        let without = |path: &str, truncated: bool| {
            SidecarData { truncated, ..Default::default() }.read_from(Path::new(path)).cleared_since(Some(stamp)).cleared
        };
        assert_ne!(without("/y/img.XMP", false), 0, "the same name, wherever it is now");
        assert_eq!(without("/x/IMG.CR3.xmp", false), 0, "another file");
        assert_eq!(without("/x/IMG.xmp", true), 0, "too many properties to read them all");
        assert_eq!(SidecarData::default().cleared_since(Some(stamp)).cleared, 0, "no file at all");
    }
}
