//! Catalog-level commands: settings, backup, integrity test, optimise, Export as Library and
//! Import from Another Library (`docs/catalog.md`).

use std::path::{Path, PathBuf};

use lcc_catalog::library::{BackupSchedule, CatalogSettings};
use lcc_catalog::transfer::{self, ConflictRule, ExportOptions};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, bool_or, cmd, str_param};
use crate::{Result, Session};

fn on_disk(s: &Session) -> std::result::Result<(), String> {
    s.catalog_dir().map(|_| ()).ok_or_else(|| "no catalog on disk is open".into())
}

fn schedule_name(b: BackupSchedule) -> &'static str {
    match b {
        BackupSchedule::Never => "never",
        BackupSchedule::EveryExit => "everyExit",
        BackupSchedule::Daily => "daily",
        BackupSchedule::Weekly => "weekly",
        BackupSchedule::Monthly => "monthly",
    }
}

pub fn parse_schedule(s: &str) -> Option<BackupSchedule> {
    Some(match s {
        "never" => BackupSchedule::Never,
        "everyExit" | "exit" => BackupSchedule::EveryExit,
        "daily" => BackupSchedule::Daily,
        "weekly" => BackupSchedule::Weekly,
        "monthly" => BackupSchedule::Monthly,
        _ => return None,
    })
}

fn settings_json(s: &Session, c: &CatalogSettings) -> Value {
    let dir = s.catalog_dir().map(Path::to_path_buf).unwrap_or_default();
    json!({
        "backup": schedule_name(c.backup),
        "backupDir": c.backup_root(&dir).display().to_string(),
        "customBackupDir": c.backup_dir.is_some(),
        "defaultBackupDir": dir.join(lcc_catalog::library::BACKUPS_DIR).display().to_string(),
        "keepBackups": c.keep_backups,
        "lastBackup": c.last_backup,
        "testIntegrity": c.test_integrity,
        "optimize": c.optimize,
        "rawJpegCompanions": c.raw_jpeg_companions,
        "backupGenfill": c.backup_genfill,
        "previews": s.preview_prefs.json(),
        "backupDue": c.backup_due(lcc_catalog::library::now_secs()),
    })
}

fn info(s: &mut Session, _: &Value) -> Result<Value> {
    let dir = s.catalog_dir().map(Path::to_path_buf);
    let entry = dir.as_deref().and_then(lcc_catalog::library::find_entry);
    let c = s.catalog_settings();
    let mut settings = settings_json(s, &c);
    // what the generative fills take now, to show beside the switch that leaves them out of backups (null: too many
    // files to count at a glance, or none)
    settings["genfillBytes"] =
        dir.as_deref().and_then(|d| lcc_catalog::library::tree_bytes(&d.join(crate::genfill::DIR))).map_or(Value::Null, |b| json!(b));
    Ok(json!({
        "dir": dir.map(|d| d.display().to_string()),
        "entry": entry.map(|e| e.display().to_string()),
        "photos": s.catalog.len(),
        "onDisk": s.catalog_dir().is_some(),
        "settings": settings,
    }))
}

fn settings(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "catalog.settings";
    let mut c = s.catalog_settings();
    let before = c.clone();
    if let Some(b) = str_param(p, "backup") {
        c.backup = parse_schedule(b).ok_or_else(|| bad(C, format!("unknown backup schedule `{b}` (never|everyExit|daily|weekly|monthly)")))?;
    }
    if let Some(d) = p.get("backupDir") {
        c.backup_dir = d.as_str().map(str::trim).filter(|d| !d.is_empty()).map(PathBuf::from);
    }
    if let Some(n) = p.get("keepBackups").and_then(Value::as_u64) {
        c.keep_backups = usize::try_from(n.min(10_000)).unwrap_or(10_000);
    }
    if let Some(b) = p.get("testIntegrity").and_then(Value::as_bool) {
        c.test_integrity = b;
    }
    if let Some(b) = p.get("optimize").and_then(Value::as_bool) {
        c.optimize = b;
    }
    if let Some(b) = p.get("rawJpegCompanions").and_then(Value::as_bool) {
        c.raw_jpeg_companions = b;
    }
    if let Some(b) = p.get("backupGenfill").and_then(Value::as_bool) {
        c.backup_genfill = b;
    }
    if c != before {
        s.set_catalog_settings(&c)?;
    }
    if let Some(prev) = p.get("previews").filter(|v| v.is_object()) {
        s.execute("library.previewSettings", prev)?;
    }
    let c = s.catalog_settings();
    Ok(settings_json(s, &c))
}

fn backup(s: &mut Session, p: &Value) -> Result<Value> {
    let root = str_param(p, "dir").map(str::trim).filter(|d| !d.is_empty()).map(PathBuf::from);
    let out = s.backup_catalog(root.as_deref())?;
    Ok(json!({"backup": out.display().to_string(), "cachesLeftOut": caches_left_out(&out), "linkedLeftOut": linked_left_out(&out),
        "linkedCopied": s.linked_into_backup()}))
}

/// The library folder a restore command is about: `library` if given, else the open library's.
fn restore_dir(s: &Session, p: &Value, id: &str) -> Result<PathBuf> {
    match str_param(p, "library").map(str::trim).filter(|d| !d.is_empty()) {
        Some(d) => Ok(PathBuf::from(d)),
        None => s.catalog_dir().map(Path::to_path_buf).ok_or_else(|| bad(id, "no catalog on disk is open; give `library`")),
    }
}

fn unix_time(t: Option<i64>) -> Value {
    t.map_or(Value::Null, Value::from)
}

/// `catalog.backups`: the backups a restore may take, newest first.
fn backups(s: &mut Session, p: &Value) -> Result<Value> {
    let dir = restore_dir(s, p, "catalog.backups")?;
    let folder = lcc_catalog::library::CatalogSettings::load(&dir).backup_root(&dir).display().to_string();
    let list: Vec<Value> = lcc_catalog::library::list_backups(&dir)
        .into_iter()
        .map(|b| {
            json!({
                "path": b.path.display().to_string(),
                "name": b.name,
                "kind": match b.kind { lcc_catalog::library::BackupKind::Scheduled => "backup", lcc_catalog::library::BackupKind::BeforeUpgrade => "beforeUpgrade" },
                "created": unix_time(b.created),
                "reason": b.reason.map(|r| serde_json::to_value(r).unwrap_or(Value::Null)),
                "catalogFormat": b.catalog_format,
                "seq": b.seq,
                "nextPhoto": b.next_photo,
                "bytes": b.bytes,
                "verified": b.has_manifest,
                "problem": b.problem,
            })
        })
        .collect();
    Ok(json!({"library": dir.display().to_string(), "folder": folder, "backups": list}))
}

fn outcome_name(o: lcc_catalog::restore_lineage::Outcome) -> &'static str {
    match o {
        lcc_catalog::restore_lineage::Outcome::Consistent => "consistent",
        lcc_catalog::restore_lineage::Outcome::Unproven => "unproven",
        lcc_catalog::restore_lineage::Outcome::Contradicted => "contradicted",
    }
}

/// Said with the plan of a library on a drive that can't be locked: confirming the restore is going on without the lock.
fn unlocked_note(s: &Session, dir: &Path) -> Option<String> {
    // (a library that is not open: its lock is taken and let go at once, to see whether the drive can hold one)
    let closed_and_unlockable =
        || s.library.is_none() && lcc_catalog::LibraryLock::acquire(dir, &crate::library::program_name()).is_ok_and(|lock| !lock.held());
    (s.library_lock_unsupported() || closed_and_unlockable())
        .then(|| "This drive can't lock the catalog, so make sure no other program or computer has it open before restoring.".to_string())
}

/// What a restore would do, as the commands show it (no `confirm`): every path with what is done to it, the relation of the two
/// histories, and the digest that says it is this plan.
fn preview_json(s: &Session, dir: &Path, pre: &lcc_catalog::restore::Preview) -> Value {
    let action = |a: lcc_catalog::restore::Action| match a {
        lcc_catalog::restore::Action::Replace => "replace",
        lcc_catalog::restore::Action::Add => "add",
        lcc_catalog::restore::Action::SetAside => "setAside",
        lcc_catalog::restore::Action::Trim => "trim",
    };
    json!({
        "confirm": false,
        "backup": pre.backup.display().to_string(),
        "digest": pre.digest,
        "verified": pre.verified,
        "bytes": pre.bytes,
        "relation": outcome_name(pre.assessment.outcome),
        "libraryIdsDiffer": pre.assessment.library_ids_differ,
        "trimPoint": pre.assessment.trim_point,
        "items": pre.items.iter().map(|i| {
            // (`cache`: tied to photo ids, so kept and cut down rather than set aside, unless the caches are set aside whole)
            let cache = lcc_catalog::restore_caches::CacheOps::handles(&crate::restore_caches::EngineCaches, &i.path);
            json!({"path": i.path, "action": action(i.action), "why": i.why, "cache": cache})
        }).collect::<Vec<_>>(),
        "ignored": pre.ignored,
        "notes": pre.notes.iter().cloned().chain(unlocked_note(s, dir)).collect::<Vec<_>>(),
        "undoable": pre.undoable,
        "cachesNotRestored": pre.caches_not_restored,
        "estimate": "what the library's caches become is known once the library is closed: the ones tied to a photo id are cut down to what the backup's catalog backs (or set aside whole when the backup is another library's)",
    })
}

fn caches_policy(p: &Value, id: &str) -> Result<lcc_catalog::restore_caches::CachePolicy> {
    use lcc_catalog::restore_caches::CachePolicy;
    match str_param(p, "caches") {
        None | Some("auto") => Ok(CachePolicy::Auto),
        Some("setAside") => Ok(CachePolicy::SetAside),
        Some("keep") => Ok(CachePolicy::KeepAnyway),
        Some(other) => Err(bad(id, format!("`caches` is auto, setAside or keep, not {other:?}"))),
    }
}

fn restore_failed(e: lcc_catalog::restore::RestoreError) -> crate::EngineError {
    crate::EngineError::Other(e.to_string())
}

/// `catalog.restore`: without `confirm` the plan (nothing is staged or changed); with it, the restore.
fn restore(s: &mut Session, p: &Value) -> Result<Value> {
    // (the plan can be shown for any library's folder, without opening it; the restore itself is of the open one)
    let dir = restore_dir(s, p, "catalog.restore")?;
    let is_open = s.catalog_dir().is_some_and(|open| crate::library::same_dir(open, &dir));
    let closed = !is_open && s.library.is_none();
    if bool_or(p, "confirm", false) && !is_open && !closed {
        return Err(bad(
            "catalog.restore",
            "a restore of another library can't be made beside the open one: open that one, or leave out `confirm` to see the plan",
        ));
    }
    let backup = match str_param(p, "backup").map(str::trim).filter(|b| !b.is_empty()) {
        Some(b) => PathBuf::from(b),
        None => lcc_catalog::library::list_backups(&dir)
            .into_iter()
            .find(|b| b.problem.is_none())
            .map(|b| b.path)
            .ok_or_else(|| bad("catalog.restore", "this catalog has no backup to restore from; give `backup`"))?,
    };
    let policy = caches_policy(p, "catalog.restore")?;
    let pre = lcc_catalog::restore::preview(&dir, &backup, is_open.then(|| s.catalog.next_photo_id())).map_err(restore_failed)?;
    if !bool_or(p, "confirm", false) {
        return Ok(preview_json(s, &dir, &pre));
    }
    if let Some(expect) = str_param(p, "expect")
        && expect != pre.digest
    {
        return Err(crate::EngineError::Other(format!(
            "the restore is not the one that was shown (digest {expect}); nothing was changed. The plan now: {}",
            preview_json(s, &dir, &pre)
        )));
    }
    let ctl = lcc_catalog::upgrade_backup::CopyControl::NONE;
    let done = if closed { s.restore_closed(&dir, &backup, &ctl, policy)? } else { s.restore_library_with(&backup, &ctl, policy)? };
    let caches: Vec<Value> = done
        .caches
        .iter()
        .map(|c| {
            json!({
                "path": c.path,
                "fate": match c.fate {
                    lcc_catalog::restore_caches::CacheFate::Kept => "kept",
                    lcc_catalog::restore_caches::CacheFate::Trimmed => "trimmed",
                    lcc_catalog::restore_caches::CacheFate::Spliced => "spliced",
                    lcc_catalog::restore_caches::CacheFate::Unloadable => "unloadable",
                },
                "kept": c.kept, "dropped": c.dropped, "fromBackup": c.from_backup, "why": c.why,
            })
        })
        .collect();
    Ok(json!({
        "restored": true,
        "backup": backup.display().to_string(),
        "stamp": done.stamp,
        "paths": done.targets,
        "caches": caches,
        "photosToSearchAgain": done.rescan_photos,
        "setAside": format!("before-restore {}", done.stamp),
        "cachesSetAside": done.caches_set_aside,
        "cachesNotRestored": done.caches_not_restored,
        "notes": done.notes,
        "undoable": done.undoable,
        "undo": done.undoable.then_some("catalog.restoreUndo"),
    }))
}

fn outcome_json(o: &lcc_catalog::restore_apply::Outcome) -> Value {
    json!({"stamp": o.stamp, "paths": o.targets, "alreadyDone": o.already})
}

/// `catalog.restoreFinish` and `catalog.restoreRollback`: a restore that stopped, in a library that is not open.
fn recover(s: &mut Session, p: &Value, id: &str, finish: bool) -> Result<Value> {
    let dir = str_param(p, "library")
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| bad(id, "missing `library`: the folder of the library whose restore did not finish"))?;
    if s.restore_running() {
        return Err(bad(id, "a restore is being made; wait for it to finish"));
    }
    // (it closes the open library and opens another: refused before it closes anything)
    s.refuse_while_importing(crate::import_turn::Refused::Restore)?;
    if s.catalog_dir().is_some_and(|open| crate::library::same_dir(open, &dir)) {
        return Err(bad(id, "that library is open: a restore that did not finish is in a library that can't be"));
    }
    let open = bool_or(p, "open", true);
    if open && s.library.is_some() {
        // (what the open library has not written is written before anything moves: a failure refuses the whole command)
        s.persist()?;
    }
    let done = if finish { crate::restore_session::finish_restore(&dir)? } else { crate::restore_session::roll_back_restore(&dir)? };
    let mut out = outcome_json(&done);
    if open {
        // (saved and closed like any switch of library)
        s.close_library()?;
        s.open_library(&dir, false)?;
        out["opened"] = Value::Bool(true);
    }
    Ok(out)
}

fn restore_finish(s: &mut Session, p: &Value) -> Result<Value> {
    recover(s, p, "catalog.restoreFinish", true)
}

fn restore_rollback(s: &mut Session, p: &Value) -> Result<Value> {
    recover(s, p, "catalog.restoreRollback", false)
}

/// `catalog.restoreUndo`: the newest restore of the open library (or `stamp`'s) is undone.
fn restore_undo(s: &mut Session, p: &Value) -> Result<Value> {
    let stamp = str_param(p, "stamp").map(str::trim).filter(|d| !d.is_empty());
    // (a library that is not open, one that will not open among them, is named by its folder)
    let done = match str_param(p, "library").map(str::trim).filter(|d| !d.is_empty()) {
        Some(dir) if s.library.is_none() => s.undo_closed(Path::new(dir), stamp)?,
        Some(dir) if !s.catalog_dir().is_some_and(|open| crate::library::same_dir(open, Path::new(dir))) => {
            return Err(bad("catalog.restoreUndo", "a restore of another library can't be undone beside the open one"));
        }
        _ => s.undo_restore(stamp)?,
    };
    Ok(outcome_json(&done))
}

/// What the backup in `folder` says it left out of the caches; `None` when it holds them all.
pub fn caches_left_out(folder: &Path) -> Option<lcc_catalog::manifest::CachesLeftOut> {
    match lcc_catalog::manifest::read(folder) {
        Ok(manifest) => manifest.and_then(|m| m.caches_left_out),
        Err(why) => {
            log::warn!("catalog: can't read back what {} holds: {why}", folder.display());
            None
        }
    }
}

/// The user's own files the backup in `folder` says it does not hold because a link leads elsewhere.
pub fn linked_left_out(folder: &Path) -> Vec<String> {
    match lcc_catalog::manifest::read(folder) {
        Ok(manifest) => manifest.map(|m| m.linked_left_out).unwrap_or_default(),
        // ([`caches_left_out`] says why in the log)
        Err(_) => Vec::new(),
    }
}

fn backup_if_due(s: &mut Session, _: &Value) -> Result<Value> {
    let out = s.backup_catalog_if_due()?;
    let left = out.as_deref().and_then(caches_left_out);
    let linked = out.as_deref().map(linked_left_out).unwrap_or_default();
    let copied = if out.is_some() { s.linked_into_backup() } else { Vec::new() };
    Ok(json!({"backup": out.map(|o| o.display().to_string()), "cachesLeftOut": left, "linkedLeftOut": linked, "linkedCopied": copied}))
}

fn check(s: &mut Session, _: &Value) -> Result<Value> {
    let r = s.check_catalog_integrity()?;
    // what a repair would change in the catalog as it opened (found at open, never applied: opening writes nothing)
    let found = s.library.as_ref().map(|l| l.report.damage_found.as_slice()).unwrap_or_default();
    Ok(integrity_result(&r, found))
}

/// The answer of `catalog.checkIntegrity`. A record the load could not read, in any table, fails the test: the
/// library shows less than the store holds, and "passed" would be wrong. (The catalog's own `ok()` is not changed for
/// it: the backup's integrity test goes by that one, and a library with such a record is still worth a backup.)
fn integrity_result(r: &lcc_catalog::library::IntegrityReport, found: &[lcc_catalog::RepairNote]) -> Value {
    let mut v = serde_json::to_value(r).unwrap_or_default();
    v["ok"] = json!(r.ok() && r.unreadable_records == 0);
    v["inconsistencies"] = serde_json::to_value(found).unwrap_or_default();
    v
}

fn optimize(s: &mut Session, _: &Value) -> Result<Value> {
    let r = s.optimize_catalog()?;
    Ok(serde_json::to_value(r).unwrap_or_default())
}

fn export(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "catalog.export";
    let parent = str_param(p, "parent")
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .ok_or_else(|| bad(C, "missing `parent` (the folder to create the catalog in)"))?;
    let name = str_param(p, "name").map(str::trim).filter(|d| !d.is_empty()).ok_or_else(|| bad(C, "missing `name`"))?;
    let photos = match str_param(p, "scope") {
        Some("all") => s.catalog.photos().filter(|p| p.in_library()).map(|p| p.id).collect(),
        Some("visible") => s.visible_cloned(),
        _ => s.targets(p)?,
    };
    if photos.is_empty() {
        return Err(bad(C, "no photos to export"));
    }
    let opts = ExportOptions { photos, include_originals: bool_or(p, "originals", false), include_previews: bool_or(p, "previews", false) };
    let r = transfer::export_catalog(&s.catalog, &opts, Path::new(parent), name)?;
    Ok(serde_json::to_value(r).unwrap_or_default())
}

fn rule_param(p: &Value) -> Result<ConflictRule> {
    match str_param(p, "rule") {
        None => Ok(ConflictRule::Keep),
        Some(r) => serde_json::from_value(json!(r))
            .map_err(|_| bad("catalog.import", format!("unknown rule `{r}` (keep|replaceSettings|replaceMetadata|replaceSettingsAndMetadata)"))),
    }
}

fn import(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "catalog.import";
    let path = str_param(p, "path").map(str::trim).filter(|d| !d.is_empty()).ok_or_else(|| bad(C, "missing `path` (the other catalog)"))?;
    let rule = rule_param(p)?;
    if let Some(dir) = s.catalog_dir()
        && lcc_catalog::library::resolve(Path::new(path)).is_ok_and(|o| same(&o, dir))
    {
        return Err(bad(C, "that is the catalog that is open"));
    }
    let (other, read) = transfer::load_readonly_with_report(Path::new(path))?;
    let plan = transfer::plan_import(&s.catalog, &other).with_read_report(read);
    let mut out = serde_json::to_value(&plan).unwrap_or_default();
    out["changedSettings"] = json!(plan.changed.iter().filter(|c| c.settings_differ).count());
    out["changedMetadata"] = json!(plan.changed.iter().filter(|c| c.metadata_differ).count());
    // what did not come across, as the numbers a window says (the detail is in `read` and `dropped`)
    out["readLeftOut"] = json!(plan.read.left_out());
    out["readDamaged"] = json!(plan.read.damaged_records);
    out["readEventsFailed"] = json!(plan.read.events_failed());
    out["droppedTotal"] = json!(plan.dropped.total());
    if bool_or(p, "preview", false) {
        return Ok(out);
    }
    if plan.new_photos.is_empty()
        && plan.new_albums.is_empty()
        && plan.extended_albums.is_empty()
        && (plan.changed.is_empty() || rule == ConflictRule::Keep)
    {
        out["imported"] = json!(false);
        return Ok(out);
    }
    // (a second import beside one that runs, which stops at its own pace: the preview above reads and changes nothing)
    s.refuse_while_importing(crate::import_turn::Refused::SecondImport)?;
    // (nor beside one that is not finished: the photos it changes could not be taken back with that one any more)
    crate::lightroom_import::refuse_while_unfinished(s, Path::new(path))?;
    let op = plan.ops(&mut s.catalog, &other, rule);
    s.commit("Import from Catalog", op)?;
    out["imported"] = json!(true);
    Ok(out)
}

fn same(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(query "catalog.info", "Catalog Info", [], None, "{} → {dir, entry, photos, onDisk, settings}", always, info),
        cmd!(
            "catalog.settings",
            "Catalog Settings",
            [],
            None,
            "{backup?: never|everyExit|daily|weekly|monthly, backupDir?: path (\"\" = backups/ in the catalog), keepBackups?: n (0 = all), testIntegrity?: bool, optimize?: bool, rawJpegCompanions?: bool (treat JPEGs next to raw files as companions of the raw: one photo per pair; issue #1692), backupGenfill?: bool (a backup holds the generative fills; default true), previews?: library.previewSettings params} → the settings (saved in the catalog's catalog-settings.json)",
            on_disk,
            settings
        ),
        cmd!(query "catalog.backup", "Back Up Catalog", ["File", "Catalog"], None, "{dir?}: checkpoint, copy the catalog into <dir or backup folder>/<time>/, test the copy; old backups pruned → {backup, cachesLeftOut: null | {noRoom, failed}, linkedLeftOut: [name], linkedCopied: [name]} (the caches a backup takes when it can: a full drive or an unreadable file leaves them out rather than failing it; linkedLeftOut: files of yours the backup does not hold because a link leads elsewhere; linkedCopied: files it holds a copy of through a link, which a restore will not replace)", on_disk, backup),
        cmd!(query "catalog.backups", "Backups of this Catalog", [], None, "{library?}: the backups a restore may take, newest first → {library, backups: [{path, name, kind: backup|beforeUpgrade, created, reason, catalogFormat, seq, nextPhoto, bytes, verified: has a manifest (checksummed), problem}]}", always, backups),
        cmd!(
            query "catalog.restore",
            "Restore Catalog from Backup",
            [],
            None,
            "{library?, backup?: path (default the newest backup), caches?: auto|setAside|keep, confirm?, expect?: digest}: put the open library back as a backup holds it. Without `confirm` nothing is staged or changed, and `library` names a folder to plan for without opening it: → {confirm: false, backup, digest, verified, bytes, relation: consistent|unproven|contradicted, items: [{path, action: replace|add|setAside, why}], notes, ignored}. With `confirm: true` (and `expect`, the digest that was shown: a different plan is an error and changes nothing) the library is closed, the backup staged and checked, what the library has is set aside under `before-restore <stamp>/` (nothing is deleted), the backup's files moved in, and the library opened again → {restored, stamp, paths, caches: [{path, fate: kept|trimmed|spliced|unloadable, kept, dropped, fromBackup}], photosToSearchAgain}. The library's caches tied to photo ids are cut down to what the backup's catalog backs (`caches: setAside` sets them aside whole; `keep` does that cut for another library's backup too). Undo with `catalog.restoreUndo`",
            always,
            restore
        ),
        cmd!(
            query "catalog.restoreFinish",
            "Finish Interrupted Restore",
            [],
            None,
            "{library, open?: bool (default true)}: carry on a restore of that library that stopped (the library is not open: it holds a `restore.journal`) → {stamp, paths, alreadyDone, opened}",
            always,
            restore_finish
        ),
        cmd!(
            query "catalog.restoreRollback",
            "Roll Back Interrupted Restore",
            [],
            None,
            "{library, open?: bool (default true)}: put back that library the way it was before a restore that stopped (what the restore had put in place goes to `restore-abandoned-<stamp>/`, nothing is deleted) → {stamp, paths, alreadyDone, opened}",
            always,
            restore_rollback
        ),
        cmd!(
            query "catalog.restoreUndo",
            "Undo Catalog Restore",
            [],
            None,
            "{library?, stamp?}: undo the newest restore of the open library (or the one with that stamp), if the library has not changed since it → {stamp, paths}; refused, with the library as it was, once it has. `library` names the folder of one to undo when none is open",
            always,
            restore_undo
        ),
        cmd!(query "catalog.backupIfDue", "Back Up Catalog If Due", [], None, "{}: the exit-time backup: only when the schedule says so → {backup: path|null, cachesLeftOut, linkedLeftOut, linkedCopied}", always, backup_if_due),
        cmd!(query "catalog.checkIntegrity", "Test Catalog Integrity", ["File", "Catalog"], None, "{} → {ok, storeOk, storedPhotos, photos, danglingRefs, unreadableRecords: records the catalog could not read when it was opened (they fail the test), inconsistencies: [{kind, message}]: what a repair would change in the catalog as it was opened (stacks, folders, History…); nothing is changed for them}", on_disk, check),
        cmd!(query "catalog.optimize", "Optimize Catalog Store", [], None, "{}: rewrite the store, rebuild indexes, compact → {bytesBefore, bytesAfter, ms}", on_disk, optimize),
        cmd!(
            query "catalog.export",
            "Export as Catalog",
            [],
            None,
            "{parent, name, ids? | scope?: selected|visible|all, originals?: bool, previews?: bool}: a new catalog folder parent/name with these photos, their albums and stacks; originals copied into its Originals/, each raw's companion JPEG beside the raw's copy → {entry, photos, albums, stacks, originalsCopied, companionsCopied: companion JPEGs copied, originalsFailed: [[path, reason]] (a companion that couldn't be copied is listed here too)}; an Originals folder that can't be flushed to disk is an error",
            always,
            export
        ),
        cmd!(
            "catalog.import",
            "Import from Another Catalog",
            [],
            None,
            "{path, rule?: keep|replaceSettings|replaceMetadata|replaceSettingsAndMetadata, preview?: bool}: photos, albums and stacks from another catalog (read-only), one undo step; with preview only the change preview → {newPhotos, changed, unchanged, newAlbums, extendedAlbums, changedSettings, changedMetadata, imported, read: what reading the other catalog left out, dropped: what new collections named that is in neither catalog and is left out, readLeftOut / readEventsFailed / droppedTotal: those as numbers, readDamaged: of readLeftOut, the records that failed their checksum}",
            always,
            import
        ),
    ]
}

#[cfg(test)]
mod tests {
    use lcc_catalog::library::IntegrityReport;
    use lcc_catalog::{RepairKind, RepairNote};
    use serde_json::json;

    use super::integrity_result;

    fn sound() -> IntegrityReport {
        IntegrityReport { store_ok: true, stored_photos: 3, photos: 3, dangling_refs: 0, unreadable_records: 0 }
    }

    /// The test passes for a sound catalog, and fails for each thing that makes it fail, a record that couldn't be
    /// read among them (whatever table it was in: that is all the report knows), with the count in the answer.
    #[test]
    fn a_record_the_load_could_not_read_fails_the_integrity_test() {
        let found = [RepairNote { kind: RepairKind::StackRemoved, message: "a stack of one".into() }];
        let ok = integrity_result(&sound(), &found);
        assert_eq!((ok["ok"].clone(), ok["unreadableRecords"].clone()), (json!(true), json!(0)), "{ok}");
        assert_eq!(ok["inconsistencies"].as_array().map(Vec::len), Some(1), "what opening found is passed on: {ok}");
        for n in [1usize, 2, 1000] {
            let r = integrity_result(&IntegrityReport { unreadable_records: n, ..sound() }, &[]);
            assert_eq!((r["ok"].clone(), r["unreadableRecords"].clone()), (json!(false), json!(n)), "{n}: {r}");
            assert_eq!((r["storeOk"].clone(), r["danglingRefs"].clone()), (json!(true), json!(0)), "nothing else is reported failed: {r}");
        }
        // the other causes still fail it, with no unreadable record
        for bad in [
            IntegrityReport { store_ok: false, ..sound() },
            IntegrityReport { stored_photos: 4, ..sound() },
            IntegrityReport { dangling_refs: 1, ..sound() },
        ] {
            let r = integrity_result(&bad, &[]);
            assert_eq!((r["ok"].clone(), r["unreadableRecords"].clone()), (json!(false), json!(0)), "{bad:?}: {r}");
        }
    }
}
