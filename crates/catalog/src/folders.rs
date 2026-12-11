//! Library folder tree built from stored photo paths (no disk I/O).
//! Volumes are top-level rows; empty/local-only/deleted/demo photos are excluded.
//! Folder records (colour label, Custom Order) are keyed by `folder_key` and retained across empty states for undo.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::query::{folder_key, folder_rest, folder_within, key_within, photo_in_root, split_path};
use crate::{Catalog, ColorLabel, Op, PhotoId, Source};

/// Max folder levels per photo (bounds tree depth and traversal).
pub const MAX_DEPTH: usize = 64;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FolderNode {
    pub name: String,
    /// Normalized path (forward slashes, no verbatim prefix) for `Filter::library_folder`.
    pub path: String,
    /// Photos in this folder and its subfolders.
    pub count: usize,
    /// Photos directly in this folder.
    pub own: usize,
    pub volume: bool,
    /// False for `/` and mount-parent dirs (`/Volumes`, `/mnt`) whose path would match child disks.
    pub selectable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<ColorLabel>,
    pub children: Vec<FolderNode>,
}

/// Per-folder metadata; empty records are pruned.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<ColorLabel>,
    /// Custom Order (issue #1583, `SortKey::Custom`, format v23) for direct children; unlisted photos follow.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub photo_order: Vec<PhotoId>,
    /// The folder's path as spelled on disk, when Folders lists it while no photo is in it: a
    /// folder made with `folder.create` (issue #2000, format v27). `None` for a folder the library
    /// knows only by its photos.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<String>,
}

impl FolderRecord {
    pub fn is_empty(&self) -> bool {
        self.label.is_none() && self.photo_order.is_empty() && self.kept.is_none()
    }
}

/// True for any absolute folder path (excludes `.` and relative/empty paths).
pub fn folder_has_custom_order(path: &str) -> bool {
    record_key(path).is_some()
}

pub(crate) fn record_key(path: &str) -> Option<String> {
    let key = folder_key(path);
    (split_path(path, true).absolute && !key.is_empty()).then_some(key)
}

struct Level {
    name: String,
    path: String,
    own: usize,
    volume: bool,
    children: Vec<String>,
}

struct Placed {
    mount: String,
    volume: String,
    names: Vec<String>,
}

/// Format gvfs mount names (e.g. `smb-share:server=tokyo,share=photos` -> `photos on tokyo`).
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

/// Volume and relative path components for an absolute `dir` (`None` if relative or bare server).
fn place(dir: &str) -> Option<Placed> {
    let sp = split_path(dir, false);
    let names: Vec<&str> = sp.parts.iter().map(String::as_str).collect();
    let named = |mount: String, volume: &str, used: usize| (mount, volume.to_string(), used);
    let (mount, volume, used) = if sp.prefix.starts_with("//") {
        // Bare `//server` without share is invalid.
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
            ["run", "user", uid, "gvfs", n, ..] => named(format!("/run/user/{uid}/gvfs/{n}"), &mount_name(n), 5),
            ["net", host, ..] => named(format!("/net/{host}"), host, 2),
            ["Network", "Servers", host, ..] => named(format!("/Network/Servers/{host}"), host, 3),
            _ => named("/".to_string(), "/", 0),
        }
    } else {
        return None;
    };
    Some(Placed { mount, volume, names: names.iter().skip(used).take(MAX_DEPTH).map(|n| n.to_string()).collect() })
}

/// Volume key from photo's stored path alone (no mount list).
pub fn volume_of(p: &crate::Photo) -> Option<VolumeKey> {
    let Source::File { path } = &p.source else { return None };
    let dir = path.rfind(['/', '\\']).and_then(|i| path.get(..i.max(1)))?;
    place(dir)?;
    Some(volume_key(dir, &Mounts::none()))
}

/// Volume identity for I/O scheduling; `id` is compared (case-folded on case-insensitive platforms), `name` is display-formatted.
#[derive(Clone, Debug)]
pub struct VolumeKey {
    id: String,
    name: String,
}

impl VolumeKey {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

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

/// Max mount points retained; excess falls back to `place()`.
pub const MAX_MOUNTS: usize = 65_536;

/// Parsed mount points for `volume_key` (no disk I/O).
#[derive(Clone, Debug, Default)]
pub struct Mounts {
    points: Vec<Vec<String>>,
    fold_case: bool,
    read: bool,
    truncated: bool,
    skipped: usize,
    /// Startup disk aliases (e.g. macOS `/Volumes/Macintosh HD` -> `/`).
    root_aliases: Vec<Vec<String>>,
    /// Mount points inside a drive or share (a Windows mounted folder: a volume mounted at
    /// `D:\Cards\A` rather than at a drive letter): the prefix as [`VolumeKey::id`] keys the drive
    /// (`d:`, `//server/share`) and the folder's components (folded like `points`).
    prefixed: Vec<(String, Vec<String>)>,
}

impl Mounts {
    pub fn none() -> Mounts {
        Mounts { fold_case: Self::platform_folds_case(), ..Default::default() }
    }

    pub fn platform_folds_case() -> bool {
        cfg!(any(target_os = "macos", target_os = "ios", windows))
    }

    pub fn from_points<S: AsRef<str>>(points: impl IntoIterator<Item = S>, fold_case: bool) -> Mounts {
        let mut m = Mounts { fold_case, read: true, ..Default::default() };
        for p in points {
            if !m.push(p.as_ref()) {
                break;
            }
        }
        m
    }

    /// Parse Linux `/proc/self/mountinfo` (field 5 = mount point; no `st_dev` refinement per I/O spec §5.1).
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

    pub fn mark_truncated(&mut self) {
        self.truncated = true;
    }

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

    /// `from_volume_names` excluding `startup_disk` aliases (treated as `/` in `root_aliases`).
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

    fn push(&mut self, point: &str) -> bool {
        if self.len() >= MAX_MOUNTS {
            self.truncated = true;
            return false;
        }
        let sp = split_path(point, false);
        let fold = self.fold_case;
        if !sp.prefix.is_empty() {
            // A drive or share alone is keyed by its prefix already; a bare `//server/` is no volume.
            let id = sp.prefix.trim_end_matches('/').to_lowercase();
            if sp.prefix.ends_with('/') || sp.parts.is_empty() {
                self.skipped = self.skipped.saturating_add(usize::from(sp.prefix.ends_with('/')));
                return true;
            }
            self.prefixed.push((id, sp.parts.into_iter().map(|p| if fold { p.to_lowercase() } else { p }).collect()));
            return true;
        }
        if !sp.absolute {
            self.skipped = self.skipped.saturating_add(1);
            return true;
        }
        self.points.push(sp.parts.into_iter().map(|p| if fold { p.to_lowercase() } else { p }).collect());
        true
    }

    pub fn is_read(&self) -> bool {
        self.read
    }

    pub fn truncated(&self) -> bool {
        self.truncated
    }

    pub fn skipped(&self) -> usize {
        self.skipped
    }

    /// Mount points held: at a path, and inside a drive or share.
    pub fn len(&self) -> usize {
        self.points.len().saturating_add(self.prefixed.len())
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty() && self.prefixed.is_empty()
    }
}

/// Longest matching mount point in `mounts`, falling back to `place()` rules (no disk I/O).
pub fn volume_key(path: &str, mounts: &Mounts) -> VolumeKey {
    key_in(path, mounts, true)
}

/// Per-folder cached `volume_key` lookup (files key as their parent dir; capped at `MAX_FOLDERS`).
#[derive(Debug)]
pub struct VolumeKeys {
    mounts: std::sync::Arc<Mounts>,
    by_folder: HashMap<String, VolumeKey>,
}

impl VolumeKeys {
    pub const MAX_FOLDERS: usize = 4096;

    pub fn new(mounts: std::sync::Arc<Mounts>) -> VolumeKeys {
        VolumeKeys { mounts, by_folder: HashMap::new() }
    }

    pub fn mounts(&self) -> &std::sync::Arc<Mounts> {
        &self.mounts
    }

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

    #[cfg(test)]
    pub(crate) fn remembered(&self) -> usize {
        self.by_folder.len()
    }
}

fn key_in(path: &str, mounts: &Mounts, aliases: bool) -> VolumeKey {
    let sp = split_path(path, false);
    let fold = |s: &str| if mounts.fold_case { s.to_lowercase() } else { s.to_string() };
    let folded: Vec<String> = sp.parts.iter().map(|p| fold(p)).collect();
    let within = |m: &Vec<String>| m.len() <= folded.len() && m.iter().zip(&folded).all(|(a, b)| a == b);
    if !sp.prefix.is_empty() {
        let name = sp.prefix.trim_end_matches('/').to_string();
        let id = name.to_lowercase();
        // the deepest folder mount inside this drive or share, else the drive or share itself
        let best = mounts.prefixed.iter().filter(|(p, m)| *p == id && within(m)).max_by_key(|(_, m)| m.len());
        if let Some((_, m)) = best {
            let names: Vec<&str> = sp.parts.iter().take(m.len()).map(String::as_str).collect();
            return VolumeKey { id: format!("{id}/{}", m.join("/")), name: format!("{name}/{}", names.join("/")) };
        }
        return VolumeKey { id, name };
    }
    if !sp.absolute {
        return VolumeKey::unplaced();
    }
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

pub fn is_disk_root(path: &str) -> bool {
    place(path).is_some_and(|p| p.names.is_empty())
}

pub fn is_startup_disk(path: &str) -> bool {
    place(path).is_some_and(|p| p.names.is_empty() && p.mount == "/")
}

/// Last two path components (`photos/travel`), or `path` if empty.
pub fn folder_label(path: &str) -> String {
    let names: Vec<&str> = path.split(['/', '\\']).filter(|n| !n.is_empty()).collect();
    if names.is_empty() { path.to_string() } else { names.iter().skip(names.len().saturating_sub(2)).copied().collect::<Vec<_>>().join("/") }
}

impl Catalog {
    pub fn folder_record(&self, path: &str) -> Option<&FolderRecord> {
        record_key(path).and_then(|k| self.folder_records.get(&k))
    }

    pub fn folder_color_label(&self, path: &str) -> Option<ColorLabel> {
        self.folder_record(path).and_then(|r| r.label)
    }

    pub fn folder_label_op(&self, path: &str, label: Option<ColorLabel>) -> Op {
        let mut record = self.folder_record(path).cloned().unwrap_or_default();
        record.label = label;
        Op::SetFolderRecord { folder: path.to_string(), record: Some(record) }
    }

    pub fn folder_photo_order_op(&self, path: &str, order: Vec<PhotoId>) -> Op {
        let mut record = self.folder_record(path).cloned().unwrap_or_default();
        record.photo_order = order;
        Op::SetFolderRecord { folder: path.to_string(), record: Some(record) }
    }

    /// The op that lists the folder at `path` in Folders even while no photo is in it (a folder made
    /// with `folder.create`); `None` for a path that is no absolute folder.
    pub fn folder_keep_op(&self, path: &str) -> Option<Op> {
        record_key(path)?;
        let mut record = self.folder_record(path).cloned().unwrap_or_default();
        record.kept = Some(path.to_string());
        Some(Op::SetFolderRecord { folder: path.to_string(), record: Some(record) })
    }

    /// Whether Folders lists the folder at `path`, or one inside it, without photos (see
    /// [`Catalog::folder_keep_op`]): such a folder can be chosen and labelled like one with photos.
    pub fn folder_kept_within(&self, path: &str) -> bool {
        let Some(root) = record_key(path) else { return false };
        self.folder_records.iter().any(|(k, r)| r.kept.is_some() && key_within(k, &root))
    }

    /// Ops that stop listing the folders at or inside `path` that Folders keeps without photos
    /// (Remove from Catalog, a folder deleted on disk); what else the library knows about them stays.
    pub fn folder_unkeep_ops(&self, path: &str) -> Vec<Op> {
        let Some(root) = record_key(path) else { return Vec::new() };
        self.folder_records
            .iter()
            .filter(|(k, r)| r.kept.is_some() && key_within(k, &root))
            .map(|(k, r)| Op::SetFolderRecord { folder: k.clone(), record: Some(FolderRecord { kept: None, ..r.clone() }) })
            .collect()
    }

    /// True if folder view is flat (`!subfolders`) or has no photos in subfolders.
    pub fn folder_view_has_custom_order(&self, path: &str, subfolders: bool) -> bool {
        record_key(path).is_some_and(|root| !subfolders || !self.holds_photos_below(&root))
    }

    /// Ops to move/rename folder records from `from` to `to`, dropping stale records at `to`.
    pub fn folder_records_follow(&self, from: &str, to: &str) -> Vec<Op> {
        self.records_follow(from, to, |_| false)
    }

    /// `folder_records_follow` for Update Folder Location: keeps records at `to` that still hold non-deleted library photos outside `from`.
    pub fn folder_records_relocate(&self, from: &str, to: &str) -> Vec<Op> {
        let Some(root) = record_key(from) else { return Vec::new() };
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
        // Disk keys end in `/` (`d:/`, `//nas/share/`); walked parent dirs do not.
        self.records_follow(from, to, |key| held.contains(key) || held.contains(key.trim_end_matches('/')))
    }

    /// `folder_records_follow` for `folder.updateLocation`: keeps all existing records at `to`.
    pub fn folder_records_located(&self, from: &str, to: &str) -> Vec<Op> {
        self.records_follow(from, to, |_| true)
    }

    fn records_follow(&self, from: &str, to: &str, keep: impl Fn(&str) -> bool) -> Vec<Op> {
        let (Some(root), Some(dest)) = (record_key(from), record_key(to)) else { return Vec::new() };
        if root == dest {
            return Vec::new();
        }
        // When `dest` is nested under `root`, records kept at `dest` belong to existing folders there.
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
                let mut r = r.clone();
                // a kept folder keeps its spelling: its names come from its own path, not the key
                // (lowered on Windows), and the new place from `to` as given
                if let Some(kept) = r.kept.take() {
                    let names = folder_rest(&kept, from).unwrap_or(rest);
                    // (a stored path is hostile: a name that isn't plain would land it elsewhere, so it is dropped)
                    let plain = names.iter().all(|n| !matches!(n.as_str(), "." | "..") && !n.contains(':'));
                    let moved = names.iter().fold(std::path::PathBuf::from(to.trim_end_matches(['/', '\\'])), |d, n| d.join(n));
                    r.kept = plain.then(|| moved.to_string_lossy().to_string());
                }
                Some((folder_key(&path), r))
            })
            .collect();
        let stale = self.folder_records.keys().filter(|k| carried(k) || (key_within(k, &dest) && !keep(k)));
        let mut ops: Vec<Op> = stale.map(|k| Op::SetFolderRecord { folder: k.clone(), record: None }).collect();
        ops.extend(moved.into_iter().map(|(k, r)| Op::SetFolderRecord { folder: k, record: Some(r) }));
        ops
    }

    pub fn folder_tree(&self) -> Vec<FolderNode> {
        let mut dirs: BTreeMap<&str, usize> = BTreeMap::new();
        for p in self.photos().filter(|p| p.in_library()) {
            if let Source::File { path } = &p.source
                && let Some(i) = path.rfind(['/', '\\'])
                && let Some(dir) = path.get(..i.max(1))
            {
                *dirs.entry(dir).or_default() += 1;
            }
        }
        // folders made in the app are listed before a photo is in them (issue #2000)
        for kept in self.folder_records.values().filter_map(|r| r.kept.as_deref()) {
            dirs.entry(kept).or_default();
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
        let mounts: Vec<String> = tree.iter().filter(|v| v.path != "/").map(|v| v.path.clone()).collect();
        mark_selectable(&mut tree, &mounts);
        tree
    }
}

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
