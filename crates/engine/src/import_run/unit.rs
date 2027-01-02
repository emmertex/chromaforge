//! What whoever makes the units hands over, and what it is asked ([`UnitSource`]).
//!
//! A **unit** is everything one source record (a photo, an album or a stack) does to the library: its ops, its journal row,
//! what a start over will need from before it, what it was planned from, its name for the report, and the exceptions it
//! met. The run knows nothing of Lightroom: it takes units, binds them to the live catalog, applies them in chunks and
//! saves each chunk with one checkpoint.

use std::sync::Arc;

use lcc_catalog::imports::{AlbumRow, Cursor, ExceptionKind, ExceptionLine, ImportId, Phase, StackRow};
use lcc_catalog::{AlbumId, Catalog, ColorLabel, Op, Photo, PhotoId, StackId};

/// What one source record does to the library.
#[derive(Clone, Debug)]
pub enum Record {
    /// A photo that is new. The row is made from it: `fp` is `fp_when_added` of the record.
    AddPhoto {
        /// The exact identity text of the source photo, kept in the row.
        identity: String,
        photo: Box<Photo>,
        /// The names of colour labels to set with it, if it is the first photo of a library that has none of its own. What was
        /// there is saved in the chunk's before-images.
        label_names: Vec<(ColorLabel, String)>,
    },
    /// A photo that is already there and is replaced by `merged` (`RemovePhoto` + `AddPhoto`, one record: [`Catalog::replace_photo_ops`]).
    /// `live` is the record the plan was made from: at bind it must still be the live one (`Arc::ptr_eq`), or the unit is
    /// stale and the units are asked for again. The row's `fp` is `fp` of `merged`, which must be the record as it is to
    /// be left (a start over compares with it): make it with `lcc_catalog::record::updated`. Its before-image is `live`,
    /// the first time the import touches the photo.
    ReplacePhoto { identity: String, merged: Box<Photo>, live: Arc<Photo> },
    /// A matched photo that nothing changes but that something binds to by source id: a bound row.
    BoundPhoto { identity: String, photo: PhotoId },
    /// A photo left out: a `skipped` row. `photo`: the library's own photo, when it is an update that was left out (what binds to the
    /// image by its source id still finds it); `None` for a rejected add, or a copy of a master that was left out.
    SkippedPhoto { identity: String, photo: Option<PhotoId> },
    /// An album: `ops` as they are (an `AddAlbum`, parents before children), and its row if it has one. An album that is
    /// already there and unchanged gets neither.
    Album { row: Option<AlbumRow>, ops: Vec<Op> },
    /// A stack: one op, packed whole.
    Stack { row: Option<StackRow>, ops: Vec<Op> },
    /// Members appended to an album that is in the library, **one unit per album, never split**. The list is worked out at
    /// bind from the live album (its members, then `members` that are not in it and are in the library): so a user's change
    /// to the album between the plan and the bind is kept. `keep_before`: the members actually appended are saved in the
    /// chunk's before-images (an album that was there before this import; an album the import made is removed whole by a
    /// start over, so it needs none). A member that is no longer in the library, or an album that is gone, is left out and
    /// counted ([`crate::import_run::Counts`]), never a failure.
    Append { album: AlbumId, members: Vec<PhotoId>, keep_before: bool },
    /// The colour label of a folder, set at bind on the folder's live record (what else that holds stays). `replace`: also where
    /// the folder has another one. What was there is saved in the chunk's before-images.
    FolderLabel { folder: String, label: ColorLabel, replace: bool },
    /// The colour label of an album that was there, likewise.
    AlbumLabel { album: AlbumId, label: ColorLabel, replace: bool },
}

/// One occurrence to count in the chunk's aggregate counters, by `(kind, field)`: a field of a record that was changed or
/// dropped on the way in (`ExceptionKind` is a closed list; `field` is a short name for the reader).
#[derive(Clone, Debug)]
pub struct Count {
    pub kind: ExceptionKind,
    pub field: String,
    /// An example for the reader (kept: the first five of a key, each cut at 256 bytes).
    pub example: Option<String>,
}

/// The source record, as one unit.
#[derive(Clone, Debug)]
pub struct Unit {
    /// The source's own id of the record: with the phase it names the record (`skipRecord`, a rejected record).
    pub source_id: i64,
    /// How the record is named in a message: a file or a collection name. Not used for anything else.
    pub name: String,
    pub record: Record,
    /// What the unit met, one line per record ([`ExceptionKind`]: the closed list).
    pub lines: Vec<ExceptionLine>,
    /// Counts of the same, by `(kind, field)`.
    pub counts: Vec<Count>,
    /// Where the cursor stands once this unit is in: the chunk's cursor is the one of its last unit, so a chunk that is cut
    /// short (a rejected record, the limit) goes on from the right place.
    pub after: Cursor,
}

/// A record that the catalog refused and the user chose to leave out, handed to the unit maker so that it can see what
/// depends on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkippedRecord {
    pub phase: Phase,
    pub source_id: i64,
    /// The catalog's own words, for the reader.
    pub reason: String,
}

/// What the run asks of the unit maker.
#[derive(Debug)]
pub struct Ask<'a> {
    pub import: ImportId,
    /// Where to begin: the phase and the cursor of the source. Not stored until a chunk lands.
    pub cursor: Cursor,
    /// How many units a chunk takes (2,500). A maker that hands over more has the rest cut (it is asked again from the
    /// cursor of the last unit that was taken), unless it says [`Planned::exempt`].
    pub limit: usize,
    /// Whether the import updates photos that are already in the library (stored with the import; never changes).
    pub update_existing: bool,
    /// Records that the catalog refused and that are to be left out (this run's, not stored): see [`Record`] and the module
    /// docs. Empty the first time a chunk is asked for.
    pub skipped: &'a [SkippedRecord],
}

/// What the unit maker may allocate: ids, and read the catalog. Nothing else.
pub struct Planner<'a> {
    pub(crate) catalog: &'a mut Catalog,
}

impl Planner<'_> {
    pub fn catalog(&self) -> &Catalog {
        self.catalog
    }

    /// For tests: the user edits the library between two of the maker's calls.
    #[cfg(test)]
    pub(crate) fn catalog_mut(&mut self) -> &mut Catalog {
        self.catalog
    }

    pub fn photo_id(&mut self) -> PhotoId {
        self.catalog.alloc_photo_id()
    }

    pub fn album_id(&mut self) -> AlbumId {
        self.catalog.alloc_album_id()
    }

    pub fn stack_id(&mut self) -> StackId {
        self.catalog.alloc_stack_id()
    }
}

/// A chunk's worth of units.
#[derive(Debug)]
pub struct Planned {
    pub units: Vec<Unit>,
    /// Where the source stands after all the units (and after source records that needed no unit: a stretch that costs
    /// no row costs no turn).
    pub cursor: Cursor,
    /// Nothing of the phase is left after these units.
    pub done: bool,
    /// This chunk is not cut at the limit: the one that creates all the albums. (The limit of 100,000 members an album
    /// chunk closes at is the maker's: it hands over fewer units.)
    pub exempt: bool,
}

/// How the unit maker answers.
#[derive(Debug)]
pub enum Supply {
    Ready(Planned),
    /// Not yet (it is being read on another thread): the run says so and is stepped again at the next frame.
    NotYet,
    /// The source cannot be read: the import ends `Failed(kind)`.
    Failed(lcc_catalog::imports::FailKind),
}

/// Whoever makes units for a run (the Lightroom reader; the synthetic driver in the tests).
pub trait UnitSource {
    /// Units from `ask.cursor` on, each made from the library **as it is during this call**, one unit for a record (and a photo
    /// of the library in one unit at most: a second would replace what the first made). Asked again for the same cursor when a unit went stale (its `live` record changed, an
    /// album is gone) and after a record was left out (`ask.skipped`).
    ///
    /// **What depends on a skipped record is the maker's to see.** A skipped record's own unit is replaced by the run (a
    /// `skipped` row, which names the library's photo for an update, and a `skip.apply_rejected` line), whatever the maker hands over
    /// for it, but the run knows nothing of what hangs on it. A later phase finds the skipped row in this import's rows (a
    /// copy of a skipped master: a `skipped` row of its own and a `MasterSkipped` line; a member or a stack photo that has no
    /// photo: left out). In the **same chunk** (the one that creates the albums), a collection whose set was skipped must be
    /// handed over with no parent, and a smart collection whose rule tests a skipped collection without that test, as the
    /// maker is told by `ask.skipped` on the next ask.
    fn units(&mut self, ask: &Ask<'_>, ids: &mut Planner<'_>) -> Supply;
}
