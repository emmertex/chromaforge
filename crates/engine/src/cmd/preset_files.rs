//! Preset files: import `.lcpreset`, XMP, `.lrtemplate`, DNG-preset, Luminar looks and zip bundles; export `.lcpreset`.

use serde_json::{Value, json};

use super::mask_effect_files as mef;
use super::{CommandSpec, always, bad, cmd, str_param};
use crate::preset_import::{group_from_dir, read_presets};
use crate::presets::{LCPRESET_EXT, expand_preset_paths_with_seen, to_lcpreset};
use crate::{Result, Session};

fn strings(p: &Value, key: &str) -> Option<Vec<String>> {
    p.get(key).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
}

fn import(s: &mut Session, p: &Value) -> Result<Value> {
    let paths = strings(p, "paths").filter(|v| !v.is_empty()).ok_or_else(|| bad("preset.import", "no paths"))?;
    let group = str_param(p, "group").map(str::trim).filter(|g| !g.is_empty()).map(str::to_string);
    let dry = p.get("dryRun").and_then(Value::as_bool).unwrap_or(false);
    let mut imported = Vec::new();
    let mut failed = Vec::new();
    let mut skipped = 0usize;
    // local adjustment (brush) presets — Lightroom's .lrtemplate, Camera Raw's local .xmp, our
    // .lceffect, also inside zips — become mask effects
    let mut effects = Vec::new();
    let mut effect_failed = Vec::new();
    // metadata and export presets (Lightroom Classic .lrtemplate, XMP metadata templates, ours)
    // (one cap over the whole import, shared with metadata.importPresets)
    let mut meta = super::metadata_files::Gathered::default();
    let mut export_found = Vec::new();
    // every file's presets, added in one go below (adding one at a time indexed the library each time)
    let mut pending: Vec<(lcc_develop::Preset, Value)> = Vec::new();
    let mut seen_dirs = std::collections::HashSet::new();
    for top in &paths {
        let from_dir = std::path::Path::new(top).is_dir();
        for f in expand_preset_paths_with_seen(std::slice::from_ref(top), &mut seen_dirs) {
            // presets in a folder go to a group named after it (unless the file names its own)
            // the path from the imported folder (inclusive) to the file's folder
            let base = std::path::Path::new(top).parent().unwrap_or(std::path::Path::new(""));
            let rel = std::path::Path::new(&f).parent().and_then(|d| d.strip_prefix(base).ok()).map(|d| d.to_string_lossy().to_string());
            let rel = rel.filter(|_| from_dir);
            let bytes = match mef::read_capped(&f) {
                Ok(b) => b,
                Err(e) => {
                    failed.push(json!([f, e]));
                    continue;
                }
            };
            let lower = f.to_ascii_lowercase();
            // an XMP look with a colour table is a profile (`profile.import`), not a preset
            if lower.ends_with(".xmp") && crate::xmp_look::is_look(&String::from_utf8_lossy(&bytes)) {
                continue;
            }
            let is_zip = lower.ends_with(".zip");
            // (a metadata preset file, read or refused: its rows, and what the cap left out, are in `failed`)
            let mut other_kind = meta.read(&f, &bytes, &mut failed);
            match super::export_preset_files::parse_bytes(&f, &bytes) {
                Some(Ok(parsed)) => {
                    super::export_preset_files::gather(&mut export_found, parsed, &f, &mut failed);
                    other_kind = true;
                }
                Some(Err(e)) => {
                    failed.push(json!([f, e]));
                    other_kind = true;
                }
                None => {}
            }
            // a zip may hold develop presets as well
            if other_kind && !is_zip {
                continue;
            }
            let maybe_local = [".lrtemplate", ".xmp", ".zip", ".lceffect"].iter().any(|x| lower.ends_with(x));
            let before = effects.len() + effect_failed.len();
            let local = maybe_local && mef::found_in(&f, &bytes, rel.as_deref().and_then(mef::group_for_dir), &mut effects, &mut effect_failed);
            // a zip may hold develop presets as well
            if local && !lower.ends_with(".zip") {
                continue;
            }
            let dir_group = rel.and_then(|d| group_from_dir(&d));
            let parsed = read_presets(&f, &bytes, dir_group);
            if local && parsed.is_err() && effects.len() + effect_failed.len() > before {
                continue;
            }
            match parsed {
                Ok(list) => {
                    for mut it in list {
                        if let Some(g) = &group {
                            it.preset.group = g.clone();
                        }
                        // the profile it names (issue #1001): one the user imported, or ours for a basic one
                        let mut profile = Value::Null;
                        if let Some((r, _)) = crate::profile_refs::apply(&mut it.preset.settings, &s.lut_profiles) {
                            let look = it.preset.settings["profile"]["look"].clone();
                            it.unmapped.retain(|u| u != "Look");
                            it.unmapped.extend(crate::profile_refs::report(&look, &r));
                            profile = json!({"name": look["name"], "id": it.preset.settings["profile"].get("id")});
                        }
                        let row = json!({"name": it.preset.name, "group": it.preset.group, "file": f, "unmapped": it.unmapped, "profile": profile});
                        pending.push((it.preset, row));
                    }
                }
                Err(e) => failed.push(json!([f, e])),
            }
        }
    }
    // split, not cloned: a large import holds one copy of the parsed presets
    let (presets, rows): (Vec<_>, Vec<_>) = pending.into_iter().unzip();
    let ids = if dry { presets.iter().map(|p| Some(p.id.clone())).collect() } else { s.add_presets_each(presets) };
    for (mut row, id) in rows.into_iter().zip(ids) {
        match id {
            Some(id) => {
                row["id"] = json!(id);
                imported.push(row);
            }
            None => skipped += 1,
        }
    }
    failed.extend(effect_failed.into_iter().map(|(f, e)| json!([f, e])));
    let (effects, dividers) = mef::add_found(s, effects, group.as_deref(), dry)?;
    let (meta_found, meta_left_out) = meta.finish();
    let metadata_presets = super::metadata_files::add_found(s, meta_found, dry)?;
    let export_presets = super::export_preset_files::add_found(s, export_found, dry)?;
    Ok(json!({"imported": imported, "skipped": skipped, "failed": failed, "effects": effects, "effectDividers": dividers,
        "metadataPresets": metadata_presets, "exportPresets": export_presets,
        "metadataPresetsLeftOut": meta_left_out, "warnings": super::metadata_files::cap_warnings(meta_left_out)}))
}

fn export(s: &mut Session, p: &Value) -> Result<Value> {
    let path = str_param(p, "path").filter(|x| !x.trim().is_empty()).ok_or_else(|| bad("preset.export", "missing path"))?;
    let mut path = std::path::PathBuf::from(path);
    if path.extension().is_none() {
        path.set_extension(LCPRESET_EXT);
    }
    let invalid_ids = || bad("preset.export", "`ids` must be an array of preset IDs");
    let ids = match p.get("ids") {
        None | Some(Value::Null) => None,
        Some(Value::Array(ids)) => Some(ids.iter().map(|id| id.as_str().ok_or_else(invalid_ids)).collect::<Result<Vec<_>>>()?),
        Some(_) => return Err(invalid_ids()),
    };
    let group = str_param(p, "group");
    let chosen: Vec<_> = s
        .presets
        .iter()
        .filter(|x| match (&ids, group) {
            (Some(ids), _) => ids.contains(&x.id.as_str()),
            (None, Some(g)) => x.group == g,
            (None, None) => !x.builtin,
        })
        .cloned()
        .collect();
    if chosen.is_empty() {
        return Err(bad("preset.export", "no presets to export (create one first, or pass ids/group)"));
    }
    let target = path.to_string_lossy();
    s.check_write_target(&target).map_err(|e| bad("preset.export", e))?;
    crate::export::write_file_durable(&target, to_lcpreset(&chosen).as_bytes()).map_err(crate::EngineError::Other)?;
    Ok(json!({"path": path.display().to_string(), "count": chosen.len()}))
}

/// `preset.exportXmp`: Lightroom-style XMP preset files, one per preset.
fn export_xmp(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "preset.exportXmp";
    let folder = str_param(p, "folder").filter(|x| !x.trim().is_empty()).ok_or_else(|| bad(C, "missing folder"))?;
    let folder = std::path::PathBuf::from(folder);
    let mut ids = strings(p, "ids").unwrap_or_default();
    if let Some(id) = str_param(p, "id") {
        ids.push(id.to_string());
    }
    if ids.is_empty() {
        return Err(bad(C, "give `id` or `ids`"));
    }
    let chosen: Vec<_> = s.presets.iter().filter(|x| ids.contains(&x.id)).cloned().collect();
    if chosen.is_empty() {
        return Err(bad(C, "no such presets"));
    }
    std::fs::create_dir_all(&folder).map_err(|e| crate::EngineError::Other(format!("{}: {e}", folder.display())))?;
    let mut written = Vec::new();
    let mut used = std::collections::HashSet::new();
    for pr in chosen {
        let (xmp, notes) = crate::preset_xmp::to_xmp(&pr);
        let mut name = crate::presets::slug(&pr.name);
        if name.is_empty() {
            name = "preset".into();
        }
        // two presets with the same name don't overwrite each other
        let mut stem = name.clone();
        let mut n = 2;
        while !used.insert(stem.clone()) {
            stem = format!("{name}-{n}");
            n += 1;
        }
        let path = folder.join(format!("{stem}.xmp"));
        std::fs::write(&path, xmp).map_err(|e| crate::EngineError::Other(format!("{}: {e}", path.display())))?;
        written.push(json!({"id": pr.id, "path": path.display().to_string(), "notes": notes}));
    }
    Ok(json!({"written": written}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "preset.exportXmp",
            "Export Presets as XMP",
            [],
            None,
            "{id | ids: [presetId], folder}: Lightroom-style .xmp presets: AI masks (Subject, Sky, Background, People parts), gradients, luminance ranges, the mask sliders, Curve and Point Color as Lightroom reads them; the full preset in lc:PresetSettings (read back on import) → {written: [{id, path, notes}]} (notes: what Lightroom can't hold)",
            always,
            export_xmp
        ),
        cmd!(
            "preset.import",
            "Import Presets",
            [],
            None,
            "{paths: [file or folder], group?, dryRun?}: .lcpreset, XMP presets, .lrtemplate, photos carrying edits (DNG/JPEG/TIFF \"DNG presets\"), Luminar looks (.lmp, .mplumpack collections) and .zip bundles of these; folders give their name as group; crs: fields mapped per docs/xmp-interop.md; local adjustment presets (Lightroom .lrtemplate, Camera Raw local .xmp, .lceffect) become mask effects (`mask.effects`; divider presets become their groups); a profile the preset names applies when it was imported with profile.import (before or after) → {imported: [{id,name,group,file,unmapped,profile: {name, id}|null}], skipped, failed, effects: [{name,group,file,unmapped}], effectDividers: [{name,group,file}], metadataPresets: [as metadata.importPresets rows], exportPresets: [as export.importPresets rows], metadataPresetsLeftOut: metadata presets the 10000-per-import cap left out, warnings: [{code: \"metadataPresetCapReached\", limit, leftOut}]}; Lightroom Classic metadata and export presets, XMP metadata templates, .lcmeta and .lcexport files become metadata / export presets",
            always,
            import
        ),
        cmd!(
            "preset.export",
            "Export Presets",
            [],
            None,
            "{path, ids?: [presetId], group?: name} (default: all user presets) → {path, count}; writes a .lcpreset JSON file",
            always,
            export
        ),
    ]
}
