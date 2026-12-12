//! XMP sidecar commands: save/read metadata to/from files, sidecar preferences.

use lcc_catalog::Op;
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, has_selection, str_param};
use crate::sidecar::SidecarNaming;
use crate::{Result, Session};

fn save(s: &mut Session, p: &Value) -> Result<Value> {
    // an automatic write still queued would land after this one
    s.settle_sidecar_writes()?;
    let mut written = Vec::new();
    let mut merged = Vec::new();
    let mut backups = Vec::new();
    let mut failed = Vec::new();
    let ids = s.targets(p)?;
    let owners = crate::sidecar::StemOwners::among(&s.catalog, &ids);
    let mut stamped = Vec::new();
    for id in ids {
        match s.save_sidecar_with(id, &owners) {
            Ok(r) => {
                stamped.push(id);
                let path = r.path.display().to_string();
                if r.merged {
                    merged.push(path.clone());
                }
                if let Some(b) = r.backup {
                    backups.push(json!({"path": path, "backup": b.display().to_string()}));
                }
                written.push(path);
            }
            Err(e) => failed.push(json!({"id": id.0, "error": e.to_string()})),
        }
    }
    s.record_xmp_stamps(&stamped, false);
    Ok(json!({"written": written, "merged": merged, "backups": backups, "failed": failed}))
}

fn read(s: &mut Session, p: &Value) -> Result<Value> {
    // read what the automatic writes queued so far wrote
    s.settle_sidecar_writes()?;
    let mut ops = Vec::new();
    let mut read = Vec::new();
    let mut failed = Vec::new();
    let mut stamped = Vec::new();
    let mut warnings = Vec::new();
    let mut fields = Vec::new();
    let ids = s.targets(p)?;
    let namings = s.sidecar_namings(&ids);
    for (id, naming) in ids.into_iter().zip(namings) {
        match s.read_sidecar_op_named(id, naming) {
            Ok(Some((op, from, mut photo_warnings, plugin_fields))) => {
                ops.push(op);
                fields.push((id, plugin_fields));
                stamped.push(id);
                read.push(json!({"id": id.0, "from": from.display().to_string()}));
                warnings.append(&mut photo_warnings);
            }
            Ok(None) => failed.push(json!({"id": id.0, "error": "no XMP sidecar or embedded XMP"})),
            Err(e) => failed.push(json!({"id": id.0, "error": e.to_string()})),
        }
    }
    if !ops.is_empty() {
        s.commit("Read Metadata from File", Op::Batch { ops })?;
        // what was just read is what the catalog holds: in step with the file
        s.record_xmp_stamps(&stamped, false);
        // Don't auto-write the sidecars just read: that would add our `lc:settings` to one that had
        // only another app's `crs:` settings, and later reads prefer `lc:settings`, so that app's
        // next edits would be ignored (issue #934). The next edit, or Save Metadata, writes them.
        s.skip_auto_write = true;
    }
    let restored = crate::cmd::plugins::restore_fields(s, &fields);
    let mut result = json!({"read": read, "failed": failed});
    if restored > 0 {
        result["pluginFields"] = json!(restored);
    }
    if !warnings.is_empty() {
        result["warnings"] = serde_json::to_value(warnings).unwrap_or_default();
    }
    Ok(result)
}

/// Read the same JPEG XMP for both preview and import, ignoring sidecars. Missing fields
/// are intentionally not treated as deletions. Develop and plug-in settings are not imported.
fn embedded_jpeg_data(s: &Session, id: lcc_catalog::PhotoId) -> std::result::Result<(crate::sidecar::SidecarData, String), String> {
    let photo = s.catalog.photo(id).ok_or_else(|| "photo not found".to_string())?;
    if photo.copy_of.is_some() {
        return Err("virtual copies have no embedded metadata of their own".into());
    }
    let original = crate::sidecar::file_path(photo).ok_or_else(|| "photo is not a file".to_string())?;
    let packet = crate::sidecar::read_embedded_jpeg_xmp(original)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "no readable standard XMP packet in the JPEG header".to_string())?;
    let mut sc = crate::sidecar::parse_sidecar(&packet, crate::crs::Target::for_photo(photo))?.with_file_orientation(original);
    sc.develop = None;
    sc.plugin_filters = None;
    sc.vignetting_maps.clear();
    sc.analysis = None;
    sc.video_trim = None;
    sc.video_poster = None;
    Ok((sc, original.to_owned()))
}

/// Preview the actual changes an embedded-XMP import would make. No sync baseline exists,
/// and unstated fields are not compared: no conclusion about which side is newer is possible.
fn preview_embedded_jpeg(s: &mut Session, p: &Value) -> Result<Value> {
    let mut photos = Vec::new();
    let mut failed = Vec::new();
    let only_changed = p.get("onlyChanged").and_then(Value::as_bool).unwrap_or(false);
    for id in s.targets(p)? {
        let result = (|| -> std::result::Result<_, String> {
            let (sc, from) = embedded_jpeg_data(s, id)?;
            let photo = s.catalog.photo(id).ok_or_else(|| "photo not found".to_string())?;
            let mut after = (**photo).clone();
            let sc = sc.resolve_label(&s.catalog);
            crate::sidecar::merge_into(&mut after, &sc, &(s.clock)());
            // Compare the same catalog fields that sidecar_op will commit. Serializing the
            // metadata object also exposes individual fields, rather than an opaque boolean.
            let before_meta = serde_json::to_value(&photo.meta).map_err(|e| e.to_string())?;
            let after_meta = serde_json::to_value(&after.meta).map_err(|e| e.to_string())?;
            let before_meta = before_meta.as_object().ok_or_else(|| "could not inspect catalog metadata".to_string())?;
            let after_meta = after_meta.as_object().ok_or_else(|| "could not inspect imported metadata".to_string())?;
            let mut changes = Vec::new();
            let keys: std::collections::BTreeSet<_> = before_meta.keys().chain(after_meta.keys()).collect();
            for key in keys {
                let before = before_meta.get(key).unwrap_or(&Value::Null);
                let after = after_meta.get(key).unwrap_or(&Value::Null);
                if before != after {
                    changes.push(json!({"field": key, "catalog": before, "imported": after}));
                }
            }
            for (field, before, after) in [
                ("rating", json!(photo.rating), json!(after.rating)),
                ("flag", json!(photo.flag), json!(after.flag)),
                ("label", json!(photo.label), json!(after.label)),
                ("captured", json!(&photo.captured), json!(&after.captured)),
            ] {
                if before != after {
                    changes.push(json!({"field": field, "catalog": before, "imported": after}));
                }
            }
            Ok((from, changes))
        })();
        match result {
            Ok((from, changes)) => {
                if !only_changed || !changes.is_empty() {
                    photos.push(json!({"id": id.0, "from": from, "wouldChange": !changes.is_empty(), "changes": changes, "newer": "unknown"}));
                }
            }
            Err(error) => failed.push(json!({"id": id.0, "error": error})),
        }
    }
    Ok(json!({"photos": photos, "failed": failed}))
}

/// Explicitly import JPEG-embedded XMP, never a sidecar. This is a partial metadata import:
/// absent fields stay in the catalog and develop/plugin settings are intentionally left alone.
fn read_embedded_jpeg(s: &mut Session, p: &Value) -> Result<Value> {
    if p.get("confirm").and_then(Value::as_bool) != Some(true) {
        return Err(bad("photo.readEmbeddedJpegMetadata", "set confirm to true to overwrite stated catalog fields from embedded JPEG XMP"));
    }
    s.settle_sidecar_writes()?;
    let mut ops = Vec::new();
    let mut read = Vec::new();
    let mut failed = Vec::new();
    for id in s.targets(p)? {
        match embedded_jpeg_data(s, id).and_then(|(sc, from)| s.sidecar_op(id, sc).map(|op| (op, from)).map_err(|e| e.to_string())) {
            Ok((op, from)) => {
                ops.push(op);
                read.push(json!({"id": id.0, "from": from}));
            }
            Err(error) => failed.push(json!({"id": id.0, "error": error})),
        }
    }
    if !ops.is_empty() {
        s.commit("Read Embedded JPEG Metadata", Op::Batch { ops })?;
        // Importing from the image must not write or falsely stamp an existing sidecar.
        s.skip_auto_write = true;
    }
    Ok(json!({"read": read, "failed": failed}))
}

/// `photo.autoReadMetadata`: read the sidecars that changed on disk (another app edited them)
/// while the photo is unchanged in the catalog since the last sync, through Read Metadata from
/// File (one undo step, journaled). Photos changed on both sides keep their conflict.
fn auto_read(s: &mut Session, p: &Value) -> Result<Value> {
    use lcc_catalog::XmpStatus;
    let ids = s.targets(p)?;
    let mut changed = Vec::new();
    let mut conflicts = Vec::new();
    let mut incomplete = Vec::new();
    for id in ids {
        match s.xmp_status(id) {
            XmpStatus::ChangedOnDisk if !s.sidecar_complete(id) => {
                incomplete.push(json!({"id": id.0, "error": "the sidecar is empty or incomplete (still being written?)"}))
            }
            XmpStatus::ChangedOnDisk => changed.push(id.0),
            XmpStatus::Conflict => conflicts.push(id.0),
            _ => {}
        }
    }
    let mut out =
        if changed.is_empty() { json!({"read": [], "failed": []}) } else { s.execute("photo.readMetadataFromFile", &json!({"ids": changed}))? };
    if let Some(f) = out.get_mut("failed").and_then(Value::as_array_mut) {
        f.extend(incomplete);
    }
    out["conflicts"] = json!(conflicts);
    Ok(out)
}

fn status(s: &mut Session, p: &Value) -> Result<Value> {
    let mut counts = serde_json::Map::new();
    let photos: Vec<Value> = s
        .targets(p)?
        .into_iter()
        .map(|id| {
            let st = serde_json::to_value(s.xmp_status(id)).unwrap_or_default();
            let key = st.as_str().unwrap_or("unknown").to_string();
            let n = counts.get(&key).and_then(Value::as_u64).unwrap_or(0);
            counts.insert(key, json!(n + 1));
            json!({"id": id.0, "status": st})
        })
        .collect();
    Ok(json!({"photos": photos, "counts": counts}))
}

fn prefs(s: &mut Session, p: &Value) -> Result<Value> {
    // (a change of naming applies to writes made from now on)
    s.settle_sidecar_writes()?;
    if let Some(a) = p.get("autoWrite").and_then(Value::as_bool) {
        s.xmp.auto_write = a;
    }
    if let Some(a) = p.get("autoRead").and_then(Value::as_bool) {
        s.xmp.auto_read = a;
    }
    if let Some(a) = p.get("writeBrowsed").and_then(Value::as_bool) {
        s.xmp.write_browsed = a;
    }
    if let Some(a) = p.get("writeAnalysis").and_then(Value::as_bool) {
        s.xmp.write_analysis = a;
    }
    if let Some(n) = str_param(p, "naming") {
        s.xmp.naming = match n {
            "stem" => SidecarNaming::Stem,
            "full" => SidecarNaming::Full,
            other => return Err(bad("library.xmpPreferences", format!("unknown naming `{other}` (stem|full)"))),
        };
    }
    if p.as_object().is_some_and(|o| !o.is_empty()) {
        s.save_prefs()?;
    }
    Ok(serde_json::to_value(s.xmp).unwrap_or_default())
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "photo.saveMetadataToFile",
            "Save Metadata to File",
            ["Metadata"],
            Some("Cmd+S"),
            "{ids?}: writes each photo's XMP sidecar (metadata + develop settings) next to the original, merged into an existing one (other apps' data kept; an unreadable one is backed up first) → {written: [path], merged: [path], backups: [{path, backup}], failed}",
            has_selection,
            save
        ),
        cmd!(
            query "photo.previewEmbeddedJpegMetadata",
            "Preview Embedded JPEG Metadata Import",
            [],
            None,
            "{ids?, onlyChanged?: bool}: preview fields a JPEG's embedded XMP would change in the catalog, ignoring sidecars. Unstated fields are not compared, and newer is unknown; no file or catalog is changed → {photos: [{id, from, wouldChange, changes: [{field, catalog, imported}], newer}], failed}",
            always,
            preview_embedded_jpeg
        ),
        cmd!(
            "photo.readEmbeddedJpegMetadata",
            "Read Embedded JPEG Metadata",
            [],
            None,
            "{ids?, confirm: true}: explicitly imports stated metadata from each JPEG's first standard embedded XMP packet, ignoring sidecars; unstated fields and develop settings are kept, one undo step; no file is written → {read, failed}. This does not import Exif/IPTC-only fields or establish a sync baseline",
            has_selection,
            read_embedded_jpeg
        ),
        cmd!(
            "photo.readMetadataFromFile",
            "Read Metadata from File",
            ["Metadata"],
            None,
            "{ids?}: reads each photo's XMP sidecar, or embedded XMP in raw/DNG and JPEG files when no sidecar exists: metadata and develop settings, one undo step; never writes the sidecar, even with auto-write on; JPEG uses the first complete standard XMP APP1 before SOS/EOI, within 16 MiB of headers and 4096 marker/fill steps; an unreadable sidecar fails without embedded fallback → {read, failed, warnings?: [{path, code, profile?, mode?, fields?}]}",
            has_selection,
            read
        ),
        cmd!(
            "photo.autoReadMetadata",
            "Read Changed Metadata Files",
            [],
            None,
            "{ids?}: reads the XMP sidecars that changed on disk (another app edited them) of photos unchanged in the catalog since the last sync, through Read Metadata from File (one undo step); photos changed on both sides are left as conflicts. The app runs it when a sidecar check finds such a change and library.xmpPreferences autoRead is on → {read, failed, conflicts: [id], warnings?}",
            always,
            auto_read
        ),
        cmd!(
            query "photo.xmpStatus",
            "Metadata File Status",
            [],
            None,
            "{ids?}: per photo: unknown (never read from / written to its XMP) | inSync | changedInCatalog | changedOnDisk | conflict → {photos: [{id, status}], counts}",
            always,
            status
        ),
        cmd!(
            "library.xmpPreferences",
            "XMP Sidecar Preferences",
            [],
            None,
            "{autoWrite?: bool, autoRead?: bool (default on: read sidecars other apps changed when the photo is unchanged in the catalog), naming?: stem (IMG_1.xmp, default) | full (IMG_1.CR3.xmp), writeBrowsed?: bool (auto-write also for photos only browsed in a folder, not added yet; default off: nothing is written into the folder until they are added), writeAnalysis?: bool (write Image Quality Scanner and Assisted Culling scores into sidecars as lc:quality*/lc:cullScore/…, read back on import and Read Metadata from File; default off; exports never carry them)} → current preferences (saved with the library)",
            always,
            prefs
        ),
        cmd!(
            "library.retrySidecars",
            "Write Waiting XMP Sidecars",
            [],
            None,
            "{}: writes again the automatic XMP sidecars that failed (folder offline, read-only or full) whose originals are reachable now → {written, waiting}",
            always,
            |s, _| {
                s.flush_sidecar_writes();
                let written = s.retry_unsaved_sidecars();
                Ok(json!({"written": written, "waiting": s.unsaved_sidecars()}))
            }
        ),
        cmd!("library.toggleAutoWriteXmp", "Automatically Write Changes into XMP", ["Metadata"], None, "{} → {autoWrite}", always, |s, _| {
            let on = !s.xmp.auto_write;
            prefs(s, &json!({"autoWrite": on}))
        }),
    ]
}
