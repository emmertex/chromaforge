//! Commands for the metadata inside image files (issue #2258): check it against the catalog, read it into the catalog,
//! write it from the catalog, let the newer side win, write what waits, report and show the photos by how they stand,
//! and the preferences. The work is [`crate::embedded_sync`]'s.

use lcc_catalog::{EmbeddedProblem, EmbeddedState, Photo, PhotoId};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, bool_opt, cmd, only_keys, save_prefs_or_restore, str_req};
use crate::embedded_sync::{MAX_ROWS, Mode, count, counts_json, targets};
use crate::{Result, Session};

/// Image files are read and written by the desktop app only.
fn native(_: &Session) -> std::result::Result<(), String> {
    if cfg!(target_arch = "wasm32") { Err("needs the desktop app".into()) } else { Ok(()) }
}

/// Why the last read or write of the photo's own file was refused. A stamp carried by a photo that takes no part
/// says nothing of it: a virtual copy starts with its master's, and a photo keeps its own when it is deleted.
fn own_problem(photo: &Photo) -> Option<EmbeddedProblem> {
    if photo.embedded_unsupported().is_some() {
        return None;
    }
    photo.embedded.as_ref().and_then(|stamp| stamp.problem)
}

/// `photo.embeddedMetadataStatus`: how each photo stands by its stamp. No file is read.
fn status(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.embeddedMetadataStatus";
    only_keys(p, C, &["ids", "id", "scope"])?;
    let ids = targets(s, C, p)?;
    let mask = s.embedded.mask();
    let mut counts = [0usize; 8];
    let mut photos = Vec::new();
    let (mut pending, mut truncated) = (0usize, false);
    let mut seen = std::collections::HashSet::new();
    for id in ids {
        if !seen.insert(id) {
            continue;
        }
        let Some(photo) = s.catalog.photo(id) else { continue };
        let state = s.catalog.embedded_state(photo, mask);
        let waits = s.catalog.embedded_pending(photo, mask);
        count(&mut counts, state);
        if waits {
            pending = pending.saturating_add(1);
        }
        if photos.len() >= MAX_ROWS {
            truncated = true;
            continue;
        }
        let mut row = serde_json::Map::new();
        row.insert("id".into(), json!(id.0));
        row.insert("state".into(), json!(state.key()));
        row.insert("pending".into(), json!(waits));
        if let Some(problem) = own_problem(photo) {
            row.insert("problem".into(), json!(problem.key()));
        }
        photos.push(Value::Object(row));
    }
    Ok(json!({"photos": photos, "counts": counts_json(&counts), "pending": pending, "truncated": truncated}))
}

/// What `library.filterEmbeddedMetadata` shows.
#[derive(Clone, Copy)]
enum Shown {
    /// The photos in this state.
    State(EmbeddedState),
    /// One side changed, both did, or they differ with no baseline to say which.
    Mismatch,
    /// A catalog change waits to be written.
    Pending,
    /// The last read or write of the photo's own file was refused.
    Problem,
}

/// `library.filterEmbeddedMetadata`: shows the catalog photos that stand one way, by their stamps.
fn filter(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "library.filterEmbeddedMetadata";
    only_keys(p, C, &["state"])?;
    let shown = match str_req(p, "state", C)? {
        "inSync" => Shown::State(EmbeddedState::InSync),
        "catalogNewer" => Shown::State(EmbeddedState::CatalogNewer),
        "fileNewer" => Shown::State(EmbeddedState::FileNewer),
        "conflict" => Shown::State(EmbeddedState::Conflict),
        "unknown" => Shown::State(EmbeddedState::Unknown),
        "unsupported" => Shown::State(EmbeddedState::Unsupported),
        "missing" => Shown::State(EmbeddedState::Missing),
        "unreadable" => Shown::State(EmbeddedState::Unreadable),
        "mismatch" => Shown::Mismatch,
        "pending" => Shown::Pending,
        "problem" => Shown::Problem,
        other => {
            return Err(bad(
                C,
                format!(
                    "unknown state `{other}` (catalogNewer|fileNewer|conflict|unknown|mismatch|pending|problem|inSync|unsupported|missing|unreadable)"
                ),
            ));
        }
    };
    let mask = s.embedded.mask();
    let ids: Vec<PhotoId> = s
        .catalog
        .photos()
        .filter(|photo| photo.in_library())
        .filter(|photo| match shown {
            Shown::State(state) => s.catalog.embedded_state(photo, mask) == state,
            Shown::Mismatch => match s.catalog.embedded_state(photo, mask) {
                EmbeddedState::CatalogNewer | EmbeddedState::FileNewer | EmbeddedState::Conflict => true,
                // (a photo never checked is unknown too, and is no mismatch anyone has seen: its stamp, if any, says
                // nothing of the file)
                EmbeddedState::Unknown => photo.embedded.as_ref().is_some_and(|stamp| !stamp.file.is_empty()),
                _ => false,
            },
            Shown::Pending => s.catalog.embedded_pending(photo, mask),
            Shown::Problem => own_problem(photo).is_some(),
        })
        .map(|photo| photo.id)
        .collect();
    let n = ids.len();
    // (a fixed list, as Find Similar's: an empty one shows no photos, not all of them)
    s.show_only(ids);
    Ok(json!({"photos": n}))
}

/// `library.embeddedMetadataPreferences`: reads the preferences, after setting the ones the call names.
fn prefs(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "library.embeddedMetadataPreferences";
    only_keys(p, C, &["writeOnClose", "rating", "label", "pick", "title", "caption", "keywords", "people", "creator", "copyright", "gps"])?;
    let before = s.embedded;
    let mut next = before;
    for (key, on) in [
        ("writeOnClose", &mut next.write_on_close),
        ("rating", &mut next.rating),
        ("label", &mut next.label),
        ("pick", &mut next.pick),
        ("title", &mut next.title),
        ("caption", &mut next.caption),
        ("keywords", &mut next.keywords),
        ("people", &mut next.people),
        ("creator", &mut next.creator),
        ("copyright", &mut next.copyright),
        ("gps", &mut next.gps),
    ] {
        if let Some(value) = bool_opt(p, key, C)? {
            *on = value;
        }
    }
    s.embedded = next;
    if p.as_object().is_some_and(|o| !o.is_empty()) {
        save_prefs_or_restore(s, |s| &mut s.embedded, before)?;
    }
    Ok(serde_json::to_value(s.embedded).unwrap_or_default())
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "photo.checkEmbeddedMetadata",
            "Check Metadata in Image Files",
            ["Metadata", "Image File Metadata"],
            None,
            "{ids? | scope?: selection|view|all | folder? | album?, background?: false}: reads the metadata inside each JPEG original (header only; sidecars are ignored), compares it with the catalog per category and records what it saw; changes no metadata and no file → {command, preview, total, done, cancelled, ids, counts: {inSync, catalogNewer, fileNewer, conflict, unknown, unsupported, missing, unreadable}, photos: [{id, state, changed: [category], why?, error?}], truncated, pending}. Which side is newer comes from the recorded baseline, never from file dates; without one the state is unknown. `pending` counts the photos of the whole catalog that wait to be written. Only JPEG is supported: other formats, virtual copies, browsed photos and previews that stand in for an original kept elsewhere are `unsupported` (`why`: format, virtualCopy, browsed, previewOnly, notAFile, deleted). With `background: true` → {started, total}, then photo.embeddedMetadataPump",
            native,
            |s, p| crate::embedded_sync::run(s, "photo.checkEmbeddedMetadata", Mode::Check, p)
        ),
        cmd!(
            "photo.readMetadataFromImageFiles",
            "Read Metadata from Image Files",
            ["Metadata", "Image File Metadata"],
            None,
            "{ids? | scope?: selection|view|all | folder? | album?, confirm?: false, overwrite?: false, background?: false}: copies metadata from JPEG originals into the catalog, per enabled category, ignoring sidecars; no file is written. Without `confirm: true` it only previews → the result of photo.checkEmbeddedMetadata with `preview: true`, `action` (read|none), `left` and `held?` (categories) per photo, `changed` being what is read, and plan: {read, left, differing} (photos). With it, categories the file changed since the baseline are read (deletions included) in one undo step; a category with no baseline is read only where the catalog has nothing, and one the catalog changed or both changed is left unless `overwrite: true`; one the catalog can't take over (a label name its set does not know, coordinates that give no position (out of range, no valid N/S/E/W), unreadable face regions, the stars of a photo another app rejected (`xmp:Rating` -1) unless `pick` is enabled and the reject is read too) is held and keeps the catalog's value → adds {read, held, failed} (photos)",
            native,
            |s, p| crate::embedded_sync::run(s, "photo.readMetadataFromImageFiles", Mode::ToCatalog, p)
        ),
        cmd!(
            "photo.writeMetadataToImageFiles",
            "Write Metadata into Image Files",
            ["Metadata", "Image File Metadata"],
            None,
            "{ids? | scope?: selection|view|all | folder? | album?, confirm?: false, overwrite?: false, background?: false}: writes the catalog's metadata into JPEG originals, per enabled category, as XMP in the file (Exif and IPTC blocks, pixels and every other byte stay; sidecars are ignored). Without `confirm: true` it only previews → the result of photo.checkEmbeddedMetadata with `preview: true`, `action` (write|none), `left`, `held?` and `problem?` per photo, `changed` being what is written, and plan: {write, left, differing} (photos). With it, categories the catalog changed since the baseline are written (deletions included); one with no baseline only where the file states nothing, and one the file changed or both changed is left unless `overwrite: true`; a value the file states but the app can't read is never replaced without it (held, when the catalog changed it). A value that would not read back (Exif or IPTC still state one that was cleared), a rating over another app's reject unless `pick` is enabled and the reject is taken back too, and face regions the catalog has not read are held. Each file is compared byte for byte right before it is replaced, and nothing is written when nothing changes; Undo does not take a written file back. Refused per photo, with the reason kept: links and hard links, read-only files, JPEGs with more than one picture or signed content, data after the image, extended XMP, a packet or file too large → adds {written, unchanged, held, failed} (photos)",
            native,
            |s, p| crate::embedded_sync::run(s, "photo.writeMetadataToImageFiles", Mode::ToFile, p)
        ),
        cmd!(
            "photo.syncMetadataWithImageFiles",
            "Synchronize Metadata with Image Files",
            ["Metadata", "Image File Metadata"],
            None,
            "{ids? | scope?: selection|view|all | folder? | album?, confirm?: false, conflicts?: skip|catalog|file, background?: false}: newer wins, by the recorded baseline: photos only the catalog changed are written as by photo.writeMetadataToImageFiles, photos only the file changed are read as by photo.readMetadataFromImageFiles (one undo step), ones without a baseline are never touched, and ones both changed go the way `conflicts` says (default skip: left; catalog: the catalog's values are written; file: the file's are read). Without `confirm: true` it only previews → `action` (write|read|none), `left`, `held?`, `why?` per photo and plan: {write, read, left, differing} (photos); with it adds {written, read, unchanged, held, failed}",
            native,
            |s, p| crate::embedded_sync::run(s, "photo.syncMetadataWithImageFiles", Mode::Newer, p)
        ),
        cmd!(
            "library.writePendingMetadata",
            "Write Pending Metadata Now",
            ["Metadata", "Image File Metadata"],
            None,
            "{confirm?: false, background?: false}: writes the catalog's metadata into the JPEG originals of all photos whose metadata changed since it last agreed with the file. Without `confirm: true` it only previews. What the catalog alone changed is written, and what the file says nothing of; a photo another program changed too (a conflict) is never written, and neither is a value of which the file says something else with no baseline to tell which is newer. A photo whose file is missing or fails for the moment goes on waiting; one that can't be written (refused, held, no baseline) keeps its `problem` and does not wait any more until its catalog values change → as photo.writeMetadataToImageFiles",
            native,
            |s, p| crate::embedded_sync::run(s, "library.writePendingMetadata", Mode::Pending, p)
        ),
        cmd!(
            query "photo.embeddedMetadataStatus",
            "Image File Metadata Status",
            [],
            None,
            "{ids? | scope?: selection|view|all} → {photos: [{id, state, pending, problem?}], counts, pending, truncated}: the state as of the last check, read or write (no file is read now); the catalog's side is always current",
            always,
            status
        ),
        cmd!(
            "library.filterEmbeddedMetadata",
            "Show Photos by Image File Metadata Status",
            [],
            None,
            "{state: catalogNewer|fileNewer|conflict|unknown|mismatch|pending|problem|inSync|unsupported|missing|unreadable}: shows the catalog photos in that state as of the last check (a fixed list: run it again after a check or a transfer) → {photos: n}",
            always,
            filter
        ),
        cmd!(
            "library.embeddedMetadataPreferences",
            "Image File Metadata Preferences",
            [],
            None,
            "{writeOnClose?, rating?, label?, pick?, title?, caption?, keywords?, people?, creator?, copyright?, gps?: bool} → the preferences; which categories are compared with and written into image files, and whether pending changes are written when quitting",
            always,
            prefs
        ),
        cmd!(
            "library.toggleWriteMetadataOnClose",
            "Write Pending Metadata When Quitting",
            ["Metadata", "Image File Metadata"],
            None,
            "{} → the preferences",
            always,
            |s, _| {
                let on = !s.embedded.write_on_close;
                prefs(s, &json!({"writeOnClose": on}))
            }
        ),
        cmd!(
            query "photo.embeddedMetadataPump",
            "Check, Read or Write Image File Metadata in the Background",
            [],
            None,
            "{budgetMs?: 10} → {running: false, stamping?} | {running: true, done, total} | {running: false, result}: advances a job started with `background: true` for about `budgetMs` (0–1000). While `writeOnClose` is on it also notes, some photos per call, what the catalog says of JPEG originals never checked, so that their later edits wait to be written (no file is read; `stamping: true`: call it again for the rest)",
            always,
            crate::embedded_sync::pump
        ),
    ]
}
