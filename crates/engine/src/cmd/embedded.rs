//! Commands for the metadata inside image files (issue #2258): check it against the catalog, read it into the catalog,
//! write it from the catalog, let the newer side win, write what waits, report and show the photos by how they stand,
//! and the preferences. The work is [`crate::embedded_sync`]'s.

use std::collections::HashSet;

use lcc_catalog::{EmbeddedProblem, EmbeddedState, Filter, Photo, PhotoId};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, bool_opt, cmd, only_keys, photo_ids, save_prefs_or_restore, str_opt, str_req};
use crate::embedded_sync::{MAX_ROWS, Mode, count, counts_json, targets};
use crate::{Result, Session};

/// Image files are read and written where the app has them.
fn native(s: &Session) -> std::result::Result<(), String> {
    s.host.has_files().map_err(str::to_string)
}

/// What waits can be written when the app quits.
fn quits(s: &Session) -> std::result::Result<(), String> {
    s.host.writes_when_quitting().map_err(str::to_string)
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
    let mut seen = HashSet::new();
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

/// Whether the view shows `photos` and nothing else. (A collapsed stack stands for those of its photos that are among
/// them.)
fn shows_exactly(s: &mut Session, photos: &[PhotoId]) -> bool {
    let named: HashSet<PhotoId> = photos.iter().copied().collect();
    let expected = s.catalog.arrange_stacks(photos);
    let visible: HashSet<PhotoId> = s.visible().iter().copied().collect();
    visible.is_subset(&named) && expected.iter().all(|id| visible.contains(id))
}

/// Shows `photos`, all of them: in the source that is open where it has them, without the rest of the filter where that
/// hides some, else in All Photos.
fn show_all_of(s: &mut Session, photos: Vec<PhotoId>) -> Result<()> {
    let before = s.filter.clone();
    // (the hits of a search by description are such a list as well, which this one replaces)
    s.filter.semantic = None;
    s.show_only(photos.clone());
    if shows_exactly(s, &photos) {
        return Ok(());
    }
    s.filter = Filter::default();
    s.show_only(photos.clone());
    if shows_exactly(s, &photos) {
        return Ok(());
    }
    // (the source that is left keeps its own filter, where filters are remembered)
    s.filter = before;
    super::library::choose_source(s, &json!({"kind": "all"}))?;
    s.filter = Filter::default();
    s.show_only(photos);
    Ok(())
}

/// Leaves no photo selected that the view doesn't show: a key pressed next (a rating, Delete) would reach it unseen.
fn select_among_shown(s: &mut Session) {
    let visible: HashSet<PhotoId> = s.visible().iter().copied().collect();
    let selection = &mut s.selection;
    selection.ids.retain(|id| visible.contains(id));
    selection.active = selection.active.filter(|id| visible.contains(id)).or_else(|| selection.ids.first().copied());
    // (none of them is shown: the first photo that is)
    s.keep_active_in_view();
}

/// `library.filterEmbeddedMetadata`: shows the catalog photos that stand one way, by their stamps, or the ones a call
/// names.
fn filter(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "library.filterEmbeddedMetadata";
    only_keys(p, C, &["state", "ids"])?;
    let named = photo_ids(p, C)?;
    let state = if named.is_some() { str_opt(p, "state", C)? } else { Some(str_req(p, "state", C)?) };
    let shown = match state {
        None => None,
        Some("inSync") => Some(Shown::State(EmbeddedState::InSync)),
        Some("catalogNewer") => Some(Shown::State(EmbeddedState::CatalogNewer)),
        Some("fileNewer") => Some(Shown::State(EmbeddedState::FileNewer)),
        Some("conflict") => Some(Shown::State(EmbeddedState::Conflict)),
        Some("unknown") => Some(Shown::State(EmbeddedState::Unknown)),
        Some("unsupported") => Some(Shown::State(EmbeddedState::Unsupported)),
        Some("missing") => Some(Shown::State(EmbeddedState::Missing)),
        Some("unreadable") => Some(Shown::State(EmbeddedState::Unreadable)),
        Some("mismatch") => Some(Shown::Mismatch),
        Some("pending") => Some(Shown::Pending),
        Some("problem") => Some(Shown::Problem),
        Some(other) => {
            return Err(bad(
                C,
                format!(
                    "unknown state `{other}` (catalogNewer|fileNewer|conflict|unknown|mismatch|pending|problem|inSync|unsupported|missing|unreadable)"
                ),
            ));
        }
    };
    let mask = s.embedded.mask();
    let fits = |photo: &Photo| match shown {
        None => true,
        Some(Shown::State(state)) => s.catalog.embedded_state(photo, mask) == state,
        Some(Shown::Mismatch) => match s.catalog.embedded_state(photo, mask) {
            EmbeddedState::CatalogNewer | EmbeddedState::FileNewer | EmbeddedState::Conflict => true,
            // (a photo never checked is unknown too, and is no mismatch anyone has seen: its stamp, if any, says
            // nothing of the file)
            EmbeddedState::Unknown => photo.embedded.as_ref().is_some_and(|stamp| !stamp.file.is_empty()),
            _ => false,
        },
        Some(Shown::Pending) => s.catalog.embedded_pending(photo, mask),
        Some(Shown::Problem) => own_problem(photo).is_some(),
    };
    if let Some(named) = named {
        let mut seen = HashSet::new();
        let ids: Vec<PhotoId> = named.into_iter().filter(|id| seen.insert(*id) && s.catalog.photo(*id).is_some_and(|photo| fits(photo))).collect();
        let n = ids.len();
        show_all_of(s, ids)?;
        select_among_shown(s);
        return Ok(json!({"photos": n}));
    }
    let ids: Vec<PhotoId> = s.catalog.photos().filter(|photo| photo.in_library() && fits(photo)).map(|photo| photo.id).collect();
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
    if next.write_on_close && !before.write_on_close {
        s.host.writes_when_quitting().map_err(|why| bad(C, why))?;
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
            "{ids? | scope?: selection|view|all | folder? | album?, background?: false, groups?: false}: reads the metadata inside each JPEG original (its header; the whole file too for a photo whose write was refused, to see whether it still is; sidecars are ignored), compares it with the catalog per category and records what it saw; changes no metadata and no image file (an empty temporary file may be made and removed beside one that belongs to another user or group) → {command, preview, total, done, cancelled, ids, counts: {inSync, catalogNewer, fileNewer, conflict, unknown, unsupported, missing, unreadable}, photos: [{id, state, changed: [category], why?, error?}], truncated, pending}. `groups: true` (here and in the four transfers below) adds groups: {<state>|left|held|failed|pending: [id]}, the photos behind those numbers. Which side is newer comes from the recorded baseline, never from file dates; without one the state is unknown. `pending` counts the photos of the whole catalog that wait to be written. Only JPEG is supported: other formats, virtual copies, browsed photos and previews that stand in for an original kept elsewhere are `unsupported` (`why`: format, virtualCopy, browsed, previewOnly, notAFile, deleted). With `background: true` → {started, total}, then photo.embeddedMetadataPump",
            native,
            |s, p| crate::embedded_sync::run(s, "photo.checkEmbeddedMetadata", Mode::Check, p)
        ),
        cmd!(
            "photo.readMetadataFromImageFiles",
            "Read Metadata from Image Files",
            ["Metadata", "Image File Metadata"],
            None,
            "{ids? | scope?: selection|view|all | folder? | album?, confirm?: false, overwrite?: false, background?: false, groups?: false}: copies metadata from JPEG originals into the catalog, per enabled category, ignoring sidecars; no file is written. Without `confirm: true` it only previews → the result of photo.checkEmbeddedMetadata with `preview: true`, `action` (read|none), `left` and `held?` (categories) per photo, `changed` being what is read, and plan: {read, left, differing} (photos). With it, categories the file changed since the baseline are read (deletions included) in one undo step; a category with no baseline is read only where the catalog has nothing, and one the catalog changed or both changed is left unless `overwrite: true`; one the catalog can't take over (a label name its set does not know, coordinates that give no position (out of range, no valid N/S/E/W), unreadable face regions, the stars of a photo another app rejected (`xmp:Rating` -1) unless `pick` is enabled and the reject is read too) is held and keeps the catalog's value → adds {read, held, failed} (photos)",
            native,
            |s, p| crate::embedded_sync::run(s, "photo.readMetadataFromImageFiles", Mode::ToCatalog, p)
        ),
        cmd!(
            "photo.writeMetadataToImageFiles",
            "Write Metadata into Image Files",
            ["Metadata", "Image File Metadata"],
            None,
            "{ids? | scope?: selection|view|all | folder? | album?, confirm?: false, overwrite?: false, background?: false, groups?: false}: writes the catalog's metadata into JPEG originals, per enabled category, as XMP in the file (Exif and IPTC blocks, pixels and every other byte stay; sidecars are ignored). Without `confirm: true` it only previews → the result of photo.checkEmbeddedMetadata with `preview: true`, `action` (write|none), `left`, `held?` and `problem?` per photo, `changed` being what is written, and plan: {write, left, differing} (photos). With it, categories the catalog changed since the baseline are written (deletions included); one with no baseline only where the file states nothing, and one the file changed or both changed is left unless `overwrite: true`; a value the file states but the app can't read is never replaced without it (held, when the catalog changed it). A value that would not read back (Exif or IPTC still state one that was cleared), a rating over another app's reject unless `pick` is enabled and the reject is taken back too, and face regions the catalog has not read are held. Each file is compared byte for byte right before it is replaced, and nothing is written when nothing changes; Undo does not take a written file back. Refused per photo, with the reason kept: links and hard links, files that are read-only, that the user may not write or whose owner or group would change, JPEGs with more than one picture or signed content, data after the image, extended XMP, a packet or file too large → adds {written, unchanged, held, failed} (photos)",
            native,
            |s, p| crate::embedded_sync::run(s, "photo.writeMetadataToImageFiles", Mode::ToFile, p)
        ),
        cmd!(
            "photo.syncMetadataWithImageFiles",
            "Synchronize Metadata with Image Files",
            ["Metadata", "Image File Metadata"],
            None,
            "{ids? | scope?: selection|view|all | folder? | album?, confirm?: false, conflicts?: skip|catalog|file, background?: false, groups?: false}: newer wins, by the recorded baseline: photos only the catalog changed are written as by photo.writeMetadataToImageFiles, photos only the file changed are read as by photo.readMetadataFromImageFiles (one undo step), ones without a baseline are never touched, and ones both changed go the way `conflicts` says (default skip: left; catalog: the catalog's values are written, but for one over a value of the file the app can't read, which is held; file: the file's are read). Without `confirm: true` it only previews → `action` (write|read|none), `left`, `held?`, `why?` per photo and plan: {write, read, left, differing} (photos); with it adds {written, read, unchanged, held, failed}",
            native,
            |s, p| crate::embedded_sync::run(s, "photo.syncMetadataWithImageFiles", Mode::Newer, p)
        ),
        cmd!(
            "library.writePendingMetadata",
            "Write Pending Metadata Now",
            ["Metadata", "Image File Metadata"],
            None,
            "{confirm?: false, background?: false, groups?: false}: writes the catalog's metadata into the JPEG originals of all photos whose metadata changed since it last agreed with the file. Without `confirm: true` it only previews. What the catalog alone changed is written, and what the file says nothing of; a photo another program changed too (a conflict) is never written, and neither is a value of which the file says something else with no baseline to tell which is newer. A photo whose file is missing or fails for the moment goes on waiting; one that can't be written (refused, held, no baseline) keeps its `problem` and does not wait any more until its catalog values change → as photo.writeMetadataToImageFiles",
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
            "{state: catalogNewer|fileNewer|conflict|unknown|mismatch|pending|problem|inSync|unsupported|missing|unreadable} | {ids, state?}: shows the catalog photos in that state as of the last check, within the source and filter that are open (a fixed list: run it again after a check or a transfer). With `ids` it shows all of those photos (the ones in `state`), leaves the filter or the source that would hide some, and keeps only shown photos selected → {photos: n}",
            always,
            filter
        ),
        cmd!(
            "library.embeddedMetadataPreferences",
            "Image File Metadata Preferences",
            [],
            None,
            "{writeOnClose?, rating?, label?, pick?, title?, caption?, keywords?, people?, creator?, copyright?, gps?: bool} → the preferences; which categories are compared with and written into image files, and whether pending changes are written when quitting (`writeOnClose` can't be turned on on the web or on Android, where no quit could write them; Android keeps track of the photos never checked without it)",
            always,
            prefs
        ),
        cmd!(
            "library.toggleWriteMetadataOnClose",
            "Write Pending Metadata When Quitting",
            ["Metadata", "Image File Metadata"],
            None,
            "{} → the preferences; not on the web or on Android, where no quit could write them",
            quits,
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
            "{budgetMs?: 10} → {running: false, stamping?} | {running: true, done, total} | {running: false, result}: works on a job started with `background: true` for about `budgetMs` (0–1000; its files are read and written by a thread of its own, so a file that takes longer is waited for in later calls, and with 0 no more than one photo is taken in). While `writeOnClose` is on, and always on Android, it also notes, some photos per call, what the catalog says of JPEG originals never checked, so that their later edits wait to be written (no file is read; `stamping: true`: call it again for the rest)",
            always,
            crate::embedded_sync::pump
        ),
    ]
}
