//! Delete from Disk (`photo.deleteFromDisk`): the photos' files go to the system trash
//! (the macOS Trash, the Windows Recycle Bin, the freedesktop trash on Linux and the BSDs) and the
//! photos leave the library.
//!
//! **Never a permanent delete.** A file is only ever *moved to the trash*, through
//! [`Session::trash`] (installed by [`Session::with_fs`]); without it (the web build, a session
//! without a file system) the command refuses, and nothing changes.
//!
//! What goes with a photo:
//! - its virtual copies (they share its file and would be left without one);
//! - its companion JPEG (issue #1692), with that JPEG's own sidecar, when it is beside the raw under its name and
//!   no staying photo uses it;
//! - its XMP sidecar: `<file>.xmp`, and `<stem>.xmp` unless another file in the folder shares the
//!   stem (`IMG_1.CR3` beside `IMG_1.JPG`: the stem sidecar may be the JPEG's too, so it stays).
//!   When both leave, `<stem>.xmp` goes only once both originals went: a JPEG whose trash failed
//!   or was cancelled stays, and keeps it.
//!
//! What stays on disk while its photo leaves the library, and the report says so:
//! - a file a staying photo uses, as its own file or as its companion (a virtual copy deleted on its own, a second
//!   record of one file, spelled another way, or reached through a link, a junction or a mapped drive under the same
//!   file name). Not seen: a link to it under another name, and the same folder reached through two network mounts
//!   or shares;
//! - a companion JPEG that is not beside its raw under its name (the raw was relinked and it stayed behind).
//!
//! What stays in the library with its file, and the report says why:
//! - a photo when the disk can't say whether a staying photo's file of the same name is its file or its companion
//!   ([`Shared::Unknown`]): deleting it again later asks again;
//! - a photo whose file is a symbolic link: the trash would take the link and leave the file;
//! - a photo whose file isn't there (a disk that isn't connected) or couldn't be moved to the
//!   trash: no photo leaves the library while its file is still somewhere on disk, except as above.
//!
//! Callers outside the UI (CLI, MCP, the control channel) must pass `confirm: true`: the command
//! moves files, so it never runs on an id alone. The desktop app asks in its Delete dialog first.
//!
//! The trashing holds an activity row ("Deleting from disk", with progress; cancellable between
//! batches of [`TRASH_BATCH`] files: what was moved by then leaves the library, the rest stays).
//! One delete runs at a time.
//!
//! One undo step brings the catalog records back, pointing at their old paths: put the files back
//! from the trash and the photos find them again, with their edits.
//!
//! Sources: own design; the behaviour (Delete from Disk next to Remove) follows Lightroom
//! Classic's delete dialog as observed in the running application.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lcc_catalog::{Catalog, PhotoId, Source};
use serde_json::{Value, json};

use crate::{EngineError, Result, Session};

/// Moves files to the system trash in one go (never deletes them outright). `Err` carries a
/// message for people; some of the files may have gone before it (see [`trash_each`]).
pub type TrashFn = Arc<dyn Fn(&[PathBuf]) -> std::result::Result<(), String> + Send + Sync>;

/// The system trash (the `trash` crate: Trash, Recycle Bin, freedesktop trash). On macOS one call
/// is one request to the Finder, with one trash sound, however many files it names.
#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub fn system_trash() -> TrashFn {
    Arc::new(|paths: &[PathBuf]| trash::delete_all(paths).map_err(|e| e.to_string()))
}

/// The activity row's kind while files go to the trash.
pub const KIND: &str = "deleteFromDisk";

/// The refusal while another Delete from Disk is moving files.
pub const STILL_RUNNING: &str = "Delete from Disk is still moving files to the system trash: wait for it to finish";

/// How many files go to the trash in one call. On macOS each call is a Finder request (about a
/// quarter of a second and a trash sound), so one per file made a 36-photo delete take 9 s and
/// play the sound 36 times. Cancel and progress act between batches.
pub const TRASH_BATCH: usize = 50;

/// Sends `paths` to the trash in one call; when that call fails, each file on its own, so each
/// gets its own outcome. After the failed call a file no longer where it was went to the trash
/// with it, but only while its folder is still there: a drive or share that dropped during the
/// call makes every file read as gone, and those photos must stay. A file at the same path that
/// isn't the one seen before the call (a new file put there meanwhile) is left alone.
fn trash_each(trash: &TrashFn, paths: &[PathBuf]) -> Vec<std::result::Result<(), String>> {
    if paths.is_empty() {
        return Vec::new();
    }
    let before: Vec<_> = paths.iter().map(|p| file_identity(p)).collect();
    if trash(paths).is_ok() {
        return paths.iter().map(|_| Ok(())).collect();
    }
    paths
        .iter()
        .zip(before)
        .map(|(p, was)| match std::fs::symlink_metadata(p) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if p.parent().is_some_and(|d| d.as_os_str().is_empty() || d.is_dir()) {
                    Ok(())
                } else {
                    Err("the file's folder is gone too (is its disk still connected?)".into())
                }
            }
            Err(e) => Err(e.to_string()),
            Ok(_) if file_identity(p) != was => Err("another file is at this path now; it was left alone".into()),
            Ok(_) => trash(std::slice::from_ref(p)),
        })
        .collect()
}

/// One file to move to the trash and the photos that leave the library with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Group {
    pub photos: Vec<PhotoId>,
    pub original: PathBuf,
    /// The raw's companion JPEGs that no staying photo's record names: each goes once every group naming it has gone.
    pub companions: Vec<PathBuf>,
    /// Its companion JPEGs that a staying photo's record names: they stay.
    pub used: Vec<PathBuf>,
    /// Companion JPEGs recorded for it that are not beside it under its name ([`is_pair_of`]): they stay.
    pub stray: Vec<PathBuf>,
}

/// The file name of `path` as a volume that ignores case and Unicode form compares it: only a staying photo's file of
/// the same name is asked about.
fn name_key(path: &str) -> String {
    let name = Path::new(path).file_name().map_or_else(|| path.into(), |n| n.to_string_lossy());
    if name.is_ascii() { name.to_ascii_lowercase() } else { crate::sidecar_owner::fold(&name) }
}

/// What a look at a path found, links followed.
#[derive(Debug, Clone)]
enum Seen {
    Nothing,
    /// The disk would not say.
    Unknown,
    File {
        /// Device and inode, where the platform says.
        node: Option<(u64, u64)>,
        /// The path with every link, junction and mapped drive resolved; `None` when it could not be worked out.
        canonical: Option<PathBuf>,
    },
}

#[cfg(test)]
thread_local! {
    /// How many paths this thread has looked at.
    static LOOKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The one look at a path that says which file it leads to (a `metadata` and a `canonicalize`).
fn look(path: &Path) -> Seen {
    #[cfg(test)]
    LOOKS.with(|n| n.set(n.get().saturating_add(1)));
    match std::fs::metadata(path) {
        Ok(m) => Seen::File { node: node_of(&m), canonical: std::fs::canonicalize(path).ok() },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Seen::Nothing,
        Err(_) => Seen::Unknown,
    }
}

/// The file system's own number for the file `m` describes (`None`: not Unix).
fn node_of(m: &std::fs::Metadata) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((m.dev(), m.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        None
    }
}

/// Whether a staying photo's file is the file asked about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shared {
    No,
    Yes,
    /// The disk would not say: the file and its photo both stay.
    Unknown,
}

/// The staying photos' files of one name, as looked at. Either answer of the disk makes two paths one file: the file
/// system's number (Unix), or the resolved path.
#[derive(Debug, Default)]
struct Named {
    nodes: HashSet<(u64, u64)>,
    canonical: HashSet<PathBuf>,
    /// One of them could not be looked at or resolved.
    unsure: bool,
}

impl Named {
    fn add(&mut self, staying: Seen) {
        match staying {
            Seen::Nothing => {}
            Seen::Unknown => self.unsure = true,
            Seen::File { node, canonical } => {
                self.nodes.extend(node);
                self.unsure |= canonical.is_none();
                self.canonical.extend(canonical);
            }
        }
    }

    fn shares(&self, leaving: &Seen) -> Shared {
        let no_staying_file = self.nodes.is_empty() && self.canonical.is_empty() && !self.unsure;
        match leaving {
            Seen::Nothing => Shared::No,
            _ if no_staying_file => Shared::No,
            Seen::Unknown => Shared::Unknown,
            Seen::File { node, canonical } => {
                if node.is_some_and(|n| self.nodes.contains(&n)) || canonical.as_ref().is_some_and(|c| self.canonical.contains(c)) {
                    Shared::Yes
                } else if self.unsure || canonical.is_none() {
                    Shared::Unknown
                } else {
                    Shared::No
                }
            }
        }
    }
}

/// The staying photos' files a delete has to ask about: each is looked at once, when a leaving file of its name is
/// first asked about, so the disk calls grow with the number of files.
struct StayingFiles<'a> {
    paths: &'a BTreeMap<String, BTreeSet<PathBuf>>,
    seen: HashMap<String, Named>,
}

impl StayingFiles<'_> {
    fn shares(&mut self, leaving: &Path) -> Shared {
        let name = name_key(&leaving.to_string_lossy());
        let Some(paths) = self.paths.get(&name) else { return Shared::No };
        let named = self.seen.entry(name).or_insert_with(|| {
            let mut named = Named::default();
            paths.iter().for_each(|p| named.add(look(p)));
            named
        });
        named.shares(&look(leaving))
    }
}

/// Whether two spellings name one path: the same as the engine decides that ([`crate::sidecar_owner::path_key`]),
/// unless the disk says they are two files (a case-sensitive volume holding `a.jpg` and `A.jpg`).
fn same_path(a: &str, b: &str) -> bool {
    a == b || (crate::sidecar_owner::path_key(a) == crate::sidecar_owner::path_key(b) && !two_files(a, b))
}

/// Both lead to a file and it is not one file.
fn two_files(a: &str, b: &str) -> bool {
    let mut first = Named::default();
    first.add(look(Path::new(a)));
    let second = look(Path::new(b));
    matches!(second, Seen::File { .. }) && first.shares(&second) == Shared::No && !first.canonical.is_empty()
}

/// Whether `jpeg` is where a raw file's companion is: beside `raw`, under its name. A record can name a JPEG that is
/// not (its raw was relinked and the JPEG stayed behind), and something else may be at that path by now.
fn is_pair_of(raw: &str, jpeg: &str) -> bool {
    let (raw, jpeg) = (Path::new(raw), Path::new(jpeg));
    let stem = |p: &Path| p.file_name().map(|n| crate::sidecar_owner::folded_stem(&n.to_string_lossy()));
    let folder = |p: &Path| p.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    stem(raw) == stem(jpeg) && same_path(&folder(raw), &folder(jpeg))
}

/// What Delete from Disk would do with a set of photos, from the catalog (no file is changed: the sidecars are looked
/// up while trashing, see [`Folders::split_sidecars_of`], and the disk is asked only about two spellings of one path).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    pub groups: Vec<Group>,
    /// Photos that leave the library while their file stays (other photos use it).
    pub keep_file: Vec<(PhotoId, String)>,
    /// Photos with no file on disk (demo scenes): they stay.
    pub no_file: Vec<PhotoId>,
    /// Untouched browse records of leaving companion JPEGs, each with its JPEG: they are not another use of it.
    pub browsed: Vec<(PhotoId, PathBuf)>,
    /// Where photos that stay say files are, as their own or as a companion, by [`name_key`], for the names of the
    /// files leaving: the worker asks the disk whether one of them is a leaving file (a linked folder, say).
    staying: BTreeMap<String, BTreeSet<PathBuf>>,
}

/// The photos `targets` (unknown ids are ignored) plus their virtual copies, grouped by file.
pub(crate) fn plan(cat: &Catalog, targets: &[PhotoId]) -> Plan {
    let mut leaving: BTreeSet<PhotoId> = targets.iter().copied().filter(|id| cat.photo(*id).is_some()).collect();
    // virtual copies go with their master: they share its file
    let copies: Vec<PhotoId> = cat.photos().filter(|p| p.copy_of.is_some_and(|m| leaving.contains(&m))).map(|p| p.id).collect();
    leaving.extend(copies);

    let mut plan = Plan::default();
    let mut by_path: BTreeMap<String, Vec<PhotoId>> = BTreeMap::new();
    for id in &leaving {
        match cat.photo(*id).map(|p| &p.source) {
            Some(Source::File { path }) if !path.is_empty() => by_path.entry(path.clone()).or_default().push(*id),
            _ => plan.no_file.push(*id),
        }
    }
    // the companion JPEG of each leaving raw (any record of the file may hold it)
    let mut companions: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for id in &leaving {
        let Some(p) = cat.photo(*id) else { continue };
        let (Source::File { path }, Some(c)) = (&p.source, p.companion_jpeg.as_deref()) else { continue };
        let Some((path, _)) = by_path.get_key_value(path.as_str()) else { continue };
        // (a JPEG that is a leaving photo of its own has a group of its own)
        if !c.is_empty() && !by_path.contains_key(c) && crate::sidecar_owner::path_key(c) != crate::sidecar_owner::path_key(path) {
            companions.entry(path.as_str()).or_default().insert(c);
        }
    }
    let wanted: HashSet<String> = by_path.keys().map(|p| name_key(p)).chain(companions.values().flatten().map(|c| name_key(c))).collect();
    // browsing a folder lists each pair's JPEG as a Local record of its own: one nothing was done to and nothing
    // refers to (what browsing may itself forget) is no other use of the file
    let mut theirs: HashMap<String, Vec<&str>> = HashMap::new();
    for c in companions.values().flatten() {
        theirs.entry(crate::sidecar_owner::path_key(c)).or_default().push(c);
    }
    let listed: Vec<(PhotoId, &str)> = cat
        .photos()
        .filter(|p| p.local && p.companion_jpeg.is_none() && !leaving.contains(&p.id))
        .filter_map(|p| {
            let Source::File { path } = &p.source else { return None };
            if !wanted.contains(&name_key(path)) {
                return None;
            }
            let c = theirs.get(&crate::sidecar_owner::path_key(path))?.iter().find(|c| **c == path.as_str() || same_path(c, path))?;
            Some((p.id, *c))
        })
        .collect();
    let forgettable: HashSet<PhotoId> = cat.forgettable_local(&listed.iter().map(|(id, _)| *id).collect::<Vec<_>>()).into_iter().collect();
    plan.browsed = listed.into_iter().filter(|(id, _)| forgettable.contains(id)).map(|(id, c)| (id, PathBuf::from(c))).collect();
    // what a photo that stays (in the library, in Recently Deleted or seen in Local) still uses, of those names; and
    // the same by whole path, ignoring spelling
    let mut spelled: HashMap<String, BTreeSet<&str>> = HashMap::new();
    for p in cat.photos().filter(|p| !leaving.contains(&p.id) && !forgettable.contains(&p.id)) {
        let file = match &p.source {
            Source::File { path } => Some(path.as_str()),
            _ => None,
        };
        for path in file.into_iter().chain(p.companion_jpeg.as_deref()) {
            let name = name_key(path);
            if wanted.contains(&name) {
                plan.staying.entry(name).or_default().insert(PathBuf::from(path));
                spelled.entry(crate::sidecar_owner::path_key(path)).or_default().insert(path);
            }
        }
    }
    let named_by_a_staying_photo =
        |path: &str| spelled.get(&crate::sidecar_owner::path_key(path)).is_some_and(|u| u.contains(path) || u.iter().any(|u| same_path(u, path)));
    for (path, photos) in &by_path {
        if named_by_a_staying_photo(path) {
            plan.keep_file.extend(photos.iter().map(|id| (*id, path.clone())));
            continue;
        }
        let mut group = Group { photos: photos.clone(), original: PathBuf::from(path), companions: Vec::new(), used: Vec::new(), stray: Vec::new() };
        for c in companions.get(path.as_str()).into_iter().flatten() {
            let list = if named_by_a_staying_photo(c) {
                &mut group.used
            } else if is_pair_of(path, c) {
                &mut group.companions
            } else {
                &mut group.stray
            };
            list.push(PathBuf::from(c));
        }
        plan.groups.push(group);
    }
    plan
}

/// The photo files of `plan` that go to the trash, originals and companions (the set [`Folders`] takes).
fn originals(plan: &Plan) -> HashSet<PathBuf> {
    plan.groups.iter().flat_map(|g| std::iter::once(&g.original).chain(&g.companions)).cloned().collect()
}

/// One folder's listing, read once for a whole Delete from Disk. The sidecar and shared-stem
/// questions for every file of the folder are answered from it, with no further file-system call.
/// What is a sidecar, what shares a stem and which spellings are one file are
/// [`crate::sidecar_owner`]'s to say; this only keeps its answers in a table.
///
/// Issue #692: listing the folder again for each file, and asking the file system about every
/// entry each time, took half an hour for 800 photos in one folder on Windows. A listing read
/// before the first file goes gives the same answers as a fresh one: everything that disappears
/// meanwhile is among `leaving` or a sidecar, and neither counts as sharing a stem.
#[derive(Debug, Default)]
pub(crate) struct FolderIndex {
    /// The folder's names; `None` when it couldn't be listed (every stem then counts as shared, and no
    /// sidecar is named).
    names: Option<Vec<String>>,
    /// Per stem, how many photo files of the folder that are not leaving have it.
    staying: HashMap<String, usize>,
}

impl FolderIndex {
    /// Lists `dir` (`""` means the current folder) once.
    fn read(dir: &Path, leaving: &HashSet<PathBuf>) -> Self {
        let Some(names) = crate::sidecar_owner::list(dir) else { return Self::default() };
        let leaving = leaving.iter().filter(|l| l.parent() == Some(dir)).filter_map(|l| l.file_name()).map(|n| n.to_string_lossy().into_owned());
        Self::of(names, leaving.collect())
    }

    /// The table for a folder listed as `names`, the photo files named `leaving` going.
    fn of(names: Vec<String>, leaving: Vec<String>) -> Self {
        let exact: HashSet<&str> = names.iter().map(String::as_str).collect();
        let mut folded: HashMap<String, Vec<&str>> = HashMap::new();
        for n in &names {
            folded.entry(crate::sidecar_owner::fold(n)).or_default().push(n);
        }
        // the listed entries the leaving files are (a catalog path may spell one in another case or Unicode form)
        let gone: HashSet<&str> = leaving
            .iter()
            .flat_map(|n| match exact.get(n.as_str()) {
                Some(listed) => vec![*listed],
                None => folded.get(&crate::sidecar_owner::fold(n)).cloned().unwrap_or_default(),
            })
            .collect();
        let mut staying = HashMap::new();
        for n in names.iter().filter(|n| !gone.contains(n.as_str())) {
            if let Some(stem) = crate::sidecar_owner::stem_key(n) {
                let count: &mut usize = staying.entry(stem).or_default();
                *count = count.saturating_add(1);
            }
        }
        Self { names: Some(names), staying }
    }

    /// A photo file of the folder that is not leaving has `original`'s stem. A folder that couldn't be listed counts
    /// as shared: the sidecar stays.
    fn stem_shared(&self, original: &str) -> bool {
        self.names.is_none() || self.staying.contains_key(&crate::sidecar_owner::folded_stem(original))
    }

    /// The XMP sidecars of `original` (a file of this folder) that go with it: `<file>.xmp`
    /// always, `<stem>.xmp` only when no photo file of the folder (besides the ones leaving)
    /// shares its stem. Only listed files are named.
    fn sidecars_of(&self, original: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let (Some(name), Some(dir), Some(names)) = (original.file_name(), original.parent(), &self.names) else {
            return (Vec::new(), Vec::new());
        };
        let name = name.to_string_lossy();
        let (whole, stem) = sidecar_names(&name, names);
        let whole = whole.into_iter().map(|n| dir.join(n)).collect();
        if self.stem_shared(&name) {
            return (whole, Vec::new());
        }
        (whole, stem.into_iter().map(|n| dir.join(n)).collect())
    }
}

/// The folders of one Delete from Disk, each listed at most once (see [`FolderIndex`]).
pub(crate) struct Folders {
    leaving: HashSet<PathBuf>,
    indexes: HashMap<PathBuf, FolderIndex>,
}

impl Folders {
    /// `leaving`: the originals going to the trash (their stems don't count as shared).
    pub(crate) fn new(leaving: HashSet<PathBuf>) -> Self {
        Self { leaving, indexes: HashMap::new() }
    }

    /// The XMP sidecars that go with `original`, from its folder's listing (read on first use).
    #[cfg(test)]
    pub(crate) fn sidecars_of(&mut self, original: &Path) -> Vec<PathBuf> {
        let (mut whole, stem) = self.split_sidecars_of(original);
        whole.extend(stem);
        whole
    }

    /// [`Folders::sidecars_of`], split: `<file>.xmp` (only this photo's), and `<stem>.xmp`, which
    /// may also belong to other originals leaving with it ([`Folders::stem_partners`]).
    pub(crate) fn split_sidecars_of(&mut self, original: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let Some(dir) = original.parent() else { return (Vec::new(), Vec::new()) };
        if !self.indexes.contains_key(dir) {
            self.indexes.insert(dir.to_path_buf(), FolderIndex::read(dir, &self.leaving));
        }
        self.indexes.get(dir).map(|i| i.sidecars_of(original)).unwrap_or_default()
    }

    /// The photo files leaving from `sidecar`'s folder whose stem is the stem sidecar's:
    /// `IMG_1.CR3` and `IMG_1.JPG` for `IMG_1.xmp`.
    fn stem_partners(&self, sidecar: &Path) -> Vec<&PathBuf> {
        let (Some(dir), Some(name)) = (sidecar.parent(), sidecar.file_name()) else { return Vec::new() };
        let stem = crate::sidecar_owner::folded_stem(&name.to_string_lossy());
        self.leaving
            .iter()
            .filter(|l| l.parent() == Some(dir) && l.file_name().is_some_and(|n| crate::sidecar_owner::folded_stem(&n.to_string_lossy()) == stem))
            .collect()
    }

    /// How many folders were listed so far.
    #[cfg(test)]
    pub(crate) fn listings(&self) -> usize {
        self.indexes.len()
    }
}

/// The entries of `names` (one folder's file names, as listed) that are `original`'s sidecars, by the rule of
/// [`crate::sidecar_owner`]: `<original>.xmp` and `<stem>.xmp` compared without case, unless the spelling is exactly
/// another listed file's (on a case-sensitive volume `img_1.jpg.xmp` is `img_1.jpg`'s, not `IMG_1.JPG`'s). Whether a
/// stem one goes is decided by the caller (every file sharing its stem must be leaving).
fn sidecar_names<'a>(original: &str, names: &'a [String]) -> (Vec<&'a str>, Vec<&'a str>) {
    let (mut w, mut st) = (Vec::new(), Vec::new());
    for (n, stem) in crate::sidecar_owner::sidecars_of(original, names, true) {
        if stem { st.push(n) } else { w.push(n) }
    }
    (w, st)
}

/// What [`prepare`] works out on the session thread: the files to trash, their folders' listings
/// and the trash to use. [`trash_files`] needs nothing else, so it can run on a worker.
pub struct Job {
    plan: Plan,
    folders: Folders,
    trash: TrashFn,
}

impl Job {
    /// How many photo files go to the trash: originals and companion JPEGs.
    pub fn files(&self) -> usize {
        photo_files(&self.plan)
    }
}

/// What [`trash_files`] did, for [`finish`] to apply to the library.
#[derive(Debug, Default)]
pub struct Outcome {
    plan: Plan,
    remove: Vec<PhotoId>,
    trashed: Vec<String>,
    /// Originals that did not go: their photos stay in the library.
    failed: Vec<(String, String)>,
    /// Sidecars and companion JPEGs of photos that did go which are still on disk.
    left: Vec<(String, String)>,
    /// Files left because a staying photo uses them too.
    shared: BTreeSet<String>,
    /// Companion JPEGs left because they are not beside their raw file under its name.
    stray: BTreeSet<String>,
    cancelled: usize,
}

/// How many photo files `plan` sends to the trash (a companion two raws name counts once).
fn photo_files(plan: &Plan) -> usize {
    let companions: HashSet<&PathBuf> = plan.groups.iter().flat_map(|g| &g.companions).collect();
    plan.groups.len().saturating_add(companions.len())
}

/// Which file is at `path` itself (`None`: nothing there; a link is its own file): for telling afterwards whether it is
/// still there, and for not sending one file twice. On Unix a file renamed in place keeps its answer and a new file put
/// at the path does not. Where the platform can't say (not Unix), it is the path without case and the file's size and
/// modified time (to the second), which a same-sized file written within that second would also give.
/// Whether two paths lead to one file is [`look`]'s and [`Named`]'s to say.
fn file_identity(path: &Path) -> Option<(u64, u64, String)> {
    let m = std::fs::symlink_metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((m.dev(), m.ino(), String::new()))
    }
    #[cfg(not(unix))]
    {
        let modified = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
        Some((m.len(), modified, path.to_string_lossy().to_lowercase()))
    }
}

/// Whether files are being moved to the trash, maybe on a worker.
pub(crate) fn running(s: &Session) -> bool {
    s.activity.list().iter().any(|t| t.kind == KIND)
}

/// `photo.deleteFromDisk`'s checks and plan, on the session thread (nothing is moved yet).
pub fn prepare(s: &mut Session, p: &Value) -> Result<Job> {
    if p.get("confirm").and_then(Value::as_bool) != Some(true) {
        return Err(crate::cmd::bad("photo.deleteFromDisk", "moves the photos' files to the system trash: pass confirm: true to go ahead"));
    }
    let Some(trash) = s.trash.clone() else {
        return Err(EngineError::Other("Delete from Disk isn't available here: this build can't move files to the system trash".into()));
    };
    // one at a time, whichever way it was asked for (the app's background run, `wait: true`, the CLI): a second plan
    // made while the first is moving files would count the first's files as missing
    if running(s) {
        return Err(EngineError::Other(STILL_RUNNING.into()));
    }
    let targets = s.targets(p)?;
    if targets.is_empty() {
        return Err(crate::cmd::bad("photo.deleteFromDisk", "no photos to delete"));
    }
    // a background sidecar write still queued could re-create `<file>.xmp` beside a file now in the trash: they are
    // made first, and a write stuck on a share that stopped answering refuses the delete before anything goes
    // (issue #1588, entry 8)
    s.settle_sidecar_writes()?;
    // the same for metadata being written into one of the files (and none is written while the files go: `running`)
    s.settle_embedded_write()?;
    // (the command is refused while a backup is built; the app's background run comes here without the command)
    if s.backup_running() {
        return Err(EngineError::Other("a backup of the catalog is being made; delete from disk when it is finished".into()));
    }
    let plan = plan(&s.catalog, &targets);
    let folders = Folders::new(originals(&plan));
    Ok(Job { plan, folders, trash })
}

/// Moves the job's files to the trash, [`TRASH_BATCH`] at a time, reporting to `task` (progress,
/// the file being moved, cancel between batches). Touches no session state, so the app runs it on
/// a worker (issue #1588, entry 8: on the UI thread a large delete froze the window).
pub fn trash_files(job: Job, task: &crate::activity::TaskHandle) -> Outcome {
    let record = std::sync::Mutex::new(Outcome::default());
    trash_files_into(job, task, &record);
    record.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// [`trash_files`], writing each file's outcome into `record` as soon as it is known, so a worker
/// that dies part way leaves a record of what went to the trash: [`finish`] takes those photos out
/// of the library and leaves the rest (the app's `died` step).
pub fn trash_files_into(job: Job, task: &crate::activity::TaskHandle, record: &std::sync::Mutex<Outcome>) {
    let Job { plan, mut folders, trash } = job;
    let shown = |path: &Path| path.to_string_lossy().to_string();
    // held for the whole run: nobody else reads it until the worker is done or dead, and a panic
    // leaves it poisoned with every outcome recorded so far
    let mut out = record.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    out.plan = plan.clone();
    let total = u64::try_from(plan.groups.len()).unwrap_or(u64::MAX);
    // the originals that went to the trash, and the stem sidecars (`IMG_1.xmp`) to send after them
    let (mut gone, mut shared_stem) = (HashSet::<PathBuf>::new(), BTreeSet::<PathBuf>::new());
    // how many groups still hold each companion back
    let mut holds: HashMap<PathBuf, usize> = HashMap::new();
    for c in plan.groups.iter().flat_map(|g| &g.companions) {
        let n = holds.entry(c.clone()).or_default();
        *n = n.saturating_add(1);
    }
    let mut staying = StayingFiles { paths: &plan.staying, seen: HashMap::new() };
    // leaving companions found to be a staying photo's file too
    let mut elsewhere = HashSet::<PathBuf>::new();
    let unsure = "can't tell whether another photo also uses this file; check that the other photos' files can be read and try again";
    let there = |path: &Path| !matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
    let mut done = 0usize;
    for batch in plan.groups.chunks(TRASH_BATCH) {
        if task.is_cancelled() {
            out.cancelled = out.cancelled.saturating_add(batch.len());
            continue;
        }
        task.progress(u64::try_from(done).unwrap_or(u64::MAX), total);
        done = done.saturating_add(batch.len());
        if let Some(name) = batch.first().and_then(|g| g.original.file_name()) {
            task.detail(&name.to_string_lossy());
        }
        let mut ready = Vec::new();
        for g in batch {
            // never remove a photo whose file is still somewhere: an unplugged disk, a folder
            match std::fs::symlink_metadata(&g.original) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    out.failed.push((shown(&g.original), "the file isn't there (is its disk connected?)".into()));
                    continue;
                }
                Err(e) => {
                    out.failed.push((shown(&g.original), e.to_string()));
                    continue;
                }
                Ok(m) if m.is_dir() => {
                    out.failed.push((shown(&g.original), "this is a folder, not a photo's file".into()));
                    continue;
                }
                // the trash would take the link and leave the file it points at
                Ok(m) if m.file_type().is_symlink() => {
                    out.failed.push((shown(&g.original), "this is a link to a file elsewhere, which would stay on disk".into()));
                    continue;
                }
                Ok(_) => {}
            }
            // a staying photo's path leads to this very file (through a linked folder or a link, say): only the
            // record goes; when that can't be told, both stay
            match staying.shares(&g.original) {
                Shared::Yes => {
                    out.shared.insert(shown(&g.original));
                    out.remove.extend(g.photos.iter().copied());
                    continue;
                }
                Shared::Unknown => {
                    out.failed.push((shown(&g.original), unsure.into()));
                    continue;
                }
                Shared::No => {}
            }
            // its companions are asked about before any file of the photo goes, so in doubt the whole photo stays
            // and can be deleted again
            let mut doubt = None;
            for c in g.companions.iter().filter(|c| std::fs::symlink_metadata(c).is_ok_and(|m| m.is_file())) {
                match staying.shares(c) {
                    Shared::Yes => {
                        elsewhere.insert(c.clone());
                    }
                    Shared::Unknown => doubt = Some(c),
                    Shared::No => {}
                }
            }
            if let Some(c) = doubt {
                out.failed.push((shown(c), unsure.into()));
                continue;
            }
            // from the folder's listing, read before its first file goes (see `FolderIndex`)
            let (sidecars, stem) = folders.split_sidecars_of(&g.original);
            ready.push((g, sidecars, stem));
        }
        let originals: Vec<PathBuf> = ready.iter().map(|(g, _, _)| g.original.clone()).collect();
        let (mut sidecars, mut companions) = (Vec::new(), Vec::new());
        for ((g, own, stem), r) in ready.into_iter().zip(trash_each(&trash, &originals)) {
            if let Err(e) = r {
                out.failed.push((shown(&g.original), e));
                continue;
            }
            out.trashed.push(shown(&g.original));
            gone.insert(g.original.clone());
            // (said only of a JPEG that is there)
            out.shared.extend(g.used.iter().filter(|c| there(c)).map(|c| shown(c)));
            out.stray.extend(g.stray.iter().filter(|c| there(c)).map(|c| shown(c)));
            out.remove.extend(g.photos.iter().copied());
            // a stem sidecar may be another leaving photo's too: decided once every original's outcome is known
            shared_stem.extend(stem);
            sidecars.extend(own);
            // a companion goes with the last group naming it
            for c in &g.companions {
                if let Some(n) = holds.get_mut(c) {
                    *n = n.saturating_sub(1);
                    if *n == 0 {
                        companions.push(c.clone());
                    }
                }
            }
        }
        companions.retain(|c| match std::fs::symlink_metadata(c) {
            // as for an original: it stays, and so does its stem's sidecar
            Ok(m) if m.is_file() && elsewhere.contains(c) => {
                out.shared.insert(shown(c));
                false
            }
            Ok(m) if m.is_file() => {
                let (own, stem) = folders.split_sidecars_of(c);
                sidecars.extend(own);
                shared_stem.extend(stem);
                true
            }
            Ok(_) => {
                out.left.push((shown(c), "the companion is a link or a folder, not a photo's file".into()));
                false
            }
            // nothing there to move: it holds no sidecar back
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                gone.insert(c.clone());
                false
            }
            Err(e) => {
                out.left.push((shown(c), e.to_string()));
                false
            }
        });
        // (on a case-insensitive disk `a.xmp` and `a.XMP` are one file: sent once)
        let mut seen = HashSet::new();
        sidecars.retain(|sc| sc.is_file() && seen.insert(file_identity(sc)));
        // companions and sidecars in one call
        let of_companions = companions.len();
        companions.append(&mut sidecars);
        for (i, (path, r)) in companions.iter().zip(trash_each(&trash, &companions)).enumerate() {
            match r {
                Ok(()) => {
                    out.trashed.push(shown(path));
                    if i < of_companions {
                        gone.insert(path.clone());
                    }
                }
                Err(e) => out.left.push((shown(path), e)),
            }
        }
    }
    // Issue #1588 (entry 6): `IMG_1.xmp` is shared by `IMG_1.CR3` and `IMG_1.JPG`. It goes only when
    // every original sharing its stem went: when the JPEG's trash failed or was cancelled, the JPEG stays
    // in the library and on disk, and keeps its sidecar.
    let stems: Vec<PathBuf> =
        shared_stem.into_iter().filter(|sc| folders.stem_partners(sc).iter().all(|p| gone.contains(*p)) && sc.is_file()).collect();
    for (sc, r) in stems.iter().zip(trash_each(&trash, &stems)) {
        match r {
            Ok(()) => out.trashed.push(shown(sc)),
            Err(e) => out.left.push((shown(sc), e)),
        }
    }
    if done > 0 {
        task.progress(u64::try_from(done).unwrap_or(u64::MAX), total);
    }
}

/// Takes the photos whose files went out of the library (one undo step) and reports. Photos
/// already gone from the library meanwhile (the delete ran in the background) are left out.
pub fn finish(s: &mut Session, out: Outcome) -> Result<Value> {
    let Outcome { plan, mut remove, trashed, mut failed, left, mut shared, mut stray, cancelled } = out;
    // virtual copies made of a photo while its file was going to the trash go with it
    let listed: HashSet<PhotoId> = remove.iter().copied().collect();
    let went: HashSet<PhotoId> = plan.groups.iter().flat_map(|g| &g.photos).copied().filter(|id| listed.contains(id)).collect();
    let made_meanwhile: Vec<PhotoId> =
        s.catalog.photos().filter(|p| !listed.contains(&p.id) && p.copy_of.is_some_and(|m| went.contains(&m))).map(|p| p.id).collect();
    remove.extend(made_meanwhile);
    // a virtual copy never had a file of its own: removing one leaves the file, with nothing to tell
    let mut under_copies = BTreeSet::new();
    for (id, path) in &plan.keep_file {
        remove.push(*id);
        let copy = s.catalog.photo(*id).is_some_and(|p| p.copy_of.is_some());
        let list = if copy { &mut under_copies } else { &mut shared };
        list.insert(path.clone());
    }
    for id in &plan.no_file {
        let name = s.catalog.photo(*id).map(|p| p.file_name.clone()).unwrap_or_default();
        failed.push((name, "not a file on disk".into()));
    }
    remove.retain(|id| s.catalog.photo(*id).is_some());
    if remove.is_empty() {
        let why = if cancelled > 0 {
            "cancelled".to_string()
        } else {
            failed.first().map(|(path, e)| format!("{path}: {e}")).unwrap_or_else(|| "no photos to delete".into())
        };
        return Err(EngineError::Other(format!("Nothing was moved to the system trash. {why}")));
    }
    // (a JPEG left beside one raw may have gone as another's)
    let went: HashSet<&String> = trashed.iter().collect();
    // the browse records of the companions that went have no file now; asked again, as one may have been changed
    // while the files were going
    let fileless: Vec<PhotoId> = plan.browsed.iter().filter(|(_, c)| went.contains(&c.to_string_lossy().to_string())).map(|(id, _)| *id).collect();
    let forget = s.catalog.forgettable_local(&fileless);
    let op = s.catalog.delete_photos_permanently_ops(&[remove.as_slice(), &forget].concat());
    // the files are gone: a sidecar write stuck on a share must not leave their photos behind
    s.commit_files_gone("Delete from Disk", op)?;
    stray.retain(|c| !went.contains(c));
    let mut message = Vec::new();
    // some files went and some didn't: say so, as the photos whose file stayed are still in the library (issue #1588)
    if let Some((path, why)) = failed.first() {
        message
            .push(format!("{} of the files could not be moved to the system trash; their photos stay in the library. {path}: {why}", failed.len()));
    }
    if let Some((path, why)) = left.first() {
        message.push(format!(
            "{} sidecar or companion files of deleted photos could not be moved to the system trash and are still on disk. {path}: {why}",
            left.len()
        ));
    }
    // files left on disk are said to be, not only listed
    if let Some(path) = shared.first() {
        message.push(format!("{} files that another photo also uses were left on disk; the deleted photos left the library. {path}", shared.len()));
    }
    if let Some(path) = stray.first() {
        message.push(format!(
            "{} companion JPEG files that are not beside their raw file under its name were left on disk; the deleted photos left the library. {path}",
            stray.len()
        ));
    }
    shared.append(&mut stray);
    shared.append(&mut under_copies);
    let kept: Vec<String> = shared.into_iter().collect();
    failed.extend(left);
    let mut out = json!({"deleted": remove.len(), "trashed": trashed, "kept": kept, "failed": failed, "cancelled": cancelled});
    if !message.is_empty() {
        out["message"] = json!(message.join(" "));
    }
    Ok(out)
}

/// `photo.deleteFromDisk` in place: move the targets' files to the trash and take the photos out of
/// the library (one undo step). See the module docs. The app runs the same three steps with the
/// trashing on a worker.
pub(crate) fn delete_from_disk(s: &mut Session, p: &Value) -> Result<Value> {
    let job = prepare(s, p)?;
    let task = s.activity.start(KIND, "Deleting from disk", crate::activity::Cancel::Yes);
    let out = trash_files(job, &task.handle());
    drop(task);
    finish(s, out)
}

/// The photos among `targets` (with their virtual copies) whose file Delete from Disk would move
/// to the trash, and how many photo files that is (originals and companion JPEGs; sidecars are not
/// counted): what the confirmation shows. Works from the catalog, looking at the disk only where one
/// path is spelled two ways, so it stays quick for thousands of photos.
pub fn preview(cat: &Catalog, targets: &[PhotoId]) -> (usize, usize) {
    let plan = plan(cat, targets);
    let photos = plan.groups.iter().map(|g| g.photos.len()).sum::<usize>() + plan.keep_file.len();
    (photos, photo_files(&plan))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A trash that moves one file at a time, as `f` says: it refuses any call naming more than one
    /// file, so Delete from Disk falls back to one call per file (see `trash_each`) and `f` sees
    /// each file on its own.
    fn each(f: impl Fn(&Path) -> std::result::Result<(), String> + Send + Sync + 'static) -> TrashFn {
        Arc::new(move |paths: &[PathBuf]| match paths {
            [one] => f(one),
            _ => Err("one file at a time (test)".into()),
        })
    }

    fn add_test_photo(s: &mut Session, path: &Path) -> PhotoId {
        let id = s.catalog.alloc_photo_id();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let op = lcc_catalog::Op::AddPhoto {
            photo: Box::new(lcc_catalog::Photo::new(
                id,
                lcc_catalog::Source::File { path: path.to_string_lossy().to_string() },
                &name,
                "JPEG",
                100,
                100,
                "2026-01-01",
            )),
        };
        s.commit("Add test photo", op).unwrap();
        id
    }

    fn add_virtual_copy(s: &mut Session, master_id: PhotoId) -> PhotoId {
        let copy_id = s.catalog.alloc_photo_id();
        let master = s.catalog.photo(master_id).unwrap();
        let mut copy = (**master).clone();
        copy.id = copy_id;
        copy.copy_of = Some(master_id);
        copy.copy_name = Some("Copy 1".into());
        let op = lcc_catalog::Op::AddPhoto { photo: Box::new(copy) };
        s.commit("Add copy", op).unwrap();
        copy_id
    }

    struct TempDir {
        path: PathBuf,
    }
    impl TempDir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("lcc-test-delete-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn plan_single_file_and_preview() {
        let tmp = TempDir::new("single");
        let file = tmp.path.join("img.jpg");
        std::fs::write(&file, b"test").unwrap();

        let mut s = Session::new();
        let id = add_test_photo(&mut s, &file);

        let p = plan(&s.catalog, &[id]);
        assert_eq!(p.groups.len(), 1);
        assert_eq!(p.groups[0].photos, vec![id]);
        assert_eq!(p.groups[0].original, file);
        assert!(Folders::new(originals(&p)).sidecars_of(&file).is_empty());
        assert!(p.keep_file.is_empty());
        assert!(p.no_file.is_empty());

        assert_eq!(preview(&s.catalog, &[id]), (1, 1));
    }

    #[test]
    fn plan_sidecars_shared_stem() {
        let tmp = TempDir::new("sidecars");
        let cr3 = tmp.path.join("test.cr3");
        let cr3_xmp = tmp.path.join("test.cr3.xmp");
        let stem_xmp = tmp.path.join("test.xmp");
        let jpg = tmp.path.join("test.jpg");

        std::fs::write(&cr3, b"raw").unwrap();
        std::fs::write(&cr3_xmp, b"xmp").unwrap();
        std::fs::write(&stem_xmp, b"xmp").unwrap();

        let mut s = Session::new();
        let id_cr3 = add_test_photo(&mut s, &cr3);

        // Alone without test.jpg: both test.cr3.xmp and test.xmp are sidecars
        let p = plan(&s.catalog, &[id_cr3]);
        assert_eq!(Folders::new(originals(&p)).sidecars_of(&cr3).len(), 2);

        // Now add test.jpg on disk and in catalog
        std::fs::write(&jpg, b"jpeg").unwrap();
        let id_jpg = add_test_photo(&mut s, &jpg);

        // Only deleting CR3: test.xmp is shared with test.jpg, so only test.cr3.xmp goes
        let p_cr3_only = plan(&s.catalog, &[id_cr3]);
        assert_eq!(Folders::new(originals(&p_cr3_only)).sidecars_of(&cr3), vec![cr3_xmp.clone()]);

        // Deleting both CR3 and JPG: test.xmp is included because all owners leave
        let p_both = plan(&s.catalog, &[id_cr3, id_jpg]);
        let mut folders = Folders::new(originals(&p_both));
        let all_sidecars: Vec<PathBuf> = p_both.groups.iter().flat_map(|g| folders.sidecars_of(&g.original)).collect();
        assert_eq!(folders.listings(), 1);
        assert!(all_sidecars.contains(&cr3_xmp));
        assert!(all_sidecars.contains(&stem_xmp));
    }

    /// Issue #159: a case-insensitive volume lists one sidecar once (probing `.xmp`, `.XMP`,
    /// `.Xmp` found it three times); a case-sensitive folder holding two spellings lists both.
    #[test]
    fn sidecar_names_follow_the_listing() {
        let one = vec!["test.cr3".to_string(), "test.cr3.XMP".to_string(), "Test.xmp".to_string(), "other.xmp".to_string()];
        assert_eq!(sidecar_names("test.cr3", &one), (vec!["test.cr3.XMP"], vec!["Test.xmp"]));
        let two = vec!["a.jpg".to_string(), "a.jpg.xmp".to_string(), "a.jpg.XMP".to_string()];
        assert_eq!(sidecar_names("a.jpg", &two).0.len(), 2);
        // an original that is itself an .xmp is never its own sidecar
        assert_eq!(sidecar_names("x.xmp", &["x.xmp".to_string()]), (vec![], vec![]));
    }

    #[test]
    fn sidecars_listed_once_on_disk() {
        let tmp = TempDir::new("once");
        let raw = tmp.path.join("img.cr3");
        std::fs::write(&raw, b"raw").unwrap();
        std::fs::write(tmp.path.join("img.cr3.xmp"), b"x").unwrap();
        assert_eq!(Folders::new(HashSet::new()).sidecars_of(&raw), vec![tmp.path.join("img.cr3.xmp")]);
    }

    #[test]
    fn plan_virtual_copies() {
        let tmp = TempDir::new("vc");
        let file = tmp.path.join("img.jpg");
        std::fs::write(&file, b"test").unwrap();

        let mut s = Session::new();
        let master = add_test_photo(&mut s, &file);
        let copy = add_virtual_copy(&mut s, master);

        // Deleting master deletes both, groups 1 file
        let p_master = plan(&s.catalog, &[master]);
        assert_eq!(p_master.groups.len(), 1);
        assert_eq!(p_master.groups[0].photos.len(), 2);
        assert_eq!(preview(&s.catalog, &[master]), (2, 1));

        // Deleting copy alone leaves file on disk
        let p_copy = plan(&s.catalog, &[copy]);
        assert_eq!(p_copy.groups.len(), 0);
        assert_eq!(p_copy.keep_file, vec![(copy, file.to_string_lossy().to_string())]);
        assert_eq!(preview(&s.catalog, &[copy]), (1, 0));
    }

    #[test]
    fn delete_from_disk_command_trashes_and_undo_restores() {
        let tmp = TempDir::new("cmd");
        let file = tmp.path.join("photo.jpg");
        let xmp = tmp.path.join("photo.jpg.xmp");
        std::fs::write(&file, b"photo").unwrap();
        std::fs::write(&xmp, b"xmp").unwrap();

        let mut s = Session::new();
        let trashed = Arc::new(Mutex::new(Vec::new()));
        let t_clone = trashed.clone();
        s.trash = Some(each(move |p: &Path| {
            t_clone.lock().unwrap().push(p.to_path_buf());
            Ok(())
        }));

        let id = add_test_photo(&mut s, &file);
        s.selection = crate::Selection::single(id);

        let r = s.execute("photo.deleteFromDisk", &json!({"ids": [id.0], "confirm": true})).unwrap();
        assert_eq!(r["deleted"], 1);

        let trashed_paths = trashed.lock().unwrap().clone();
        assert!(trashed_paths.contains(&file));
        assert!(trashed_paths.contains(&xmp));
        assert!(s.catalog.photo(id).is_none(), "photo permanently removed from catalog");

        // Undo brings catalog record back
        s.execute("edit.undo", &json!({})).unwrap();
        assert!(s.catalog.photo(id).is_some(), "undo restored catalog record");
    }

    #[test]
    fn delete_from_disk_virtual_copy_keeps_file() {
        let tmp = TempDir::new("vc-del");
        let file = tmp.path.join("photo.jpg");
        std::fs::write(&file, b"photo").unwrap();

        let mut s = Session::new();
        let trashed = Arc::new(Mutex::new(Vec::new()));
        let t_clone = trashed.clone();
        s.trash = Some(each(move |p: &Path| {
            t_clone.lock().unwrap().push(p.to_path_buf());
            Ok(())
        }));

        let master = add_test_photo(&mut s, &file);
        let copy = add_virtual_copy(&mut s, master);
        s.selection = crate::Selection::single(copy);

        let r = s.execute("photo.deleteFromDisk", &json!({"ids": [copy.0], "confirm": true})).unwrap();
        assert_eq!(r["deleted"], 1);
        assert!(trashed.lock().unwrap().is_empty(), "file was NOT trashed");
        // a virtual copy never had a file of its own: nothing to say about the one left
        assert!(r.get("message").is_none(), "{r}");
        assert!(s.catalog.photo(copy).is_none(), "copy was removed");
        assert!(s.catalog.photo(master).is_some(), "master remains");
    }

    #[test]
    fn delete_from_disk_missing_file_or_no_trash_fails_safely() {
        let mut s = Session::new();
        let id = s.catalog.alloc_photo_id();
        let op = lcc_catalog::Op::AddPhoto {
            photo: Box::new(lcc_catalog::Photo::new(
                id,
                lcc_catalog::Source::File { path: "/nonexistent/photo.jpg".into() },
                "photo.jpg",
                "JPEG",
                100,
                100,
                "2026-01-01",
            )),
        };
        s.commit("Add photo", op).unwrap();
        s.selection = crate::Selection::single(id);

        // Without trash
        let err = s.execute("photo.deleteFromDisk", &json!({"ids": [id.0], "confirm": true})).unwrap_err();
        assert!(err.to_string().contains("Delete from Disk isn't available here"));

        // With trash, but file doesn't exist
        s.trash = Some(Arc::new(|_| Ok(())));
        let err = s.execute("photo.deleteFromDisk", &json!({"ids": [id.0], "confirm": true})).unwrap_err();
        assert!(err.to_string().contains("Nothing was moved"));
        assert!(s.catalog.photo(id).is_some(), "photo stayed in library");
    }

    /// CLI, MCP and the control channel can't move files to the trash without saying so.
    #[test]
    fn delete_from_disk_requires_confirm() {
        let tmp = TempDir::new("confirm");
        let file = tmp.path.join("photo.jpg");
        std::fs::write(&file, b"photo").unwrap();
        let mut s = Session::new();
        let trashed = Arc::new(Mutex::new(Vec::new()));
        let t_clone = trashed.clone();
        s.trash = Some(each(move |p: &Path| {
            t_clone.lock().unwrap().push(p.to_path_buf());
            Ok(())
        }));
        let id = add_test_photo(&mut s, &file);
        s.selection = crate::Selection::single(id);
        for p in [json!({"ids": [id.0]}), json!({"ids": [id.0], "confirm": false}), json!({"ids": [id.0], "confirm": "yes"})] {
            assert!(s.execute("photo.deleteFromDisk", &p).is_err(), "{p}");
        }
        assert!(trashed.lock().unwrap().is_empty(), "nothing trashed without confirm");
        assert!(s.catalog.photo(id).is_some());
    }

    /// The trashing shows in the activity stack while it runs and leaves no row behind.
    #[test]
    fn delete_from_disk_shows_in_the_activity_stack() {
        let tmp = TempDir::new("activity");
        let file = tmp.path.join("photo.jpg");
        std::fs::write(&file, b"photo").unwrap();
        let mut s = Session::new();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (activity, seen2) = (s.activity.clone(), seen.clone());
        s.trash = Some(each(move |_: &Path| {
            seen2.lock().unwrap().extend(activity.list().into_iter().map(|t| t.kind));
            Ok(())
        }));
        let id = add_test_photo(&mut s, &file);
        s.selection = crate::Selection::single(id);
        s.execute("photo.deleteFromDisk", &json!({"ids": [id.0], "confirm": true})).unwrap();
        assert!(seen.lock().unwrap().contains(&"deleteFromDisk"), "a row while trashing");
        assert!(s.activity.list().is_empty(), "no row afterwards");
    }

    /// Cancelling from the stack stops between batches: what was moved leaves the library, the rest stays.
    #[test]
    fn delete_from_disk_cancel_keeps_the_rest() {
        let tmp = TempDir::new("cancel");
        let mut s = Session::new();
        let ids: Vec<PhotoId> = (0..=TRASH_BATCH)
            .map(|i| {
                let f = tmp.path.join(format!("p{i:03}.jpg"));
                std::fs::write(&f, b"x").unwrap();
                add_test_photo(&mut s, &f)
            })
            .collect();
        let calls = Arc::new(Mutex::new(Vec::<usize>::new()));
        let (activity, c) = (s.activity.clone(), calls.clone());
        s.trash = Some(Arc::new(move |paths: &[PathBuf]| {
            c.lock().unwrap().push(paths.len());
            activity.cancel_all();
            Ok(())
        }));
        s.selection = crate::Selection::single(ids[0]);
        let all: Vec<u64> = ids.iter().map(|id| id.0).collect();
        let r = s.execute("photo.deleteFromDisk", &json!({"ids": all, "confirm": true})).unwrap();
        assert_eq!(calls.lock().unwrap().clone(), vec![TRASH_BATCH], "one call for the first batch, then the cancel");
        assert_eq!(r["deleted"], TRASH_BATCH);
        assert_eq!(r["cancelled"], 1);
        assert_eq!(ids.iter().filter(|id| s.catalog.photo(**id).is_some()).count(), 1);
    }

    /// A trash that really moves files (into `bin`), naming each call's size in `calls`, and stops
    /// at a path in `refuse` after moving the ones before it, as a Finder call may.
    fn moving_trash(bin: PathBuf, refuse: Vec<PathBuf>, calls: Arc<Mutex<Vec<usize>>>) -> TrashFn {
        Arc::new(move |paths: &[PathBuf]| {
            calls.lock().unwrap().push(paths.len());
            std::fs::create_dir_all(&bin).map_err(|e| e.to_string())?;
            for p in paths {
                if refuse.contains(p) {
                    return Err("the file is locked (test)".into());
                }
                std::fs::rename(p, bin.join(p.file_name().ok_or("no name")?)).map_err(|e| e.to_string())?;
            }
            Ok(())
        })
    }

    /// Each batch's originals go in one call and their sidecars in another: on macOS one Finder
    /// request and one trash sound, where one per file took 9 s for 36 photos.
    #[test]
    fn a_delete_moves_its_files_in_a_few_calls() {
        let tmp = TempDir::new("batched");
        let src = tmp.path.join("src");
        std::fs::create_dir_all(&src).unwrap();
        let mut s = Session::new();
        let ids: Vec<u64> = (0..36)
            .map(|i| {
                let f = src.join(format!("IMG_{i:02}.CR3"));
                std::fs::write(&f, b"x").unwrap();
                std::fs::write(src.join(format!("IMG_{i:02}.CR3.xmp")), b"x").unwrap();
                add_test_photo(&mut s, &f).0
            })
            .collect();
        let calls = Arc::new(Mutex::new(Vec::new()));
        s.trash = Some(moving_trash(tmp.path.join("bin"), Vec::new(), calls.clone()));
        s.selection = crate::Selection::single(PhotoId(ids[0]));
        let r = s.execute("photo.deleteFromDisk", &json!({"ids": ids, "confirm": true})).unwrap();
        assert_eq!(calls.lock().unwrap().clone(), vec![36, 36], "originals, then sidecars: {r}");
        assert_eq!(r["deleted"], 36);
        assert!(std::fs::read_dir(&src).unwrap().next().is_none());
    }

    /// A batch that fails part-way: what it moved counts as moved, the rest is tried one file at a
    /// time, and only the file that can't go keeps its photo.
    #[test]
    fn a_failed_batch_is_tried_one_file_at_a_time() {
        let tmp = TempDir::new("batch-fails");
        let mut s = Session::new();
        let files: Vec<PathBuf> = (0..5).map(|i| tmp.path.join(format!("p{i}.jpg"))).collect();
        let ids: Vec<PhotoId> = files
            .iter()
            .map(|f| {
                std::fs::write(f, b"x").unwrap();
                add_test_photo(&mut s, f)
            })
            .collect();
        let calls = Arc::new(Mutex::new(Vec::new()));
        s.trash = Some(moving_trash(tmp.path.join("bin"), vec![files[2].clone()], calls.clone()));
        s.selection = crate::Selection::single(ids[0]);
        let all: Vec<u64> = ids.iter().map(|id| id.0).collect();
        let r = s.execute("photo.deleteFromDisk", &json!({"ids": all, "confirm": true})).unwrap();
        // the batch moved p0 and p1, then stopped at p2; p2, p3 and p4 were tried on their own
        assert_eq!(calls.lock().unwrap().clone(), vec![5, 1, 1, 1], "{r}");
        assert_eq!(r["deleted"], 4, "{r}");
        assert_eq!(r["failed"].as_array().map(Vec::len), Some(1), "{r}");
        assert!(s.catalog.photo(ids[2]).is_some() && files[2].is_file());
        assert_eq!(ids.iter().filter(|id| s.catalog.photo(**id).is_some()).count(), 1);
    }

    /// The app trashes on a worker: a photo removed from the library meanwhile is left out when the
    /// result comes back, and the others still leave in one undo step.
    #[test]
    fn a_photo_removed_while_its_file_was_trashed_is_left_out() {
        let tmp = TempDir::new("removed-meanwhile");
        let (a, b) = (tmp.path.join("a.jpg"), tmp.path.join("b.jpg"));
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        let mut s = Session::new();
        let (ia, ib) = (add_test_photo(&mut s, &a), add_test_photo(&mut s, &b));
        s.trash = Some(moving_trash(tmp.path.join("bin"), Vec::new(), Arc::new(Mutex::new(Vec::new()))));
        let job = prepare(&mut s, &json!({"ids": [ia.0, ib.0], "confirm": true})).unwrap();
        assert_eq!(job.files(), 2);
        let task = s.activity.start(KIND, "Deleting from disk", crate::activity::Cancel::Yes);
        let out = trash_files(job, &task.handle());
        drop(task);
        let op = s.catalog.delete_photos_permanently_ops(&[ib]);
        s.commit("Remove from Catalog", op).unwrap();
        let r = finish(&mut s, out).unwrap();
        assert_eq!(r["deleted"], 1, "{r}");
        assert!(s.catalog.photo(ia).is_none());
    }

    /// `n` photos with files in `dir` (made here), the first one selected.
    fn photos_in(s: &mut Session, dir: &Path, n: usize) -> (Vec<PathBuf>, Vec<u64>) {
        std::fs::create_dir_all(dir).unwrap();
        let files: Vec<PathBuf> = (0..n).map(|i| dir.join(format!("p{i}.jpg"))).collect();
        let ids = files
            .iter()
            .map(|f| {
                std::fs::write(f, b"x").unwrap();
                add_test_photo(s, f).0
            })
            .collect::<Vec<_>>();
        s.selection = crate::Selection::single(PhotoId(ids[0]));
        (files, ids)
    }

    /// Review of #2454: a drive or share that drops during a batch makes the call fail and every
    /// file read as gone. Nothing went to the trash, so every photo stays in the library.
    #[test]
    fn files_gone_with_their_folder_after_a_failed_batch_keep_their_photos() {
        let tmp = TempDir::new("drive-dropped");
        let (src, away) = (tmp.path.join("drive"), tmp.path.join("unplugged"));
        let mut s = Session::new();
        let (_, ids) = photos_in(&mut s, &src, 3);
        let (from, to) = (src.clone(), away.clone());
        // the call fails with the folder gone (the drive was unplugged), and nothing in the trash
        s.trash = Some(Arc::new(move |_: &[PathBuf]| {
            if from.is_dir() {
                std::fs::rename(&from, &to).map_err(|e| e.to_string())?;
            }
            Err("the volume is gone (test)".into())
        }));
        let e = s.execute("photo.deleteFromDisk", &json!({"ids": ids, "confirm": true})).unwrap_err().to_string();
        assert!(e.contains("Nothing was moved") && e.contains("folder is gone"), "{e}");
        assert!(ids.iter().all(|id| s.catalog.photo(PhotoId(*id)).is_some()), "every photo stays");
        assert_eq!(std::fs::read_dir(&away).unwrap().count(), 3, "and every file is where the drive has it");
    }

    /// Review of #2454: after a failed batch, a file at one of its paths that isn't the one seen
    /// before the call (put there meanwhile) is never sent to the trash, and its photo stays.
    #[test]
    fn a_new_file_at_a_path_after_a_failed_batch_is_left_alone() {
        let tmp = TempDir::new("replaced-meanwhile");
        let mut s = Session::new();
        let (files, ids) = photos_in(&mut s, &tmp.path.join("src"), 2);
        let bin = tmp.path.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let (first, calls) = (files[0].clone(), Arc::new(Mutex::new(Vec::new())));
        let seen = calls.clone();
        s.trash = Some(Arc::new(move |paths: &[PathBuf]| {
            seen.lock().unwrap().push(paths.to_vec());
            if paths.len() > 1 {
                // the first file went, then another program wrote a new one at its path, and the call failed
                std::fs::rename(&first, bin.join("p0.jpg")).map_err(|e| e.to_string())?;
                std::fs::write(&first, b"someone else's").map_err(|e| e.to_string())?;
                return Err("interrupted (test)".into());
            }
            for p in paths {
                std::fs::rename(p, bin.join(p.file_name().ok_or("no name")?)).map_err(|e| e.to_string())?;
            }
            Ok(())
        }));
        let r = s.execute("photo.deleteFromDisk", &json!({"ids": ids, "confirm": true})).unwrap();
        assert_eq!(r["deleted"], 1, "only the second photo leaves: {r}");
        assert!(r["message"].as_str().is_some_and(|m| m.contains("another file is at this path")), "{r}");
        assert!(s.catalog.photo(PhotoId(ids[0])).is_some());
        assert_eq!(std::fs::read(&files[0]).unwrap(), b"someone else's", "the new file is untouched");
        assert_eq!(calls.lock().unwrap().iter().map(Vec::len).collect::<Vec<_>>(), vec![2, 1], "only p1 was sent again");
    }

    /// Review of #2454: one Delete from Disk at a time, however it was asked for: `wait: true` and
    /// the CLI are refused while the app's background run moves files.
    #[test]
    fn a_second_delete_is_refused_while_one_moves_files() {
        let tmp = TempDir::new("one-at-a-time");
        let mut s = Session::new();
        let (files, ids) = photos_in(&mut s, &tmp.path.join("src"), 1);
        s.trash = Some(moving_trash(tmp.path.join("bin"), Vec::new(), Arc::new(Mutex::new(Vec::new()))));
        let running = s.activity.start(KIND, "Deleting from disk", crate::activity::Cancel::Yes);
        let e = s.execute("photo.deleteFromDisk", &json!({"ids": ids, "confirm": true, "wait": true})).unwrap_err().to_string();
        assert!(e.contains(STILL_RUNNING), "{e}");
        assert!(files[0].is_file() && s.catalog.photo(PhotoId(ids[0])).is_some(), "nothing moved");
        drop(running);
        let r = s.execute("photo.deleteFromDisk", &json!({"ids": ids, "confirm": true})).unwrap();
        assert_eq!(r["deleted"], 1, "once the first is done: {r}");
    }

    /// Review of #2454: a worker that dies part way leaves a record of the batches it moved, and
    /// `finish` takes exactly those photos out of the library.
    #[test]
    fn a_worker_that_dies_part_way_records_what_went() {
        let tmp = TempDir::new("worker-dies");
        let mut s = Session::new();
        let (files, ids) = photos_in(&mut s, &tmp.path.join("src"), TRASH_BATCH + 1);
        let inner = moving_trash(tmp.path.join("bin"), Vec::new(), Arc::new(Mutex::new(Vec::new())));
        let calls = Arc::new(Mutex::new(0usize));
        let seen = calls.clone();
        // the first batch moves; the second call panics
        s.trash = Some(Arc::new(move |paths: &[PathBuf]| {
            let n = {
                let mut c = seen.lock().unwrap();
                *c += 1;
                *c
            };
            assert!(n < 2, "the trash panicked (test)");
            inner(paths)
        }));
        let job = prepare(&mut s, &json!({"ids": ids, "confirm": true})).unwrap();
        let task = s.activity.start(KIND, "Deleting from disk", crate::activity::Cancel::Yes);
        let handle = task.handle();
        let record = Arc::new(Mutex::new(Outcome::default()));
        let r2 = record.clone();
        let died = std::thread::spawn(move || trash_files_into(job, &handle, &r2)).join();
        assert!(died.is_err(), "the worker panicked");
        drop(task);
        let out = std::mem::take(&mut *record.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        let r = finish(&mut s, out).unwrap();
        assert_eq!(r["deleted"], TRASH_BATCH, "{r}");
        let left: Vec<u64> = ids.iter().copied().filter(|id| s.catalog.photo(PhotoId(*id)).is_some()).collect();
        assert_eq!(left.len(), 1, "the photo of the batch that never went stays");
        assert!(files.iter().filter(|f| f.is_file()).count() == 1);
    }

    /// Issue #692: 800 photos in one folder took half an hour, the folder being listed (and every
    /// entry stat-ed) again for each file. One Delete from Disk lists each folder once.
    #[test]
    fn delete_from_disk_lists_each_folder_once() {
        let tmp = TempDir::new("once-per-folder");
        let sub = tmp.path.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let mut s = Session::new();
        let mut ids = Vec::new();
        for i in 0..40 {
            let dir = if i % 2 == 0 { &tmp.path } else { &sub };
            let f = dir.join(format!("img_{i:03}.cr3"));
            std::fs::write(&f, b"raw").unwrap();
            std::fs::write(dir.join(format!("img_{i:03}.cr3.xmp")), b"x").unwrap();
            std::fs::write(dir.join(format!("img_{i:03}.xmp")), b"x").unwrap();
            ids.push(add_test_photo(&mut s, &f));
        }
        let plan = plan(&s.catalog, &ids);
        let mut folders = Folders::new(originals(&plan));
        let sidecars: Vec<PathBuf> = plan.groups.iter().flat_map(|g| folders.sidecars_of(&g.original)).collect();
        assert_eq!(folders.listings(), 2, "one listing per folder");
        assert_eq!(sidecars.len(), 80, "both sidecars of every file");

        let trashed = Arc::new(Mutex::new(0usize));
        let t = trashed.clone();
        s.trash = Some(each(move |p: &Path| {
            std::fs::remove_file(p).map_err(|e| e.to_string())?;
            *t.lock().unwrap() += 1;
            Ok(())
        }));
        s.selection = crate::Selection { ids: ids.clone(), active: ids.first().copied() };
        let r = s.execute("photo.deleteFromDisk", &json!({"ids": ids.iter().map(|i| i.0).collect::<Vec<_>>(), "confirm": true})).unwrap();
        assert_eq!(r["deleted"], 40);
        assert_eq!(*trashed.lock().unwrap(), 120, "40 originals and 80 sidecars");
        assert!(std::fs::read_dir(&sub).unwrap().next().is_none());
    }

    /// The listing answers the same way the file system did: one sidecar under two spellings
    /// on a case-insensitive volume, a stem shared with a file that stays or leaves, a listed
    /// original whose catalog path is spelled in another case, and a folder that can't be listed.
    #[test]
    fn folder_index_answers_like_the_file_system() {
        let tmp = TempDir::new("index");
        for n in ["IMG.CR3", "IMG.JPG", "IMG.xmp", "IMG.CR3.xmp", "alone.cr3", "alone.xmp", "pair.cr3", "pair.xmp"] {
            std::fs::write(tmp.path.join(n), b"x").unwrap();
        }
        std::fs::create_dir_all(tmp.path.join("pair")).unwrap();
        let cr3 = tmp.path.join("IMG.CR3");
        let jpg = tmp.path.join("IMG.JPG");

        // IMG.xmp may be the JPEG's too: it stays while the JPEG stays
        let mut only_cr3 = Folders::new(HashSet::from([cr3.clone()]));
        assert_eq!(only_cr3.sidecars_of(&cr3), vec![tmp.path.join("IMG.CR3.xmp")]);
        // and goes when both leave, named once
        let mut both = Folders::new(HashSet::from([cr3.clone(), jpg.clone()]));
        assert_eq!(both.sidecars_of(&cr3), vec![tmp.path.join("IMG.CR3.xmp"), tmp.path.join("IMG.xmp")]);
        assert_eq!(both.sidecars_of(&jpg), vec![tmp.path.join("IMG.xmp")]);
        assert_eq!(both.listings(), 1);
        // a catalog path spelled in another case still names the listed file, so it isn't
        // "another file with the stem", and the sidecar goes; this folder lists one spelling
        let respelled = tmp.path.join("img.cr3");
        let mut other_case = Folders::new(HashSet::from([respelled.clone(), tmp.path.join("img.jpg")]));
        let index = FolderIndex::read(&tmp.path, &other_case.leaving);
        assert!(!index.stem_shared("img.cr3"));
        assert_eq!(other_case.sidecars_of(&respelled).len(), 2);
        // a folder named like the stem is no photo and shares nothing
        let pair = tmp.path.join("pair.cr3");
        assert_eq!(Folders::new(HashSet::from([pair.clone()])).sidecars_of(&pair), vec![tmp.path.join("pair.xmp")]);
        // nothing else shares "alone"
        let alone = tmp.path.join("alone.cr3");
        assert_eq!(Folders::new(HashSet::from([alone.clone()])).sidecars_of(&alone), vec![tmp.path.join("alone.xmp")]);
        // an unlistable folder: no sidecar is named, nothing panics
        let missing = tmp.path.join("missing").join("x.cr3");
        assert!(Folders::new(HashSet::from([missing.clone()])).sidecars_of(&missing).is_empty());
        assert!(Folders::new(HashSet::new()).sidecars_of(Path::new("")).is_empty());
    }

    /// A case-sensitive folder listing both `IMG.JPG` and `img.jpg` holds two files: the one
    /// leaving doesn't free the stem sidecar the other may use.
    #[test]
    fn folder_index_tells_two_spellings_apart() {
        let names = |v: &[&str]| v.iter().map(|n| n.to_string()).collect::<Vec<String>>();
        let index = FolderIndex::of(names(&["IMG.JPG", "img.jpg", "img.xmp"]), names(&["IMG.JPG"]));
        assert!(index.stem_shared("IMG.JPG"));
        // a case-insensitive volume lists one spelling: the catalog's other spelling is that file
        let one = FolderIndex::of(names(&["IMG.JPG", "img.xmp"]), names(&["img.jpg"]));
        assert!(!one.stem_shared("img.jpg"));
        // a folder that couldn't be listed keeps every stem sidecar
        assert!(FolderIndex::default().stem_shared("img.jpg"));
    }

    /// A trash function that records what it moved and fails for the paths named `refuse` (a locked
    /// file, a trash that refuses it).
    fn recording_trash(s: &mut Session, refuse: &[PathBuf]) -> Arc<Mutex<Vec<PathBuf>>> {
        let trashed = Arc::new(Mutex::new(Vec::new()));
        let (t, refuse) = (trashed.clone(), refuse.to_vec());
        s.trash = Some(each(move |p: &Path| {
            if refuse.iter().any(|r| r == p) {
                return Err("the file is locked (test)".into());
            }
            t.lock().unwrap().push(p.to_path_buf());
            Ok(())
        }));
        trashed
    }

    /// Issue #1588 (entry 6): `IMG_1.CR3` and `IMG_1.JPG` share `IMG_1.xmp`. Both are deleted, but
    /// the JPEG can't go (locked): it stays in the library and on disk, and keeps its sidecar.
    #[test]
    fn a_shared_stem_sidecar_stays_when_its_other_photo_stays() {
        let tmp = TempDir::new("stem-stays");
        let (cr3, jpg, xmp) = (tmp.path.join("IMG_1.CR3"), tmp.path.join("IMG_1.JPG"), tmp.path.join("IMG_1.xmp"));
        for f in [&cr3, &jpg, &xmp] {
            std::fs::write(f, b"x").unwrap();
        }
        let mut s = Session::new();
        let (ic, ij) = (add_test_photo(&mut s, &cr3), add_test_photo(&mut s, &jpg));
        s.selection = crate::Selection::single(ic);
        let trashed = recording_trash(&mut s, std::slice::from_ref(&jpg));
        let r = s.execute("photo.deleteFromDisk", &json!({"ids": [ic.0, ij.0], "confirm": true})).unwrap();
        let gone = trashed.lock().unwrap().clone();
        assert_eq!(gone, vec![cr3.clone()], "{r}");
        assert!(s.catalog.photo(ic).is_none());
        assert!(s.catalog.photo(ij).is_some(), "the JPEG that couldn't go stays in the library");
        assert!(!r["trashed"].to_string().contains("IMG_1.xmp"), "{r}");

        // and when both go, so does their sidecar
        let mut s = Session::new();
        let (ic, ij) = (add_test_photo(&mut s, &cr3), add_test_photo(&mut s, &jpg));
        s.selection = crate::Selection::single(ic);
        let trashed = recording_trash(&mut s, &[]);
        s.execute("photo.deleteFromDisk", &json!({"ids": [ic.0, ij.0], "confirm": true})).unwrap();
        let gone = trashed.lock().unwrap().clone();
        assert!(gone.contains(&cr3) && gone.contains(&jpg) && gone.contains(&xmp), "{gone:?}");

        // a cancel before the JPEG keeps it with its sidecar too (the JPEG is in the second batch)
        let mut s = Session::new();
        let mut first: Vec<u64> = (1..TRASH_BATCH)
            .map(|i| {
                let f = tmp.path.join(format!("A_{i:03}.jpg"));
                std::fs::write(&f, b"x").unwrap();
                add_test_photo(&mut s, &f).0
            })
            .collect();
        let (ic, ij) = (add_test_photo(&mut s, &cr3), add_test_photo(&mut s, &jpg));
        first.extend([ic.0, ij.0]);
        s.selection = crate::Selection::single(ic);
        let trashed = Arc::new(Mutex::new(Vec::new()));
        let (t, activity) = (trashed.clone(), s.activity.clone());
        s.trash = Some(Arc::new(move |paths: &[PathBuf]| {
            activity.cancel_all();
            t.lock().unwrap().extend(paths.iter().cloned());
            Ok(())
        }));
        let r = s.execute("photo.deleteFromDisk", &json!({"ids": first, "confirm": true})).unwrap();
        assert_eq!(r["cancelled"], 1, "{r}");
        assert!(trashed.lock().unwrap().contains(&cr3) && !trashed.lock().unwrap().contains(&jpg));
        assert!(s.catalog.photo(ij).is_some());
        assert!(!trashed.lock().unwrap().contains(&xmp), "{:?}", trashed.lock().unwrap());
    }

    /// Issue #1588 (entry 10): a catalog path that names a folder never sends the folder to the
    /// trash, and the photo stays.
    #[test]
    fn a_folder_is_never_trashed_as_a_photo() {
        let tmp = TempDir::new("folder-guard");
        let folder = tmp.path.join("looks_like.jpg");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("inside.jpg"), b"x").unwrap();
        let mut s = Session::new();
        let id = add_test_photo(&mut s, &folder);
        s.selection = crate::Selection::single(id);
        let trashed = recording_trash(&mut s, &[]);
        let err = s.execute("photo.deleteFromDisk", &json!({"ids": [id.0], "confirm": true})).unwrap_err();
        assert!(err.to_string().contains("folder"), "{err}");
        assert!(trashed.lock().unwrap().is_empty());
        assert!(folder.join("inside.jpg").is_file());
        assert!(s.catalog.photo(id).is_some());
    }

    /// Issue #1588 (entry 10): a photo whose file couldn't be moved to the trash stays in the
    /// library; the others leave, and the report names the failure.
    #[test]
    fn a_photo_whose_file_failed_to_go_stays_in_the_library() {
        let tmp = TempDir::new("failed-stays");
        let (a, b) = (tmp.path.join("a.jpg"), tmp.path.join("b.jpg"));
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        let mut s = Session::new();
        let (ia, ib) = (add_test_photo(&mut s, &a), add_test_photo(&mut s, &b));
        s.selection = crate::Selection::single(ia);
        recording_trash(&mut s, std::slice::from_ref(&b));
        let r = s.execute("photo.deleteFromDisk", &json!({"ids": [ia.0, ib.0], "confirm": true})).unwrap();
        assert_eq!(r["deleted"], 1, "{r}");
        assert!(s.catalog.photo(ia).is_none());
        assert!(s.catalog.photo(ib).is_some(), "b's file is still on disk, so b stays");
        assert!(r["failed"].to_string().contains("b.jpg"), "{r}");
        assert!(r["message"].as_str().is_some_and(|m| m.starts_with("1 of the files") && m.contains("b.jpg")), "said so: {r}");
        // nothing went: an error, and nothing leaves
        let err = s.execute("photo.deleteFromDisk", &json!({"ids": [ib.0], "confirm": true})).unwrap_err();
        assert!(err.to_string().contains("Nothing was moved"), "{err}");
        assert!(s.catalog.photo(ib).is_some());
    }

    /// The companion is asked about on disk as an original is: a staying photo whose path leads to it through a
    /// linked folder keeps it, whether as its own file or as its companion.
    #[cfg(unix)]
    #[test]
    fn a_companion_a_staying_photo_reaches_through_a_link_is_kept() {
        for as_file in [true, false] {
            let tmp = TempDir::new(if as_file { "companion-link" } else { "companion-link-two" });
            let src = tmp.path.join("src");
            let [raw, jpg, xmp] = ["IMG_1.CR3", "IMG_1.JPG", "IMG_1.xmp"].map(|n| write(&src, n));
            std::os::unix::fs::symlink(&src, tmp.path.join("link")).unwrap();
            let mut s = session_with_trash(&tmp, Vec::new());
            let id = add_test_photo(&mut s, &raw);
            set_companion(&mut s, id, &jpg);
            let linked = tmp.path.join("link").join("IMG_1.JPG");
            if as_file {
                add_test_photo(&mut s, &linked);
            } else {
                let other = add_test_photo(&mut s, &write(&tmp.path.join("other"), "IMG_1.CR3"));
                set_companion(&mut s, other, &linked);
            }
            let r = delete(&mut s, &[id]);
            assert!(!raw.exists(), "{r}");
            assert!(jpg.exists(), "as_file {as_file}: {r}");
            assert!(xmp.exists(), "the stem sidecar stays with the JPEG: {r}");
            assert!(r["kept"].to_string().contains("IMG_1.JPG") && r["message"].as_str().is_some_and(|m| m.contains("another photo")), "{r}");
        }
    }

    /// A staying photo whose own path is a link to the file would be left with nothing: the file stays.
    #[cfg(unix)]
    #[test]
    fn a_file_a_staying_link_stands_for_is_kept() {
        let tmp = TempDir::new("staying-link");
        let real = write(&tmp.path.join("real"), "IMG_1.JPG");
        let link = tmp.path.join("links").join("IMG_1.JPG");
        std::fs::create_dir_all(tmp.path.join("links")).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let mut s = session_with_trash(&tmp, Vec::new());
        let id = add_test_photo(&mut s, &real);
        let staying = add_test_photo(&mut s, &link);
        let r = delete(&mut s, &[id]);
        assert!(real.exists() && s.catalog.photo(staying).is_some() && s.catalog.photo(id).is_none(), "{r}");
        assert!(r["message"].as_str().is_some_and(|m| m.contains("another photo")), "{r}");
    }

    /// The answer is three-valued, from what was seen: either the number or the resolved path makes one file; "no" only
    /// when the disk answered for both; everything else is "can't tell". Without numbers (Windows) paths decide.
    #[test]
    fn one_file_another_file_and_cannot_tell() {
        let file = |node: Option<u64>, path: Option<&str>| Seen::File { node: node.map(|n| (1, n)), canonical: path.map(PathBuf::from) };
        let named = |staying: &[Seen]| {
            let mut n = Named::default();
            staying.iter().for_each(|s| n.add(s.clone()));
            n
        };
        for numbered in [true, false] {
            let node = |n: u64| numbered.then_some(n);
            let one = named(&[file(node(1), Some("/a/x")), Seen::Nothing]);
            assert_eq!(one.shares(&file(node(1), Some("/a/x"))), Shared::Yes);
            assert_eq!(one.shares(&file(node(2), Some("/b/x"))), Shared::No);
            assert_eq!(one.shares(&Seen::Nothing), Shared::No);
            assert_eq!(one.shares(&Seen::Unknown), Shared::Unknown);
            assert_eq!(one.shares(&file(node(2), None)), Shared::Unknown);
            // a staying path the disk would not answer for: only a positive match is still an answer
            for doubt in [Seen::Unknown, file(node(3), None)] {
                let n = named(&[file(node(1), Some("/a/x")), doubt]);
                assert_eq!(n.shares(&file(node(1), Some("/a/x"))), Shared::Yes);
                assert_eq!(n.shares(&file(node(2), Some("/b/x"))), Shared::Unknown);
                assert_eq!(n.shares(&Seen::Nothing), Shared::No);
            }
            // nothing is at any staying path: nothing to share with
            let none = named(&[Seen::Nothing]);
            for leaving in [file(node(1), None), Seen::Unknown] {
                assert_eq!(none.shares(&leaving), Shared::No);
            }
        }
        // the number decides where the paths differ (a second name of one file), and the path where numbers differ
        let n = named(&[file(Some(1), Some("/a/x"))]);
        assert_eq!(n.shares(&file(Some(1), Some("/a/second"))), Shared::Yes);
        assert_eq!(n.shares(&file(Some(9), Some("/a/x"))), Shared::Yes);
    }

    /// Each staying file is looked at once and each leaving file once, however many share a name; and a pair goes
    /// although a pair of the same names stays in another folder.
    #[test]
    fn the_disk_is_asked_once_per_file() {
        for n in [1, 4] {
            let tmp = TempDir::new(&format!("looks-{n}"));
            let mut s = session_with_trash(&tmp, Vec::new());
            let mut pairs = Vec::new();
            // one leaving folder and `n` staying ones, all with the same two names
            for folder in 0..=n {
                let dir = tmp.path.join(format!("f{folder}"));
                let [raw, jpg] = ["IMG_1.CR3", "IMG_1.JPG"].map(|name| write(&dir, name));
                let id = add_test_photo(&mut s, &raw);
                set_companion(&mut s, id, &jpg);
                pairs.push((id, raw, jpg));
            }
            let (id, raw, jpg) = pairs.remove(0);
            LOOKS.with(|c| c.set(0));
            let r = delete(&mut s, &[id]);
            assert!(!raw.exists() && !jpg.exists(), "n={n}: {r}");
            assert_eq!(r.get("message"), None, "n={n}: {r}");
            assert_eq!(LOOKS.with(|c| c.get()), 2 * n + 2, "n={n}");
        }
        // many leaving files of one name: still one look each
        let tmp = TempDir::new("looks-many");
        let mut s = session_with_trash(&tmp, Vec::new());
        let ids: Vec<PhotoId> = (0..6).map(|f| add_test_photo(&mut s, &write(&tmp.path.join(format!("f{f}")), "IMG_1.JPG"))).collect();
        LOOKS.with(|c| c.set(0));
        delete(&mut s, &ids[..3]);
        assert_eq!(LOOKS.with(|c| c.get()), 6);
    }

    /// A staying path the disk won't answer for holds back only a photo with a file of its name, whole: its file,
    /// its companion and its record stay, to be deleted again.
    #[cfg(unix)]
    #[test]
    fn a_photo_that_may_be_shared_stays_whole() {
        use std::os::unix::fs::PermissionsExt;
        for (case, hidden) in [("companion", "IMG_1.JPG"), ("original", "IMG_1.CR3")] {
            let tmp = TempDir::new(&format!("unsure-{case}"));
            let mut s = session_with_trash(&tmp, Vec::new());
            let mut pair = |stem: &str| {
                let src = tmp.path.join("src");
                let [raw, jpg] = ["CR3", "JPG"].map(|e| write(&src, &format!("{stem}.{e}")));
                let id = add_test_photo(&mut s, &raw);
                set_companion(&mut s, id, &jpg);
                (id, raw, jpg)
            };
            let (a, b) = (pair("IMG_1"), pair("IMG_2"));
            // files of the other pair's names that the disk does answer for
            for name in ["IMG_2.CR3", "IMG_2.JPG"] {
                add_test_photo(&mut s, &write(&tmp.path.join("elsewhere"), name));
            }
            let locked = tmp.path.join("locked");
            add_test_photo(&mut s, &write(&locked, hidden));
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
            if std::fs::metadata(locked.join(hidden)).is_ok() {
                std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
                return; // (run as root: nothing is refused)
            }
            let r = delete(&mut s, &[a.0, b.0]);
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(a.1.exists() && a.2.exists() && s.catalog.photo(a.0).is_some(), "{case}: {r}");
            assert!(!b.1.exists() && !b.2.exists() && s.catalog.photo(b.0).is_none(), "{case}: {r}");
            assert_eq!((r["deleted"].as_u64(), r["failed"].as_array().map(Vec::len)), (Some(1), Some(1)), "{case}: {r}");
            assert!(r["message"].as_str().is_some_and(|m| m.contains("can't tell") && m.contains("stay in the library")), "{case}: {r}");
            // asked again once the disk answers, it goes
            let r = delete(&mut s, &[a.0]);
            assert!(!a.1.exists() && !a.2.exists() && s.catalog.photo(a.0).is_none(), "{case}: {r}");
        }
    }

    /// A leaving photo whose file a staying raw records as its companion only leaves the library, however the raw
    /// spells the way there.
    #[cfg(unix)]
    #[test]
    fn a_staying_raws_companion_is_not_trashed_as_a_photo() {
        for through_a_link in [false, true] {
            let tmp = TempDir::new(&format!("original-is-companion-{through_a_link}"));
            let src = tmp.path.join("src");
            let [raw, jpg] = ["IMG_1.CR3", "IMG_1.JPG"].map(|n| write(&src, n));
            std::os::unix::fs::symlink(&src, tmp.path.join("link")).unwrap();
            let mut s = session_with_trash(&tmp, Vec::new());
            let staying = add_test_photo(&mut s, &raw);
            set_companion(&mut s, staying, &if through_a_link { tmp.path.join("link").join("IMG_1.JPG") } else { jpg.clone() });
            let id = add_test_photo(&mut s, &jpg);
            let r = delete(&mut s, &[id]);
            assert!(jpg.exists() && s.catalog.photo(id).is_none() && s.catalog.photo(staying).is_some(), "{r}");
            assert_eq!(r["trashed"], json!([]), "{r}");
            assert!(r["message"].as_str().is_some_and(|m| m.contains("another photo") && m.contains("left the library")), "{r}");
        }
    }

    /// A companion recorded in another spelling of its raw's folder is beside it. (Where the volume tells the
    /// spellings apart there is nothing at the recorded path, and nothing to say.)
    #[test]
    fn a_companion_in_another_spelling_of_the_folder_is_beside_its_raw() {
        let tmp = TempDir::new("folder-case");
        let [raw, jpg] = ["IMG_1.CR3", "IMG_1.JPG"].map(|n| write(&tmp.path.join("Shoot"), n));
        let other = tmp.path.join("shoot").join("IMG_1.JPG");
        let mut s = session_with_trash(&tmp, Vec::new());
        let id = add_test_photo(&mut s, &raw);
        set_companion(&mut s, id, &other);
        let one_folder = other.exists();
        let r = delete(&mut s, &[id]);
        assert!(!raw.exists() && jpg.exists() != one_folder, "{r}");
        assert_eq!(r.get("message"), None, "{r}");
    }

    /// A JPEG that is beside no raw of the delete but one goes as that one's companion, and is not also reported as
    /// left; one left by two raws is reported once.
    #[test]
    fn a_stray_companion_is_reported_once_and_only_if_it_stays() {
        for pair_leaves in [true, false] {
            let tmp = TempDir::new(&format!("stray-once-{pair_leaves}"));
            let jpg = write(&tmp.path.join("src"), "IMG_1.JPG");
            let mut s = session_with_trash(&tmp, Vec::new());
            let mut ids: Vec<PhotoId> = ["a", "b"].iter().map(|f| add_test_photo(&mut s, &write(&tmp.path.join(f), "IMG_1.CR3"))).collect();
            if pair_leaves {
                ids.push(add_test_photo(&mut s, &write(&tmp.path.join("src"), "IMG_1.CR3")));
            }
            for id in &ids {
                set_companion(&mut s, *id, &jpg);
            }
            let r = delete(&mut s, &ids);
            assert_eq!(jpg.exists(), !pair_leaves, "{r}");
            if pair_leaves {
                assert_eq!(r["kept"], json!([]), "{r}");
                assert_eq!(r.get("message"), None, "{r}");
            } else {
                assert_eq!(r["kept"].as_array().map(Vec::len), Some(1), "{r}");
                assert!(r["message"].as_str().is_some_and(|m| m.starts_with("1 companion")), "{r}");
            }
        }
    }

    /// A record can name a companion that is not beside its raw (the raw was relinked and the JPEG stayed behind),
    /// and something else may be there now: it stays, and the report says so.
    #[test]
    fn a_companion_that_is_not_beside_its_raw_is_left() {
        for (case, folder, name) in [("folder", "old", "IMG_1.JPG"), ("stem", "src", "IMG_2.JPG")] {
            let tmp = TempDir::new(&format!("stray-{case}"));
            let raw = write(&tmp.path.join("src"), "IMG_1.CR3");
            let jpg = write(&tmp.path.join(folder), name);
            let mut s = session_with_trash(&tmp, Vec::new());
            let id = add_test_photo(&mut s, &raw);
            set_companion(&mut s, id, &jpg);
            assert_eq!(preview(&s.catalog, &[id]), (1, 1), "{case}");
            let r = delete(&mut s, &[id]);
            assert!(!raw.exists() && jpg.exists() && s.catalog.photo(id).is_none(), "{case}: {r}");
            assert!(r["kept"].to_string().contains(name) && r["message"].as_str().is_some_and(|m| m.contains("not beside")), "{case}: {r}");
        }
        // nothing at the recorded path: nothing to say
        let tmp = TempDir::new("stray-gone");
        let raw = write(&tmp.path.join("src"), "IMG_1.CR3");
        let mut s = session_with_trash(&tmp, Vec::new());
        let id = add_test_photo(&mut s, &raw);
        set_companion(&mut s, id, &tmp.path.join("old").join("IMG_1.JPG"));
        let r = delete(&mut s, &[id]);
        assert_eq!(r.get("message"), None, "{r}");
        assert_eq!(r["kept"], json!([]), "{r}");
    }

    fn set_companion(s: &mut Session, id: PhotoId, jpeg: &Path) {
        s.commit("Set companion", lcc_catalog::Op::SetCompanion { id, companion: Some(jpeg.to_string_lossy().to_string()) }).unwrap();
    }

    /// A session whose trash moves files into `<tmp>/bin`, refusing those in `refuse`.
    fn session_with_trash(tmp: &TempDir, refuse: Vec<PathBuf>) -> Session {
        let mut s = Session::new();
        s.trash = Some(moving_trash(tmp.path.join("bin"), refuse, Arc::new(Mutex::new(Vec::new()))));
        s
    }

    fn write(dir: &Path, name: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(&p, name.as_bytes()).unwrap();
        p
    }

    fn delete(s: &mut Session, ids: &[PhotoId]) -> Value {
        s.selection = crate::Selection::single(ids[0]);
        let all: Vec<u64> = ids.iter().map(|id| id.0).collect();
        s.execute("photo.deleteFromDisk", &json!({"ids": all, "confirm": true})).unwrap()
    }

    /// Browsing a folder lists a pair's JPEG as a Local record of its own. Untouched, it is no other use of the file:
    /// the JPEG goes with its raw, and the record with it. One the user did something to, or that something refers to,
    /// keeps the file.
    #[test]
    fn a_companion_that_was_only_browsed_goes_with_its_raw() {
        for case in ["untouched", "rated", "copied", "second-raw", "rated-meanwhile"] {
            let tmp = TempDir::new(&format!("browsed-{case}"));
            let src = tmp.path.join("src");
            let raw = write(&src, "IMG_1.CR3");
            let jpg = src.join("IMG_1.JPG");
            let pixels = [90u8; 12];
            let image = lcc_codecs::EncodeImage::new(2, 2, 3, lcc_codecs::Samples::U8(&pixels));
            std::fs::write(&jpg, lcc_codecs::encode_jpeg(&image, 90, Default::default(), &Default::default()).unwrap()).unwrap();
            // (`with_fs` installs the system trash: the test's own goes in after it)
            let mut s = Session::new().with_fs();
            s.trash = Some(moving_trash(tmp.path.join("bin"), Vec::new(), Arc::new(Mutex::new(Vec::new()))));
            let id = add_test_photo(&mut s, &raw);
            set_companion(&mut s, id, &jpg);
            s.execute("library.browse", &json!({"path": src})).unwrap();
            let seen = s.catalog.photos().find(|p| p.local).expect("the JPEG is listed").id;
            let rate = |s: &mut Session| s.commit("Rate", lcc_catalog::Op::SetRating { id: seen, rating: 3 }).unwrap();
            match case {
                "rated" => rate(&mut s),
                "copied" => drop(add_virtual_copy(&mut s, seen)),
                "second-raw" => {
                    let other = write(&tmp.path.join("elsewhere"), "IMG_1.DNG");
                    let other = add_test_photo(&mut s, &other);
                    set_companion(&mut s, other, &jpg);
                }
                _ => {}
            }
            let goes = case == "untouched" || case == "rated-meanwhile";
            assert_eq!(preview(&s.catalog, &[id]), (1, 1 + usize::from(goes)), "{case}");
            s.selection = crate::Selection::single(id);
            let job = prepare(&mut s, &json!({"ids": [id.0], "confirm": true})).unwrap();
            let task = s.activity.start(KIND, "test", crate::activity::Cancel::Yes);
            let out = trash_files(job, &task.handle());
            drop(task);
            if case == "rated-meanwhile" {
                rate(&mut s);
            }
            let r = finish(&mut s, out).unwrap();
            assert!(!raw.exists(), "{case}: {r}");
            assert_eq!(jpg.exists(), !goes, "{case}: {r}");
            assert_eq!(r["deleted"], 1, "{case}: {r}");
            assert_eq!(s.catalog.photo(seen).is_some(), case != "untouched", "{case}: {r}");
            assert_eq!(r["message"].as_str().is_some_and(|m| m.contains("another photo")), !goes, "{case}: {r}");
        }
    }

    /// A raw+JPEG photo is one shot: both files go, with both sidecars and the one they share, and the preview
    /// counts both.
    #[test]
    fn the_companion_jpeg_goes_with_its_raw() {
        let tmp = TempDir::new("companion");
        let src = tmp.path.join("src");
        let [raw, jpg, x1, x2] = ["IMG_1.CR3", "IMG_1.JPG", "IMG_1.xmp", "IMG_1.JPG.xmp"].map(|n| write(&src, n));
        let mut s = session_with_trash(&tmp, Vec::new());
        let id = add_test_photo(&mut s, &raw);
        set_companion(&mut s, id, &jpg);
        assert_eq!(preview(&s.catalog, &[id]), (1, 2));
        let r = delete(&mut s, &[id]);
        for f in [&raw, &jpg, &x1, &x2] {
            assert!(!f.exists(), "{}: {r}", f.display());
        }
        assert_eq!(r.get("message"), None, "{r}");
    }

    /// The companion stays while a staying photo uses it, as its file or as its own companion, and keeps the
    /// sidecar the two share.
    #[test]
    fn a_companion_a_staying_photo_uses_stays() {
        for as_file in [true, false] {
            let tmp = TempDir::new(if as_file { "companion-own" } else { "companion-two" });
            let src = tmp.path.join("src");
            let [raw, jpg, xmp] = ["IMG_1.CR3", "IMG_1.JPG", "IMG_1.xmp"].map(|n| write(&src, n));
            let mut s = session_with_trash(&tmp, Vec::new());
            let id = add_test_photo(&mut s, &raw);
            set_companion(&mut s, id, &jpg);
            if as_file {
                add_test_photo(&mut s, &jpg);
            } else {
                let other = add_test_photo(&mut s, &write(&src, "IMG_1.DNG"));
                set_companion(&mut s, other, &jpg);
            }
            assert_eq!(preview(&s.catalog, &[id]), (1, 1), "as_file {as_file}");
            let r = delete(&mut s, &[id]);
            assert!(!raw.exists());
            assert!(jpg.exists() && xmp.exists(), "as_file {as_file}");
            assert!(r["message"].as_str().is_some_and(|m| m.contains("another photo")), "{r}");
        }
    }

    /// Two raws name one JPEG: it goes only when both went. A raw whose trash fails keeps it.
    #[test]
    fn a_companion_stays_with_a_raw_that_did_not_go() {
        let tmp = TempDir::new("companion-fail");
        let src = tmp.path.join("src");
        let [cr3, dng, jpg, xmp] = ["IMG_1.CR3", "IMG_1.DNG", "IMG_1.JPG", "IMG_1.xmp"].map(|n| write(&src, n));
        let mut s = session_with_trash(&tmp, vec![dng.clone()]);
        let a = add_test_photo(&mut s, &cr3);
        let b = add_test_photo(&mut s, &dng);
        set_companion(&mut s, a, &jpg);
        set_companion(&mut s, b, &jpg);
        let r = delete(&mut s, &[a, b]);
        assert!(!cr3.exists() && dng.exists() && jpg.exists() && xmp.exists(), "{r}");
        assert!(s.catalog.photo(b).is_some());
        assert!(r["message"].as_str().unwrap().contains("stay in the library"), "{r}");
    }

    /// A companion that can't go is reported as left on disk; the photo whose raw went leaves. The message does not
    /// claim the photo stayed. The same for a sidecar.
    #[test]
    fn a_leftover_companion_or_sidecar_is_not_said_to_keep_its_photo() {
        for name in ["IMG_1.JPG", "IMG_1.CR3.xmp"] {
            let tmp = TempDir::new(&format!("leftover-{name}"));
            let src = tmp.path.join("src");
            let [raw, left] = ["IMG_1.CR3", name].map(|n| write(&src, n));
            let mut s = session_with_trash(&tmp, vec![left.clone()]);
            let id = add_test_photo(&mut s, &raw);
            if name.ends_with("JPG") {
                set_companion(&mut s, id, &left);
            }
            let r = delete(&mut s, &[id]);
            assert!(left.exists() && s.catalog.photo(id).is_none(), "{r}");
            let m = r["message"].as_str().unwrap();
            assert!(m.contains("still on disk") && !m.contains("stay in the library"), "{m}");
        }
    }

    /// Two records spelling one file in another letter case are one file (on a volume holding two such files, the
    /// disk says which): deleting one keeps the file the other uses.
    #[test]
    fn a_file_spelled_another_way_by_a_staying_photo_is_kept() {
        for (name, other) in [("a.jpg", "A.JPG"), ("caf\u{e9}.jpg", "cafe\u{301}.jpg")] {
            let tmp = TempDir::new("spelled");
            let src = tmp.path.join("src");
            let file = write(&src, name);
            let mut s = session_with_trash(&tmp, Vec::new());
            let a = add_test_photo(&mut s, &file);
            add_test_photo(&mut s, &src.join(other));
            assert_eq!(preview(&s.catalog, &[a]), (1, 0), "{name}");
            let r = delete(&mut s, &[a]);
            assert!(file.exists(), "{name}");
            assert!(r["message"].as_str().is_some_and(|m| m.contains("another photo")), "{name}: {r}");
        }
    }

    /// Where the volume tells the two spellings apart, they are two files and the deleted one goes.
    #[test]
    fn two_files_differing_only_in_case_are_two_files() {
        let tmp = TempDir::new("two-cases");
        let src = tmp.path.join("src");
        let [a, b] = ["a.jpg", "A.JPG"].map(|n| write(&src, n));
        if file_identity(&a) == file_identity(&b) {
            return; // this volume ignores case: there is only one file
        }
        let mut s = session_with_trash(&tmp, Vec::new());
        let id = add_test_photo(&mut s, &a);
        add_test_photo(&mut s, &b);
        delete(&mut s, &[id]);
        assert!(!a.exists() && b.exists());
    }

    /// A staying photo reaching the file through a linked folder uses it too.
    #[cfg(unix)]
    #[test]
    fn a_file_a_staying_photo_reaches_through_a_link_is_kept() {
        let tmp = TempDir::new("linked-folder");
        let file = write(&tmp.path.join("real"), "a.jpg");
        std::os::unix::fs::symlink(tmp.path.join("real"), tmp.path.join("link")).unwrap();
        let mut s = session_with_trash(&tmp, Vec::new());
        let a = add_test_photo(&mut s, &file);
        add_test_photo(&mut s, &tmp.path.join("link").join("a.jpg"));
        let r = delete(&mut s, &[a]);
        assert!(file.exists() && s.catalog.photo(a).is_none(), "{r}");
    }

    /// A photo in Recently Deleted still uses its file.
    #[test]
    fn a_photo_in_recently_deleted_keeps_the_shared_file() {
        let tmp = TempDir::new("recently-deleted");
        let file = write(&tmp.path.join("src"), "a.jpg");
        let mut s = session_with_trash(&tmp, Vec::new());
        let a = add_test_photo(&mut s, &file);
        let b = add_test_photo(&mut s, &file);
        s.selection = crate::Selection::single(b);
        s.execute("photo.delete", &json!({"ids": [b.0]})).unwrap();
        assert!(s.catalog.photo(b).unwrap().deleted);
        delete(&mut s, &[a]);
        assert!(file.exists());
    }

    /// Only photo files share a stem (the rule of `sidecar_owner`, as rename and Move have it): another app's
    /// `.aae` beside the photo doesn't keep its sidecar; a partner spelled in another Unicode form does.
    #[test]
    fn stems_are_shared_as_sidecar_owner_says() {
        let tmp = TempDir::new("stem-rule");
        let src = tmp.path.join("src");
        let [jpg, _aae, xmp] = ["IMG_1.JPG", "IMG_1.AAE", "IMG_1.xmp"].map(|n| write(&src, n));
        let raw = write(&src, "cafe\u{301}.CR3");
        let kept = write(&src, "caf\u{e9}.xmp");
        write(&src, "caf\u{e9}.JPG");
        let mut s = session_with_trash(&tmp, Vec::new());
        let a = add_test_photo(&mut s, &jpg);
        let b = add_test_photo(&mut s, &raw);
        delete(&mut s, &[a, b]);
        assert!(!xmp.exists(), "a file that is no photo shares nothing");
        assert!(kept.exists(), "the JPEG that stays may own it");
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_original_is_left_with_its_photo() {
        let tmp = TempDir::new("link-original");
        let target = write(&tmp.path.join("elsewhere"), "a.jpg");
        std::fs::create_dir_all(tmp.path.join("src")).unwrap();
        let link = tmp.path.join("src").join("a.jpg");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let mut s = session_with_trash(&tmp, Vec::new());
        let id = add_test_photo(&mut s, &link);
        s.selection = crate::Selection::single(id);
        let err = s.execute("photo.deleteFromDisk", &json!({"ids": [id.0], "confirm": true})).unwrap_err();
        assert!(err.to_string().contains("link"), "{err}");
        assert!(link.symlink_metadata().is_ok() && target.exists() && s.catalog.photo(id).is_some());
    }

    /// A virtual copy made while the files were going to the trash leaves with its photo.
    #[test]
    fn a_virtual_copy_made_during_the_delete_goes_too() {
        let tmp = TempDir::new("copy-meanwhile");
        let file = write(&tmp.path.join("src"), "a.jpg");
        let mut s = session_with_trash(&tmp, Vec::new());
        let id = add_test_photo(&mut s, &file);
        let job = prepare(&mut s, &json!({"ids": [id.0], "confirm": true})).unwrap();
        let copy = add_virtual_copy(&mut s, id);
        let task = s.activity.start(KIND, "Deleting from disk", crate::activity::Cancel::Yes);
        let out = trash_files(job, &task.handle());
        drop(task);
        let r = finish(&mut s, out).unwrap();
        assert!(s.catalog.photo(copy).is_none() && s.catalog.photo(id).is_none(), "{r}");
    }

    /// Delete from Disk plans only once queued sidecar writes are done (one would put `<file>.xmp` back beside a
    /// trashed file); a write that gets stuck during the delete does not stop the records following their files.
    #[cfg(unix)]
    #[test]
    fn queued_sidecar_writes_are_settled_before_and_do_not_block_after() {
        let tmp = TempDir::new("settle");
        let src = tmp.path.join("src");
        let [a_file, b_file] = ["a.jpg", "b.jpg"].map(|n| write(&src, n));
        let mut s = session_with_trash(&tmp, Vec::new());
        let a = add_test_photo(&mut s, &a_file);
        let b = add_test_photo(&mut s, &b_file);
        // (its original was read: automatic writing waits for one that was not)
        let read = lcc_catalog::Op::SetContent {
            id: b,
            width: 100,
            height: 100,
            file_size: 1,
            content_hash: Some("read".into()),
            preview_only: None,
            preview_checked: String::new(),
        };
        s.commit("Read", read).unwrap();
        s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
        s.set_background_sidecar_writes(true);
        s.flush_sidecar_writes();
        s.set_sidecar_flush_limit(std::time::Duration::from_millis(100));
        let held = src.join("b.xmp");
        let _ = std::fs::remove_file(&held);

        crate::sidecar_writer::stall::hold(&held);
        s.execute("photo.rate", &json!({"ids": [b.0], "rating": 3})).unwrap();
        let refused = prepare(&mut s, &json!({"ids": [a.0], "confirm": true})).map(|_| ()).map_err(|e| e.to_string());
        crate::sidecar_writer::stall::release(&held);
        assert!(refused.clone().is_err_and(|e| e.contains("still running")), "{refused:?}");
        assert!(a_file.exists());

        s.set_sidecar_flush_limit(std::time::Duration::from_secs(10));
        s.flush_sidecar_writes();
        let job = prepare(&mut s, &json!({"ids": [a.0], "confirm": true})).unwrap();
        s.set_sidecar_flush_limit(std::time::Duration::from_millis(100));
        crate::sidecar_writer::stall::hold(&held);
        s.execute("photo.rate", &json!({"ids": [b.0], "rating": 4})).unwrap();
        let task = s.activity.start(KIND, "Deleting from disk", crate::activity::Cancel::Yes);
        let out = trash_files(job, &task.handle());
        drop(task);
        let r = finish(&mut s, out);
        crate::sidecar_writer::stall::release(&held);
        s.set_sidecar_flush_limit(std::time::Duration::from_secs(10));
        s.set_background_sidecar_writes(false);
        r.unwrap();
        assert!(s.catalog.photo(a).is_none() && !a_file.exists());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn no_delete_is_planned_while_a_backup_is_built() {
        let tmp = TempDir::new("during-backup");
        let file = write(&tmp.path.join("src"), "a.jpg");
        let mut s = session_with_trash(&tmp, Vec::new());
        s.open_library(tmp.path.join("library"), false).unwrap();
        let id = add_test_photo(&mut s, &file);
        s.start_backup(Some(&tmp.path.join("backups")), lcc_catalog::manifest::Reason::Manual).unwrap();
        let refused = prepare(&mut s, &json!({"ids": [id.0], "confirm": true})).map(|_| ()).map_err(|e| e.to_string());
        assert!(refused.clone().is_err_and(|e| e.contains("backup")), "{refused:?}");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while s.poll_backup().is_none() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}
