//! The collections and stacks of a Lightroom catalog, as units.
//!
//! **Albums, in two goes.** First every album that the import has no row for yet is made, empty, in one chunk: sets, parents
//! before what is in them, then the collections, then the smart albums, so that a row refers only to rows before it. A chunk
//! that is cut short at a record the catalog refuses is gone on with: the cursor enters the collections only once all are made.
//! Then the color labels of albums that were there (one that is made has its label from the start), then their photos, one unit
//! for a collection.
//!
//! - **Which album a collection is** ([`Standing::of`]): the one in this import's row; else in the newest row of an earlier
//!   import of the same catalog that names one; else in the index an import in one step wrote. It counts only while the library
//!   has it, and for one collection.
//! - **A row** is written for every album made, and for one that was there unless the newest row an earlier import has for the
//!   collection names it already.
//! - **An album that was there** keeps its name, place, rules and layout (and its label, unless the import updates), and gains the photos it doesn't have; one that is a
//!   folder or a smart album by now can't, and is named in the report.
//!
//! **Folder labels** come after them, in chunks of their own before the stacks, of the folders whose label is to be set.
//!
//! **Stacks** come last, one unit each, of the photos that are in no stack yet.

use std::collections::{BTreeMap, HashMap, HashSet};

use lcc_catalog::imports::{AlbumRow, Cursor, ExceptionKind, ExceptionLine, ImportRecord, LabelMark, Phase, StackRow};
use lcc_catalog::{Album, AlbumId, Catalog, Creation, Op, PhotoId, Stack};

use super::{Image, LightroomStream, Lookups, SOURCE};
use crate::import_run::{Ask, Planned, Planner, Record, Supply, Unit};
use crate::lightroom_albums::{
    Collection, CollectionKind, CollectionNote, Collections, Duplicate, NewSmartAlbums, ToStack, takes_no_photos, to_stack, too_few_line,
};
use crate::lightroom_catalog::{ImportIndex, collection_key};
use crate::lightroom_labels::{FolderLabel, album_to_set, to_set};

/// An ask ends once its albums hold this many photos together, those of the source included (an album with more is one by
/// itself): an album that gains a photo is written whole.
const MEMBERS_IN_AN_ASK: usize = 100_000;

/// The photos of the catalog's images as the library is now.
struct Photos<'a> {
    cat: &'a Catalog,
    lookups: &'a Lookups,
    images: [&'a BTreeMap<i64, Image>; 2],
}

impl Photos<'_> {
    /// The photo an image became, if the library still has it. (An image that isn't in the catalog any more has none, whatever
    /// an earlier import has a row for.)
    fn of_image(&self, image: i64) -> Option<PhotoId> {
        let here = self.images.iter().any(|m| matches!(m.get(&image), Some(Image::Photo(_))));
        self.lookups.photo_of_image(image).filter(|id| here && self.cat.photo(*id).is_some())
    }

    /// Those of collection `c` that are not in `have`, each once, in the collection's order.
    fn of_collection(&self, c: &Collection, have: &HashSet<PhotoId>) -> Vec<PhotoId> {
        let mut seen = HashSet::new();
        c.images.iter().filter_map(|image| self.of_image(*image)).filter(|p| !have.contains(p) && seen.insert(*p)).collect()
    }
}

/// The album of each collection as the library is now.
struct Standing {
    /// Of those that have one in the library.
    albums: HashMap<i64, AlbumId>,
}

impl Standing {
    fn of(cat: &Catalog, book: &Collections, lookups: &Lookups, index: &ImportIndex, source: &str) -> Standing {
        let there = |id: &AlbumId| cat.album(*id).is_some();
        let mut albums: HashMap<i64, AlbumId> = lookups.my_albums.iter().filter_map(|(id, row)| Some((*id, row.album.filter(there)?))).collect();
        // (two collections never share an album)
        let mut taken: HashSet<AlbumId> = albums.values().copied().collect();
        for c in book.list.iter().filter(|c| !c.system_only && !lookups.my_albums.contains_key(&c.id)) {
            let free = |id: &AlbumId| there(id) && !taken.contains(id);
            let indexed = || index.collections.get(&collection_key(source, c.id)).copied().map(AlbumId).filter(free);
            if let Some(id) = lookups.earlier_albums.get(&c.id).copied().filter(free).or_else(indexed) {
                taken.insert(id);
                albums.insert(c.id, id);
            }
        }
        Standing { albums }
    }

    fn album<'c>(&self, cat: &'c Catalog, collection: i64) -> Option<&'c Album> {
        self.albums.get(&collection).and_then(|id| cat.album(*id))
    }
}

pub(super) fn line(c: &Collection, note: &CollectionNote) -> ExceptionLine {
    let kind = match note {
        CollectionNote::Duplicate { .. } => ExceptionKind::CollectionDuplicated,
        CollectionNote::Moved { .. } => ExceptionKind::CollectionMoved,
        CollectionNote::SetNotCreated => ExceptionKind::SetNotCreated,
        CollectionNote::StaysStatic | CollectionNote::MadeStatic(_) => ExceptionKind::SmartMadeStatic,
        CollectionNote::RulesLost(_) => ExceptionKind::SmartRulesLost,
        CollectionNote::LayoutNotImported(_) => ExceptionKind::LayoutNotImported,
        CollectionNote::LayoutChanged(_) => ExceptionKind::LayoutChanged,
        CollectionNote::LayoutNotAdded => ExceptionKind::LayoutNotAdded,
        CollectionNote::TakesNoPhotos { .. } => ExceptionKind::AlbumTakesNoPhotos,
    };
    ExceptionLine { kind, source_id: c.id, name: c.name.clone(), reason: note.line(&c.name, c.id, SOURCE) }
}

impl LightroomStream {
    /// The units of the albums: those that are still to be made, or else the photos of the collections after `after`.
    pub(super) fn albums(&mut self, ask: &Ask<'_>, ids: &mut Planner<'_>, after: Option<i64>) -> Supply {
        self.lookups(ask, ids);
        let Self { data, book, index, masters, copies, lookups: Some(lookups), .. } = self else {
            return Supply::Failed(lcc_catalog::imports::FailKind::Internal);
        };
        let standing = Standing::of(ids.catalog(), book, lookups, index, &data.source);
        if after.is_none() {
            let units = new_albums(ask, ids, book, lookups, [masters, copies], &standing);
            if !units.is_empty() {
                return Supply::Ready(Planned { units, cursor: ask.cursor, done: false, exempt: true });
            }
            let units = album_labels(ask, ids.catalog(), book, lookups, &standing);
            if !units.is_empty() {
                return Supply::Ready(Planned { units, cursor: ask.cursor, done: false, exempt: false });
            }
        }
        members(ask, &Photos { cat: ids.catalog(), lookups, images: [masters, copies] }, book, &standing, after)
    }

    pub(super) fn stacks(&mut self, ask: &Ask<'_>, ids: &mut Planner<'_>, after: Option<i64>) -> Supply {
        use std::ops::Bound;
        self.lookups(ask, ids);
        let Self { data, stacks, masters, copies, lookups: Some(lookups), .. } = self else {
            return Supply::Failed(lcc_catalog::imports::FailKind::Internal);
        };
        if after.is_none() {
            let units = folder_labels(ask, ids.catalog(), &data.folder_labels);
            if !units.is_empty() {
                return Supply::Ready(Planned { units, cursor: ask.cursor, done: false, exempt: false });
            }
        }
        let (mut units, mut taken, mut at) = (Vec::new(), HashSet::new(), after);
        let mut left = stacks.by_id.range((after.map_or(Bound::Unbounded, Bound::Excluded), Bound::Unbounded));
        for (source_id, members) in left.by_ref().take(ask.limit) {
            at = Some(*source_id);
            let cat = ids.catalog();
            let photos = Photos { cat, lookups, images: [masters, copies] };
            let before = |p| cat.stack_of(p).is_some_and(|k| !lookups.my_stacks.contains(&k.id));
            let mut unit = |record, lines| {
                units.push(Unit {
                    source_id: *source_id,
                    name: format!("stack {source_id}"),
                    record,
                    lines,
                    counts: Vec::new(),
                    after: Cursor::Stacks { after: at },
                });
            };
            match to_stack(cat, members, &|image| photos.of_image(image), &mut taken, &before) {
                ToStack::Make { photos, collapsed } => {
                    let id = ids.stack_id();
                    let row = StackRow { source_id: *source_id, stack: Some(id), added: true, skipped: false };
                    unit(Record::Stack { row: Some(row), ops: vec![Op::AddStack { stack: Stack { id, photos, collapsed } }] }, Vec::new());
                }
                ToStack::TooFew => {
                    let line = ExceptionLine {
                        kind: ExceptionKind::StackTooSmall,
                        source_id: *source_id,
                        name: format!("stack {source_id}"),
                        reason: too_few_line(*source_id),
                    };
                    unit(Record::Stack { row: None, ops: Vec::new() }, vec![line]);
                }
                ToStack::Nothing => {}
            }
        }
        let done = left.next().is_none();
        Supply::Ready(Planned { units, cursor: Cursor::Stacks { after: at }, done, exempt: false })
    }
}

/// A unit for each folder label that is still to be set, as many as a chunk takes. Once they have landed, none of them is
/// asked for again ([`to_set`]), so the phase goes on to the stacks.
fn folder_labels(ask: &Ask<'_>, cat: &Catalog, labels: &[FolderLabel]) -> Vec<Unit> {
    let refused = |id: i64| ask.skipped.iter().any(|s| s.phase == Phase::Stacks && s.source_id == id);
    to_set(cat, labels, ask.update_existing, cat.import(ask.import).map(|rec| &**rec))
        .into_iter()
        .filter(|l| !refused(l.folder))
        .take(ask.limit)
        .map(|l| Unit {
            source_id: l.folder,
            name: l.path.clone(),
            record: Record::FolderLabel { folder: l.path.clone(), label: l.label, replace: ask.update_existing },
            lines: Vec::new(),
            counts: Vec::new(),
            after: ask.cursor,
        })
        .collect()
}

/// A unit for every collection that this import has no row for and needs one: an album that is made (empty), and one that was
/// there and that no row of an earlier import names.
fn new_albums(
    ask: &Ask<'_>,
    ids: &mut Planner<'_>,
    book: &Collections,
    lookups: &Lookups,
    images: [&BTreeMap<i64, Image>; 2],
    standing: &Standing,
) -> Vec<Unit> {
    let unit = |c: &Collection, row: AlbumRow, ops, lines| Unit {
        source_id: c.id,
        name: c.name.clone(),
        record: Record::Album { row: Some(row), ops },
        lines,
        counts: Vec::new(),
        after: ask.cursor,
    };
    let (mut units, mut made) = (Vec::new(), HashMap::new());
    for c in book.list.iter().filter(|c| !c.system_only && !lookups.my_albums.contains_key(&c.id)) {
        match standing.albums.get(&c.id) {
            Some(album) if lookups.earlier_albums.get(&c.id) == Some(album) => {}
            Some(album) => {
                units.push(unit(c, AlbumRow { source_id: c.id, album: Some(*album), added: false, skipped: false }, Vec::new(), Vec::new()))
            }
            None => {
                made.insert(c.id, ids.album_id());
            }
        }
    }
    if made.is_empty() {
        return units;
    }
    let cat = ids.catalog();
    let photos = Photos { cat, lookups, images };
    // (the run puts a skipped row in the place of these, so nothing may refer to their albums)
    let refused: HashSet<i64> = ask.skipped.iter().filter(|s| s.phase == Phase::Albums).map(|s| s.source_id).collect();
    let album_of = |id: i64| standing.albums.get(&id).copied().or_else(|| made.get(&id).copied().filter(|_| !refused.contains(&id)));
    // A set whose album could not be made, or is gone, still is where its collections were to go.
    let is_folder = |id: i64| match standing.album(cat, id) {
        Some(album) => album.folder,
        None => book.get(id).is_some_and(|c| c.kind == CollectionKind::Set && !c.system_only),
    };
    let is_lost = |id: i64| album_of(id).is_none() && book.get(id).is_some_and(|c| !c.system_only);
    let named = book.named(&album_of);
    let mut smart = NewSmartAlbums::default();
    let mut order = book.parents_first();
    order.sort_by_key(|c| match c.kind {
        CollectionKind::Set => 0,
        CollectionKind::SavedPrint | CollectionKind::Plain => 1,
        CollectionKind::Smart => 2,
    });
    for c in order {
        let Some(id) = made.get(&c.id).copied() else { continue };
        let mut notes = Vec::new();
        let mut album = Album::new(id, c.name.clone());
        album.folder = c.kind == CollectionKind::Set;
        album.label = c.label;
        if let Some(rules) = c.rules(&named) {
            let lost = book.rules_lost(c, &is_lost);
            if !lost.is_empty() {
                notes.push(CollectionNote::RulesLost(lost.into_iter().map(String::from).collect()));
            }
            match rules.and_then(|rules| smart.filter(cat, id, rules)) {
                Ok(filter) => album.smart = Some(filter),
                Err(why) => notes.push(CollectionNote::MadeStatic(why)),
            }
        }
        if c.kind == CollectionKind::SavedPrint {
            match c.saved_print(&|image| photos.of_image(image), &photos.of_collection(c, &HashSet::new())) {
                Ok(print) => {
                    notes.extend(print.notes.into_iter().map(CollectionNote::LayoutChanged));
                    album.creation = Some(Creation { kind: "print".into(), document: print.document });
                }
                Err(why) => notes.push(CollectionNote::LayoutNotImported(why)),
            }
        }
        let (set, moved) = book.parent(c, &is_folder);
        album.parent = set.and_then(album_of);
        if set.is_some() && album.parent.is_none() {
            notes.push(CollectionNote::SetNotCreated);
        } else if moved {
            notes.push(book.moved(c, set, &|id| standing.album(cat, id)));
        }
        let row = AlbumRow { source_id: c.id, album: Some(id), added: true, skipped: false };
        units.push(unit(c, row, vec![Op::AddAlbum { album }], notes.iter().map(|n| line(c, n)).collect()));
    }
    units
}

/// The albums whose label an import has set so far.
fn albums_marked(import: Option<&ImportRecord>) -> HashSet<AlbumId> {
    let marks = import.into_iter().flat_map(|rec| rec.before.values()).flat_map(|b| &b.labels);
    marks
        .filter_map(|m| match m {
            LabelMark::Album { album, .. } => Some(*album),
            LabelMark::Folder { .. } | LabelMark::Name { .. } => None,
        })
        .collect()
}

/// A unit for each label that is still to be set on an album that was there, as many as a chunk takes; as [`folder_labels`].
fn album_labels(ask: &Ask<'_>, cat: &Catalog, book: &Collections, lookups: &Lookups, standing: &Standing) -> Vec<Unit> {
    let refused = |id: i64| ask.skipped.iter().any(|s| s.phase == Phase::Albums && s.source_id == id);
    // (an album this import made got its label then; what it has now is the user's)
    let mine = |id: i64| lookups.my_albums.get(&id).is_some_and(|row| row.added);
    let marked = albums_marked(cat.import(ask.import).map(|rec| &**rec));
    book.list
        .iter()
        .filter(|c| !mine(c.id) && !refused(c.id))
        .filter_map(|c| Some((c, c.label?, standing.albums.get(&c.id).copied()?)))
        .filter(|(_, label, album)| album_to_set(cat, *album, *label, ask.update_existing, &marked))
        .take(ask.limit)
        .map(|(c, label, album)| Unit {
            source_id: c.id,
            name: c.name.clone(),
            record: Record::AlbumLabel { album, label, replace: ask.update_existing },
            lines: Vec::new(),
            counts: Vec::new(),
            after: ask.cursor,
        })
        .collect()
}

/// The photos of the collections after `after`, and what is to be said of an album that was there: a unit for a collection
/// that has either.
fn members(ask: &Ask<'_>, photos: &Photos<'_>, book: &Collections, standing: &Standing, after: Option<i64>) -> Supply {
    let Photos { cat, lookups, .. } = photos;
    let named = book.named(&|id| standing.albums.get(&id).copied());
    let mut duplicates: HashMap<i64, Vec<&Duplicate>> = HashMap::new();
    for d in &book.duplicates {
        duplicates.entry(d.id).or_default().push(d);
    }
    let (mut units, mut at, mut looked, mut held) = (Vec::new(), after, 0usize, 0usize);
    let mut left = book.after(after).peekable();
    while let Some(c) = left.peek() {
        let album = standing.album(cat, c.id);
        held = held.saturating_add(c.images.len()).saturating_add(album.map_or(0, |a| a.photos.len()));
        if looked >= ask.limit || (looked > 0 && held > MEMBERS_IN_AN_ASK) {
            break;
        }
        looked = looked.saturating_add(1);
        at = Some(c.id);
        let mut notes: Vec<ExceptionLine> = Vec::new();
        for d in duplicates.get(&c.id).into_iter().flatten() {
            let note = CollectionNote::Duplicate { kept: c.name.clone(), photos: !c.images.is_empty() };
            notes.push(ExceptionLine {
                kind: ExceptionKind::CollectionDuplicated,
                source_id: d.id,
                name: d.name.clone(),
                reason: note.line(&d.name, d.id, SOURCE),
            });
        }
        let mut record = Record::Album { row: None, ops: Vec::new() };
        if let Some(album) = album {
            let mine = lookups.my_albums.get(&c.id).is_some_and(|row| row.added);
            let have: HashSet<PhotoId> = album.photos.iter().copied().collect();
            let new = photos.of_collection(c, &have);
            if album.folder || album.is_smart() {
                notes.extend(takes_no_photos(c, album, &new).map(|n| line(c, &n)));
            } else {
                if !mine {
                    // (what an earlier import has said of an album is not said again)
                    let known = lookups.earlier_albums.get(&c.id) == Some(&album.id);
                    notes.extend(of_an_album_that_was_there(photos, c, album, &new, &named, known).iter().map(|n| line(c, n)));
                }
                if !new.is_empty() {
                    record = Record::Append { album: album.id, members: new, keep_before: !mine };
                }
            }
        }
        if !notes.is_empty() || matches!(record, Record::Append { .. }) {
            let after = Cursor::Albums { after: at };
            units.push(Unit { source_id: c.id, name: c.name.clone(), record, lines: notes, counts: Vec::new(), after });
        }
        left.next();
    }
    let done = left.peek().is_none();
    Supply::Ready(Planned { units, cursor: Cursor::Albums { after: at }, done, exempt: false })
}

/// What a plain album that was in the library doesn't become: a smart album, a Saved Print.
fn of_an_album_that_was_there(
    photos: &Photos<'_>,
    c: &Collection,
    album: &Album,
    new: &[PhotoId],
    named: &[(&str, AlbumId)],
    known: bool,
) -> Option<CollectionNote> {
    if let Some(rules) = c.rules(named) {
        return match rules {
            Ok(_) => Some(CollectionNote::StaysStatic),
            Err(why) => (!known).then_some(CollectionNote::MadeStatic(why)),
        };
    }
    if c.kind != CollectionKind::SavedPrint || album.creation.is_some() {
        return None;
    }
    let all: Vec<PhotoId> = album.photos.iter().chain(new).copied().collect();
    match c.saved_print(&|image| photos.of_image(image), &all) {
        Ok(_) => Some(CollectionNote::LayoutNotAdded),
        Err(why) => (!known).then_some(CollectionNote::LayoutNotImported(why)),
    }
}
