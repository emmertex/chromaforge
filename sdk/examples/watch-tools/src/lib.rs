//! Example plug-in: background work. Build: `cargo build --release --target
//! wasm32-unknown-unknown`, then install `target/wasm32-unknown-unknown/release/watch_tools.wasm`
//! from the Plug-in Manager. Needs the `fsFiles`, `folderSettings`, `watch` and `timers` hosts.
//!
//! Its manifest names no folder: the user picks an inbox and a report folder on its Settings tab.
//! Background work starts only from one of its commands; after that it keeps going (and resumes
//! when the app starts) until **Stop Watching** or **Stop** in the Plug-in Manager ends it.
//!
//! - **Settings**: *Inbox folder* (a `folder` setting, read), *Report folder* (a `folder` setting
//!   with `write`), *File patterns* (comma-separated, `*` and `?`, case ignored), *Look in
//!   subfolders* and *Report every (minutes)*.
//! - **Watch Inbox** (menu command): watches the inbox for new files matching the patterns
//!   (`background::watch`). Each `{"hook": "watch"}` call gets the files that came in and kept their
//!   size (`req.watched_files()`, lent for reading); it reads each file's first bytes
//!   (`host::read`) to tell a raw from a JPEG or HEIF, and adds a line per file to
//!   `inbox-pending.tsv` in the report folder (or, with none chosen, logs it).
//! - **Start Inbox Report** (menu command): a timer (`background::timer`) that, every few minutes,
//!   folds the pending lines into `inbox-report.txt` ("Report 3: 4 files, 96.1 MB (raw 3, jpeg 1)"
//!   and each file) and clears them; a turn with nothing new only logs so.
//! - **Stop Watching** (menu command): stops both (`background::stop_watch`, `stop_timer`).
//! - **Background Status** (menu command): what runs (`background::list`).
//!
//! A hook's work must end within the call's time limit; a watch that hands over a great many large
//! files would queue them for a job handler instead (`job::spawn`, see `convert-tools`).

use lcc_plugin_sdk::serde_json::{Value, json};
use lcc_plugin_sdk::{Request, WatchedFile, background, export_plugin, host};

const MANIFEST: &str = r#"{
  "id": "org.example.watch-tools",
  "name": "Inbox Watcher (example)",
  "requires": ["settings", "fsFiles", "folderSettings", "watch", "timers"],
  "author": "the app's authors",
  "settings": [
    {"key": "inbox", "label": "Inbox folder", "type": "folder"},
    {"key": "report", "label": "Report folder", "type": "folder", "write": true},
    {"key": "patterns", "label": "File patterns", "type": "text", "default": "*.cr3, *.cr2, *.nef, *.arw, *.raf, *.dng, *.jpg, *.heic"},
    {"key": "subfolders", "label": "Look in subfolders", "type": "bool", "default": false},
    {"key": "minutes", "label": "Report every (minutes)", "type": "number", "min": 1, "max": 1440, "default": 15}
  ],
  "hooks": {"watch": true, "timer": true},
  "commands": [
    {"id": "watch", "label": "Watch Inbox", "menu": "Examples"},
    {"id": "report", "label": "Start Inbox Report", "menu": "Examples"},
    {"id": "stop", "label": "Stop Watching", "menu": "Examples"},
    {"id": "status", "label": "Background Status", "menu": "Examples"}
  ]
}"#;

/// The watch's and the timer's names (the plug-in's own ids for them).
const WATCH: &str = "inbox";
const TIMER: &str = "report";
/// Where the watch hook notes new files, and the report the timer folds them into.
const PENDING: &str = "inbox-pending.tsv";
const REPORT: &str = "inbox-report.txt";

fn handle(req: &Request) -> Result<Value, String> {
    match (req.hook(), req.command()) {
        ("command", "watch") => start_watch(),
        ("command", "report") => start_report(),
        ("command", "stop") => stop(),
        ("command", "status") => status(),
        ("watch", _) => new_files(req),
        ("timer", _) => report(req),
        (hook, command) => Err(format!("unsupported request {hook} {command}")),
    }
}

/// `folder/name`, with the separator the folder already uses.
fn join(folder: &str, name: &str) -> String {
    let sep = if folder.contains('\\') && !folder.contains('/') { '\\' } else { '/' };
    format!("{}{sep}{name}", folder.trim_end_matches(['/', '\\']))
}

/// The patterns setting as a list: comma-separated, blanks dropped.
fn patterns() -> Vec<String> {
    let text = host::setting("patterns");
    text.as_str().unwrap_or_default().split(',').map(str::trim).filter(|p| !p.is_empty()).map(str::to_string).collect()
}

fn start_watch() -> Result<Value, String> {
    let Some(inbox) = host::chosen_folder("inbox") else {
        return Ok(json!({"message": "Choose the inbox folder on the plug-in's Settings tab first"}));
    };
    let patterns = patterns();
    let subfolders = host::setting("subfolders").as_bool().unwrap_or(false);
    let refs: Vec<&str> = patterns.iter().map(String::as_str).collect();
    let started = background::watch(WATCH, &inbox, subfolders, &refs)?;
    let what = if patterns.is_empty() { "every file".to_string() } else { patterns.join(", ") };
    let message = format!("Watching {} for {what}", started["path"].as_str().unwrap_or(&inbox));
    host::log(&message);
    Ok(json!({"message": message, "watch": started}))
}

fn start_report() -> Result<Value, String> {
    let Some(folder) = host::chosen_folder("report") else {
        return Ok(json!({"message": "Choose the report folder on the plug-in's Settings tab first"}));
    };
    let minutes = host::setting("minutes").as_f64().unwrap_or(15.0);
    let every = background::timer(TIMER, minutes * 60.0)?;
    let message = format!("Writing {} every {} minutes", join(&folder, REPORT), every.div_ceil(60));
    host::log(&message);
    Ok(json!({"message": message, "everySeconds": every}))
}

fn stop() -> Result<Value, String> {
    let watched = background::stop_watch(WATCH)?;
    let timed = background::stop_timer(TIMER)?;
    let message = match (watched, timed) {
        (false, false) => "Nothing was running",
        (true, false) => "Stopped watching the inbox",
        (false, true) => "Stopped the report",
        (true, true) => "Stopped watching the inbox and the report",
    };
    Ok(json!({"message": message}))
}

fn status() -> Result<Value, String> {
    let list = background::list()?;
    let count = |key: &str| list[key].as_array().map_or(0, Vec::len);
    let message = match (count("watches"), count("timers")) {
        (0, 0) => "Nothing runs in the background".to_string(),
        (w, t) => format!("{w} folder(s) watched, {t} timer(s) running"),
    };
    Ok(json!({"message": message, "background": list}))
}

/// What a file is, from its first bytes: `raw` (TIFF-based or Canon CR3), `jpeg`, `heif` or
/// `other`.
fn kind(head: &[u8]) -> &'static str {
    let brand = head.get(4..12);
    match head {
        [0xFF, 0xD8, 0xFF, ..] => "jpeg",
        [b'I', b'I', 0x2A, 0, ..] | [b'M', b'M', 0, 0x2A, ..] | [b'I', b'I', b'R', b'O', ..] | [b'I', b'I', b'U', 0, ..] => "raw",
        _ if brand == Some(b"ftypcrx ") => "raw",
        _ if brand.is_some_and(|b| b.starts_with(b"ftyphei") || b.starts_with(b"ftypmif1")) => "heif",
        _ => "other",
    }
}

/// `{"hook": "watch"}`: notes each new file, with its kind, for the next report.
fn new_files(req: &Request) -> Result<Value, String> {
    if req.watch_id() != WATCH {
        return Ok(json!({}));
    }
    let files: Vec<WatchedFile> = req.watched_files();
    let mut lines = String::new();
    for f in &files {
        // the file is lent to this call for reading: its first bytes say what it is
        let k = host::read(&f.path, 0, 16).map_or("unreadable", |c| kind(&c.data));
        lines.push_str(&format!("{k}\t{}\t{}\n", f.size, f.path.replace(['\t', '\n'], " ")));
    }
    host::log(&format!("{} new file(s) in {}", files.len(), req.path()));
    let Some(folder) = host::chosen_folder("report") else {
        for l in lines.lines() {
            host::log(l);
        }
        return Ok(json!({"noted": files.len()}));
    };
    let pending = join(&folder, PENDING);
    let before = if host::exists(&pending)? { host::read_text(&pending)? } else { String::new() };
    host::write_text(&pending, &(before + &lines))?;
    Ok(json!({"noted": files.len()}))
}

/// `{"hook": "timer"}`: folds the pending lines into the report and clears them.
fn report(req: &Request) -> Result<Value, String> {
    if req.timer_id() != TIMER {
        return Ok(json!({}));
    }
    let Some(folder) = host::chosen_folder("report") else {
        host::log("No report folder is chosen: nothing written");
        return Ok(json!({}));
    };
    let pending = join(&folder, PENDING);
    let lines = if host::exists(&pending)? { host::read_text(&pending)? } else { String::new() };
    let entries: Vec<(&str, u64, &str)> = lines
        .lines()
        .filter_map(|l| {
            let mut parts = l.splitn(3, '\t');
            Some((parts.next()?, parts.next()?.parse().ok()?, parts.next()?))
        })
        .collect();
    if entries.is_empty() {
        host::log("No new files since the last report");
        return Ok(json!({"reported": 0}));
    }
    let path = join(&folder, REPORT);
    let mut text = if host::exists(&path)? { host::read_text(&path)? } else { String::new() };
    let number = text.lines().filter(|l| l.starts_with("Report ")).count() + 1;
    let bytes: u64 = entries.iter().map(|e| e.1).sum();
    let mut kinds: Vec<(&str, usize)> = Vec::new();
    for (k, _, _) in &entries {
        match kinds.iter_mut().find(|(have, _)| have == k) {
            Some((_, n)) => *n += 1,
            None => kinds.push((k, 1)),
        }
    }
    let by_kind = kinds.iter().map(|(k, n)| format!("{k} {n}")).collect::<Vec<_>>().join(", ");
    text.push_str(&format!("Report {number}: {} files, {:.1} MB ({by_kind})\n", entries.len(), bytes as f64 / 1e6));
    for (k, size, file) in &entries {
        text.push_str(&format!("  {file} ({k}, {size} bytes)\n"));
    }
    host::write_text(&path, &text)?;
    host::remove(&pending)?;
    host::log(&format!("Report {number}: {} files", entries.len()));
    Ok(json!({"reported": entries.len()}))
}

export_plugin!(package: MANIFEST, handle);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_from_first_bytes() {
        assert_eq!(kind(&[0xFF, 0xD8, 0xFF, 0xE1]), "jpeg");
        assert_eq!(kind(b"II*\0\x08\0\0\0"), "raw");
        assert_eq!(kind(b"MM\0*\0\0\0\x08"), "raw");
        assert_eq!(kind(b"\0\0\0\x18ftypcrx \0\0\0\x01"), "raw");
        assert_eq!(kind(b"\0\0\0\x18ftypheic\0\0\0\0"), "heif");
        assert_eq!(kind(b""), "other");
        assert_eq!(kind(b"hello"), "other");
    }
}
