//! The Classic Folders panel's disk and catalog operations: create / delete a folder on disk
//! (undoable), synchronise a folder with the catalog (new files, missing files, sidecars changed
//! by other programs), update a moved folder's location, and the disks with their free space.

use std::path::{Path, PathBuf};

use lcc_catalog::{Op, PhotoId, Source};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, str_param};
use crate::{Result, Session};

/// Do a step's folder change on disk: rename `from` → `to`; with `to` empty, remove the (empty)
/// folder `from`; with `from` empty, create the folder `to`. Undo steps store the reverse.
pub(crate) fn folder_on_disk(from: &str, to: &str) -> std::result::Result<(), String> {
    match (from.is_empty(), to.is_empty()) {
        (false, false) => super::browse::rename_folder_on_disk(from, to),
        (false, true) => remove_empty(from),
        (true, false) => {
            if Path::new(to).exists() {
                return Err(format!("{to} already exists"));
            }
            std::fs::create_dir_all(to).map_err(|e| format!("{to}: {e}"))
        }
        (true, true) => Ok(()),
    }
}

/// Remove an empty folder; a folder with anything in it (hidden files too) is refused.
fn remove_empty(path: &str) -> std::result::Result<(), String> {
    let p = Path::new(path);
    if !p.is_dir() {
        return Err(format!("{path} is not a folder"));
    }
    let mut entries = std::fs::read_dir(p).map_err(|e| format!("{path}: {e}"))?;
    if entries.next().is_some() {
        return Err(format!("{path} is not empty"));
    }
    std::fs::remove_dir(p).map_err(|e| format!("{path}: {e}"))
}

/// The library photos stored at or below `folder`.
fn photos_in(s: &Session, folder: &Path) -> Vec<(PhotoId, PathBuf)> {
    s.catalog
        .photos()
        .filter(|p| !p.local && !p.deleted)
        .filter_map(|p| match &p.source {
            Source::File { path } => {
                let pb = PathBuf::from(path);
                pb.starts_with(folder).then_some((p.id, pb))
            }
            _ => None,
        })
        .collect()
}

fn folder_param(p: &Value, c: &str) -> Result<String> {
    let path = str_param(p, "path").map(|x| x.trim_end_matches(['/', '\\'])).filter(|x| !x.is_empty()).ok_or_else(|| bad(c, "missing path"))?;
    Ok(path.to_string())
}

// `folder.create` lives in `cmd/browse.rs` (the fork's version, which refuses a taken name).

fn delete(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "folder.delete";
    let path = folder_param(p, c)?;
    if !photos_in(s, Path::new(&path)).is_empty() {
        return Err(bad(c, "the folder holds catalog photos: remove them from the catalog first"));
    }
    remove_empty(&path).map_err(|e| bad(c, e))?;
    let name = Path::new(&path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let undo = crate::FolderMove { from: String::new(), to: path.clone() };
    // a folder made in the app is no longer listed (issue #2000)
    let ops = s.catalog.folder_unkeep_ops(&path);
    if let Err(e) = s.commit_with_folder(&format!("Delete Folder “{name}”"), Op::Batch { ops }, undo) {
        let _ = std::fs::create_dir_all(&path);
        return Err(e);
    }
    Ok(json!({"path": path}))
}

/// Whether `name` is one ordinary file or folder name on this system, which `Path::join` adds
/// below the path it is joined to.
pub(super) fn plain_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!((parts.next(), parts.next()), (Some(std::path::Component::Normal(_)), None))
}

fn relocate(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "folder.relocate";
    let from = folder_param(p, c)?;
    let to = str_param(p, "to").map(|x| x.trim_end_matches(['/', '\\'])).filter(|x| !x.is_empty()).ok_or_else(|| bad(c, "missing to"))?;
    if !Path::new(to).is_dir() {
        return Err(bad(c, format!("{to} is not a folder")));
    }
    // the folder's photos as the folder list finds them, by name with either separator, so a folder
    // of a catalog made on another system (`C:\…` read on macOS) is found too; each goes to the same
    // place below `to`, joined by the platform
    let dst = PathBuf::from(to);
    // Every record under the folder goes along: the library's photos, those in Recently Deleted (restoring one must
    // find its file) and the records browsing left (they point into the folder too). One left behind keeps the old
    // path, and its file is reported missing.
    let mut ops: Vec<Op> = s
        .catalog
        .photos()
        .filter_map(|p| {
            let Source::File { path } = &p.source else { return None };
            let rest = lcc_catalog::query::folder_rest(path, &from).filter(|r| !r.is_empty())?;
            // a stored path is hostile: a name that isn't a plain name here (`..` left in a relative
            // path, a drive like `C:` on Windows, which `join` puts in place of `to`) would land the
            // photo outside `to`, so that photo stays where it is
            if !rest.iter().all(|name| plain_name(name)) {
                return None;
            }
            let np = rest.iter().fold(dst.clone(), |d, name| d.join(name));
            Some(Op::Relink {
                id: p.id,
                file_name: p.file_name.clone(),
                source: Source::File { path: np.to_string_lossy().to_string() },
                format: None,
            })
        })
        .collect();
    let n = ops.len();
    if n == 0 {
        return Err(bad(c, format!("no library photo is in {from}")));
    }
    let moving: std::collections::HashSet<PhotoId> =
        ops.iter().filter_map(|op| if let Op::Relink { id, .. } = op { Some(*id) } else { None }).collect();
    s.record_embedded_write_of(|id| moving.contains(&id))?;
    let (mut found, mut repointed) = (0usize, Vec::new());
    for op in &ops {
        let Op::Relink { id, source: Source::File { path }, .. } = op else { continue };
        let Ok(meta) = std::fs::metadata(path) else { continue };
        if !meta.is_file() {
            continue;
        }
        found = found.saturating_add(1);
        // The record of how a photo's metadata stood to its file's is checked against the header of the file at the new
        // place, whatever its length: another file of that length can say something else. Reading every file whole would
        // take too long, so that is done only where the file can be the photo's in its other form, which differs from it
        // in length by what metadata takes.
        let Some(p) = s.catalog.photo(*id) else { continue };
        let other = p.file_size != meta.len() && p.file_size.abs_diff(meta.len()) <= lcc_meta::MAX_LENGTH_CHANGE && p.other_content_hash().is_some();
        let hash = other.then(|| super::missing::file_hash(path)).flatten();
        repointed.extend(super::missing::repoint_ops(&s.catalog, *id, path, hash.as_deref()));
    }
    ops.extend(super::browse::companions_follow(s, &ops, &from, &dst));
    ops.extend(repointed);
    // what the library knows about the folder (and those inside it) goes along, in the same step;
    // what it knows about a folder already at the new place stays
    ops.extend(s.catalog.folder_records_relocate(&from, to));
    s.commit("Update Folder Location", Op::Batch { ops })?;
    super::browse::follow_folder(s, &from, to);
    Ok(json!({"relinked": n, "found": found, "path": to}))
}

/// Free and total bytes of the file system holding `path` (Unix, Windows; `None` elsewhere).
pub fn disk_space(path: &str) -> Option<(u64, u64)> {
    // an unplugged disk has no space to report (Windows would answer for the drive the path names)
    if !std::path::Path::new(path).exists() {
        return None;
    }
    #[cfg(all(unix, not(target_arch = "wasm32")))]
    {
        let st = rustix::fs::statvfs(path).ok()?;
        let unit = st.f_frsize.max(1);
        let free = st.f_bavail.saturating_mul(unit);
        let total = st.f_blocks.saturating_mul(unit);
        return Some((free, total));
    }
    // Windows: GetDiskFreeSpaceExW behind fs4's safe API (no unsafe here)
    #[cfg(windows)]
    {
        let free = fs4::available_space(path).ok()?;
        let total = fs4::total_space(path).ok()?;
        return Some((free, total));
    }
    #[allow(unreachable_code)]
    {
        let _ = path;
        None
    }
}

fn volumes(s: &mut Session, _p: &Value) -> Result<Value> {
    let tree = s.catalog.folder_tree();
    let mut out = Vec::new();
    // a disk is a volume row of the tree; the startup disk (`/`) is the top row
    for n in tree.iter().take(256) {
        let space = disk_space(&n.path);
        out.push(json!({
            "path": n.path,
            "name": n.name,
            "photos": n.count,
            "online": Path::new(&n.path).is_dir(),
            "free": space.map(|x| x.0),
            "total": space.map(|x| x.1),
        }));
    }
    Ok(json!(out))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "folder.delete",
            "Delete Empty Folder",
            [],
            None,
            "{path}: remove an empty folder from disk (one holding anything, or library photos, is refused); one undo step (undo creates it again) → {path}",
            always,
            delete
        ),
        cmd!(
            "folder.relocate",
            "Update Folder Location",
            [],
            None,
            "{path, to}: the folder was moved or renamed outside the app: point its library photos at `to` (nothing on disk changes); one undo step → {relinked, found, path}",
            always,
            relocate
        ),
        cmd!(query "library.volumes", "Volumes", [], None, "{} → [{path, name, photos, online, free, total}] the disks the library's photos are on (free/total bytes where the system tells)", always, volumes),
    ]
}
