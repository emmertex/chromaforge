//! Example plug-in: converting raws as they are imported, handing work to a job handler, and
//! importing a folder. Build: `cargo build --release --target wasm32-unknown-unknown`, then install
//! `target/wasm32-unknown-unknown/release/convert_tools.wasm` from the Plug-in Manager. Needs the
//! `importFiles`, `convert`, `programRun`, `jobSpawn` and `libraryImport` hosts.
//!
//! - **Settings**: *Convert files with these extensions* (comma-separated, say `cr2, nef`),
//!   *Converter* (`built-in`, the app's own DNG converter, or `program`, an installed converter
//!   declared in the manifest with `"hooks": true`) and *Inbox folder* (a `folder` setting).
//! - **Before import** (`hooks.beforeImport`): a file with one of those extensions, in an import
//!   that copies (`req.import_mode()` `copy` or `move`), is converted into the import's scratch
//!   folder (`req.tmp_dir()`): with the built-in converter by `host::convert_to_dng`, or with the
//!   program by `host::program_run` (it writes `out.dng` in its own run folder, which lives only
//!   until the call ends, so the hook copies it out with `host::copy`). The reply
//!   `replace_with(dng, true)` imports the DNG instead, and the host deletes it once the import has
//!   copied it into the library. An import that adds files where they are keeps the original (a
//!   scratch file would be gone after it), and so does any failure: an import is never failed by
//!   its hooks.
//! - **After import** (`hooks.afterImport`): finds the photos a plug-in converted
//!   (`imported_from(photo)` with `replaced_from`) and queues one item for its job handler
//!   (`job::spawn`), so the hook returns at once.
//! - **The job handler** (`hooks.job`): records each converted photo's original in the read-only
//!   *Converted from* field, ten photos per call, with progress and cancel, going on with
//!   `job::continue_with`. That is little work, to show the hand-off: a real plug-in copies to an
//!   archive or uploads here, where its calls' time doesn't hold up an import.
//! - **Import Inbox…** (menu command): imports the chosen inbox folder with `host::library_import`
//!   (`copy` or `add`), into the album it was started from; no plug-in's import hooks are asked.

use lcc_plugin_sdk::serde_json::{Value, json};
use lcc_plugin_sdk::{Request, export_plugin, host, imported_from, job, replace_with};

const MANIFEST: &str = r#"{
  "id": "org.example.convert-tools",
  "name": "Convert Tools (example)",
  "version": "1.0.0",
  "requires": ["settings", "programs", "beforeImport", "afterImport", "importFiles", "fsFiles", "folderSettings",
               "convert", "programRun", "jobSpawn", "libraryImport"],
  "description": "Converts raws to DNG as they are imported, records what each came from, and imports an inbox folder",
  "author": "the app's authors",
  "license": "MIT",
  "permissions": {
    "libraryImport": true,
    "programs": [{"id": "converter", "name": "DNG Converter (example)", "macBundleIds": ["org.example.dngconv"],
                  "windowsExe": "dngconv.exe", "linuxExe": "dngconv", "hooks": true}]
  },
  "settings": [
    {"key": "extensions", "label": "Convert files with these extensions", "type": "text", "default": ""},
    {"key": "converter", "label": "Converter", "type": "choice", "options": ["built-in", "program"], "default": "built-in"},
    {"key": "inbox", "label": "Inbox folder", "type": "folder"}
  ],
  "hooks": {"beforeImport": true, "afterImport": true, "job": true},
  "metadataFields": [{"key": "convertedFrom", "label": "Converted from", "type": "text", "readOnly": true}],
  "commands": [
    {"id": "inbox", "label": "Import Inbox…",
     "dialog": [{"key": "mode", "label": "Import by", "type": "choice", "options": ["copy", "add"], "default": "copy"}]}
  ]
}"#;

/// Photos the job handler records per call.
const PER_CALL: usize = 10;

fn handle(req: &Request) -> Result<Value, String> {
    match req.hook() {
        "beforeImport" => before_import(req),
        "afterImport" => after_import(req),
        "job" => record(req),
        "command" if req.command() == "inbox" => import_inbox(req),
        other => Err(format!("unsupported hook {other}")),
    }
}

/// The extension of `path`, lower case.
fn ext_of(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

/// `path`'s file name without its extension.
fn stem_of(path: &str) -> &str {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    name.rsplit_once('.').map_or(name, |(s, _)| s)
}

/// The extensions the *Convert* setting lists, lower case.
fn wanted(settings: &Value) -> Vec<String> {
    settings["extensions"]
        .as_str()
        .unwrap_or("")
        .split(',')
        .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|e| !e.is_empty() && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .collect()
}

/// Converts a listed raw into the scratch folder and imports the DNG instead; anything else, or
/// any failure, imports the file as it is.
fn before_import(req: &Request) -> Result<Value, String> {
    let settings = host::settings()?;
    let path = req.path();
    if !wanted(&settings).contains(&ext_of(path)) {
        return Ok(json!({}));
    }
    if req.import_mode() == "add" {
        host::log(&format!("{path}: kept, an import that adds files where they are can't take a converted copy"));
        return Ok(json!({}));
    }
    let tmp = req.tmp_dir();
    if tmp.is_empty() {
        return Ok(json!({}));
    }
    // one scratch folder per import: give each file a name of its own
    let mut out = format!("{tmp}/{}.dng", stem_of(path));
    let mut n = 1;
    while host::stat(&out)?.is_some() {
        n += 1;
        out = format!("{tmp}/{}-{n}.dng", stem_of(path));
    }
    let made = match settings["converter"].as_str() {
        Some("program") => with_program(path, &out),
        _ => host::convert_to_dng(path, &out).map(|_| ()),
    };
    match made {
        Ok(()) => {
            host::log(&format!("{path} → {out}"));
            Ok(replace_with(&out, true))
        }
        Err(e) => {
            host::log(&format!("{path}: not converted, the original imports ({e})"));
            Ok(json!({}))
        }
    }
}

/// Runs the declared converter on `path` to its end and copies what it made to `out`.
fn with_program(path: &str, out: &str) -> Result<(), String> {
    let ran = host::program_run("converter", &["-o", "{tmpDir}/out.dng", path], json!({}), None)?;
    if let Some(code) = ran["code"].as_i64().filter(|c| *c != 0) {
        return Err(format!("the converter exited with {code}"));
    }
    let made = format!("{}/out.dng", ran["tmpDir"].as_str().unwrap_or(""));
    // the run's folder goes when this call ends: copy the result out now
    host::copy(&made, out, None, false).map(|_| ())
}

/// Queues the converted photos for the job handler.
fn after_import(req: &Request) -> Result<Value, String> {
    let items: Vec<Value> = req
        .imported()
        .into_iter()
        .filter_map(|photo| {
            let id = photo.get("id").map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_string))?;
            let original = imported_from(photo)?.replaced_from?;
            Some(json!({"photo": id, "from": original}))
        })
        .collect();
    if items.is_empty() {
        return Ok(json!({}));
    }
    let n = items.len();
    job::spawn(&format!("Record {n} converted photo(s)"), json!({"items": items, "next": 0}))?;
    Ok(json!({"message": format!("Recording {n} converted photo(s) in the background")}))
}

/// One call of queued work: up to [`PER_CALL`] photos, then on with the rest.
fn record(req: &Request) -> Result<Value, String> {
    let state = req.state();
    let items = state["items"].as_array().cloned().unwrap_or_default();
    let start = state["next"].as_u64().unwrap_or(0) as usize;
    let total = items.len() as u64;
    let mut next = start;
    for item in items.iter().skip(start).take(PER_CALL) {
        if job::cancelled() {
            return Ok(json!({"message": format!("Stopped after {next} of {total} photos")}));
        }
        let (Some(photo), Some(from)) = (item["photo"].as_str(), item["from"].as_str()) else {
            job::item_failed("an item without a photo or a file");
            next += 1;
            continue;
        };
        job::detail(from);
        match host::ns_set(photo, "convertedFrom", json!(from)) {
            Ok(()) => job::item_done(),
            Err(e) => job::item_failed(&format!("{photo}: {e}")),
        }
        next += 1;
        job::progress(next as u64, total);
    }
    if next < items.len() {
        return Ok(job::continue_with(json!({"items": items, "next": next})));
    }
    Ok(json!({"message": format!("Recorded {total} converted photo(s)")}))
}

/// Imports the chosen inbox folder.
fn import_inbox(req: &Request) -> Result<Value, String> {
    let Some(inbox) = host::chosen_folder("inbox") else {
        return Ok(json!({"message": "Choose an inbox folder on the plug-in's Settings tab first."}));
    };
    let mode = match req.arg("mode").as_str() {
        Some("add") => "add",
        _ => "copy",
    };
    let r = host::library_import(&[inbox.as_str()], mode, req.source_album())?;
    let count = |k: &str| r[k].as_array().map_or(0, Vec::len);
    Ok(json!({
        "message": format!("Imported {} photo(s); {} already in the library, {} failed", count("imported") + count("restored"),
            count("duplicates"), count("failed")),
        "imported": r["imported"]
    }))
}

export_plugin!(MANIFEST, handle);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions_and_names() {
        assert_eq!(ext_of("/a/IMG_1.CR2"), "cr2");
        assert_eq!(ext_of("/a.b/IMG"), "");
        assert_eq!(stem_of("C:\\x\\IMG_1.NEF"), "IMG_1");
        assert_eq!(wanted(&json!({"extensions": " .CR2, nef,, bad ext!"})), vec!["cr2".to_string(), "nef".to_string()]);
        assert!(wanted(&json!({})).is_empty());
    }
}
