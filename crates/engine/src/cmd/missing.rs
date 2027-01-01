//! Missing originals: photos whose file is no longer where the library expects it (moved,
//! renamed, on an unplugged drive), and relinking them — one at a time (`photo.relink`) or by
//! searching a folder for files with the same name and size, or the same content
//! (`library.findMissing`).

use std::collections::{HashMap, HashSet};
use std::path::Path;

use lcc_catalog::{Catalog, Op, Photo, PhotoId, Source};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, str_param};
use crate::{Result, Session};

/// The file Missing Photos checks for `p`, if it is in scope: a library photo (not in Recently
/// Deleted, not a Local-only record seen while browsing a folder) whose original is a file.
///
/// Local browse records are out of scope on purpose: browsing can leave tens of thousands of
/// them in the catalog, they never show in library views (Missing Photos included), and a
/// folder that is gone is simply not browsed again. The sidebar count, the Missing Photos view,
/// `library.missing` and Find Missing Photos all use this one rule.
pub fn checked_path(p: &Photo) -> Option<&str> {
    match &p.source {
        Source::File { path } if p.in_library() => Some(path),
        _ => None,
    }
}

/// Every in-scope photo's file ([`checked_path`]), without touching the disk.
pub fn candidates(cat: &Catalog) -> Vec<String> {
    cat.photos().filter_map(|p| checked_path(p).map(str::to_string)).collect()
}

/// [`missing`] with the existence check supplied (tests count the file-system calls).
pub fn missing_with(cat: &Catalog, mut exists: impl FnMut(&str) -> bool) -> Vec<(PhotoId, String)> {
    cat.photos().filter_map(|p| checked_path(p).filter(|f| !exists(f)).map(|f| (p.id, f.to_string()))).collect()
}

/// Library photos whose original file can't be found: (id, path).
pub fn missing(s: &Session) -> Vec<(PhotoId, String)> {
    if cfg!(target_arch = "wasm32") {
        return Vec::new();
    }
    let mut out = missing_with(&s.catalog, |f| Path::new(f).exists());
    out.retain(|(id, _)| !s.original_elsewhere(*id));
    out
}

/// The files the Missing Photos count checks: [`candidates`] without the photos whose original was never sent here
/// ([`Session::original_elsewhere`]).
pub fn counted_files(s: &Session) -> Vec<String> {
    s.catalog.photos().filter(|p| !s.original_elsewhere(p.id)).filter_map(|p| checked_path(p).map(str::to_string)).collect()
}

/// The photos a search for missing files is about: [`find_candidates`] without those whose original was never sent
/// here.
pub fn sought(s: &Session) -> Vec<FindCandidate> {
    let mut out = find_candidates(&s.catalog);
    out.retain(|c| !s.original_elsewhere(c.id));
    out
}

/// Whether photo `id` is in scope and its file is gone (the Missing Photos view checks only
/// the photos its query already narrowed to). In the app `avail` answers from its cache (files
/// not checked yet count as present until the background check finds them gone).
pub fn is_missing(s: &Session, id: PhotoId) -> bool {
    !cfg!(target_arch = "wasm32")
        && !s.original_elsewhere(id)
        && s.catalog.photo(id).and_then(|p| checked_path(p)).is_some_and(|f| s.media.availability.is_offline(f))
}

pub(crate) fn relink_op(id: PhotoId, path: &str) -> Op {
    let file_name = Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string());
    Op::Relink { id, file_name, source: Source::File { path: path.to_string() }, format: None }
}

fn relink(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.relink";
    let id = s.photo_or_active(p, C)?;
    let path = str_param(p, "path").ok_or_else(|| bad(C, "missing `path`"))?;
    let abs = std::path::absolute(path).map_err(|e| bad(C, e.to_string()))?;
    if !abs.is_file() {
        return Err(bad(C, format!("{path}: no such file")));
    }
    if !matches!(s.catalog.photo(id).map(|p| &p.source), Some(Source::File { .. })) {
        return Err(bad(C, "only photos from files can be relinked"));
    }
    let abs = abs.to_string_lossy().to_string();
    // (the record of a file being replaced goes to the photo before it points elsewhere)
    s.record_embedded_write_of(|other| other == id)?;
    let (mut changed, mut hashed) = (Vec::new(), Vec::new());
    let (mut ops, read) = relink_ops(s, id, &abs, &mut changed, &mut hashed);
    let copy = crate::embedded_sync::repoint_written_copy(&s.catalog, id, &abs, read.as_deref(), &mut ops);
    let op = match <[Op; 1]>::try_from(ops) {
        Ok([op]) => op,
        Err(ops) => Op::Batch { ops },
    };
    s.commit_repointing("Relink Photo", op, copy.then_some(id).into_iter().collect())?;
    crate::cmd::convert::queue_link_check(s, &hashed);
    s.media.forget(id);
    for c in changed {
        s.media.forget(c);
    }
    Ok(json!({"id": id.0, "path": abs}))
}

/// The ops that point photo `id` at `path` and bring its record up to date with the file there
/// (when the session has a file probe): the file may differ from the one imported (another export,
/// a raw that decodes now or not), so its size, dimensions and preview-only state follow it; a
/// record made without its file (a Lightroom catalog import whose original wasn't there) gets the
/// camera and exposure fields it never had, and the lens data and as-shot white balance the file
/// carries (adapted from upstream #3969). `changed` gets the photos whose records change; `hashed`
/// gets `id` when it takes the new file's SHA-1, to queue once committed
/// ([`crate::cmd::convert::queue_link_check`]). Only `id` itself takes any of the new file's facts,
/// never its family ([`crate::cmd::convert::Reach::Target`]): the family is read before the relink
/// applies and still names the old file. Returned with the ops: the content hash of the file, where the probe read it.
pub(crate) fn relink_ops(s: &Session, id: PhotoId, path: &str, changed: &mut Vec<PhotoId>, hashed: &mut Vec<PhotoId>) -> (Vec<Op>, Option<String>) {
    let mut ops = vec![relink_op(id, path)];
    let mut read = None;
    if s.media.file_probe.is_some()
        && let Some(Ok(info)) = crate::import::probe_paths(s, std::slice::from_ref(&path.to_string())).pop()
    {
        read = info.content_hash.clone();
        let reach = crate::cmd::convert::Reach::Target;
        crate::cmd::convert::reload_ops(&s.catalog, id, &info, reach, &mut ops, changed, hashed);
    }
    (ops, read)
}

/// A record that takes what its file says when it is found again: one whose original was never read (a Lightroom
/// catalog import lists an original that isn't there, with what the catalog knows of it), or one with no camera and no
/// exposure information.
fn never_read(p: &Photo) -> bool {
    let m = &p.meta;
    crate::cmd::read_originals::never_read(p)
        || m.camera.is_empty() && m.shutter.is_empty() && m.aperture.is_none() && m.iso.is_none() && m.focal_mm.is_none()
}

/// The stored content hash of a photo, without the `:dupN` suffix duplicates get.
fn stored_hash(p: &Photo) -> Option<&str> {
    p.content_hash.as_deref().map(|h| h.split(':').next().unwrap_or(h)).filter(|h| !h.is_empty())
}

#[cfg(test)]
thread_local! {
    /// Tests: how many files [`file_hash`] was asked to read whole on this thread.
    pub(crate) static FILES_HASHED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The content hash of the file at `path` (as import computes it), if it can be read. Read in
/// pieces: the file is whatever is on the disk, of any size.
pub(crate) fn file_hash(path: &str) -> Option<String> {
    use std::io::Read;
    #[cfg(test)]
    FILES_HASHED.with(|n| n.set(n.get().saturating_add(1)));
    // the opened file must be regular (a FIFO or device would never end), and no more than its size at open is read
    let (file, len) = lcc_readcap::open_read(std::path::Path::new(path), lcc_readcap::Follow::Links).ok()?;
    hash_reader(file.take(len))
}

/// The content hash of what `r` gives, read in pieces (the hash import computes of the whole).
fn hash_reader(mut r: impl std::io::Read) -> Option<String> {
    let mut hasher = lcc_preview::Hasher128::new();
    let mut piece = vec![0u8; 1 << 16];
    loop {
        match r.read(&mut piece) {
            Ok(0) => return Some(hasher.finish().to_string()),
            Ok(n) => {
                hasher.update(piece.get(..n)?);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
}

/// An in-scope photo ([`checked_path`]) as Find Missing Photos sees it: its file, the size and
/// content hash the library knows (0 / `None` = unknown), and the photo whose file it shares
/// (its own id, or the original of a virtual copy).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindCandidate {
    pub id: PhotoId,
    pub original: PhotoId,
    pub path: String,
    pub size: u64,
    pub hash: Option<String>,
    /// The content hash of the photo's file in its other form ([`Photo::other_content_hash`]).
    pub earlier: Option<String>,
}

/// Every in-scope photo, for [`plan_find_missing`]: the missing ones are looked for, and no
/// photo's file is used for another, except a photo and its virtual copies. No file-system calls, so the app takes this snapshot on the
/// UI thread and plans on a worker without holding the session.
pub fn find_candidates(cat: &Catalog) -> Vec<FindCandidate> {
    cat.photos()
        .filter_map(|p| {
            checked_path(p).map(|f| FindCandidate {
                id: p.id,
                original: p.copy_of.unwrap_or(p.id),
                path: f.to_string(),
                size: p.file_size,
                hash: stored_hash(p).map(str::to_string),
                earlier: p.other_content_hash().map(|h| crate::sync::base_hash(&h).to_string()),
            })
        })
        .collect()
}

/// Which originals' photos use each file: a photo and its virtual copies share one (the
/// `original` of [`FindCandidate`]).
type FileOwners = HashMap<String, HashSet<PhotoId>>;

fn file_owners(candidates: &[FindCandidate]) -> FileOwners {
    let mut owners = FileOwners::new();
    for c in candidates {
        owners.entry(c.path.clone()).or_default().insert(c.original);
    }
    owners
}

/// Whether `file` is free for a photo of `original`: no photo uses it, or only that original and
/// its virtual copies do.
fn free_for(owners: &FileOwners, file: &str, original: PhotoId) -> bool {
    owners.get(file).is_none_or(|o| o.iter().all(|x| *x == original))
}

/// How a missing photo's file was recognised.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchBy {
    /// Same name and size (and content, when the library knows its hash).
    Name,
    /// Renamed: same content hash (and size, when the library knows it).
    Content,
}

impl MatchBy {
    pub fn as_str(self) -> &'static str {
        match self {
            MatchBy::Name => "name",
            MatchBy::Content => "content",
        }
    }
}

/// A missing photo and the file found for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundFile {
    pub id: PhotoId,
    pub from: String,
    pub to: String,
    pub by: MatchBy,
}

/// A missing photo with several look-alike files (same name and size, no hash to tell them
/// apart): skipped, never guessed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AmbiguousFile {
    pub id: PhotoId,
    pub from: String,
    pub candidates: Vec<String>,
}

/// The error of a search stopped before it ended ([`plan_find_missing_until`]).
pub const FIND_MISSING_STOPPED: &str = "Find Missing Photos was stopped";

/// What Find Missing Photos found ([`plan_find_missing`]), before relinking.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FindPlan {
    pub found: Vec<FoundFile>,
    /// In-scope photos that stay missing (the ambiguous ones included).
    pub missing: usize,
    pub ambiguous: Vec<AmbiguousFile>,
}

impl FindPlan {
    /// `{found: [{id, from, to, by}], missing, ambiguous: [{id, from, candidates}]}` — the
    /// command's result, and what `library.findMissing {found, …}` takes back.
    pub fn to_json(&self) -> Value {
        let found: Vec<Value> = self.found.iter().map(|f| json!({"id": f.id.0, "from": f.from, "to": f.to, "by": f.by.as_str()})).collect();
        let ambiguous: Vec<Value> = self.ambiguous.iter().map(|a| json!({"id": a.id.0, "from": a.from, "candidates": a.candidates})).collect();
        json!({"found": found, "missing": self.missing, "ambiguous": ambiguous})
    }

    /// The inverse of [`FindPlan::to_json`] (entries it can't read are dropped).
    pub fn from_json(v: &Value) -> FindPlan {
        let list = |k: &str| v.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
        let found = list("found")
            .iter()
            .filter_map(|f| {
                let by = if f.get("by").and_then(Value::as_str) == Some("content") { MatchBy::Content } else { MatchBy::Name };
                Some(FoundFile {
                    id: PhotoId(f.get("id")?.as_u64()?),
                    from: str_param(f, "from")?.to_string(),
                    to: str_param(f, "to")?.to_string(),
                    by,
                })
            })
            .collect();
        let ambiguous = list("ambiguous")
            .iter()
            .filter_map(|a| {
                let candidates = a.get("candidates")?.as_array()?.iter().filter_map(|c| c.as_str().map(str::to_string)).collect();
                Some(AmbiguousFile { id: PhotoId(a.get("id")?.as_u64()?), from: str_param(a, "from")?.to_string(), candidates })
            })
            .collect();
        let missing = v.get("missing").and_then(Value::as_u64).map_or(0, |n| usize::try_from(n).unwrap_or(usize::MAX));
        FindPlan { found, missing, ambiguous }
    }
}

/// How Find Missing compares file names: the part after the last `/` or `\`, in lower case. A
/// library made on Windows keeps Windows paths, whose `\` isn't a separator to `Path` on macOS or
/// Linux. Files on disk are named by the same rule, so a macOS or Linux file name that holds a
/// `\` (`a\b.jpg`) still meets its photo, and a `b.jpg` beside it makes that match ambiguous
/// rather than a guess. With no `a\b.jpg` there, such a photo may be found as `b.jpg`, if the
/// size on record agrees.
fn name_key(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or_default().to_lowercase()
}

/// A way Find Missing knows a photo's file, the surest first: the numbered rules of [`plan_find_missing`].
#[derive(Clone, Copy)]
enum Pass {
    SameName,
    Renamed,
    OtherForm,
    NameAndSize,
}

/// The file-system half of Find Missing Photos: which `candidates` are gone, and which file in
/// `folder` (recursively) is each one's. Touches only the disk — never the session — so the app
/// runs it on a worker thread (walking a big folder on a network share and hashing look-alikes
/// takes a while) and relinks the result with `library.findMissing {found, missing, ambiguous}`.
///
/// Matching, each rule for all the photos before the next:
/// 1. a file with the same name ([`name_key`]: any letter case), the same size and the same
///    content hash;
/// 2. renamed: a file with the same content hash (and the same size, when one is on record; with
///    no size on record every file is read, but the hash alone confirms identity);
/// 3. the photo's file in its other form, as before or after the app wrote metadata into it
///    ([`FindCandidate::earlier`]): one of the same name, else one whose size is within what such a write changes;
/// 4. without a hash to confirm (or the file was edited in place): the one file with the same
///    name and size. Several such files are ambiguous: the photo is skipped and reported in
///    `ambiguous`, never guessed (two cameras' `IMG_0001.CR3` of one size are different photos).
///
/// Files that are already some photo's original, or that another photo was just matched with,
/// are not used, except by a virtual copy of that photo or by the photo a copy was made from
/// (they share one file).
pub fn plan_find_missing(candidates: &[FindCandidate], folder: &str) -> std::result::Result<FindPlan, String> {
    plan_find_missing_until(candidates, folder, &|| false)
}

/// [`plan_find_missing`] that stops between missing photos once `stopped()` says so (the activity row's ✕, Quit):
/// it then finds nothing ([`FIND_MISSING_STOPPED`]), so nothing is relinked. The looks at the disk
/// (a stat, a file's size or hash) give up once stopped too, so a large folder stops as quickly.
pub fn plan_find_missing_until(candidates: &[FindCandidate], folder: &str, stopped: &dyn Fn() -> bool) -> std::result::Result<FindPlan, String> {
    if !Path::new(folder).is_dir() {
        return Err(format!("{folder}: not a folder"));
    }
    if cfg!(target_arch = "wasm32") {
        return Ok(FindPlan::default());
    }
    let lost: Vec<&FindCandidate> = candidates.iter().filter(|c| !stopped() && !Path::new(&c.path).exists()).collect();
    if stopped() {
        return Err(FIND_MISSING_STOPPED.into());
    }
    if lost.is_empty() {
        return Ok(FindPlan::default());
    }
    let mut owners = file_owners(candidates);
    // file name (lower case) → candidate paths; size → paths (filled lazily)
    let mut by_name: HashMap<String, Vec<String>> = HashMap::new();
    let files: Vec<String> = crate::import::expand(&[folder.to_string()], None);
    if stopped() {
        return Err(FIND_MISSING_STOPPED.into());
    }
    for f in &files {
        let name = name_key(f);
        if !name.is_empty() {
            by_name.entry(name).or_default().push(f.clone());
        }
    }
    let mut by_size: Option<HashMap<u64, Vec<String>>> = None;
    let mut hashes: HashMap<String, Option<String>> = HashMap::new();
    // (once stopped they look no further and find nothing; the stop is returned after the loop)
    let mut hash_of = |f: &str| if stopped() { None } else { hashes.entry(f.to_string()).or_insert_with(|| file_hash(f)).clone() };
    let size_of = |f: &str| if stopped() { None } else { std::fs::metadata(f).map(|m| m.len()).ok() };
    let mut plan = FindPlan::default();
    // One pass over all the lost photos for each way of knowing a file, the surest first: a file that is one photo's as it
    // is now is not taken by an earlier photo that only had it before, or only shares its name and size.
    let mut hits: Vec<Option<(String, MatchBy)>> = vec![None; lost.len()];
    for pass in [Pass::SameName, Pass::Renamed, Pass::OtherForm, Pass::NameAndSize] {
        for (c, slot) in lost.iter().zip(hits.iter_mut()) {
            if slot.is_some() {
                continue;
            }
            if stopped() {
                return Err(FIND_MISSING_STOPPED.into());
            }
            let name = name_key(&c.path);
            let size = c.size;
            let hash = c.hash.as_deref();
            let named = |owners: &HashMap<String, HashSet<PhotoId>>| -> Vec<&String> {
                by_name
                    .get(&name)
                    .map(|v| v.iter().filter(|f| free_for(owners, f, c.original) && (size == 0 || size_of(f) == Some(size))).collect())
                    .unwrap_or_default()
            };
            let mut hit: Option<(String, MatchBy)> = None;
            match pass {
                // 1. same name and size, confirmed by the content hash
                Pass::SameName => {
                    hit =
                        hash.and_then(|h| named(&owners).into_iter().find(|f| hash_of(f).as_deref() == Some(h))).map(|f| (f.clone(), MatchBy::Name));
                }
                // 2. renamed: same content, and same size when one is on record
                Pass::Renamed => {
                    let Some(h) = hash else { continue };
                    if size > 0 {
                        let sizes = by_size.get_or_insert_with(|| {
                            let mut m: HashMap<u64, Vec<String>> = HashMap::new();
                            for f in &files {
                                if let Some(n) = size_of(f) {
                                    m.entry(n).or_default().push(f.clone());
                                }
                            }
                            m
                        });
                        hit = sizes
                            .get(&size)
                            .and_then(|v| v.iter().find(|f| free_for(&owners, f, c.original) && hash_of(f).as_deref() == Some(h)))
                            .map(|f| (f.clone(), MatchBy::Content));
                    } else {
                        hit = files
                            .iter()
                            .find(|f| free_for(&owners, f, c.original) && hash_of(f).as_deref() == Some(h))
                            .map(|f| (f.clone(), MatchBy::Content));
                    }
                }
                // 3. the file in its other form, which is not of the size on record
                Pass::OtherForm => {
                    let Some(h) = c.earlier.as_deref() else { continue };
                    let free = |f: &&String| free_for(&owners, f, c.original);
                    hit = by_name
                        .get(&name)
                        .and_then(|v| v.iter().filter(free).find(|f| hash_of(f).as_deref() == Some(h)))
                        .map(|f| (f.clone(), MatchBy::Name));
                    if hit.is_none() {
                        let near = |f: &&String| size == 0 || size_of(f).is_some_and(|n| n.abs_diff(size) <= lcc_meta::MAX_LENGTH_CHANGE);
                        hit =
                            files.iter().filter(free).filter(near).find(|f| hash_of(f).as_deref() == Some(h)).map(|f| (f.clone(), MatchBy::Content));
                    }
                }
                // 4. same name and size only (no hash, or the file was edited in place): one candidate
                //    is taken, several are ambiguous and skipped rather than guessed
                Pass::NameAndSize => {
                    let named = named(&owners);
                    match named.as_slice() {
                        [one] => hit = Some(((*one).clone(), MatchBy::Name)),
                        [] => {}
                        _ => plan.ambiguous.push(AmbiguousFile {
                            id: c.id,
                            from: c.path.clone(),
                            candidates: named.iter().map(|f| (*f).clone()).collect(),
                        }),
                    }
                }
            }
            if let Some((path, _)) = &hit {
                owners.entry(path.clone()).or_default().insert(c.original);
                *slot = hit;
            }
        }
    }
    for (c, hit) in lost.iter().zip(hits) {
        let Some((path, by)) = hit else { continue };
        plan.found.push(FoundFile { id: c.id, from: c.path.clone(), to: path, by });
    }
    if stopped() {
        return Err(FIND_MISSING_STOPPED.into());
    }
    plan.missing = lost.len() - plan.found.len();
    Ok(plan)
}

/// Relink what [`plan_find_missing`] found, in one undoable step, re-checked against the
/// catalog as it is now (the search may have run on a worker while the library changed): a
/// photo that no longer points at the path it was missing from (relinked, removed) is left
/// alone, and a file that is now an unrelated photo's original — or that the plan names for two
/// unrelated photos — is not used (that photo stays missing). A photo and its virtual copies may
/// share one. `missing` is the plan's count, corrected for what changed
/// among the photos the plan names.
fn commit_find(s: &mut Session, plan: FindPlan) -> Result<Value> {
    s.record_embedded_write_of(|id| plan.found.iter().any(|f| f.id == id))?;
    let still_at = |cat: &Catalog, id: PhotoId, from: &str| cat.photo(id).and_then(|p| checked_path(p)) == Some(from);
    let mut owners = file_owners(&find_candidates(&s.catalog));
    let mut found = Vec::new();
    let mut missing = plan.missing;
    for f in plan.found {
        if !still_at(&s.catalog, f.id, &f.from) {
            continue;
        }
        let original = s.catalog.photo(f.id).and_then(|p| p.copy_of).unwrap_or(f.id);
        if !free_for(&owners, &f.to, original) {
            missing += 1;
            continue;
        }
        owners.entry(f.to.clone()).or_default().insert(original);
        found.push(f);
    }
    let planned = plan.ambiguous.len();
    let ambiguous: Vec<AmbiguousFile> = plan.ambiguous.into_iter().filter(|a| still_at(&s.catalog, a.id, &a.from)).collect();
    // ambiguous photos relinked meanwhile aren't missing any more
    missing = missing.saturating_sub(planned - ambiguous.len());
    if !found.is_empty() {
        // a record that was never read gets what its file says; the rest, imported from their
        // files, need only the new path (reading every found file would hash them all)
        let (mut changed, mut hashed, mut repointed) = (Vec::new(), Vec::new(), Vec::new());
        let ops = found
            .iter()
            .flat_map(|f| {
                let (mut ops, read) = match s.catalog.photo(f.id) {
                    Some(p) if never_read(p) => relink_ops(s, f.id, &f.to, &mut changed, &mut hashed),
                    _ => (vec![relink_op(f.id, &f.to)], None),
                };
                // (a photo whose file was written can be found as a copy of it: what the search, or a caller, says the
                // file holds does not count, only what is read of it now)
                if crate::embedded_sync::repoint_written_copy(&s.catalog, f.id, &f.to, read.as_deref(), &mut ops) {
                    repointed.push(f.id);
                }
                ops
            })
            .collect();
        s.commit_repointing("Find Missing Photos", Op::Batch { ops }, repointed)?;
        crate::cmd::convert::queue_link_check(s, &hashed);
        for id in found.iter().map(|f| f.id).chain(changed) {
            s.media.forget(id);
        }
    }
    Ok(FindPlan { found, missing, ambiguous }.to_json())
}

/// Search `folder` (recursively) for each missing photo's file ([`plan_find_missing`]) and
/// relink every match in one undoable step. With `found` instead (what a search on a worker
/// thread returned, as `{found, missing, ambiguous}`), only the relinking is done.
fn find_missing(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "library.findMissing";
    if p.get("found").is_some_and(Value::is_array) {
        return commit_find(s, FindPlan::from_json(p));
    }
    let folder = str_param(p, "folder").ok_or_else(|| bad(C, "missing `folder`"))?;
    let plan = plan_find_missing(&sought(s), folder).map_err(|e| bad(C, e))?;
    commit_find(s, plan)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            query "dng.validate",
            "Validate DNG Files",
            [],
            None,
            "{ids?}: recompute the raw-image digest (NewRawImageDigest, else RawImageDigest) of the selected photos' DNG files and compare it with the stored one; runs here on the calling thread (the app's Library ▸ Validate DNG Files does it in the background with a cancel) → {total, checked, intact, damaged: [{file, why}] (digest mismatch, unreadable raw data or file), unverifiable: [{file, why}] (no digest in the file, or a layout the check does not cover), cancelled}",
            super::has_selection,
            |s, p| {
                let ids = s.targets(p)?;
                let targets = crate::dng_validate::dng_targets(s, &ids);
                Ok(crate::dng_validate::validate(&targets, &std::sync::atomic::AtomicBool::new(false), &|_| {}).to_json())
            }
        ),
        cmd!(query "library.missing", "Missing Photos", [], None, "{} → [{id, path}]: photos whose original file isn't where the library expects it", always, |s, _| {
            Ok(Value::Array(missing(s).into_iter().map(|(id, path)| json!({"id": id.0, "path": path})).collect()))
        }),
        cmd!(
            "photo.relink",
            "Locate Photo",
            [],
            None,
            "{id?, path}: point a photo at its file's new location (undo never moves files) → {id, path}. A file that is, by its content, the photo's image file from before the app wrote metadata into it or after the write brings the photo's record of how its metadata stood to its file's along (the catalog's values stay, what waits to be written goes on waiting); for every other file the record stays as it is",
            always,
            relink
        ),
        cmd!(
            "library.findMissing",
            "Find Missing Photos",
            [],
            None,
            "{folder}: relink every missing photo whose file is somewhere in the folder: same name and size (and content, when the library knows its hash), or, if renamed, same content (and size, when the library knows it); or {found, missing, ambiguous}: relink what a search already found (the app searches on a worker thread; photos relinked meanwhile and files now in use are skipped) → {found: [{id, from, to, by: name|content}], missing, ambiguous: [{id, from, candidates}] (several same-name candidates and no hash to tell them apart: skipped)}; a photo whose image file the app has written metadata into is also found as that file from before the write or after it, and where the file found has another length than the one on record it is read again at relinking and, if it is one of those two by its content, the photo's record of how its metadata stood to its file's is brought to it; for every other file the record stays as it is",
            always,
            find_missing
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reader that gives its bytes a few at a time, and an interruption in between.
    struct Trickle<'a>(&'a [u8], bool);

    impl std::io::Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.1 = !self.1;
            if self.1 {
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            let n = self.0.len().min(buf.len()).min(7);
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    #[test]
    fn a_hash_read_in_pieces_is_the_hash_of_the_whole_and_a_file_hash_is_the_import_hash() {
        // a hash read in pieces is the hash of the whole
        {
            // longer than one piece, so the read loop runs more than once
            let bytes: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
            let whole = lcc_preview::hash_bytes(&bytes).to_string();
            assert_eq!(hash_reader(bytes.as_slice()).as_deref(), Some(whole.as_str()));
            assert_eq!(hash_reader(Trickle(&bytes[..1000], false)).as_deref(), Some(lcc_preview::hash_bytes(&bytes[..1000]).to_string().as_str()));
            assert_eq!(hash_reader(std::io::empty()).as_deref(), Some(lcc_preview::hash_bytes(&[]).to_string().as_str()));
        }
        // a file hash is the import hash and a missing file has none
        {
            let dir = Scratch(std::env::temp_dir().join(format!("lc-file-hash-{}", std::process::id())));
            let _ = std::fs::remove_dir_all(&dir.0);
            std::fs::create_dir_all(&dir.0).unwrap();
            let f = dir.0.join("a.bin");
            std::fs::write(&f, b"pixels").unwrap();
            assert_eq!(file_hash(f.to_str().unwrap()), Some(lcc_preview::hash_bytes(b"pixels").to_string()));
            assert_eq!(file_hash(dir.0.join("nope").to_str().unwrap()), None);
        }
    }

    /// The background readers of a photo's file are refused a FIFO in its place, not left waiting for a writer.
    #[cfg(unix)]
    #[test]
    fn a_fifo_in_place_of_a_photo_stalls_no_background_reader() {
        let dir = lcc_testkit::TempDir::new("lc-fifo-background");
        let fifo = dir.join("pipe.nef");
        if !lcc_testkit::make_fifo(&fifo) {
            lcc_testkit::skip!(System, "mkfifo is not available");
            return;
        }
        let path = fifo.to_string_lossy().into_owned();
        let p = path.clone();
        assert_eq!(lcc_testkit::within(20, move || file_hash(&p)).expect("file_hash"), None);
        let p = path.clone();
        assert!(lcc_testkit::within(20, move || crate::focus_scan::read_focus(&p).is_err()).expect("read_focus"));
        let p = path.clone();
        assert!(lcc_testkit::within(20, move || crate::source_colour_scan::read_file(&p).is_err()).expect("source colour"));
        assert!(lcc_testkit::within(20, move || crate::vignetting_calibration_placement::header_info(&path).is_none()).expect("header_info"));
    }

    /// A scratch folder that goes away with the test, however it ends.
    struct Scratch(std::path::PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
