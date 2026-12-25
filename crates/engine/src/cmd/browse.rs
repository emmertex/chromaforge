//! Local: browse a folder on disk without adding it to the library (Lightroom's Local tab).
//! The folder's photos are probed in place as `local` photos — only folder views list them —
//! and edits go to the files' XMP sidecars like any photo added in place. "Add to My Photos"
//! makes them ordinary library photos.
//!
//! Each browse records when the folders it listed were browsed. Untouched records of folders
//! not browsed for [`Session::forget_local_days`] are forgotten (when the library opens, or with
//! `library.forgetLocal`); see [`lcc_catalog::local`] for what "untouched" means. Files
//! and sidecars on disk are never touched, and browsing the folder again brings them back. A
//! browse also forgets at once the untouched records of the folder's files that are gone from
//! the disk (deleted or moved by another app), so the folder shows what is on disk.

use std::path::Path;

use lcc_catalog::query::in_folder;
use lcc_catalog::{Op, PhotoId, Source};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, bool_or, cmd, str_param};
use crate::import::{ImportMode, ImportOptions, browse_folder_string, import_with, is_supported};
use crate::{Browse, LibrarySource, Result, Session};

fn browse(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "library.browse";
    let path = str_param(p, "path").ok_or_else(|| bad(C, "missing `path`"))?;
    let dir = std::path::absolute(Path::new(path)).map_err(|e| bad(C, e.to_string()))?;
    if !dir.is_dir() {
        return Err(bad(C, format!("{path}: not a folder")));
    }
    let dir_s = browse_folder_string(&dir);
    // subfolders: given, it wins; left out, a re-browse of the same folder keeps the choice and a
    // new folder starts with subfolders in (the Import tab's browse applies the same rule)
    let subfolders = bool_or(p, "subfolders", s.browse.as_ref().is_none_or(|b| b.path != dir_s || b.subfolders));
    let files: Vec<String> = if subfolders {
        crate::import::expand(std::slice::from_ref(&dir_s), None)
    } else {
        let mut v: Vec<String> = std::fs::read_dir(&dir)
            .map_err(|e| bad(C, format!("{path}: {e}")))?
            .flatten()
            .map(|e| e.path())
            .filter(|f| f.is_file() && is_supported(f) && !f.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')))
            .map(|f| f.to_string_lossy().to_string())
            .collect();
        v.sort();
        v
    };
    // looking at a folder never brings its deleted photos back (importing the files does)
    let opts = ImportOptions { mode: ImportMode::Add, local: true, on_deleted: crate::import::OnDeleted::Skip, ..Default::default() };
    let report = import_with(s, &files, &opts)?;
    let forgotten = forget_gone(s, &dir_s, subfolders, &files);
    stamp_browsed(s, &dir_s, &files);
    // the Browse tab's quick filter: `show: all|notImported`; left out, a re-browse of the same
    // folder keeps the choice and a new folder shows everything on disk
    let not_imported = match p.get("show").and_then(Value::as_str) {
        Some("all") => false,
        Some("notImported") => true,
        Some(other) => return Err(bad(C, format!("unknown show `{other}` (all|notImported)"))),
        None => s.browse.as_ref().is_some_and(|b| b.not_imported && b.path == dir_s),
    };
    s.browse = Some(Browse { path: dir_s.clone(), subfolders, not_imported });
    s.source = LibrarySource::Folder;
    s.keep_active_in_view();
    let shown = s.visible().len();
    Ok(json!({
        "path": dir_s,
        "subfolders": subfolders,
        "notImported": not_imported,
        "photos": shown,
        "new": report.imported.len(),
        "failed": report.failed.len(),
        "forgotten": forgotten,
    }))
}

impl Session {
    /// Forget the untouched Local records of files gone from the folder `dir` (with its subfolders when
    /// `subfolders`) that a browse just listed as `files`: what `library.browse` does after reading a folder, for a
    /// UI that reads it on a worker thread instead. Returns how many went.
    pub fn forget_gone_from(&mut self, dir: &str, subfolders: bool, files: &[String]) -> usize {
        forget_gone(self, dir, subfolders, files)
    }
}

#[cfg(test)]
thread_local! {
    /// The files [`forget_gone`] looked for on disk on this thread (tests).
    pub(crate) static DISK_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Whether `p` exists on disk, counted for tests ([`DISK_CHECKS`]).
fn on_disk(p: &Path) -> bool {
    #[cfg(test)]
    DISK_CHECKS.with(|c| c.set(c.get() + 1));
    p.exists()
}

/// Local records in the browsed folder whose files are no longer on disk (deleted or moved by
/// another app) and that nothing was changed on are forgotten, as `library.forgetLocal` forgets
/// them: the folder shows what is on disk, not photos that fail to load (and log an error) on
/// every visit (issue #1392). Records the user changed stay, shown as missing, and so do those
/// the session holds (selected, edited, in the undo history) or with a smart preview. Returns how
/// many went.
fn forget_gone(s: &mut Session, dir: &str, subfolders: bool, files: &[String]) -> usize {
    let listed: std::collections::HashSet<&str> = files.iter().map(String::as_str).collect();
    let held = held(s);
    let smart = s.media.smart_dir.clone();
    // (the folder and the listing first, the disk only for a file the listing left out: a smart preview checked on
    // disk for every Local photo of the library held the UI 0.75-1.2 s at each read of a folder in a 3,400-photo
    // library, CULL-SPEED-FORGET-GONE)
    let gone: Vec<PhotoId> = s
        .catalog
        .photos()
        .filter(|p| p.local && !p.deleted && !held.contains(&p.id))
        .filter(|p| match &p.source {
            Source::File { path } => in_folder(path, dir, subfolders) && !listed.contains(path.as_str()),
            Source::Demo { .. } => false,
        })
        // a file left out of the listing is checked on disk: another spelling of its path, or a listing that missed it,
        // keeps it
        .filter(|p| matches!(&p.source, Source::File { path } if !on_disk(Path::new(path))))
        // a smart preview may be all that is left of the picture
        .filter(|p| !smart.as_ref().is_some_and(|d| on_disk(&crate::smart::file_path(d, p))))
        .map(|p| p.id)
        .collect();
    if gone.is_empty() {
        return 0;
    }
    let mut forgotten = 0;
    for chunk in s.catalog.forgettable_local(&gone).chunks(2000) {
        let op = Op::Batch { ops: chunk.iter().map(|id| Op::RemovePhoto { id: *id }).collect() };
        match s.catalog.apply(op.clone()) {
            Ok(_) => {
                s.pending_log.push(op);
                forgotten += chunk.len();
            }
            Err(e) => log::warn!("forget Local records of files gone from {dir}: {e}"),
        }
    }
    if forgotten > 0 {
        log::info!("forgot {forgotten} untouched Local record(s) of files gone from {dir}");
    }
    forgotten
}

impl Session {
    /// Record that the folder `root` was browsed now, with the folders of `files` (the photos it showed): what
    /// `library.browse` does after reading a folder, for a UI that reads it on a worker thread instead. Untouched
    /// Local photos are forgotten only from folders not browsed for the set number of days, so a browse that
    /// isn't recorded lets a folder in daily use be forgotten.
    pub fn note_browsed(&mut self, root: &str, files: &[String]) {
        stamp_browsed(self, root, files);
    }
}

/// Folders whose browse time is refreshed at most this often (keeps repeated browsing from
/// growing the log; far finer than the days the eviction counts in).
const RESTAMP_SECS: i64 = 3600;

/// Record that `root` and the folders of `files` were browsed now (journaled, not an undo step).
fn stamp_browsed(s: &mut Session, root: &str, files: &[String]) {
    let now = (s.clock)();
    let now_s = lcc_catalog::stacks::iso_seconds(&now);
    let mut folders: std::collections::BTreeSet<String> = files.iter().filter_map(|f| Path::new(f).parent().map(browse_folder_string)).collect();
    folders.insert(root.to_string());
    let ops: Vec<Op> = folders
        .into_iter()
        .filter(|f| {
            let at = s.catalog.last_browsed(f).and_then(lcc_catalog::stacks::iso_seconds);
            match (at, now_s) {
                (Some(at), Some(n)) => n - at >= RESTAMP_SECS || n < at,
                _ => true,
            }
        })
        .map(|folder| Op::SetBrowsed { folder, at: Some(now.clone()) })
        .collect();
    if !ops.is_empty() {
        let op = Op::Batch { ops };
        if s.catalog.apply(op.clone()).is_ok() {
            s.pending_log.push(op);
        }
    }
}

/// Photos the session still needs, whatever their state: shown, selected, being edited, or
/// referred to by an undo / redo step.
fn in_use(s: &mut Session) -> std::collections::HashSet<PhotoId> {
    let mut keep = held(s);
    // Missing Photos lists library photos only, never Local records, so it keeps nothing here; and
    // working it out checks every original (minutes on a sleeping NAS when the library opens on it)
    if s.source != crate::LibrarySource::Missing {
        keep.extend(s.visible().iter().copied());
    }
    keep
}

/// Photos the session holds whatever is shown: selected, being edited, or referred to by an undo
/// / redo step.
fn held(s: &Session) -> std::collections::HashSet<PhotoId> {
    let mut keep: std::collections::HashSet<PhotoId> = std::collections::HashSet::new();
    keep.extend(s.selection.ids.iter().copied());
    keep.extend(s.selection.active);
    keep.extend(s.previous_active);
    keep.extend(s.interaction.as_ref().map(|i| i.photo));
    for e in s.undo.iter().chain(s.redo.iter()) {
        e.op.photo_ids(&mut |id| {
            keep.insert(id);
        });
    }
    keep
}

impl Session {
    /// Forget untouched Local records whose folder wasn't browsed for `days` (default
    /// [`Session::forget_local_days`]; 0 = never). With `dry_run`, only report what would go.
    /// Journaled (durable, replayed after a crash) but not an undo step; nothing on disk changes.
    pub fn forget_local(&mut self, dry_run: bool, days: Option<u32>) -> lcc_catalog::ForgetPlan {
        let days = days.unwrap_or(self.forget_local_days);
        let now = (self.clock)();
        let keep = in_use(self);
        let smart = self.media.smart_dir.clone();
        let plan = self
            .catalog
            .forget_local_plan(&now, days, &|p| keep.contains(&p.id) || smart.as_ref().is_some_and(|d| crate::smart::file_path(d, p).exists()));
        if dry_run {
            return plan;
        }
        for op in plan.ops() {
            match self.catalog.apply(op.clone()) {
                Ok(_) => self.pending_log.push(op),
                Err(e) => log::warn!("forget Local records: {e}"),
            }
        }
        if !plan.evict.is_empty() {
            log::info!("forgot {} untouched Local record(s) of folders not browsed for {days} days", plan.evict.len());
        }
        plan
    }
}

fn forget_local(s: &mut Session, p: &Value) -> Result<Value> {
    let dry_run = bool_or(p, "dryRun", false);
    let days = match p.get("days") {
        None | Some(Value::Null) => None,
        Some(v) => {
            Some(v.as_u64().ok_or_else(|| bad("library.forgetLocal", "days must be a whole number (0 = never)"))?.min(u64::from(u32::MAX)) as u32)
        }
    };
    let used = days.unwrap_or(s.forget_local_days);
    let plan = s.forget_local(dry_run, days);
    if !dry_run && !plan.evict.is_empty() {
        s.compact_soon();
    }
    Ok(json!({
        "dryRun": dry_run,
        "days": used,
        "local": plan.local,
        "forgotten": plan.evict.len(),
        "keptRecent": plan.kept_recent,
        "keptTouched": plan.kept_touched,
        "keptInUse": plan.kept_in_use,
        "foldersStamped": plan.stamp.len(),
    }))
}

/// How many of `ids`, now library photos, have an original still to be read
/// ([`crate::cmd::read_originals::is_unread`]): what a reply reports as `originalsToRead`, so the app
/// wakes its background reader.
pub(crate) fn originals_to_read(s: &Session, ids: &[PhotoId]) -> usize {
    ids.iter().filter(|id| s.catalog.photo(**id).is_some_and(|p| !p.local && crate::cmd::read_originals::is_unread(p))).count()
}

/// The browsed photos among `ids` (default: the selection) become library photos.
fn add_to_library(s: &mut Session, p: &Value) -> Result<Value> {
    let ids: Vec<PhotoId> = s.targets(p)?.into_iter().filter(|id| s.catalog.photo(*id).is_some_and(|ph| ph.local)).collect();
    if ids.is_empty() {
        return Ok(json!({"added": 0}));
    }
    let n = ids.len();
    let added = ids.clone();
    let mut ops: Vec<Op> = Vec::new();
    for id in ids {
        ops.push(Op::SetLocal { id, local: false });
        let Some(ph) = s.catalog.photo(id) else { continue };
        // the Import panel's camera profile (else its body's) and the serial its file states, as an
        // import gives them
        if let Some(serial) = s.missing_serial(ph, true) {
            let mut meta = ph.meta.clone();
            meta.camera_serial = serial;
            ops.push(Op::SetMeta { id, meta: Box::new(meta) });
        }
        if let Some(camera) = s.import_profile_for(ph, &s.import_profile_choice, true) {
            let mut d = (*ph.develop).clone();
            d.profile.camera = camera;
            ops.push(Op::SetDevelop { id, settings: std::sync::Arc::new(d), label: "Camera Profile".into(), edited: ph.edited.clone() });
        }
    }
    s.commit("Add to My Photos", Op::Batch { ops })?;
    // nothing is read here: a photo a browse left without hashes (issue #2522) is read by the
    // background originals reader, which the app wakes for this
    Ok(json!({"added": n, "originalsToRead": originals_to_read(s, &added)}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "folder.rename",
            "Rename Folder",
            [],
            None,
            "{path, name}: rename a folder on disk (its files and sidecars go along) and relink the photos in it; one undo step (undo renames it back, refused if the old name is taken) → {path, relinked}",
            always,
            |s, p| {
                let from = str_param(p, "path").ok_or_else(|| bad("folder.rename", "missing path"))?.trim_end_matches(['/', '\\']);
                let from = library_spelling(s, from);
                let name = str_param(p, "name")
                    .map(str::trim)
                    .filter(|n| !n.is_empty() && !n.contains(['/', '\\']) && *n != "." && *n != "..")
                    .ok_or_else(|| bad("folder.rename", "give a folder name (no slashes)"))?;
                let to = Path::new(&from).with_file_name(name).to_string_lossy().to_string();
                let n = move_folder(s, &from, &to).map_err(|e| bad("folder.rename", e))?;
                Ok(json!({"path": to, "relinked": n}))
            }
        ),
        cmd!(
            "folder.move",
            "Move Folder",
            [],
            None,
            "{path, into: destination folder}: move a folder on disk into another and relink the photos in it; one undo step (undo moves it back, refused if the old place is taken) → {path, relinked}",
            always,
            |s, p| {
                let from = str_param(p, "path").ok_or_else(|| bad("folder.move", "missing path"))?.trim_end_matches(['/', '\\']);
                let from = library_spelling(s, from);
                let into = library_spelling(s, str_param(p, "into").ok_or_else(|| bad("folder.move", "missing into"))?);
                let name = Path::new(&from).file_name().ok_or_else(|| bad("folder.move", "bad path"))?;
                let to = Path::new(&into).join(name).to_string_lossy().to_string();
                let n = move_folder(s, &from, &to).map_err(|e| bad("folder.move", e))?;
                Ok(json!({"path": to, "relinked": n}))
            }
        ),
        cmd!(
            "folder.create",
            "New Folder on Disk",
            [],
            None,
            "{parent, name}: create a folder on disk inside `parent` (refused if the name is taken); library.folders lists it from then on, also while no photo is in it; one undo step (undo removes it again while it is empty) → {path}",
            always,
            create_folder
        ),
        cmd!(
            "photo.moveToFolder",
            "Move to Folder",
            [],
            None,
            "{folder, ids?}: move the photos' files (default: the selection) with their XMP sidecars into `folder` on disk and relink them; virtual copies follow their master; across volumes the file is copied, verified and only then removed; never overwrites (a name taken in `folder` refuses the whole move); missing/offline and Local photos are refused; one undo step (undo moves them back) → {moved, folder}",
            always,
            move_to_folder
        ),
        cmd!(
            "library.browse",
            "Browse Folder",
            [],
            None,
            "{path, subfolders?: bool, show?: all|notImported}: show a folder's photos without adding them to the library (they're read in place; edits go to XMP sidecars; `subfolders` says whether the folder's subfolders come too (in for a folder browsed for the first time, kept as chosen for the same folder again); `show` picks the quick filter: everything on disk (the default) or just the files an import would take) → {path, photos, new, notImported}",
            always,
            browse
        ),
        cmd!(
            "library.forgetLocal",
            "Forget Unchanged Local Photos",
            [],
            None,
            "{dryRun?: bool, days?: n (default: the library preference, 0 = never)}: remove Local (browsed, not added) photos nobody changed, of folders not browsed for `days`, from the catalog; files and sidecars stay, browsing the folder again brings them back; not an undo step → {local, forgotten, keptRecent, keptTouched, keptInUse, foldersStamped, days, dryRun}",
            always,
            forget_local
        ),
        cmd!(
            "photo.addToLibrary",
            "Add to My Photos",
            ["Photo", "File"],
            None,
            "{ids?} → {added, originalsToRead}: browsed (Local) photos join the library, unread (originalsToRead: those still without hashes, which the background originals reader reads)",
            always,
            add_to_library
        ),
    ]
}

/// Rename `from` to `to` on disk (a folder; everything in it goes along). Never overwrites:
/// refused when `to` exists (a case-only rename on a case-insensitive file system goes through
/// a temporary name). Missing parents of `to` are created.
pub(crate) fn rename_folder_on_disk(from: &str, to: &str) -> std::result::Result<(), String> {
    let (src, dst) = (Path::new(from), Path::new(to));
    if !src.is_dir() {
        return Err(format!("{from} is not a folder (moved or deleted?)"));
    }
    let case_only = from != to && from.to_lowercase() == to.to_lowercase();
    if dst.exists() && !case_only {
        return Err(format!("{to} already exists"));
    }
    if dst.starts_with(src) {
        return Err("a folder can't move into itself".into());
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    if case_only {
        let tmp = src.with_file_name(format!(".lc-rename-{}", std::process::id()));
        if tmp.exists() {
            return Err(format!("{} already exists", tmp.display()));
        }
        rename_dir(src, &tmp).map_err(|e| said(from, to, &e))?;
        return rename_dir(&tmp, dst).map_err(|e| {
            let _ = rename_dir(&tmp, src);
            said(from, to, &e)
        });
    }
    rename_dir(src, dst).map_err(|e| said(from, to, &e))
}

/// `std::fs::rename` for a folder. On Windows a folder can't be renamed while something holds a
/// folder or file inside it open (issue #2000): the app's own change notifications, which let go a
/// moment after they are stopped, a virus scanner or the indexer looking at a new file. Those pass,
/// so a refusal is tried again for a little while before it is reported.
fn rename_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    const TRIES: u32 = if cfg!(windows) { 20 } else { 1 };
    let mut tried = 1;
    loop {
        match std::fs::rename(src, dst) {
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && tried < TRIES => {
                tried += 1;
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            r => return r,
        }
    }
}

/// What a folder rename that failed says: what to do about it where that is known.
fn said(from: &str, to: &str, e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::CrossesDevices => {
            format!(
                "{from} → {to}: a folder can't be moved to another disk yet; move its photos instead (select them, then Move Selected Photos Here)"
            )
        }
        std::io::ErrorKind::PermissionDenied if cfg!(windows) => {
            format!("{from} → {to}: a file or folder in it is open in another program; close it and try again ({e})")
        }
        _ => format!("{from} → {to}: {e}"),
    }
}

/// Do an undo step's folder change on disk: rename `from` → `to`; with `to` empty, remove the
/// empty folder `from`; with `from` empty, create the folder `to`. Never overwrites.
pub(crate) fn folder_on_disk(from: &str, to: &str) -> std::result::Result<(), String> {
    match (from.is_empty(), to.is_empty()) {
        (false, false) => rename_folder_on_disk(from, to),
        (false, true) => remove_empty_folder(from),
        (true, false) => {
            if Path::new(to).exists() {
                return Err(format!("{to} already exists"));
            }
            std::fs::create_dir(to).map_err(|e| format!("{to}: {e}"))
        }
        (true, true) => Ok(()),
    }
}

/// Remove an empty folder; one with anything in it (hidden files too) is refused.
fn remove_empty_folder(path: &str) -> std::result::Result<(), String> {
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

/// A folder path parameter without trailing separators (`None` when missing or blank).
fn folder_param<'a>(p: &'a Value, key: &str) -> Option<&'a str> {
    str_param(p, key).map(|x| x.trim_end_matches(['/', '\\'])).filter(|x| !x.is_empty())
}

/// `path` without the separators at its end, except that a root (`/`) stays one: a folder can be
/// made in the root of a disk.
pub(crate) fn without_trailing_separators(path: &str) -> &str {
    let trimmed = path.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() { path.get(..1).unwrap_or("") } else { trimmed }
}

/// `parent` and `name` as one path. A bare drive (`D:`, a disk's row in Folders) gets `sep`:
/// joining it as a path would make `D:name`, which lies in the drive's working directory. Any
/// other parent is joined as the host joins paths.
pub(crate) fn child_path(parent: &str, name: &str, sep: char) -> String {
    if matches!(parent.as_bytes(), [d, b':'] if d.is_ascii_alphabetic()) {
        format!("{parent}{sep}{name}")
    } else {
        Path::new(parent).join(name).to_string_lossy().to_string()
    }
}

/// `folder.create`: a new folder on disk inside `parent`, listed in Folders while it is still empty;
/// undo removes it while it is empty.
fn create_folder(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "folder.create";
    let parent = str_param(p, "parent").map(without_trailing_separators).filter(|x| !x.is_empty()).ok_or_else(|| bad(C, "missing parent"))?;
    let name = str_param(p, "name")
        .map(str::trim)
        .filter(|n| !n.is_empty() && !n.contains(['/', '\\']) && *n != "." && *n != "..")
        .ok_or_else(|| bad(C, "give a folder name (no slashes)"))?;
    if !Path::new(parent).is_dir() {
        return Err(bad(C, format!("{parent} is not a folder (offline, moved or deleted?)")));
    }
    let path = child_path(parent, name, std::path::MAIN_SEPARATOR);
    if Path::new(&path).exists() {
        return Err(bad(C, format!("{path} already exists: choose another name")));
    }
    folder_on_disk("", &path).map_err(|e| bad(C, e))?;
    let undo = crate::FolderMove { from: path.clone(), to: String::new() };
    // listed in Folders at once, before a photo is in it (issue #2000); Undo takes the row away too
    let ops = s.catalog.folder_keep_op(&path).into_iter().collect();
    if let Err(e) = s.commit_with_folder(&format!("Create Folder “{name}”"), Op::Batch { ops }, undo) {
        let _ = remove_empty_folder(&path);
        return Err(e);
    }
    Ok(json!({"path": path}))
}

/// `photo.moveToFolder`: move the photos' files (with their sidecars) into `folder` and relink
/// them, as one undo step. Virtual copies follow their master's file. Never overwrites: a name
/// already taken in `folder` refuses the whole move.
fn move_to_folder(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.moveToFolder";
    let folder = folder_param(p, "folder").ok_or_else(|| bad(C, "missing folder"))?;
    let dir = Path::new(folder);
    if !dir.is_dir() {
        return Err(bad(C, format!("{folder} is not a folder (create it first with folder.create)")));
    }
    let ids = s.targets(p)?;
    if ids.is_empty() {
        return Err(bad(C, "no photos to move: select some or give ids"));
    }
    // each file once: a virtual copy goes with its photo
    let mut moving: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut photos = Vec::new();
    for id in ids {
        let ph = s.catalog.photo(id).ok_or_else(|| bad(C, format!("no photo {}", id.0)))?;
        if ph.local {
            return Err(bad(C, format!("{} is not in the catalog (Local): add it first", ph.file_name)));
        }
        let lcc_catalog::Source::File { path } = &ph.source else {
            return Err(bad(C, format!("{} has no file on disk", ph.file_name)));
        };
        if moving.insert(path.as_str()) {
            photos.push((id, ph, path));
        }
    }
    let companions = crate::rename::travelling_companions(&s.catalog, &moving);
    let leaving: Vec<(String, String)> = photos.iter().map(|(_, _, path)| ((*path).clone(), (*path).clone())).collect();
    let disk = crate::rename::ListedSources::new(&crate::rename::RealFs, &leaving);
    let exists = |p: &Path| crate::rename::MoveFs::exists(&disk, p);
    let mut claims = crate::rename::Claims::default();
    let mut plans: Vec<crate::rename::RenamePlan> = Vec::new();
    let mut clashes: Vec<String> = Vec::new();
    for (id, ph, path) in photos {
        let src = Path::new(path);
        if !src.is_file() {
            return Err(bad(C, format!("{path} is missing or offline: find it first (Find Missing Photos)")));
        }
        let Some(file) = src.file_name() else { return Err(bad(C, format!("{path}: no file name"))) };
        if src.parent() == Some(dir) {
            continue; // already there
        }
        let to = dir.join(file);
        let to_s = to.to_string_lossy().to_string();
        let name_of = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        // the raw's companion JPEG (issue #1692) moves with it, keeping its own name; one that
        // isn't on disk has nothing to move
        let companion = crate::rename::Claims::companion_to_move(&disk, path, companions.get(path.as_str()).map(String::as_str))
            .and_then(|from| Path::new(from).file_name().map(|n| (from.to_string(), dir.join(n).to_string_lossy().to_string())));
        let pair = companion.as_ref().map(|(from, to)| (from.as_str(), to.as_str()));
        // what is taken in `folder`: the file's own name or the companion's, or a sidecar's (another file's packet,
        // which this photo's own could not then follow it to). The same check a rename makes, so a move cannot leave
        // the companion's names out of it; a name taken is reported here, where a rename numbers it until it is free.
        if let Some(blocked) = claims.pair_blocker(&disk, &exists, (path.as_str(), to_s.as_str()), pair) {
            clashes.push(match blocked {
                crate::rename::Blocked::Photo(taken) => {
                    let taken = name_of(&taken);
                    if taken == name_of(&to) { taken } else { format!("{taken} (a sidecar name of {})", name_of(&to)) }
                }
                crate::rename::Blocked::Companion(taken) => {
                    format!("{} (the companion JPEG of {}, or its sidecar)", name_of(&taken), name_of(&to))
                }
            });
            continue;
        }
        claims.claim_pair(&disk, (path.as_str(), to_s.as_str()), pair);
        let name = ph.file_name.clone();
        plans.push(crate::rename::RenamePlan {
            id: id.0,
            from: name.clone(),
            to: name,
            from_path: Some(path.clone()),
            to_path: Some(to_s),
            companion,
            problem: None,
        });
    }
    if !clashes.is_empty() {
        let s_ = if clashes.len() == 1 { "" } else { "s" };
        return Err(bad(
            C,
            format!("{} already in {folder}: nothing was moved. Rename the photo{s_} first or choose another folder", clashes.join(", ")),
        ));
    }
    let n = plans.len();
    if n == 0 {
        return Ok(json!({"moved": 0, "folder": folder}));
    }
    let plural = |k: usize| if k == 1 { "" } else { "s" };
    let _task = s.activity.start(
        "move",
        &format!("Moving {n} photo{}", plural(n)),
        crate::activity::Cancel::MustFinish("moves the files and the catalog's records together"),
    );
    let name = dir.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_else(|| folder.to_string());
    s.apply_file_plans(&crate::rename::RealFs, &plans, &|k| format!("Move {k} Photo{} to “{name}”", plural(k)))?;
    Ok(json!({"moved": n, "folder": folder}))
}

/// After a folder moved from `from` to `to`: a browsed folder at or below it follows.
pub(crate) fn follow_folder(s: &mut Session, from: &str, to: &str) {
    // a library folder chosen at or below it follows too, as a source or as a filter, and so do the folders of
    // several sources shown together
    follow_library_folder(&mut s.library_folder, from, to);
    for m in &mut s.source_union {
        follow_library_folder(&mut m.folder, from, to);
    }
    follow_library_folder(&mut s.filter.library_folder, from, to);
    // and so does the filter's own folder criterion, or the photos that moved with it would stop matching
    follow_library_folder(&mut s.filter.folder, from, to);
    if let Some(f) = s.shelved_filter.as_mut() {
        follow_library_folder(&mut f.library_folder, from, to);
        follow_library_folder(&mut f.folder, from, to);
    }
    if let Some(b) = &mut s.browse
        && let Ok(rel) = Path::new(&b.path).strip_prefix(from)
    {
        b.path = Path::new(to).join(rel).to_string_lossy().to_string();
        let f = b.path.clone();
        s.filter.folder = Some(f);
    }
}

/// A chosen library folder at or below `from` becomes the same place below `to`. Compared the
/// way the filter does, by folder identity, so a differently spelled choice is not widened to
/// the folder itself.
fn follow_library_folder(chosen: &mut Option<String>, from: &str, to: &str) {
    let Some(c) = chosen.as_deref() else { return };
    if let Some(rest) = lcc_catalog::query::folder_rest(c, from) {
        // joined by the platform, so the result is spelled like `to` and like a path read from disk
        *chosen = Some(rest.iter().fold(std::path::PathBuf::from(to), |p, name| p.join(name)).to_string_lossy().to_string());
    }
}

/// `path` spelled the way the open library spells its own folder, when the two differ only in
/// letter case and name the same folder on disk (a volume that ignores letter case: Windows,
/// macOS); `path` as given otherwise. The library's photos are stored under its own spelling, so a
/// folder rename or move named through another spelling would match none of them and leave them
/// pointing at the old folder (upstream #4816; written for the fork, which compares the library's
/// protected folders on disk already).
fn library_spelling(s: &Session, path: &str) -> String {
    let Some(lib) = s.library.as_ref().map(|l| l.dir.as_path()) else { return path.to_string() };
    let given = Path::new(path);
    let Some(rest) = case_only_rest(given, lib) else { return path.to_string() };
    // the spelling given must be the library's own folder on disk: a volume that tells letter case
    // apart can hold `LIB` next to `lib`, and then it is another folder
    let prefix: std::path::PathBuf = given.components().take(lib.components().count()).collect();
    let same = matches!((prefix.canonicalize(), lib.canonicalize()), (Ok(a), Ok(b)) if a == b);
    if !same {
        return path.to_string();
    }
    let spelled = if rest.as_os_str().is_empty() { lib.to_path_buf() } else { lib.join(rest) };
    spelled.to_string_lossy().to_string()
}

/// What follows `lib` in `path` when `path` begins with `lib`'s names in other letter case;
/// `None` when it begins with `lib` exactly (nothing to respell) or with other names.
fn case_only_rest(path: &Path, lib: &Path) -> Option<std::path::PathBuf> {
    if path.starts_with(lib) {
        return None;
    }
    let mut names = path.components();
    for l in lib.components() {
        let p = names.next()?;
        if p.as_os_str().to_string_lossy().to_lowercase() != l.as_os_str().to_string_lossy().to_lowercase() {
            return None;
        }
    }
    Some(names.as_path().to_path_buf())
}

/// The companion JPEGs (issue #1692) of the photos `relinks` moves from folder `from` to `to`,
/// where they are inside it too: each record is re-pointed beside its raw, in the same step. No
/// file moves for these ([`crate::Session::file_moves`]).
pub(crate) fn companions_follow(s: &Session, relinks: &[Op], from: &str, to: &Path) -> Vec<Op> {
    relinks
        .iter()
        .filter_map(|op| {
            let Op::Relink { id, .. } = op else { return None };
            let companion = s.catalog.photo(*id)?.companion_jpeg.as_deref()?;
            let rest = lcc_catalog::query::folder_rest(companion, from).filter(|r| !r.is_empty())?;
            rest.iter().all(|name| super::folders::plain_name(name)).then(|| {
                let moved = rest.iter().fold(to.to_path_buf(), |d, name| d.join(name));
                Op::SetCompanion { id: *id, companion: Some(moved.to_string_lossy().to_string()) }
            })
        })
        .collect()
}

/// Rename or move a folder on disk (everything in it goes along, sidecars included) and relink
/// the photos inside, as one undo step: undo renames the folder back and restores the photos'
/// paths, redo repeats the move — each refused (and reported) when the destination is taken.
pub(crate) fn move_folder(s: &mut Session, from: &str, to: &str) -> std::result::Result<usize, String> {
    let (src, dst) = (Path::new(from), Path::new(to));
    if !src.is_dir() {
        return Err(format!("{from} is not a folder"));
    }
    // `a/../b` names a folder without spelling it, which the checks below and the relink can't see
    if src.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return Err(format!("{from}: give the folder's path without '..'"));
    }
    // the library folder itself, and its own top-level folders (`Originals`, `thumbs`), stay where
    // the library expects them; folders below those (an import's date folders) can be renamed
    // compared as the folders are on disk (a differently spelled or linked path to the library names the same
    // folder), with the spelling as a fallback where that can't be told (upstream #3676)
    let on_disk = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let protected = |l: &Path| {
        let (lib, chosen) = (on_disk(l), on_disk(src));
        lib.starts_with(&chosen) || chosen.parent() == Some(lib.as_path()) || l.starts_with(src) || src.parent() == Some(l)
    };
    if s.library.as_ref().is_some_and(|l| protected(&l.dir)) {
        return Err("the catalog's own folders can't be moved here".into());
    }
    // Repairs retain their exact old paths, including those on surviving history entries.
    // Complete them before the directory moves; an unavailable repair leaves it in place.
    s.repair_sidecars_with(&crate::rename::RealFs).map_err(|e| e.to_string())?;
    rename_folder_on_disk(from, to)?;
    let mut ops: Vec<Op> = s
        .catalog
        .photos()
        .filter_map(|p| match &p.source {
            // found the way the folder lists find a photo (either separator, any letter case on Windows): a path
            // spelled differently from the folder's would otherwise stay behind, pointing at the old place
            lcc_catalog::Source::File { path } => {
                let rest = lcc_catalog::query::folder_rest(path, from).filter(|r| !r.is_empty())?;
                rest.iter()
                    .all(|name| super::folders::plain_name(name))
                    .then(|| (p.id, p.file_name.clone(), rest.iter().fold(dst.to_path_buf(), |d, name| d.join(name))))
            }
            _ => None,
        })
        .map(|(id, file_name, np)| Op::Relink {
            id,
            file_name,
            source: lcc_catalog::Source::File { path: np.to_string_lossy().to_string() },
            format: None,
        })
        .collect();
    let n = ops.len();
    ops.extend(companions_follow(s, &ops, from, dst));
    // what the library knows about the folder (and those inside it) goes along, in the same step
    ops.extend(s.catalog.folder_records_follow(from, to));
    let name = Path::new(to).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let renamed = src.parent() == dst.parent();
    let label = if renamed { format!("Rename Folder to “{name}”") } else { format!("Move Folder “{name}”") };
    let folder = crate::FolderMove { from: to.to_string(), to: from.to_string() };
    if let Err(e) = s.commit_with_folder(&label, Op::Batch { ops }, folder) {
        // the catalog didn't take it: put the folder back where the photos still point
        let back = rename_folder_on_disk(to, from).err().map(|b| format!("; moving it back failed too: {b}")).unwrap_or_default();
        return Err(format!("{e}{back}"));
    }
    follow_folder(s, from, to);
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::case_only_rest;
    use std::path::{Path, PathBuf};

    #[test]
    fn a_path_that_differs_only_in_letter_case_is_respelled_under_the_library() {
        let lib = Path::new("/photos/lib");
        assert_eq!(case_only_rest(Path::new("/photos/LIB/Originals/day"), lib), Some(PathBuf::from("Originals/day")));
        assert_eq!(case_only_rest(Path::new("/Photos/Lib"), lib), Some(PathBuf::new()), "the library itself");
        assert_eq!(case_only_rest(Path::new("/photos/lib/Originals/day"), lib), None, "spelled exactly: nothing to respell");
        assert_eq!(case_only_rest(Path::new("/photos/library/Originals"), lib), None, "another name is another folder");
        assert_eq!(case_only_rest(Path::new("/photos"), lib), None, "a shorter path is not inside");
        assert_eq!(case_only_rest(Path::new(""), lib), None);
        assert_eq!(case_only_rest(Path::new("photos/LIB"), lib), None, "a relative path is not the library");
    }
}
