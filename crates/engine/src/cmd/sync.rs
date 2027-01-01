//! Synchronize Folder commands (see [`crate::sync`]).

use serde_json::{Value, json};

use super::{CommandSpec, always, bad, bool_opt, cmd, only_keys, str_opt};
use crate::folder_watch::{self, NewFilePolicy};
use crate::sync::{SyncChoice, scan, synchronize};
use crate::{Result, Session};

/// What `folder.synchronize` takes; `folder.scanChanges` takes the same (a dry run of the same call), of which only
/// `path` and `disk` are its own.
const SYNC_KEYS: &[&str] = &["path", "disk", "scanned", "importNew", "importDuplicates", "relinkMoved", "removeMissing", "readMetadata"];

fn path(p: &Value, c: &str) -> Result<String> {
    str_opt(p, "path", c)?.filter(|d| !d.trim().is_empty()).map(str::to_string).ok_or_else(|| bad(c, "missing `path`"))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            query "folder.scanChanges",
            "Scan Folder for Changes",
            [],
            None,
            "{path, disk?: bool (a whole disk or share, or a folder holding disks)} (takes the parameters of folder.synchronize too, to scan what a call of it would act on; others, and values of the wrong type, are errors): compare a folder of the library (and the folders inside it) with the disk; changes nothing → {path, new: [{path, name, format, …}] files the library doesn't have, duplicates: [{path, name, …, existing?: photoId}] (a list of candidates, no longer a count; library.importPreview's `duplicates` is still a count) files whose content a photo already has (the library's photo, or none for a copy of a file found earlier in the scan): imported only with importDuplicates, unreadable: [{path, error}], missing: [{id, path}] photos whose file is gone, moved: [{id, from, to}] photos whose file is elsewhere in the folder (same content), metadata: [{id, path}] photos whose XMP sidecar was saved after they came in or were last edited here (and, for a photo the library holds a record of reading or writing the sidecar of, saved by another app since) and says something the library doesn't: anything reading it would change (rating, flag, label, metadata, capture time, develop settings, quality and culling scores, a clip's trim and poster; the library's own sidecars are no news)}",
            always,
            |s, p| {
                const C: &str = "folder.scanChanges";
                let path = path(p, C)?;
                only_keys(p, C, SYNC_KEYS)?;
                let changes = scan(s, &path, bool_opt(p, "disk", C)?.unwrap_or(false)).map_err(|e| bad(C, e.to_string()))?;
                let v = serde_json::to_value(&changes).unwrap_or_default();
                s.folder_changes = Some(changes);
                Ok(v)
            }
        ),
        cmd!(
            "folder.synchronize",
            "Synchronize Folder",
            [],
            None,
            "{path, disk?: bool, scanned?: bool, importNew?: true, importDuplicates?: bool (with importNew, the files whose content a photo already has come in too, as photos of their own; default: the library's setting, library.preferences import.importDuplicates, off), relinkMoved?: true, removeMissing?: false, readMetadata?: bool (true: read every sidecar the scan found news in, the sidecar wins, and `replaced` names the photos whose own unsynced changes that replaced; false: read none; absent or null: the library's automatic read when library.xmpPreferences autoRead is on, else none: a sidecar another app changed while the photo stood still here is read, one changed in both places is a conflict, the rest is left alone and named in `skipped`)}: bring a folder of the library up to date with the disk (see folder.scanChanges): import its new files in place, relink photos whose file was renamed or moved within it, move photos whose file is gone to Recently Deleted, read XMP sidecars saved by other apps (a relinked file that is, by its content, the photo's image file from before the app wrote metadata into it or after the write brings the photo's record of how its metadata stood to its file's along; for every other file the record stays as it is); acts on the last folder.scanChanges of the folder while it is current (the folder's photos unchanged), else scans again (or, with `scanned: true`, refuses); a parameter of the wrong type or one not listed here is an error and nothing is done; one undo step, no photo file is changed → {imported, relinked, removed, read (both ways of reading), failed: [[path, error]] (a file or sidecar that could not be read, or the whole automatic read failing: the rest of the run is kept; nothing left alone on purpose is here), conflicts?: [photoId] (the automatic read ran: the photos changed here and in their sidecar, left as they are), skipped?: [{id, path, why}] (the automatic read left the photo's sidecar alone; why: noRecord = the library never read or wrote it, so can't tell which side changed (Read Metadata from File takes it); changedHere = the photo was changed here and the file is as the library last had it; inSync; incomplete = empty or cut off, still being written), replaced?: [photoId] (the explicit read went over the photo's own unsynced changes), warnings?: [{path, code, photo?, fields?, profile?, mode?}] (only when there are some: what a new file's import or a sidecar read, either way, could not carry over whole, as library.import's `warnings`; code settingsUnreadable names, in `fields`, the saved develop settings of a sidecar that could not be read, `lc:settings` for all of it or `lc:settings.<key>` for each key: the rest of the sidecar was applied)}",
            always,
            sync
        ),
        cmd!(
            "folder.watchPreferences",
            "Folder Polling Preferences",
            [],
            None,
            "{poll?: bool (off by default: costly on a VPN or slow link), intervalMinutes?: 1..1440 (default 5), newFiles?: ask (default: an \"N new\" badge on the folder) | add (added at once)} (absent or null leaves a preference as it is; a value of the wrong type or a parameter not listed is an error and nothing is changed) → current preferences (saved with the library)",
            always,
            watch_prefs
        ),
        cmd!(
            "folder.poll",
            "Check Folders for New Photos",
            [],
            None,
            "{}: list each of the library's folders once and scan again, as folder.scanChanges, only those whose listing (modification time or entries) changed since the last poll (the first poll only records the listings); new files are added (newFiles: add, imported in place) or counted for the folder's badge (ask; see folder.newFiles). Runs whether or not polling is on → {listed, offline, changed: [path], new: [{path, count}], imported, failed: [[path, error]]}",
            always,
            poll
        ),
        cmd!(
            query "folder.newFiles",
            "New Files in Folders",
            [],
            None,
            "{}: the folders in which a poll found files the library doesn't have yet (newFiles: ask), until they are added (folder.synchronize) → {folders: [{path, count}], total}",
            always,
            |s, _| {
                let folders: Vec<Value> = s.folder_new.iter().map(|(p, n)| json!({"path": p, "count": n})).collect();
                Ok(json!({"folders": folders, "total": s.folder_new.values().sum::<usize>()}))
            }
        ),
    ]
}

fn watch_prefs(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "folder.watchPreferences";
    only_keys(p, C, &["poll", "intervalMinutes", "newFiles"])?;
    let mut w = s.folder_watch;
    // (absent or null leaves a preference as it is; a value of another type is refused, whatever the preference)
    if let Some(on) = bool_opt(p, "poll", C)? {
        w.poll = on;
    }
    match p.get("intervalMinutes") {
        None | Some(Value::Null) => {}
        Some(m) => {
            let m = m.as_u64().ok_or_else(|| bad(C, format!("`intervalMinutes` is a whole number of minutes, got {m}")))?;
            w.interval_minutes = u32::try_from(m).unwrap_or(u32::MAX);
        }
    }
    if let Some(n) = str_opt(p, "newFiles", C)? {
        w.new_files = NewFilePolicy::parse(n).ok_or_else(|| bad(C, format!("unknown newFiles `{n}` (ask|add)")))?;
    }
    let w = w.sanitized();
    if w != s.folder_watch {
        s.folder_watch = w;
        s.save_prefs()?;
    }
    Ok(serde_json::to_value(s.folder_watch).unwrap_or_default())
}

fn poll(s: &mut Session, _: &Value) -> Result<Value> {
    let dirs = folder_watch::watched_dirs(&s.catalog);
    let polled = folder_watch::poll_dirs(&dirs, &s.folder_stamps, &std::sync::atomic::AtomicBool::new(false));
    Ok(folder_watch::apply(s, polled, |s, path| scan(s, path, false).map_err(|e| e.to_string())))
}

fn sync(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "folder.synchronize";
    only_keys(p, C, SYNC_KEYS)?;
    let path = path(p, C)?;
    let d = SyncChoice::default();
    // `readMetadata`: true or false is the person's choice; absent or null (one convention for every parameter) leaves it to
    // the library's automatic read (library.xmpPreferences autoRead), photos changed here too being conflicts, kept for the
    // person. A value of any other type is refused, for this and every flag below, never taken for the default.
    let read = bool_opt(p, "readMetadata", C)?;
    let choice = SyncChoice {
        import_new: bool_opt(p, "importNew", C)?.unwrap_or(d.import_new),
        import_duplicates: bool_opt(p, "importDuplicates", C)?.unwrap_or(s.import_defaults.import_duplicates),
        relink_moved: bool_opt(p, "relinkMoved", C)?.unwrap_or(d.relink_moved),
        remove_missing: bool_opt(p, "removeMissing", C)?.unwrap_or(d.remove_missing),
        read_metadata: read.unwrap_or(d.read_metadata),
        auto_read: read.is_none() && s.xmp.auto_read,
    };
    let scanned = bool_opt(p, "scanned", C)?.unwrap_or(false);
    let disk = bool_opt(p, "disk", C)?.unwrap_or(false);
    let changes = match s.take_folder_changes(&path) {
        Some(c) => c,
        // the person agreed to what a scan showed: never act on something else
        None if scanned => return Err(bad(C, format!("{path} changed since it was scanned: scan again"))),
        None => scan(s, &path, disk).map_err(|e| bad(C, e.to_string()))?,
    };
    let r = synchronize(s, changes, choice)?;
    let mut out = json!({"imported": r.imported, "relinked": r.relinked, "removed": r.removed, "read": r.read, "failed": r.failed});
    if !r.warnings.is_empty() {
        out["warnings"] = serde_json::to_value(&r.warnings).unwrap_or_default();
    }
    if !r.skipped.is_empty() {
        out["skipped"] = serde_json::to_value(&r.skipped).unwrap_or_default();
    }
    if !r.replaced.is_empty() {
        out["replaced"] = json!(r.replaced);
    }
    if let Some(conflicts) = r.conflicts {
        out["conflicts"] = json!(conflicts);
    }
    Ok(out)
}
