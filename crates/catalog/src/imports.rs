//! The journal of an import that can stop and go on (format version 33).
//!
//! A streamed import works in chunks. Each chunk's photos and its rows in this journal become durable in one store
//! transaction, so a chunk is either wholly there or not there at all, and a stopped import knows where it stands. The
//! journal is part of [`Catalog`] (`Catalog::imports`): the checkpoint writes what differs in it, Optimise rebuilds the
//! store from it, and a backup carries it. Nothing kept beside the catalog would survive those.
//!
//! One [`ImportRecord`] per import: a header (what it is, how far it got, how it stands), and by chunk number the rows
//! the chunk wrote, the before-images of the photos it updated and the exceptions it met. Chunks are held by number, not
//! by position: a chunk whose stored value cannot be read costs only itself.
//!
//! Four ops carry it ([`Op::ImportChunk`], [`Op::ImportUnchunk`], [`Op::ImportStatus`], [`Op::ImportDrop`]):
//!
//! | op | logged | inverse | in a batch |
//! |---|---|---|---|
//! | `ImportChunk` | never (the checkpoint of its chunk writes it) | `ImportUnchunk` | yes |
//! | `ImportUnchunk` | never | none | yes |
//! | `ImportStatus`, not ending the import | yes | the status it replaced | yes |
//! | `ImportStatus(Complete \| Forgotten)` | never (applied alone, and checkpointed at once) | none | **no** |
//! | `ImportDrop` | never (the same) | none | **no** |
//!
//! `Complete`, `Forgotten` and `ImportDrop` drop the before-images and exceptions (or the whole record), which no
//! inverse could bring back without carrying them: they are refused in a batch ([`Op::ends_an_import`]), and wherever an
//! op is logged or made an undo step ([`Op::check_recordable`]).
//!
//! What this module does not hold: the packed bytes of a before-image (opaque here; the group codec belongs to the
//! engine), and whether an import is *interrupted* (a stored `Running` read by a process in which nothing works on it).
//! [`Catalog::import_is_damaged`] is worked out when the library opens and never stored.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::{AlbumId, Catalog, CatalogError, ColorLabel, Op, PhotoId, Result, StackId, label_key};

/// The number of a chunk within its import: 0, 1, 2, ... in the order they were applied.
pub type ChunkNo = u64;

/// The most photos one group of packed before-images holds. A group can hold fewer (a photo can leave its group), so a
/// photo's group is found by adding up the lengths of the groups ([`BeforeChunk::locate`]), never by dividing by this.
pub const GROUP_MAX: usize = 50;

/// The most keys of aggregate counters one chunk's exceptions hold (the rest count in [`ExceptionChunk::overflow`]).
pub const COUNTER_KEYS_MAX: usize = 1_000;
/// The most examples one aggregate counter keeps.
pub const COUNTER_EXAMPLES_MAX: usize = 5;
/// The most bytes one example of an aggregate counter keeps.
pub const COUNTER_EXAMPLE_BYTES_MAX: usize = 256;

/// A random 128-bit id, written as 32 hex digits (a JSON number of 128 bits does not read back). It names an import's
/// files and scratch folders: a restored backup can repeat an ordinal, never an id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ImportId(pub u128);

impl ImportId {
    /// A new id from the system's random source.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn random() -> Result<ImportId> {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|e| CatalogError::Io(format!("no random ids: {e}")))?;
        Ok(ImportId(u128::from_be_bytes(bytes)))
    }

    /// The id written as `Display` writes it: exactly 32 hex digits (no sign, no prefix).
    pub fn from_hex(s: &str) -> Option<ImportId> {
        (s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())).then(|| u128::from_str_radix(s, 16).ok().map(ImportId)).flatten()
    }
}

impl std::fmt::Display for ImportId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}

impl Serialize for ImportId {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for ImportId {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        ImportId::from_hex(&s).ok_or_else(|| serde::de::Error::custom("not an import id"))
    }
}

/// Why an import ended as `Failed`: a closed list, nothing reads a message's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FailKind {
    /// The log could not be written.
    LogWriteFailed,
    /// The drive is full.
    DiskFull,
    /// A record that nobody foresaw was rejected, and the import stopped at it.
    RecordRejected,
    Internal,
}

/// How an import stands. The stored value only: *interrupted* is a `Running` that no task of this process works on, and
/// *damaged* is worked out when the library opens ([`Catalog::import_is_damaged`]); neither is ever stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ImportStatus {
    Running,
    Cancelled,
    Failed(FailKind),
    Complete,
    Forgotten,
}

impl ImportStatus {
    /// `Complete` and `Forgotten`: the import is over, its before-images and exceptions are dropped, and it never goes
    /// on. Setting one is applied alone, in a checkpoint turn of its own.
    pub fn is_terminal(self) -> bool {
        matches!(self, ImportStatus::Complete | ImportStatus::Forgotten)
    }
}

/// What an import is doing: bringing a catalog in, or taking what it brought back out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ImportKind {
    Import,
    StartOver,
}

/// The phases of an import and of a start over.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    Masters,
    Copies,
    Albums,
    Stacks,
    RemoveAlbums,
    StripAlbums,
    RemovePhotos,
    RestorePhotos,
}

impl Phase {
    /// The kind of import this is a phase of.
    pub fn kind(self) -> ImportKind {
        match self {
            Phase::Masters | Phase::Copies | Phase::Albums | Phase::Stacks => ImportKind::Import,
            Phase::RemoveAlbums | Phase::StripAlbums | Phase::RemovePhotos | Phase::RestorePhotos => ImportKind::StartOver,
        }
    }
}

/// The phase and where it stands: one value, so a cursor of one phase cannot survive a change to another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "phase")]
pub enum Cursor {
    /// After this source row id (`None`: from the start).
    Masters {
        after: Option<i64>,
    },
    Copies {
        after: Option<i64>,
    },
    /// After this collection id.
    Albums {
        after: Option<i64>,
    },
    /// After this stack id.
    Stacks {
        after: Option<i64>,
    },
    /// No position: the list is worked out again from the rows and the live catalog, so what is gone drops out.
    RemoveAlbums,
    /// After this album id.
    StripAlbums {
        after: Option<u64>,
    },
    /// The next photo to remove: row `row` of chunk `chunk`.
    RemovePhotos {
        chunk: ChunkNo,
        row: u64,
    },
    /// The next photo to restore: the `index`th before-image through chunk `chunk` ([`BeforeChunk::locate`]).
    RestorePhotos {
        chunk: ChunkNo,
        index: u64,
    },
}

impl Cursor {
    pub fn phase(&self) -> Phase {
        match self {
            Cursor::Masters { .. } => Phase::Masters,
            Cursor::Copies { .. } => Phase::Copies,
            Cursor::Albums { .. } => Phase::Albums,
            Cursor::Stacks { .. } => Phase::Stacks,
            Cursor::RemoveAlbums => Phase::RemoveAlbums,
            Cursor::StripAlbums { .. } => Phase::StripAlbums,
            Cursor::RemovePhotos { .. } => Phase::RemovePhotos,
            Cursor::RestorePhotos { .. } => Phase::RestorePhotos,
        }
    }
}

/// The most bytes of the source file's start that a [`SourceStamp`] keeps.
pub const STAMP_HEAD_MAX: usize = 100;
/// The most bytes of its write-ahead log's start that a [`SourceStamp`] keeps.
pub const STAMP_WAL_HEAD_MAX: usize = 32;

/// What the source looked like when the import began, to tell on a later run whether it is still the same (a changed one
/// may go on, but the user is told). No modification times: a copied or restored source has new ones and is not changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceStamp {
    pub len: u64,
    /// The file's first bytes, at most [`STAMP_HEAD_MAX`].
    pub head: Packed,
    /// Its write-ahead log, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wal: Option<WalStamp>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WalStamp {
    pub len: u64,
    /// The log's first bytes, at most [`STAMP_WAL_HEAD_MAX`].
    pub head: Packed,
}

impl SourceStamp {
    /// Whether the caps hold.
    pub fn is_well_formed(&self) -> bool {
        self.head.0.len() <= STAMP_HEAD_MAX && self.wal.as_ref().is_none_or(|w| w.head.0.len() <= STAMP_WAL_HEAD_MAX)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportHeader {
    /// What was imported (the source catalog's path).
    pub source: String,
    /// What the source looked like when the import began. Never changes.
    pub source_stamp: SourceStamp,
    /// Whether the import updates photos that are already in the library. Never changes: an import that goes on later
    /// treats the photos that are left as it treated the first ones.
    pub update_existing: bool,
    /// When it began (ISO 8601).
    pub started: String,
    /// The user said what the source's names of colour labels stand for. Never changes. `None`: they mean what they mean in
    /// the library.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<LabelColors>,
    /// Orders the imports of a library: each is one more than the largest before it.
    pub ordinal: u64,
    pub kind: ImportKind,
    pub status: ImportStatus,
    pub cursor: Cursor,
}

/// The colours that the names of colour labels in an import's source stand for, as settled when it began.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LabelColors(pub BTreeMap<String, Option<ColorLabel>>);

impl LabelColors {
    /// What was settled for `name`: a colour, or `Some(None)` for no label. `None`: nothing was.
    pub fn of(&self, name: &str) -> Option<Option<ColorLabel>> {
        self.0.get(&label_key(name)).copied()
    }

    pub fn set(&mut self, name: &str, color: Option<ColorLabel>) {
        self.0.insert(label_key(name), color);
    }
}

impl ImportHeader {
    /// Whether the kind and the cursor's phase belong together, and the source's stamp keeps to its caps (a stored header
    /// that fails this is unreadable).
    pub fn is_consistent(&self) -> bool {
        self.cursor.phase().kind() == self.kind && self.source_stamp.is_well_formed()
    }

    /// What stands in, in memory only, for a stored header that cannot be read: an unfinished import that names no source.
    /// Its import is damaged ([`Catalog::import_is_damaged`]), so of this nothing is used but that the import is there and
    /// can be forgotten. The store keeps the unreadable value until then.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn stand_in() -> ImportHeader {
        ImportHeader {
            source: String::new(),
            source_stamp: SourceStamp { len: 0, head: Packed::default(), wal: None },
            update_existing: false,
            started: String::new(),
            labels: None,
            ordinal: 0,
            kind: ImportKind::Import,
            status: ImportStatus::Running,
            cursor: Cursor::Masters { after: None },
        }
    }
}

/// The row of one source photo.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhotoRow {
    /// The identity of the source photo, as exact text (not only a hash of it).
    pub identity: String,
    /// The source's own id for it.
    pub source_id: i64,
    /// The photo it is in the library. `None`: left out (a rejected add, a copy of a skipped master). With `skipped`: the library's
    /// own photo, whose update was left out.
    pub photo: Option<PhotoId>,
    /// Added by this import (not matched to a photo that was there).
    pub added: bool,
    pub skipped: bool,
    /// A hash of the record as the import's latest touch of the photo left it (an added or updated photo). A photo that the import
    /// updates again after someone changed it keeps the hash from before the change: it goes on counting as changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fp: Option<u64>,
}

/// The row of one source collection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumRow {
    pub source_id: i64,
    pub album: Option<AlbumId>,
    pub added: bool,
    pub skipped: bool,
}

/// The row of one source stack.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StackRow {
    pub source_id: i64,
    pub stack: Option<StackId>,
    pub added: bool,
    pub skipped: bool,
}

/// The rows of one chunk. Immutable once the chunk is committed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkRows {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub photos: Vec<PhotoRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub albums: Vec<AlbumRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stacks: Vec<StackRow>,
}

impl ChunkRows {
    pub fn len(&self) -> usize {
        self.photos.len().saturating_add(self.albums.len()).saturating_add(self.stacks.len())
    }

    pub fn is_empty(&self) -> bool {
        self.photos.is_empty() && self.albums.is_empty() && self.stacks.is_empty()
    }
}

/// Bytes that this crate does not look into, written as base64 text in the store's JSON (a list of numbers would be
/// nearly four times as long).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Packed(pub Vec<u8>);

impl Serialize for Packed {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        use base64::Engine as _;
        s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for Packed {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        use base64::Engine as _;
        let s = String::deserialize(d)?;
        base64::engine::general_purpose::STANDARD.decode(s.as_bytes()).map(Packed).map_err(|_| serde::de::Error::custom("not base64 bytes"))
    }
}

/// Up to [`GROUP_MAX`] before-images, packed together by whoever made them. The ids stand outside the packed bytes, in
/// the packed order, so that whether a photo has a before-image, the counts and a cursor need no unpacking.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeforeGroup {
    pub photos: Vec<PhotoId>,
    pub packed: Packed,
}

/// What a start over needs to put back after one chunk: the whole prior record of each photo the chunk updated (in
/// groups), for each album that was already there the photos the import appended to it, and the labels it set.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeforeChunk {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<BeforeGroup>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub albums: Vec<(AlbumId, Vec<PhotoId>)>,
    /// The colour labels it set of things that aren't photos, and the names of labels.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<LabelMark>,
}

/// A colour label that an import set, and what was there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LabelMark {
    /// Of the folder at this path.
    Folder { folder: String, before: Option<ColorLabel>, set: ColorLabel },
    /// Of an album that was there. (One the import made has its label from the start and goes with it.)
    Album { album: AlbumId, before: Option<ColorLabel>, set: ColorLabel },
    /// Not a label: the catalog's own name for the colour `label` (`None`: it has none).
    Name { label: ColorLabel, before: Option<String>, set: Option<String> },
}

impl BeforeChunk {
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty() && self.albums.is_empty() && self.labels.is_empty()
    }

    /// How many photos have a before-image in this chunk.
    pub fn photo_count(&self) -> u64 {
        self.groups.iter().fold(0u64, |n, g| n.saturating_add(g.photos.len() as u64))
    }

    /// The group and the place in it of the photo that is the `index`th (from 0) through the groups in order: found by
    /// adding up the lengths of the groups, since a group can hold fewer than [`GROUP_MAX`]. `None` past the last.
    pub fn locate(&self, index: u64) -> Option<(usize, usize)> {
        let mut start = 0u64;
        for (n, group) in self.groups.iter().enumerate() {
            let end = start.checked_add(u64::try_from(group.photos.len()).ok()?)?;
            if index < end {
                return Some((n, usize::try_from(index.checked_sub(start)?).ok()?));
            }
            start = end;
        }
        None
    }

    /// The photo that is the `index`th through the groups.
    pub fn photo_at(&self, index: u64) -> Option<PhotoId> {
        let (group, at) = self.locate(index)?;
        self.groups.get(group)?.photos.get(at).copied()
    }

    /// Whether the chunk is one a well-formed writer makes: every group holds between 1 and [`GROUP_MAX`] photos, and no
    /// photo has two before-images. A stored value that fails this is unreadable.
    pub fn is_well_formed(&self) -> bool {
        let mut seen = BTreeSet::new();
        self.groups.iter().all(|g| (1..=GROUP_MAX).contains(&g.photos.len()) && g.photos.iter().all(|p| seen.insert(*p)))
    }
}

/// The ways a record can be left out or changed, as a closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExceptionKind {
    /// A record the catalog rejected when applied, skipped on the user's say.
    ApplyRejected,
    /// A copy left out because its master was.
    MasterSkipped,
    /// A set that could not be made, so its collections lost their parent.
    SetNotCreated,
    /// A print layout that an existing album did not get.
    LayoutNotAdded,
    /// A photo left out: the source's own record of its file or folder is missing or incomplete.
    RecordIncomplete,
    /// A photo left out: its path must not be opened (it is on another computer or a device, or is no plain file name).
    PathRefused,
    /// The metadata packet the source keeps of a photo could not be read, or not whole.
    PacketUnreadable,
    /// A photo's develop settings could not be read or applied: it is imported without them.
    SettingsUnreadable,
    /// History steps that could not be read or applied.
    HistoryStepsLeftOut,
    /// The oldest History steps, past the limit.
    HistoryTrimmed,
    /// Snapshots that could not be read or applied.
    SnapshotsLeftOut,
    /// The source's capture time is not a date: the photo is imported without it.
    CaptureTimeInvalid,
    /// The library's own capture time is not a date and stays: the source's was not applied.
    LibraryCaptureTimeKept,
    /// The source's colour label is a name that stands for no label here: it was not imported.
    LabelNotImported,
    /// The source has no edit time that can be read.
    EditTimeMissing,
    /// A develop setting with no counterpart here (counted by its name, never a line).
    SettingUnsupported,
    /// A photo left out: its file is not of a type the app reads.
    NotMedia,
    /// A collection left out: another one has its id.
    CollectionDuplicated,
    /// A collection that is not where the source has it, but in the nearest set above, or at the top level.
    CollectionMoved,
    /// A smart collection that is an album with the photos it had: its rules can't be used here, or an earlier import made it so.
    SmartMadeStatic,
    /// A smart collection whose rules test a collection that has no album.
    SmartRulesLost,
    /// A collection whose album in the library is a folder or a smart album by now: its photos were not added.
    AlbumTakesNoPhotos,
    /// A saved print's layout that can't be used.
    LayoutNotImported,
    /// Something of a saved print's layout is different here.
    LayoutChanged,
    /// A stack left out: fewer than two of its photos are left to stack.
    StackTooSmall,
}

/// One record that an import left out or changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExceptionLine {
    pub kind: ExceptionKind,
    pub source_id: i64,
    pub name: String,
    /// For the reader of the report; nothing branches on it.
    pub reason: String,
}

/// How often a thing happened to a field, with a few examples.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExceptionCounter {
    pub kind: ExceptionKind,
    pub field: String,
    pub count: u64,
    /// At most [`COUNTER_EXAMPLES_MAX`], each at most [`COUNTER_EXAMPLE_BYTES_MAX`] bytes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub examples: Vec<String>,
}

/// What one chunk met: a line per record and counters per `(kind, field)`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExceptionChunk {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<ExceptionLine>,
    /// At most [`COUNTER_KEYS_MAX`], one per `(kind, field)`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub counters: Vec<ExceptionCounter>,
    /// What would have been counted under keys beyond [`COUNTER_KEYS_MAX`].
    #[serde(default, skip_serializing_if = "is_zero")]
    pub overflow: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl ExceptionChunk {
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty() && self.counters.is_empty() && self.overflow == 0
    }

    /// Whether the caps hold: [`COUNTER_KEYS_MAX`] keys, each `(kind, field)` once, and the examples' caps.
    pub fn is_well_formed(&self) -> bool {
        let mut keys = BTreeSet::new();
        self.counters.len() <= COUNTER_KEYS_MAX
            && self.counters.iter().all(|c| {
                keys.insert((c.kind, c.field.as_str()))
                    && c.examples.len() <= COUNTER_EXAMPLES_MAX
                    && c.examples.iter().all(|e| e.len() <= COUNTER_EXAMPLE_BYTES_MAX)
            })
    }
}

/// One import: its header, and by chunk number what each chunk wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportRecord {
    pub header: Arc<ImportHeader>,
    pub chunks: BTreeMap<ChunkNo, Arc<ChunkRows>>,
    pub before: BTreeMap<ChunkNo, Arc<BeforeChunk>>,
    pub exceptions: BTreeMap<ChunkNo, Arc<ExceptionChunk>>,
}

impl ImportRecord {
    /// The record of a new import: no chunk yet.
    pub fn new(header: ImportHeader) -> ImportRecord {
        ImportRecord { header: Arc::new(header), chunks: BTreeMap::new(), before: BTreeMap::new(), exceptions: BTreeMap::new() }
    }

    /// The number the next chunk gets: one past the largest held (`None` when the numbers are used up).
    pub fn next_chunk(&self) -> Option<ChunkNo> {
        self.chunks.keys().next_back().map_or(Some(0), |last| last.checked_add(1))
    }

    /// Whether the chunk numbers are not 0, 1, 2, ... without a hole: a chunk is missing from the start or the middle.
    /// (A missing last chunk cannot be told: nothing stored says how many there were.)
    pub fn has_gap(&self) -> bool {
        self.chunks.keys().zip(0u64..).any(|(no, want)| *no != want)
    }
}

/// The first chunk's extra: it creates the record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportBegin {
    pub source: String,
    pub source_stamp: SourceStamp,
    pub update_existing: bool,
    pub started: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<LabelColors>,
}

/// What [`Op::ImportChunk`] adds: the rows, before-images and exceptions of one chunk, and where the import stands after
/// it. With no rows, no before-images and no exceptions it stores no chunk and only moves the header: the phase or the
/// cursor, or the kind (to a start over).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportChunk {
    pub import: ImportId,
    /// Set on the first chunk, which creates the record; `None` on every later one.
    pub begin: Option<ImportBegin>,
    pub kind: ImportKind,
    pub cursor: Cursor,
    pub rows: ChunkRows,
    pub before: BeforeChunk,
    pub exceptions: ExceptionChunk,
}

/// Why an op of the import journal was refused, as a closed list: nothing branches on the message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ImportRefusal {
    /// There is no such import.
    NoSuchImport,
    /// The first chunk of an import that exists.
    ImportExists,
    /// The import is over (`Complete` or `Forgotten`): it takes no chunk and no other status.
    ImportEnded,
    /// The import is damaged ([`Catalog::import_is_damaged`]): it takes no chunk, which could get the number of one that
    /// could not be read and be written over it.
    ImportDamaged,
    /// The header's kind and its cursor's phase do not belong together.
    KindAndPhaseDisagree,
    /// A source stamp past its caps ([`SourceStamp::is_well_formed`]).
    BadSourceStamp,
    /// A before-chunk that is not well formed ([`BeforeChunk::is_well_formed`]).
    BadBeforeChunk,
    /// An exception chunk past its caps ([`ExceptionChunk::is_well_formed`]).
    BadExceptionChunk,
    /// The import's ordinal or chunk number would pass what a number holds.
    NumbersUsedUp,
    /// `ImportChunk` and `ImportUnchunk` are written by their chunk's checkpoint, never logged and never an undo step.
    ChunkNotRecordable,
    /// `ImportStatus(Complete | Forgotten)` and `ImportDrop` are applied alone, never logged and never an undo step.
    EndNotRecordable,
    /// `ImportStatus(Complete | Forgotten)` and `ImportDrop` inside a batch (nothing could take them back).
    EndInBatch,
}

impl std::fmt::Display for ImportRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ImportRefusal::NoSuchImport => "there is no such import in the library",
            ImportRefusal::ImportExists => "that import already exists",
            ImportRefusal::ImportEnded => "the import is over",
            ImportRefusal::ImportDamaged => "part of the import's record could not be read, so it cannot go on",
            ImportRefusal::KindAndPhaseDisagree => "the import's kind and its phase do not belong together",
            ImportRefusal::BadSourceStamp => "the import's source stamp is past its caps",
            ImportRefusal::BadBeforeChunk => "the import's before-images are not well formed",
            ImportRefusal::BadExceptionChunk => "the import's exceptions are past their caps",
            ImportRefusal::NumbersUsedUp => "the import's numbers are used up",
            ImportRefusal::ChunkNotRecordable => "an import chunk is saved with its own checkpoint: it is never logged or made an undo step",
            ImportRefusal::EndNotRecordable => "ending or dropping an import is applied alone: it is never logged or made an undo step",
            ImportRefusal::EndInBatch => "ending or dropping an import cannot be part of a batch",
        })
    }
}

impl From<ImportRefusal> for CatalogError {
    fn from(r: ImportRefusal) -> Self {
        CatalogError::Import(r)
    }
}

/// The imports whose stored values the last open could not read whole, as a set held in memory (never saved). Compares
/// equal whatever it holds, like the catalog's other notes of how it came to be.
#[derive(Clone, Debug, Default)]
pub(crate) struct DamagedImports {
    pub(crate) damaged: BTreeSet<ImportId>,
    /// The chunks whose exceptions value could not be read, by import: lines of a report are missing for them.
    pub(crate) unread_exceptions: BTreeMap<ImportId, BTreeSet<ChunkNo>>,
    /// The imports whose header is a stand-in ([`ImportHeader::stand_in`]); each is in `damaged` too.
    pub(crate) no_header: BTreeSet<ImportId>,
}

impl DamagedImports {
    fn over(&mut self, import: ImportId) {
        self.damaged.remove(&import);
        self.unread_exceptions.remove(&import);
        self.no_header.remove(&import);
    }
}

impl PartialEq for DamagedImports {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Op {
    /// Whether the op is, or holds, an [`Op::ImportChunk`] or [`Op::ImportUnchunk`]: never logged, never an undo step.
    pub fn is_import_chunk(&self) -> bool {
        match self {
            Op::ImportChunk { .. } | Op::ImportUnchunk { .. } => true,
            Op::Batch { ops } => ops.iter().any(Op::is_import_chunk),
            _ => false,
        }
    }

    /// Whether the op is, or holds, one that ends an import or removes it ([`ImportStatus::is_terminal`],
    /// [`Op::ImportDrop`]): it drops what no inverse could bring back, so it is applied alone.
    pub fn ends_an_import(&self) -> bool {
        match self {
            Op::ImportDrop { .. } => true,
            Op::ImportStatus { status, .. } => status.is_terminal(),
            Op::Batch { ops } => ops.iter().any(Op::ends_an_import),
            _ => false,
        }
    }

    /// `Ok` when the op may be logged and made an undo step. THE place that says so: [`crate::Journal::append`] and the
    /// engine's `commit`, `apply_unrecorded` and `apply_system` ask it.
    pub fn check_recordable(&self) -> Result<()> {
        if self.is_import_chunk() {
            return Err(ImportRefusal::ChunkNotRecordable.into());
        }
        if self.ends_an_import() {
            return Err(ImportRefusal::EndNotRecordable.into());
        }
        Ok(())
    }
}

fn no_import() -> CatalogError {
    ImportRefusal::NoSuchImport.into()
}

impl Catalog {
    /// The journal of the library's streamed imports, by id.
    pub fn imports(&self) -> &BTreeMap<ImportId, Arc<ImportRecord>> {
        &self.imports
    }

    pub fn import(&self, id: ImportId) -> Option<&Arc<ImportRecord>> {
        self.imports.get(&id)
    }

    /// Whether the import is damaged: it is not over, and when the library was opened its header or one of its chunk or
    /// before-image values could not be read, or its chunk numbers had a gap. Worked out then and held in memory, never stored. An
    /// exceptions value that could not be read does not count (it costs lines of a report, not data), and an import that
    /// is `Complete` or `Forgotten` is not damaged, whatever of its rows is missing: its way out must stay open.
    pub fn import_is_damaged(&self, id: ImportId) -> bool {
        self.damaged_imports.damaged.contains(&id) && self.imports.get(&id).is_some_and(|r| !r.header.status.is_terminal())
    }

    /// Set by the load of the store: the imports it found damaged.
    pub(crate) fn set_damaged_imports(&mut self, damaged: BTreeSet<ImportId>) {
        self.damaged_imports.damaged = damaged;
    }

    /// Set by the load of the store: the imports whose header it could not read.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn set_imports_without_header(&mut self, no_header: BTreeSet<ImportId>) {
        self.damaged_imports.no_header = no_header;
    }

    /// Whether the import's header is a stand-in, which the store must not get in the place of the one it could not read
    /// (the import would no longer be damaged at the next open).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn import_header_is_stand_in(&self, id: ImportId) -> bool {
        self.damaged_imports.no_header.contains(&id)
    }

    /// Set by the load of the store: for each import the chunks whose exceptions value it could not read.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn set_unread_exceptions(&mut self, unread: BTreeMap<ImportId, BTreeSet<ChunkNo>>) {
        self.damaged_imports.unread_exceptions = unread;
    }

    /// The chunks of the import whose exceptions could not be read when the library was opened (never stored): the lines
    /// they held are missing from any report made from the journal. Empty once the import is over.
    pub fn import_unread_exceptions(&self, id: ImportId) -> BTreeSet<ChunkNo> {
        self.damaged_imports.unread_exceptions.get(&id).cloned().unwrap_or_default()
    }

    pub(crate) fn import_chunk(&mut self, c: ImportChunk) -> Result<Op> {
        let ImportChunk { import, begin, kind, cursor, rows, before, exceptions } = c;
        if cursor.phase().kind() != kind {
            return Err(ImportRefusal::KindAndPhaseDisagree.into());
        }
        if !before.is_well_formed() {
            return Err(ImportRefusal::BadBeforeChunk.into());
        }
        if !exceptions.is_well_formed() {
            return Err(ImportRefusal::BadExceptionChunk.into());
        }
        // (everything is checked before anything changes: a refused chunk leaves the catalog as it was)
        let (header, number) = match (self.imports.get(&import), begin) {
            (Some(_), Some(_)) => return Err(ImportRefusal::ImportExists.into()),
            (None, None) => return Err(no_import()),
            (None, Some(b)) => {
                if !b.source_stamp.is_well_formed() {
                    return Err(ImportRefusal::BadSourceStamp.into());
                }
                let ordinal = match self.imports.values().map(|r| r.header.ordinal).max() {
                    None => 0,
                    Some(top) => top.checked_add(1).ok_or(ImportRefusal::NumbersUsedUp)?,
                };
                let header = ImportHeader {
                    source: b.source,
                    source_stamp: b.source_stamp,
                    update_existing: b.update_existing,
                    started: b.started,
                    labels: b.labels,
                    ordinal,
                    kind,
                    status: ImportStatus::Running,
                    cursor,
                };
                (header, Some(0))
            }
            (Some(rec), None) => {
                if rec.header.status.is_terminal() {
                    return Err(ImportRefusal::ImportEnded.into());
                }
                if self.import_is_damaged(import) {
                    return Err(ImportRefusal::ImportDamaged.into());
                }
                let next = if rows.is_empty() && before.is_empty() && exceptions.is_empty() {
                    None
                } else {
                    Some(rec.next_chunk().ok_or(ImportRefusal::NumbersUsedUp)?)
                };
                (ImportHeader { kind, cursor, ..(*rec.header).clone() }, next)
            }
        };
        let created = !self.imports.contains_key(&import);
        let top_photo = rows.photos.iter().filter_map(|r| r.photo).map(|p| p.0).max();
        let top_album = rows.albums.iter().filter_map(|r| r.album).map(|a| a.0).max();
        let top_stack = rows.stacks.iter().filter_map(|r| r.stack).map(|s| s.0).max();
        let keeps = !rows.is_empty() || !before.is_empty() || !exceptions.is_empty();
        let previous = if created {
            self.imports.insert(import, Arc::new(ImportRecord::new(header)));
            None
        } else {
            let rec = Arc::make_mut(self.imports.get_mut(&import).ok_or_else(no_import)?);
            Some(std::mem::replace(&mut rec.header, Arc::new(header)))
        };
        let mut chunk = None;
        if keeps && let (Some(no), Some(rec)) = (number, self.imports.get_mut(&import)) {
            let rec = Arc::make_mut(rec);
            rec.chunks.insert(no, Arc::new(rows));
            if !before.is_empty() {
                rec.before.insert(no, Arc::new(before));
            }
            if !exceptions.is_empty() {
                rec.exceptions.insert(no, Arc::new(exceptions));
            }
            chunk = Some(no);
        }
        // an id that a row names is never handed out again, whatever becomes of the record it names
        self.next_photo = self.next_photo.max(top_photo.map_or(0, |t| t.saturating_add(1)));
        self.next_album = self.next_album.max(top_album.map_or(0, |t| t.saturating_add(1)));
        self.next_stack = self.next_stack.max(top_stack.map_or(0, |t| t.saturating_add(1)));
        Ok(Op::ImportUnchunk { import, header: previous, chunk })
    }

    /// The inverse of [`Catalog::import_chunk`], for a batch that failed after it: puts back the header that was (or, when
    /// there was none, removes the record) and removes the chunk it made. It has no inverse of its own.
    pub(crate) fn import_unchunk(&mut self, import: ImportId, header: Option<Arc<ImportHeader>>, chunk: Option<ChunkNo>) -> Result<Op> {
        let Some(header) = header else {
            self.imports.remove(&import).ok_or_else(no_import)?;
            return Ok(Op::Batch { ops: Vec::new() });
        };
        let rec = Arc::make_mut(self.imports.get_mut(&import).ok_or_else(no_import)?);
        rec.header = header;
        if let Some(no) = chunk {
            rec.chunks.remove(&no);
            rec.before.remove(&no);
            rec.exceptions.remove(&no);
        }
        Ok(Op::Batch { ops: Vec::new() })
    }

    pub(crate) fn import_status(&mut self, import: ImportId, status: ImportStatus) -> Result<Op> {
        let rec = self.imports.get_mut(&import).ok_or_else(no_import)?;
        let was = rec.header.status;
        if was.is_terminal() && status != was {
            return Err(ImportRefusal::ImportEnded.into());
        }
        let rec = Arc::make_mut(rec);
        rec.header = Arc::new(ImportHeader { status, ..(*rec.header).clone() });
        if status.is_terminal() {
            // (what is dropped cannot come back: no inverse, and a batch refuses it)
            rec.before.clear();
            rec.exceptions.clear();
            self.damaged_imports.over(import);
            return Ok(Op::Batch { ops: Vec::new() });
        }
        Ok(Op::ImportStatus { import, status: was })
    }

    pub(crate) fn import_drop(&mut self, import: ImportId) -> Result<Op> {
        self.imports.remove(&import).ok_or_else(no_import)?;
        self.damaged_imports.over(import);
        Ok(Op::Batch { ops: Vec::new() })
    }
}
