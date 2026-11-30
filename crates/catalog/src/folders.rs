//! The library's folder tree: where on disk the imported photos live.
//!
//! A *folder* here is a folder holding at least one photo of the library (imported, not deleted,
//! not merely browsed in Local; demo scenes have no folder). The tree lists those folders and the
//! ones above them, never a folder that holds nothing of the library, with how many photos each
//! holds — its subfolders included, like a year in By Date counts its months.
//!
//! Every folder is a row of its own, the ones above the imported photos included
//! (`/Users` → `me` → `Pictures`), so a row is exactly the folder it names. A folder spelled two
//! ways (`/` or `\`, repeated or trailing separators, `.`) is one folder (see
//! [`crate::query::folder_key`]).
//!
//! Each disk is a *volume*, a top-level row of its own: a drive letter (`D:`), a Windows share
//! (`//server/share`), a mounted disk or share (macOS `/Volumes/tokyo`, Linux `/media/me/usb`,
//! `/mnt/disk`, `/run/user/1000/gvfs/smb-share:…`, `/net/host`) or, for everything else, the
//! startup disk (`/`). Only the spelling of the stored paths tells them apart: no disk is
//! touched, so a share that is asleep or gone lists and counts like one that is there, and the
//! sidebar never waits on the network.
//!
//! Limits of reading only the stored spelling of a path: file names are compared as written
//! (Windows folds case, other systems do not), so on a case-insensitive disk `/Volumes/tokyo` and
//! `/Volumes/TOKYO` are two volumes here; and one place reached by two spellings
//! (`/Volumes/Macintosh HD/Users/me` and `/Users/me`, `/media/me/usb` and `/run/media/me/usb`) is
//! two rows. Each row is still consistent: choosing it shows exactly the photos it counts.
//!
//! A folder is otherwise only where photos are, but the library can also keep a
//! [`FolderRecord`] about it (its colour label, and the Custom Order of its photos), stored under
//! the folder's identity ([`crate::query::folder_key`]). A record follows its folder when the
//! folder is renamed or moved here ([`Catalog::folder_records_follow`]), or found again somewhere
//! else on disk ([`Catalog::folder_records_relocate`]); one about a folder that no longer holds a
//! photo is kept (undo can bring the photos back) and shows again when the folder does.
//!
//! This is the library's own view of its photos; browsing any folder on disk without importing
//! is Local's job (see [`crate::local`]).

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::query::{folder_key, folder_rest, folder_within, key_within, photo_in_root, split_path};
use crate::{Catalog, ColorLabel, Op, PhotoId, Source};

/// Folder levels kept per photo. No real path comes near it; a deeper one is counted at its
/// ancestor this many levels down, which bounds the tree's depth (and so every walk of it)
/// whatever a catalog holds.
pub const MAX_DEPTH: usize = 64;

/// One row of the library's folder tree.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FolderNode {
    /// What the row says: the folder's name; for a volume, its name (`nas`, `D:`,
    /// `//server/share`, `/` for the startup disk).
    pub name: String,
    /// The folder the row stands for, written out from the names of the photos' paths (forward
    /// slashes, no verbatim prefix); hand it back to [`crate::Filter::library_folder`] to see its
    /// photos.
    pub path: String,
    /// Photos in this folder or any folder inside it.
    pub count: usize,
    /// Photos directly in this folder.
    pub own: usize,
    /// A disk rather than a folder in one; its `path` is where it is mounted.
    pub volume: bool,
    /// Whether choosing the row (`Filter::library_folder`) shows exactly its `count` photos. Not
    /// so for the startup disk and for folders that hold other disks (`/Volumes`, `/mnt`…): their
    /// path covers those disks' photos too, so choosing them is not offered.
    pub selectable: bool,
    /// The folder's colour label (see [`FolderRecord`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<ColorLabel>,
    pub children: Vec<FolderNode>,
}

/// What the library keeps about one of its folders beyond the photos in it. A record with
/// nothing in it is not kept.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderRecord {
    /// A colour label, as a photo has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<ColorLabel>,
    /// The folder's Custom Order (issue #1583): its photos in the order the user set by hand
    /// ([`crate::SortKey::Custom`], format version 23). Only the photos directly in the folder
    /// count; the ones the order doesn't list follow. A photo taken out of the folder is left out
    /// while it is away and finds its place again when it comes back, until the order is saved
    /// anew without it. Read it through [`Catalog::folder_photo_order`], which leaves out what the
    /// folder no longer holds. Empty: no custom order yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub photo_order: Vec<PhotoId>,
}

impl FolderRecord {
    /// Whether the record says nothing (and so is not kept).
    pub fn is_empty(&self) -> bool {
        self.label.is_none() && self.photo_order.is_empty()
    }
}

/// Whether `path` names a folder whose photos can be put in Custom Order: any absolute folder,
/// however it is spelled; not `.`, a relative path or nothing.
pub fn folder_has_custom_order(path: &str) -> bool {
    record_key(path).is_some()
}

/// The identity a folder's record is kept under: its [`folder_key`]; `None` for a path that
/// names no folder (empty, relative, `.`).
pub(crate) fn record_key(path: &str) -> Option<String> {
    let key = folder_key(path);
    (split_path(path, true).absolute && !key.is_empty()).then_some(key)
}

/// A folder while the tree is being built (children by identity key).
struct Level {
    name: String,
    path: String,
    own: usize,
    volume: bool,
    children: Vec<String>,
}

/// Where a stored folder path lies: its volume and the folder names below it.
struct Placed {
    mount: String,
    volume: String,
    names: Vec<String>,
}

/// A gvfs mount's name made readable: `smb-share:server=tokyo,share=photos` → `photos on tokyo`;
/// any other (`sftp:host=nas`) as it is.
fn mount_name(n: &str) -> String {
    let field = |key: &str| {
        let rest = n.strip_prefix("smb-share:")?;
        rest.split(',').find_map(|kv| kv.strip_prefix(key)?.strip_prefix('=')).filter(|v| !v.is_empty())
    };
    match (field("share"), field("server")) {
        (Some(share), Some(server)) => format!("{share} on {server}"),
        _ => n.to_string(),
    }
}

/// The volume `dir` lies on and the folder names below it, read the way [`folder_key`] reads a
/// path (so a row and the filter that chooses it never disagree). `None` for a path that is not
/// absolute or names no share.
fn place(dir: &str) -> Option<Placed> {
    let sp = split_path(dir, false);
    let names: Vec<&str> = sp.parts.iter().map(String::as_str).collect();
    let named = |mount: String, volume: &str, used: usize| (mount, volume.to_string(), used);
    let (mount, volume, used) = if sp.prefix.starts_with("//") {
        // `//server/share`: a server alone (no share) is no place to keep photos
        if sp.prefix.ends_with('/') {
            return None;
        }
        named(sp.prefix.clone(), &sp.prefix, 0)
    } else if !sp.prefix.is_empty() {
        named(sp.prefix.clone(), &sp.prefix, 0)
    } else if sp.absolute {
        match names.as_slice() {
            ["Volumes", n, ..] => named(format!("/Volumes/{n}"), n, 2),
            ["run", "media", u, n, ..] => named(format!("/run/media/{u}/{n}"), n, 4),
            ["media", u, n, ..] => named(format!("/media/{u}/{n}"), n, 3),
            ["mnt", n, ..] => named(format!("/mnt/{n}"), n, 2),
            // Linux desktops mount network places per user, naming server and share
            ["run", "user", uid, "gvfs", n, ..] => named(format!("/run/user/{uid}/gvfs/{n}"), &mount_name(n), 5),
            // NFS automounts: Linux `/net/<host>`, macOS `/Network/Servers/<host>`
            ["net", host, ..] => named(format!("/net/{host}"), host, 2),
            ["Network", "Servers", host, ..] => named(format!("/Network/Servers/{host}"), host, 3),
            _ => named("/".to_string(), "/", 0),
        }
    } else {
        return None;
    };
    Some(Placed { mount, volume, names: names.iter().skip(used).take(MAX_DEPTH).map(|n| n.to_string()).collect() })
}

/// The disk or share (`/Volumes/nas`, `D:`, `/` for the startup disk) a file-backed photo is on,
/// from its stored path alone: its [`volume_key`] with no mount list, so this and the I/O
/// scheduler share one rule of volume identity (names compared without case where the platform's
/// are, [`Mounts::platform_folds_case`]). `None` for a photo with no file, or a path that names no
/// volume.
pub fn volume_of(p: &crate::Photo) -> Option<VolumeKey> {
    let Source::File { path } = &p.source else { return None };
    let dir = path.rfind(['/', '\\']).and_then(|i| path.get(..i.max(1)))?;
    place(dir)?;
    Some(volume_key(dir, &Mounts::none()))
}

/// The volume a file is read from, for the engine's I/O scheduler: files on one key share that
/// volume's queue and concurrency limit, and a volume that stops answering is contained by key.
///
/// Two spellings of one volume give one key: the `id` is compared (lower-cased where the
/// platform's names are case-insensitive), the `name` is how the first path spelled it.
#[derive(Clone, Debug)]
pub struct VolumeKey {
    id: String,
    name: String,
}

impl VolumeKey {
    /// The identity the key is compared by.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The volume as a path spelled it (`/Volumes/archive2`, `D:`, `//nas/photos`), for messages.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The key of every path that names no volume (relative, empty): one queue for all of them.
    fn unplaced() -> VolumeKey {
        VolumeKey { id: String::new(), name: "(no volume)".into() }
    }
}

impl PartialEq for VolumeKey {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for VolumeKey {}

impl std::hash::Hash for VolumeKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl std::fmt::Display for VolumeKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.name)
    }
}

/// Most mount points kept from one listing; a longer one is cut there and says so
/// ([`Mounts::truncated`]): the paths past the cut fall back to [`place`]'s rules.
pub const MAX_MOUNTS: usize = 65_536;

/// A list of mount points for [`volume_key`], read without touching the volumes themselves
/// (Linux `/proc/self/mountinfo`, the names in macOS `/Volumes`). The engine reads it; this only
/// parses and matches.
#[derive(Clone, Debug, Default)]
pub struct Mounts {
    /// Each mount point's names (`/srv/nas` → `["srv", "nas"]`; `/` → none), lower-cased when
    /// `fold_case`.
    points: Vec<Vec<String>>,
    fold_case: bool,
    /// A list was read (a [`Mounts::none`] decides by [`place`] alone).
    read: bool,
    /// Entries left out past [`MAX_MOUNTS`].
    truncated: bool,
    /// Lines of a mountinfo listing that had no mount point field (malformed), left out.
    skipped: usize,
    /// Other names of the startup disk (macOS `/Volumes/Macintosh HD`, a link to `/`), as
    /// `points`: a path through one keys as the same path without it.
    root_aliases: Vec<Vec<String>>,
}

impl Mounts {
    /// No list (none read yet, or a platform without one): every key comes from [`place`].
    pub fn none() -> Mounts {
        Mounts { fold_case: Self::platform_folds_case(), ..Default::default() }
    }

    /// Whether this platform's volume names compare without case (macOS, Windows).
    pub fn platform_folds_case() -> bool {
        cfg!(any(target_os = "macos", target_os = "ios", windows))
    }

    /// A list of absolute mount points (`/srv/nas`); anything not absolute is left out.
    pub fn from_points<S: AsRef<str>>(points: impl IntoIterator<Item = S>, fold_case: bool) -> Mounts {
        let mut m = Mounts { fold_case, read: true, ..Default::default() };
        for p in points {
            if !m.push(p.as_ref()) {
                break;
            }
        }
        m
    }

    /// The mount points of a Linux `/proc/self/mountinfo` listing (case-sensitive names).
    ///
    /// Fields of a line (proc(5)): mount id, parent id, `major:minor`, root, **mount point**,
    /// mount options, optional fields, `-`, filesystem type, source, super options. Only the mount
    /// point is extracted (octal escapes such as `\040` decoded by
    /// [`lcc_sysmem::limits::unescape_mount_path`], fields split as there); the rest are dropped:
    /// the device numbers by design (§5.1 of the I/O spec: no `st_dev` refinement), the others
    /// because a key needs only where the volume is mounted. A line with no fifth field is
    /// counted in [`Mounts::skipped`]. A listing read only in part says so with
    /// [`Mounts::mark_truncated`].
    pub fn from_mountinfo(text: &str) -> Mounts {
        let mut m = Mounts { fold_case: false, read: true, ..Default::default() };
        for line in text.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let Some(point) = line.split_whitespace().nth(4) else {
                m.skipped = m.skipped.saturating_add(1);
                continue;
            };
            if !m.push(&lcc_sysmem::limits::unescape_mount_path(point)) {
                break;
            }
        }
        m
    }

    /// The listing these mount points came from was cut before its end (the mount points past the
    /// cut fall back to [`place`]'s rules, as past [`MAX_MOUNTS`]).
    pub fn mark_truncated(&mut self) {
        self.truncated = true;
    }

    /// The volumes listed by name in macOS `/Volumes` (each mounted at `/Volumes/<name>`; names
    /// compared without case).
    pub fn from_volume_names<S: AsRef<str>>(names: impl IntoIterator<Item = S>) -> Mounts {
        let points = names
            .into_iter()
            .filter(|n| {
                let n = n.as_ref();
                !n.is_empty() && !n.contains(['/', '\\']) && n != "." && n != ".."
            })
            .map(|n| format!("/Volumes/{}", n.as_ref()));
        Mounts::from_points(points, true)
    }

    /// The volumes listed in macOS `/Volumes` as [`Mounts::from_volume_names`], where the names
    /// in `startup_disk` are links to `/` (the startup disk's own entry, `Macintosh HD`): those
    /// are not volumes of their own, and a path through one keys as the startup disk.
    pub fn from_volume_entries<S: AsRef<str>, T: AsRef<str>>(
        names: impl IntoIterator<Item = S>,
        startup_disk: impl IntoIterator<Item = T>,
    ) -> Mounts {
        let aliases: Vec<String> = startup_disk.into_iter().map(|n| n.as_ref().to_string()).collect();
        let mut m = Mounts::from_volume_names(names.into_iter().filter(|n| !aliases.iter().any(|a| a == n.as_ref())));
        for a in aliases {
            if a.is_empty() || a.contains(['/', '\\']) || a == "." || a == ".." {
                continue;
            }
            let sp = split_path(&format!("/Volumes/{a}"), false);
            let fold = m.fold_case;
            m.root_aliases.push(sp.parts.into_iter().map(|p| if fold { p.to_lowercase() } else { p }).collect());
        }
        m
    }

    /// Add one mount point; `false` once [`MAX_MOUNTS`] are held (the rest are cut).
    fn push(&mut self, point: &str) -> bool {
        if self.points.len() >= MAX_MOUNTS {
            self.truncated = true;
            return false;
        }
        let sp = split_path(point, false);
        if !sp.absolute || !sp.prefix.is_empty() {
            self.skipped = self.skipped.saturating_add(1);
            return true;
        }
        let fold = self.fold_case;
        self.points.push(sp.parts.into_iter().map(|p| if fold { p.to_lowercase() } else { p }).collect());
        true
    }

    /// Whether a list was read ([`Mounts::none`] was not).
    pub fn is_read(&self) -> bool {
        self.read
    }

    /// Whether entries were left out: past [`MAX_MOUNTS`], or past the end of a listing read only
    /// in part ([`Mounts::mark_truncated`]).
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// Entries left out as malformed or not absolute.
    pub fn skipped(&self) -> usize {
        self.skipped
    }

    /// Mount points held.
    pub fn len(&self) -> usize {
        self.points.len()
    }

    /// Whether no mount point is held.
    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }
}

/// The volume `path` is on, from the path and a mount list alone (no I/O, so it can't block, time
/// out or split a volume in two): the longest listed mount point that holds `path` by whole names
/// (`/Volumes/Photo` never holds `/Volumes/Photos 2`), else [`place`]'s rules (`/Volumes/x`,
/// `/media`, `/run/media`, `/mnt`, gvfs, `/net`, `/Network/Servers`, `//server/share`, drive
/// letters, else `/`). Drive letters and Windows shares compare without case, as do other paths
/// where [`Mounts`] says so (macOS); `\\?\X:\` and `\\?\UNC\server\share` reduce to `X:` and
/// `//server/share`. A path through another name of the startup disk that the list knows
/// ([`Mounts::from_volume_entries`]: `/Volumes/Macintosh HD/Users/me`) keys as the same path
/// without it (`/Users/me`). A path that names no volume (relative, empty) gets one shared key.
pub fn volume_key(path: &str, mounts: &Mounts) -> VolumeKey {
    key_in(path, mounts, true)
}

/// [`volume_key`] for many files under one mount list, remembered per folder: a file is keyed
/// as the folder holding it (a file is never a mount point: a bind-mounted file, or a file where
/// `place()` alone would see a volume, `/Volumes/x.jpg`, is keyed as its folder), so an import
/// keys each of its folders once instead of each file, a copy's
/// destination folder once for every copy into it. A path whose last name is not a file's
/// (`.`, `..`, empty) or that names no folder is keyed on its own. Holds at most
/// [`VolumeKeys::MAX_FOLDERS`] folders (then starts over).
#[derive(Debug)]
pub struct VolumeKeys {
    mounts: std::sync::Arc<Mounts>,
    by_folder: HashMap<String, VolumeKey>,
}

impl VolumeKeys {
    /// Folders remembered at most.
    pub const MAX_FOLDERS: usize = 4096;

    pub fn new(mounts: std::sync::Arc<Mounts>) -> VolumeKeys {
        VolumeKeys { mounts, by_folder: HashMap::new() }
    }

    /// The mount list the keys come from.
    pub fn mounts(&self) -> &std::sync::Arc<Mounts> {
        &self.mounts
    }

    /// The key of file `path`: [`volume_key`] of the folder holding it.
    pub fn file(&mut self, path: &str) -> VolumeKey {
        let folder = path.rfind(['/', '\\']).and_then(|i| {
            let cut = i.checked_add(1)?;
            let name = path.get(cut..)?;
            if matches!(name, "" | "." | "..") { None } else { path.get(..cut) }
        });
        match folder {
            Some(f) => self.folder(f),
            None => volume_key(path, &self.mounts),
        }
    }

    /// The key of folder `path` ([`volume_key`] of the folder itself, which may be a mount point).
    pub fn folder(&mut self, path: &str) -> VolumeKey {
        if let Some(k) = self.by_folder.get(path) {
            return k.clone();
        }
        let k = volume_key(path, &self.mounts);
        if self.by_folder.len() >= Self::MAX_FOLDERS {
            self.by_folder.clear();
        }
        self.by_folder.insert(path.to_string(), k.clone());
        k
    }

    /// Folders remembered (tests).
    #[cfg(test)]
    pub(crate) fn remembered(&self) -> usize {
        self.by_folder.len()
    }
}

/// [`volume_key`], following [`Mounts`]' other names of the startup disk when `aliases`.
fn key_in(path: &str, mounts: &Mounts, aliases: bool) -> VolumeKey {
    let sp = split_path(path, false);
    if !sp.prefix.is_empty() {
        // a drive letter or `//server/share` (a server alone keys as itself)
        let name = sp.prefix.trim_end_matches('/').to_string();
        return VolumeKey { id: name.to_lowercase(), name };
    }
    if !sp.absolute {
        return VolumeKey::unplaced();
    }
    let fold = |s: &str| if mounts.fold_case { s.to_lowercase() } else { s.to_string() };
    let folded: Vec<String> = sp.parts.iter().map(|p| fold(p)).collect();
    // another name of the startup disk: the same path without it
    let within = |m: &Vec<String>| m.len() <= folded.len() && m.iter().zip(&folded).all(|(a, b)| a == b);
    if aliases && let Some(alias) = mounts.root_aliases.iter().find(|a| within(a)) {
        let rest: Vec<&str> = sp.parts.iter().skip(alias.len()).map(String::as_str).collect();
        return key_in(&format!("/{}", rest.join("/")), mounts, false);
    }
    let best = mounts.points.iter().filter(|m| within(m)).max_by_key(|m| m.len());
    if let Some(m) = best {
        let id = format!("/{}", m.join("/"));
        let name = format!("/{}", sp.parts.iter().take(m.len()).cloned().collect::<Vec<_>>().join("/"));
        return VolumeKey { id, name };
    }
    match place(path) {
        Some(pl) => VolumeKey { id: fold(&pl.mount), name: pl.mount },
        None => VolumeKey::unplaced(),
    }
}

/// Whether `path` is a whole disk or share (`/`, `C:\`, `\\srv\share`, `/Volumes/nas`), not a
/// folder in one.
pub fn is_disk_root(path: &str) -> bool {
    place(path).is_some_and(|p| p.names.is_empty())
}

/// Whether `path` is the startup disk's root (`/`), whose path also covers every other disk.
pub fn is_startup_disk(path: &str) -> bool {
    place(path).is_some_and(|p| p.names.is_empty() && p.mount == "/")
}

/// A folder named by its last two names (`photos/travel`), so two folders called `travel` are
/// told apart; the path itself when it has no names (`/`).
pub fn folder_label(path: &str) -> String {
    let names: Vec<&str> = path.split(['/', '\\']).filter(|n| !n.is_empty()).collect();
    if names.is_empty() { path.to_string() } else { names.iter().skip(names.len().saturating_sub(2)).copied().collect::<Vec<_>>().join("/") }
}

impl Catalog {
    /// What the library keeps about folder `path`, however it is spelled.
    pub fn folder_record(&self, path: &str) -> Option<&FolderRecord> {
        record_key(path).and_then(|k| self.folder_records.get(&k))
    }

    /// The colour label of folder `path`, however it is spelled.
    pub fn folder_color_label(&self, path: &str) -> Option<ColorLabel> {
        self.folder_record(path).and_then(|r| r.label)
    }

    /// The op that gives folder `path` colour label `label` (`None`: takes it off), keeping the
    /// rest of its record. Applying it checks the path.
    pub fn folder_label_op(&self, path: &str, label: Option<ColorLabel>) -> Op {
        let mut record = self.folder_record(path).cloned().unwrap_or_default();
        record.label = label;
        Op::SetFolderRecord { folder: path.to_string(), record: Some(record) }
    }

    /// The op that puts the photos of folder `path` in the Custom Order `order` (see
    /// [`FolderRecord::photo_order`]; empty clears it), keeping the rest of its record. Applying
    /// it checks the path.
    pub fn folder_photo_order_op(&self, path: &str, order: Vec<PhotoId>) -> Op {
        let mut record = self.folder_record(path).cloned().unwrap_or_default();
        record.photo_order = order;
        Op::SetFolderRecord { folder: path.to_string(), record: Some(record) }
    }

    /// Whether a view of the library folder `path` is sorted by the folder's Custom Order
    /// ([`crate::SortKey::Custom`]): one shown without the photos of the folders inside it
    /// (`subfolders` false), or one holding no photo below it — the view is the folder's own photos
    /// either way. With the photos of the folders inside it shown as well there is no one order to
    /// go by. `false` for a path that names no folder.
    pub fn folder_view_has_custom_order(&self, path: &str, subfolders: bool) -> bool {
        record_key(path).is_some_and(|root| !subfolders || !self.holds_photos_below(&root))
    }

    /// The ops that carry the records of folder `from` and the folders inside it over to `to`
    /// (the same place below it), for a folder renamed or moved on disk: commit them with the
    /// photos' relinks so undo puts both back. Records already at or below `to` are left from a
    /// folder that is no longer there and are dropped (undo restores them). Empty when there is
    /// nothing to carry or drop.
    pub fn folder_records_follow(&self, from: &str, to: &str) -> Vec<Op> {
        self.records_follow(from, to, |_| false)
    }

    /// [`Catalog::folder_records_follow`] for a folder found again somewhere else on disk
    /// (Update Folder Location), whose new place may already be a folder of the library: a record
    /// at or below `to` stays while its folder, or one inside it, still holds a library photo from
    /// outside `from` (one in Recently Deleted doesn't count), unless one carried over replaces
    /// it. The others are dropped as for a move.
    pub fn folder_records_relocate(&self, from: &str, to: &str) -> Vec<Op> {
        let Some(root) = record_key(from) else { return Vec::new() };
        // the folders (and those above them) that hold a library photo staying where it is: one
        // pass over the photos, not one per record
        let mut held = std::collections::HashSet::new();
        for p in self.photos().filter(|p| !p.deleted && !p.local && !photo_in_root(p, &root)) {
            let mut dir = crate::local::folder_of(p);
            while let Some(d) = dir.take() {
                dir = d.rsplit_once('/').map(|(up, _)| if up.is_empty() { "/" } else { up }).filter(|up| *up != d).map(str::to_string);
                if !held.insert(d) {
                    break;
                }
            }
        }
        // a disk's key ends in `/` (`d:/`, `//nas/share/`), the folders walked up to it don't
        self.records_follow(from, to, |key| held.contains(key) || held.contains(key.trim_end_matches('/')))
    }

    /// [`Catalog::folder_records_follow`] for a folder located where it already is on disk
    /// (`folder.updateLocation`): nothing arrived at `to`, the library only learned that the
    /// folder is there. So what it knows about folders at or below `to` (other folders of the
    /// library there) stays; a record carried over replaces the one at the same place.
    pub fn folder_records_located(&self, from: &str, to: &str) -> Vec<Op> {
        self.records_follow(from, to, |_| true)
    }

    /// The ops of both: `keep(key)` says whether the record at `key`, at or below the
    /// destination, stays.
    fn records_follow(&self, from: &str, to: &str, keep: impl Fn(&str) -> bool) -> Vec<Op> {
        let (Some(root), Some(dest)) = (record_key(from), record_key(to)) else { return Vec::new() };
        if root == dest {
            return Vec::new();
        }
        // a folder located below itself: what is already at or below `to` and stays belongs to the
        // folders of the library there, not to the folder located, so it is neither carried nor
        // cleared (the record of `from` itself still lands at `to`, replacing the one there)
        let nested = key_within(&dest, &root);
        let carried = |k: &str| key_within(k, &root) && !(nested && key_within(k, &dest) && keep(k));
        let moved: Vec<(String, FolderRecord)> = self
            .folder_records
            .iter()
            .filter(|(k, _)| carried(k))
            .filter_map(|(k, r)| {
                let rest = folder_rest(k, &root)?;
                let base = dest.trim_end_matches('/');
                let path = if rest.is_empty() { dest.clone() } else { format!("{base}/{}", rest.join("/")) };
                Some((folder_key(&path), r.clone()))
            })
            .collect();
        // what was known at the old place goes, and so does what is left at the new one (also
        // when the moved folder carries nothing: the folder now there is not the one it was about)
        let stale = self.folder_records.keys().filter(|k| carried(k) || (key_within(k, &dest) && !keep(k)));
        let mut ops: Vec<Op> = stale.map(|k| Op::SetFolderRecord { folder: k.clone(), record: None }).collect();
        ops.extend(moved.into_iter().map(|(k, r)| Op::SetFolderRecord { folder: k, record: Some(r) }));
        ops
    }

    /// The library's volumes with their folders and photo counts: volumes by name
    /// (case-insensitive), each folder with its subfolders the same way.
    pub fn folder_tree(&self) -> Vec<FolderNode> {
        // photos per containing folder, as spelled (sorted, so the spelling that names a folder
        // never depends on hash order)
        let mut dirs: BTreeMap<&str, usize> = BTreeMap::new();
        for p in self.photos().filter(|p| p.in_library()) {
            if let Source::File { path } = &p.source
                && let Some(i) = path.rfind(['/', '\\'])
                // a photo straight in the root has an empty folder part: the root itself
                && let Some(dir) = path.get(..i.max(1))
            {
                *dirs.entry(dir).or_default() += 1;
            }
        }
        let mut levels: HashMap<String, Level> = HashMap::new();
        let mut roots: Vec<String> = Vec::new();
        for (dir, n) in dirs {
            let Some(placed) = place(dir) else { continue };
            let vkey = folder_key(&placed.mount);
            if !levels.contains_key(&vkey) {
                levels.insert(
                    vkey.clone(),
                    Level { name: placed.volume.clone(), path: placed.mount.clone(), own: 0, volume: true, children: Vec::new() },
                );
                roots.push(vkey.clone());
            }
            let mut prefix = if placed.mount == "/" { String::new() } else { placed.mount.clone() };
            let mut parent = vkey;
            for name in &placed.names {
                prefix.push('/');
                prefix.push_str(name);
                let key = folder_key(&prefix);
                if !levels.contains_key(&key) {
                    levels.insert(key.clone(), Level { name: name.clone(), path: prefix.clone(), own: 0, volume: false, children: Vec::new() });
                    if let Some(l) = levels.get_mut(&parent) {
                        l.children.push(key.clone());
                    }
                }
                parent = key;
            }
            if let Some(l) = levels.get_mut(&parent) {
                l.own += n;
            }
        }
        let mut tree: Vec<FolderNode> = roots.iter().filter_map(|k| build(k, &levels, &self.folder_records)).collect();
        sort(&mut tree);
        // a folder that holds another disk's mount covers that disk's photos too
        let mounts: Vec<String> = tree.iter().filter(|v| v.path != "/").map(|v| v.path.clone()).collect();
        mark_selectable(&mut tree, &mounts);
        tree
    }
}

/// The node for `key` with everything below it (at most [`MAX_DEPTH`] deep).
fn build(key: &str, levels: &HashMap<String, Level>, records: &BTreeMap<String, FolderRecord>) -> Option<FolderNode> {
    let l = levels.get(key)?;
    let mut children: Vec<FolderNode> = l.children.iter().filter_map(|k| build(k, levels, records)).collect();
    sort(&mut children);
    let count = l.own + children.iter().map(|c| c.count).sum::<usize>();
    Some(FolderNode {
        name: l.name.clone(),
        path: l.path.clone(),
        count,
        own: l.own,
        volume: l.volume,
        selectable: true,
        label: records.get(key).and_then(|r| r.label),
        children,
    })
}

fn mark_selectable(nodes: &mut [FolderNode], mounts: &[String]) {
    for n in nodes {
        n.selectable = !(n.volume && n.path == "/") && (n.volume || !mounts.iter().any(|m| folder_within(m, &n.path)));
        mark_selectable(&mut n.children, mounts);
    }
}

fn sort(v: &mut [FolderNode]) {
    v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.name.cmp(&b.name)));
}
