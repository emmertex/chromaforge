//! `backup.json`: what a backup (or a copy kept before an upgrade) holds, written last, so that its presence means the
//! copy is whole.
//!
//! Each file the folder holds has an entry with its size and SHA-256; a folder store (`Profiles/`, `genfill/`) has one
//! entry for the whole folder: the number of files, their bytes, and a hash over its sorted `name:size:hash` lines, so a
//! store of hundreds of thousands of files is not hundreds of thousands of entries. The header says what the copy is of:
//! the library, the catalog's `seq`, generation and format, the `next_photo` (and whether it is exact or a lower bound)
//! and the library's lineage. A restore reads this first; a copy without it (every backup made before it existed) is a
//! "legacy" one, taken as the folder holds it, with nothing verified.

use std::io::{self, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::library_files::class_of;
use crate::lineage::Lineage;
use crate::upgrade_backup::{CopyControl, CopyPhase};

pub const MANIFEST_FILE: &str = "backup.json";
/// The manifest format this build writes and reads.
pub const FORMAT: u32 = 1;
/// The note a copy kept before an upgrade holds beside the files (not a file of the library).
pub(crate) const NOTE_FILE: &str = "README.txt";
/// The most a manifest is read as.
const MAX_MANIFEST_BYTES: u64 = 16 << 20;
/// The most entries a manifest lists, and a backup folder is read for.
const MAX_ENTRIES: usize = 100_000;

/// Why a copy was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Reason {
    /// The user asked for it (`catalog.backup`).
    Manual,
    /// The schedule (every exit, daily, weekly, monthly), checked at exit.
    Exit,
    /// The copy kept before the catalog is upgraded to a newer format.
    BeforeUpgrade,
}

/// One name in the copy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    /// The name as it is in the folder (never a path).
    pub name: String,
    /// What it is ([`crate::library_files::Class::key`]), or `note` or `unknown`.
    pub class: String,
    /// A folder store: `sha256` is then over its files, `files` counts them and `bytes` adds them up.
    pub folder: bool,
    pub bytes: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<u64>,
}

/// Where the catalog stood when the copy was made, as far as the maker knew.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Point {
    pub seq: Option<u64>,
    pub generation: Option<u64>,
    /// The id counter: `None` when the copy was made without reading it (a v3 library is not parsed before its copy).
    pub next_photo: Option<u64>,
    /// `next_photo` is the counter itself; not exact, it is the head record's, which can lag the log: a lower bound.
    pub next_photo_exact: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub format: u32,
    pub app_version: String,
    pub reason: Reason,
    pub library_id: Option<String>,
    /// The catalog format the copied catalog holds.
    pub catalog_format: u32,
    pub seq: Option<u64>,
    pub generation: Option<u64>,
    pub next_photo: Option<u64>,
    pub next_photo_exact: bool,
    /// Seconds since the epoch.
    pub created: i64,
    pub lineage: Option<Lineage>,
    pub files: Vec<Entry>,
    /// The caches this backup does not hold although the library had them; `None` when it holds them all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caches_left_out: Option<CachesLeftOut>,
    /// Names of the user's own files that the library has behind a link to somewhere else, so this backup does not
    /// hold them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_left_out: Vec<String>,
}

/// What a backup left out of the caches it takes when it can ([`crate::library_files::LibraryFile::remade`]). The
/// catalog and the user's own files are never among them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachesLeftOut {
    /// All of them: there was no room.
    pub no_room: bool,
    /// Files that could not be copied.
    pub failed: u64,
}

impl Manifest {
    /// The manifest of the finished copy in `folder`: its entries are read from what the folder holds (and hashed), so it
    /// lists what is there, not what was meant to be.
    pub fn of_copy(
        folder: &Path,
        reason: Reason,
        library_id: Option<String>,
        catalog_format: u32,
        point: Point,
        lineage: Option<Lineage>,
        ctl: &CopyControl,
    ) -> io::Result<Manifest> {
        Ok(Manifest {
            format: FORMAT,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            reason,
            library_id,
            catalog_format,
            seq: point.seq,
            generation: point.generation,
            next_photo: point.next_photo,
            next_photo_exact: point.next_photo_exact,
            created: crate::library::now_secs(),
            lineage,
            files: entries_of(folder, ctl)?,
            caches_left_out: None,
            linked_left_out: Vec::new(),
        })
    }
}

/// The SHA-256 of a file, as 64 lower-case hex digits.
pub fn sha256_file(path: &Path) -> io::Result<String> {
    Hashing::new(&CopyControl::NONE, 0).file(path)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Checksums files and says how far it has got, and stops when its flag is set (a backup's check pass reads every byte of
/// the copy once more).
struct Hashing<'a> {
    ctl: &'a CopyControl<'a>,
    total: u64,
    done: u64,
    buf: Vec<u8>,
}

impl<'a> Hashing<'a> {
    fn new(ctl: &'a CopyControl<'a>, total: u64) -> Hashing<'a> {
        Hashing { ctl, total, done: 0, buf: vec![0u8; 1 << 20] }
    }

    fn file(&mut self, path: &Path) -> io::Result<String> {
        let mut file = std::fs::File::open(path)?;
        let mut hash = Sha256::new();
        loop {
            self.ctl.check()?;
            let n = file.read(&mut self.buf)?;
            if n == 0 {
                break;
            }
            hash.update(self.buf.get(..n).unwrap_or_default());
            self.done = self.done.saturating_add(n as u64);
            self.ctl.report(CopyPhase::Checking, self.done.min(self.total), self.total);
        }
        Ok(hex(&hash.finalize()))
    }

    /// A folder store: (files, bytes, the hash over its sorted `name:size:hash` lines).
    fn tree(&mut self, root: &Path) -> io::Result<(u64, u64, String)> {
        let files = crate::upgrade_backup::files_in_tree(root, crate::upgrade_backup::max_tree_entries())?;
        let (mut count, mut bytes) = (0u64, 0u64);
        let mut outer = Sha256::new();
        for (name, path) in files {
            let size = path.metadata()?.len();
            outer.update(format!("{name}:{size}:{}\n", self.file(&path)?).as_bytes());
            count += 1;
            bytes = bytes.saturating_add(size);
        }
        Ok((count, bytes, hex(&outer.finalize())))
    }

    fn entry(&mut self, folder: &Path, name: &str, is_dir: bool) -> io::Result<Entry> {
        let path = folder.join(name);
        let class = if name == NOTE_FILE { "note".to_string() } else { class_of(name).map_or("unknown", |c| c.key()).to_string() };
        if is_dir {
            let (files, bytes, sha256) = self.tree(&path)?;
            Ok(Entry { name: name.to_string(), class, folder: true, bytes, sha256, files: Some(files) })
        } else {
            Ok(Entry { name: name.to_string(), class, folder: false, bytes: path.metadata()?.len(), sha256: self.file(&path)?, files: None })
        }
    }
}

/// The bytes in the regular files under `path` (a file, or a folder at any depth; links are not followed).
fn weigh(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return 0 };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    crate::upgrade_backup::files_in_tree(path, crate::upgrade_backup::max_tree_entries())
        .map(|files| files.iter().map(|(_, p)| p.metadata().map_or(0, |m| m.len())).sum())
        .unwrap_or(0)
}

/// The entries of the copy in `folder`: every regular file and every folder in it but the manifest itself, by name.
/// Links are not entries (a copy does not hold one).
fn entries_of(folder: &Path, ctl: &CopyControl) -> io::Result<Vec<Entry>> {
    let mut names: Vec<(String, bool)> = Vec::new();
    for item in std::fs::read_dir(folder)? {
        if names.len() >= MAX_ENTRIES {
            return Err(io::Error::other(format!("{} holds more than {MAX_ENTRIES} entries", folder.display())));
        }
        let item = item?;
        let name = item.file_name().to_string_lossy().into_owned();
        if name == MANIFEST_FILE {
            continue;
        }
        let kind = item.file_type()?;
        if kind.is_dir() {
            names.push((name, true));
        } else if kind.is_file() {
            names.push((name, false));
        }
    }
    names.sort();
    let total = names.iter().map(|(n, _)| weigh(&folder.join(n))).sum();
    let mut hashing = Hashing::new(ctl, total);
    names.iter().map(|(name, is_dir)| hashing.entry(folder, name, *is_dir)).collect()
}

/// Write `manifest` into `folder`, atomically. It goes in last: the copy is whole only once it is there.
pub fn write(folder: &Path, manifest: &Manifest) -> io::Result<()> {
    let json = serde_json::to_vec_pretty(manifest).map_err(io::Error::other)?;
    crate::safe_file::write_atomic(&folder.join(MANIFEST_FILE), &json)
}

/// The manifest of the copy in `folder`: `None` for a legacy copy (it has none), an error with the reason for one that
/// is there and cannot be used: not a regular file, too large, not a manifest, or of a newer format than this build
/// reads.
pub fn read(folder: &Path) -> Result<Option<Manifest>, String> {
    read_typed(folder).map_err(|e| e.to_string())
}

/// Why a manifest can't be used: it is of a newer format than this build reads (an update is the answer), or it is not
/// one that can be used (the copy is damaged, or not a backup's).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadError {
    Newer(String),
    Unusable(String),
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadError::Newer(why) | ReadError::Unusable(why) => f.write_str(why),
        }
    }
}

/// [`read`], with the reason typed.
pub fn read_typed(folder: &Path) -> Result<Option<Manifest>, ReadError> {
    let unusable = |why: String| ReadError::Unusable(why);
    let bytes = match crate::safe_file::read_no_follow_max(&folder.join(MANIFEST_FILE), MAX_MANIFEST_BYTES) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(unusable(format!("{MANIFEST_FILE} can't be read: {e}"))),
    };
    let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|e| unusable(format!("{MANIFEST_FILE} isn't a backup's manifest: {e}")))?;
    if manifest.format > FORMAT {
        return Err(ReadError::Newer(format!(
            "{MANIFEST_FILE} is manifest format {}; this version reads format {FORMAT} and older",
            manifest.format
        )));
    }
    if manifest.files.len() > MAX_ENTRIES {
        return Err(unusable(format!("{MANIFEST_FILE} lists more than {MAX_ENTRIES} entries")));
    }
    if let Some(lineage) = &manifest.lineage
        && let Err(why) = lineage.check()
    {
        return Err(unusable(format!("{MANIFEST_FILE}'s lineage can't be used: {why}")));
    }
    Ok(Some(manifest))
}

/// The entry of `name` (a file, or a folder store) of the copy in `folder`, hashed as a manifest lists it.
pub(crate) fn entry_of(folder: &Path, name: &str, ctl: &CopyControl) -> io::Result<Entry> {
    let path = folder.join(name);
    let meta = std::fs::symlink_metadata(&path)?;
    if !meta.is_dir() && !meta.is_file() {
        return Err(io::Error::other(format!("{name} is not a file or a folder")));
    }
    let mut hashing = Hashing::new(ctl, weigh(&path));
    hashing.entry(folder, name, meta.is_dir())
}

/// What is wrong with the copy in `folder` against its `manifest`: a name the manifest lists that is not there, a name
/// that is there and not listed, a size or hash that differs. Empty when the copy is what the manifest says.
pub fn verify(folder: &Path, manifest: &Manifest) -> Vec<String> {
    let mut problems = Vec::new();
    let found = match entries_of(folder, &CopyControl::NONE) {
        Ok(found) => found,
        Err(e) => return vec![format!("the copy can't be read: {e}")],
    };
    for want in &manifest.files {
        match found.iter().find(|f| f.name == want.name) {
            None => problems.push(format!("{} is in the manifest but not in the copy", want.name)),
            Some(have) if have.folder != want.folder => problems.push(format!("{} is a folder in one and a file in the other", want.name)),
            Some(have) if have.bytes != want.bytes || have.files != want.files => {
                problems.push(format!("{} is not the size the manifest says", want.name));
            }
            Some(have) if have.sha256 != want.sha256 => problems.push(format!("{} is not what the manifest says (its checksum differs)", want.name)),
            Some(_) => {}
        }
    }
    for have in &found {
        if !manifest.files.iter().any(|w| w.name == have.name) {
            problems.push(format!("{} is in the copy but not in the manifest", have.name));
        }
    }
    problems
}
