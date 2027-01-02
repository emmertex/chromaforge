//! What a Lightroom catalog holds, handed to a streamed import ([`crate::import_run`]) as units: which photo of the library a
//! catalog image is, and what becomes of it.
//!
//! The catalog has been read whole and checked before the import begins ([`LightroomStream::new`]); what one image says
//! becomes a record in [`crate::lightroom_map`], the mapping that the import in one step uses too. Here is what that one does
//! around it (`lightroom_catalog::apply_prepared`), a chunk at a time and from the library as it is at each ask:
//!
//! - **Which photo it is** ([`Lookups::library_photo`]): by the image's identity in the rows of earlier imports, the newest
//!   row that names a photo; where there is none, by the index an import in one step wrote; an original also by its path.
//!   However it was found, it counts only if the library's photo has the image's path: two catalogs can share identities (a
//!   copy that went its own way), and a wrong match writes over a photo while a missed one only adds a second record.
//!   A photo that this import added is never a match: two images of one original each get a record of their own.
//! - **What it does**: nothing ([`lcc_catalog::record::is_unchanged`]), a new photo, or the record that replaces the
//!   library's ([`onto_live`]).
//! - **Which row it gets**: one for every photo added, updated or left out. A photo that is there and unchanged gets one only
//!   if something will look it up by the image's id (its virtual copies, a collection, a stack) or there is something to
//!   report of it, and not if the newest row an earlier import of the same catalog has for the image says the same already.
//!   So importing an unchanged catalog again writes almost nothing.
//!
//! **An ask looks at `limit` images at most**, whether or not they need a row, and at fewer where they have many History
//! steps ([`STEPS_IN_AN_ASK`]): mapping them is the work, and the window waits for it. What each image is, and the ids, are
//! found in order; the mapping, which needs only that, runs on several threads.
//!
//! **One library photo, one image in an ask.** Two images can be the same photo of the library (one path, twice in the
//! catalog, added here before). As in an import in one step the later one goes on top of what the earlier one left, so the
//! ask ends before it and it is mapped from the record as it is then.
//!
//! The collections and stacks: [`albums`].

mod albums;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Bound;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use lcc_catalog::imports::{AlbumRow, ChunkNo, ChunkRows, Cursor, ExceptionKind, ExceptionLine, FailKind, ImportId, LabelColors, PhotoRow};
use lcc_catalog::record::{is_unchanged, updated};
use lcc_catalog::{AlbumId, Catalog, ColorLabel, MediaKind, Photo, PhotoId, StackId};
use rayon::prelude::*;

use crate::import::{ImportDefaults, ImportWarning, NewPhotoLook};
use crate::import_run::{Ask, Count, Planned, Planner, Record, Supply, Unit, UnitSource, takes_label_names};
use crate::lightroom_albums::{Collections, Stacks, stacks_of, unkeyed_members_line, unkeyed_stacks_line};
use crate::lightroom_catalog::{CatalogImport, CatalogPhoto, ImportIndex, Original, SkipReason, identity, key, number, source_path, text};
use crate::lightroom_import::labels::{self, NameCount};
use crate::lightroom_map::{CaptureOneTally, MapContext, MapNote, Mapped, StartFrom, keep_unsettable_capture_time, map_photo, start_photo};

/// The program's name in the lines of the report.
const SOURCE: &str = "Lightroom";

/// An ask ends once its images have this many History steps and snapshots together (an image with more is one by itself): each
/// is a whole set of settings to map.
const STEPS_IN_AN_ASK: usize = 20_000;

/// Run `f` on the import's own threads, so that the window doesn't wait for renders and previews on the shared ones too. In
/// place where they could not be started.
fn on_threads<R: Send>(f: impl FnOnce() -> R + Send) -> R {
    static POOL: std::sync::OnceLock<Option<rayon::ThreadPool>> = std::sync::OnceLock::new();
    match POOL.get_or_init(|| rayon::ThreadPoolBuilder::new().thread_name(|i| format!("lc-import-{i}")).build().ok()) {
        Some(pool) => pool.install(f),
        None => f(),
    }
}

/// What a new photo starts with, as the session had it when the run began: a default changed halfway does not split an
/// import. Nothing of it is stored; a Continue takes the values of its own start.
pub(crate) struct Look {
    defaults: ImportDefaults,
    metadata_presets: Vec<crate::cmd::metadata::MetadataPreset>,
    presets: crate::presets::PresetList,
    profiles: BTreeMap<String, String>,
    serials: Arc<crate::profile_bodies::FileSerials>,
}

impl Look {
    pub fn of(s: &crate::Session) -> Look {
        Look {
            defaults: s.import_defaults.clone(),
            metadata_presets: s.metadata_presets.clone(),
            presets: s.presets.clone(),
            profiles: s.body_profiles.clone(),
            serials: s.file_serials.clone(),
        }
    }

    fn borrow(&self) -> NewPhotoLook<'_> {
        NewPhotoLook {
            defaults: &self.defaults,
            metadata_presets: &self.metadata_presets,
            presets: &self.presets,
            bodies: crate::profile_bodies::Bodies { profiles: &self.profiles, serials: &self.serials },
        }
    }
}

/// An image of the catalog, as the photo phases go through them.
#[derive(Clone, Debug)]
enum Image {
    /// Its place in the catalog's photos.
    Photo(usize),
    LeftOut(LeftOut),
}

/// An image that is not imported, whatever the library holds.
#[derive(Clone, Debug)]
struct LeftOut {
    identity: String,
    name: String,
    kind: ExceptionKind,
    reason: String,
}

/// A Lightroom catalog as the source of a streamed import.
pub(crate) struct LightroomStream {
    data: CatalogImport,
    /// By the image's id, which is the order they are taken in.
    masters: BTreeMap<i64, Image>,
    copies: BTreeMap<i64, Image>,
    /// The images that something looks up by id: masters with copies, members of collections and of stacks, the cells of
    /// saved prints.
    named: HashSet<i64>,
    book: Collections,
    stacks: Stacks,
    /// What an import in one step kept of the photos it brought in.
    index: ImportIndex,
    look: Look,
    now: String,
    lookups: Option<Lookups>,
    /// By the image's id: its saved settings that could not all be read (an image that is asked for again says it again).
    settings_warnings: Mutex<BTreeMap<i64, ImportWarning>>,
    passed: Passed,
    /// The names of colour labels that an empty library takes on with its first photo.
    label_names: Vec<(ColorLabel, String)>,
    /// The names of colour labels of the images that are imported.
    found_labels: Vec<NameCount>,
    /// What they stand for, where the user said so.
    label_colors: Option<LabelColors>,
}

/// The catalog is let go of on a thread of its own: freeing the records of 680,000 photos takes three seconds, and the stream
/// goes on the thread that has the library (the window's), when the import is over, stopped or never began.
impl Drop for LightroomStream {
    fn drop(&mut self) {
        let records = self.take_records();
        // (without a thread they are freed here: a closure that can't be run is dropped)
        if let Err(e) = std::thread::Builder::new().name("lightroom-free".into()).spawn(move || drop(records)) {
            log::debug!("import: the catalog is freed on this thread: {e}");
        }
    }
}

/// What there is one of for every photo, collection or member of the catalog.
type Records = (Vec<CatalogPhoto>, [BTreeMap<i64, Image>; 2], Collections, Stacks, ImportIndex);

/// How many of the catalog's images the photo phases have gone past, for whoever shows how far the import is.
#[derive(Default)]
struct Passed {
    images: Arc<AtomicUsize>,
    /// Where the last ask ended (whether of the copies, after which image). An ask from anywhere else counts again.
    at: Option<(bool, Option<i64>)>,
}

impl LightroomStream {
    /// The source for the catalog `data`, with the session's import defaults as they are now. `Err`: the catalog's records
    /// contradict each other, and nothing of it can be imported.
    #[cfg(test)]
    pub fn new(s: &crate::Session, data: CatalogImport, index: ImportIndex) -> Result<LightroomStream, String> {
        LightroomStream::with(Look::of(s), (s.clock)(), data, index)
    }

    /// The source for the catalog `data`. `look` and `now`: the session's import defaults and its time when the run is begun.
    /// `Err`: the catalog's records contradict each other, and nothing of it can be imported.
    pub fn with(look: Look, now: String, mut data: CatalogImport, index: ImportIndex) -> Result<LightroomStream, String> {
        crate::lightroom_catalog::refuse_non_media(&mut data);
        crate::lightroom_catalog::validate_for_job(&data)?;
        let (mut masters, mut copies) = (BTreeMap::new(), BTreeMap::new());
        for skipped in &data.skipped {
            let (kind, reason) = match skipped.reason {
                SkipReason::MissingFile => (ExceptionKind::RecordIncomplete, "the catalog's record of its file is missing"),
                SkipReason::MissingFolder => (ExceptionKind::RecordIncomplete, "the catalog's record of its folder is missing"),
                SkipReason::MissingRoot => (ExceptionKind::RecordIncomplete, "the catalog's record of its root folder is missing"),
                SkipReason::IncompletePath => (ExceptionKind::RecordIncomplete, "its file name or its folder's path is empty"),
                SkipReason::MasterSkipped => (ExceptionKind::MasterSkipped, "its original was not imported"),
            };
            let left_out = LeftOut {
                identity: format!("{}:{}", key(&data.source), skipped.image),
                name: format!("image {}", skipped.image),
                kind,
                reason: reason.into(),
            };
            masters.insert(skipped.image, Image::LeftOut(left_out));
        }
        for n in &data.not_media {
            let (kind, reason) = if n.copy {
                (ExceptionKind::MasterSkipped, "its original was not imported")
            } else {
                (ExceptionKind::NotMedia, "its file is not of a type the app reads")
            };
            let left_out = LeftOut { identity: n.identity.clone(), name: file_name(&n.path), kind, reason: reason.into() };
            if n.copy { &mut copies } else { &mut masters }.insert(n.image, Image::LeftOut(left_out));
        }
        // (a path that must not be looked at must not become a record the app would look at later; its copies go with it)
        let refused: HashSet<i64> = data.photos.iter().filter(|p| matches!(p.original, Original::Refused(_))).map(|p| p.source_id).collect();
        for (at, src) in data.photos.iter().enumerate() {
            let master = number(&src.image, "masterImage");
            let left_out = |kind, reason: String| Image::LeftOut(LeftOut { identity: identity(&data, src), name: name_of(src), kind, reason });
            let image = match &src.original {
                Original::Refused(why) => left_out(ExceptionKind::PathRefused, why.clone()),
                // (`masterImage` is 0 for a master: a refused image with the id 0 has no copies)
                _ if master != 0 && refused.contains(&master) => left_out(ExceptionKind::MasterSkipped, "its original was not imported".into()),
                _ => Image::Photo(at),
            };
            // (an image that is there is not one that was skipped, whatever a damaged catalog says)
            masters.remove(&src.source_id);
            copies.remove(&src.source_id);
            if master == 0 {
                masters.insert(src.source_id, image)
            } else {
                copies.insert(src.source_id, image)
            };
        }
        let (book, stacks) = (Collections::of(&data), stacks_of(&data));
        // (all that is needed of them is in those two; a catalog can have millions)
        for rows in [&mut data.collections, &mut data.members, &mut data.collection_content, &mut data.stacks] {
            *rows = Vec::new();
        }
        let named = data
            .photos
            .iter()
            .map(|p| number(&p.image, "masterImage"))
            .filter(|id| *id != 0)
            .chain(book.list.iter().flat_map(|c| c.images.iter().copied().chain(c.print_images())))
            .chain(stacks.by_id.values().flatten().map(|m| m.image))
            .collect();
        // (those of the images that are left out say nothing about the library's)
        let imported = masters.values().chain(copies.values()).filter_map(|i| match i {
            Image::Photo(at) => data.photos.get(*at),
            Image::LeftOut(_) => None,
        });
        let found_labels = labels::count(imported.map(|p| text(&p.image, "colorLabels")));
        let label_names = lcc_catalog::names_to_adopt(found_labels.iter().map(|f| (f.name.as_str(), f.photos)));
        let label_names = label_names.into_iter().map(|(l, n)| (l, n.to_string())).collect();
        Ok(LightroomStream {
            label_names,
            found_labels,
            label_colors: None,
            masters,
            copies,
            named,
            book,
            stacks,
            index,
            look,
            now,
            lookups: None,
            data,
            settings_warnings: Mutex::default(),
            passed: Passed::default(),
        })
    }

    /// The catalog's path.
    pub fn source(&self) -> &str {
        &self.data.source
    }

    /// The names of colour labels in it, the most used first.
    pub fn found_labels(&self) -> &[NameCount] {
        &self.found_labels
    }

    /// What was settled about them for this import, when something was: the library takes on no names by itself then.
    pub fn settle_labels(&mut self, colors: LabelColors) {
        self.label_names = Vec::new();
        self.label_colors = Some(colors);
    }

    /// Leave the stream with nothing, for its end.
    fn take_records(&mut self) -> Records {
        use std::mem::take;
        (
            take(&mut self.data.photos),
            [take(&mut self.masters), take(&mut self.copies)],
            take(&mut self.book),
            take(&mut self.stacks),
            take(&mut self.index),
        )
    }

    /// The images the photo phases go through, those that are left out included.
    pub fn images(&self) -> usize {
        self.masters.len().saturating_add(self.copies.len())
    }

    /// How many of [`LightroomStream::images`] have been gone past, kept up while the import runs.
    pub fn passed(&self) -> Arc<AtomicUsize> {
        self.passed.images.clone()
    }

    /// The originals that are not files here now (a file-system call for each). `None`: `stop` was set.
    pub fn missing(&self, stop: &std::sync::atomic::AtomicBool) -> Option<u64> {
        let mut missing = 0u64;
        for image in self.masters.values() {
            if stop.load(Ordering::Relaxed) {
                return None;
            }
            if let Image::Photo(at) = image
                && self.data.photos.get(*at).is_some_and(|p| !p.original_is_file())
            {
                missing = missing.saturating_add(1);
            }
        }
        Some(missing)
    }

    /// The images whose saved settings could not all be read, of those this run has mapped, in the order of the catalog.
    pub fn settings_warnings(&self) -> Vec<ImportWarning> {
        self.settings_warnings.lock().unwrap_or_else(PoisonError::into_inner).values().cloned().collect()
    }

    /// What is wrong with the catalog as a whole, for the result of the import: what the reader found, and records that name
    /// no collection and no stack. (What is wrong with one photo, collection or stack is a line of the exceptions file.)
    pub fn warnings(&self) -> Vec<String> {
        let imported = |id: &&i64| [&self.masters, &self.copies].iter().any(|m| matches!(m.get(id), Some(Image::Photo(_))));
        let stacks = self.stacks.unkeyed.iter().filter(imported).count();
        self.data.warnings.iter().cloned().chain(unkeyed_members_line(self.book.unkeyed_members)).chain(unkeyed_stacks_line(stacks)).collect()
    }

    /// Something else to say of the import as a whole.
    pub fn add_warnings(&mut self, lines: Vec<String>) {
        self.data.warnings.extend(lines);
    }

    /// The lookups for the import of `ask`, with the library as it is now.
    fn lookups(&mut self, ask: &Ask<'_>, ids: &Planner<'_>) {
        let lookups = match &mut self.lookups {
            Some(l) if l.import == Some(ask.import) => l,
            other => other.insert(Lookups::new(ids.catalog(), Some(ask.import), &self.data.source)),
        };
        lookups.catch_up(ids.catalog());
    }

    /// The units of the photo phase `copies` (or of the masters) after the image `after`.
    fn photos(&mut self, ask: &Ask<'_>, ids: &mut Planner<'_>, copies: bool, after: Option<i64>) -> Supply {
        self.lookups(ask, ids);
        let Self {
            data,
            masters,
            copies: copies_of,
            named,
            index,
            look,
            now,
            lookups: Some(lookups),
            settings_warnings,
            passed,
            label_names,
            label_colors,
            ..
        } = self
        else {
            return Supply::Failed(FailKind::Internal);
        };
        let cursor_at = |after| if copies { Cursor::Copies { after } } else { Cursor::Masters { after } };
        let images = if copies { &*copies_of } else { &*masters };
        let mut left = images.range((after.map_or(Bound::Unbounded, Bound::Excluded), Bound::Unbounded)).peekable();
        let (mut at, mut steps) = (after, 0usize);
        let mut pieces: Vec<Piece<'_>> = Vec::new();
        let mut seen: HashSet<PhotoId> = HashSet::new();
        while let Some((source_id, image)) = left.peek() {
            if pieces.len() >= ask.limit {
                break;
            }
            let (source_id, after) = (**source_id, cursor_at(Some(**source_id)));
            let piece = match image {
                Image::LeftOut(l) => Piece::Made(l.unit(source_id, after)),
                Image::Photo(n) => {
                    let Some(src) = data.photos.get(*n) else { return Supply::Failed(FailKind::Internal) };
                    steps = steps.saturating_add(src.history.len()).saturating_add(src.snapshots.len());
                    if steps > STEPS_IN_AN_ASK && !pieces.is_empty() {
                        break;
                    }
                    let identity = identity(data, src);
                    let live = lookups.library_photo(ids.catalog(), index, &identity, src, !copies).cloned();
                    if live.as_ref().is_some_and(|p| !seen.insert(p.id)) {
                        break;
                    }
                    let one = One {
                        ask,
                        src,
                        identity,
                        after,
                        look,
                        now,
                        named: named.contains(&source_id),
                        settings_warnings,
                        label_colors: label_colors.as_ref(),
                    };
                    match live {
                        Some(live) => Piece::There(one, live),
                        None => one.new_photo(ids, lookups),
                    }
                }
            };
            pieces.push(piece);
            at = Some(source_id);
            left.next();
        }
        let done = left.peek().is_none();
        if passed.at != Some((copies, after)) {
            let before = after.map_or(0, |after| images.range(..=after).count());
            passed.images.store(before.saturating_add(if copies { masters.len() } else { 0 }), Ordering::Relaxed);
        }
        passed.images.fetch_add(pieces.len(), Ordering::Relaxed);
        passed.at = Some((copies, at));
        let (catalog, lookups) = (ids.catalog(), &*lookups);
        // (what the import set is not set again in a library that was emptied since)
        let adds = || catalog.import(ask.import).is_some_and(|rec| rec.chunks.values().any(|c| c.photos.iter().any(|p| p.added)));
        let names = !label_names.is_empty() && takes_label_names(catalog) && !adds();
        let units: Result<Vec<Option<Unit>>, FailKind> = on_threads(|| pieces.into_par_iter().map(|p| p.unit(catalog, lookups)).collect());
        match units {
            Ok(units) => {
                let mut units: Vec<Unit> = units.into_iter().flatten().collect();
                // (a record that is to be left out would take them with it)
                let comes = |u: &&mut Unit| !ask.skipped.iter().any(|s| s.phase == ask.cursor.phase() && s.source_id == u.source_id);
                if names && let Some(first) = units.iter_mut().filter(comes).find_map(names_of_new) {
                    first.clone_from(label_names);
                }
                Supply::Ready(Planned { units, cursor: cursor_at(at), done, exempt: false })
            }
            Err(kind) => Supply::Failed(kind),
        }
    }
}

impl UnitSource for LightroomStream {
    fn units(&mut self, ask: &Ask<'_>, ids: &mut Planner<'_>) -> Supply {
        match ask.cursor {
            Cursor::Masters { after } => self.photos(ask, ids, false, after),
            Cursor::Copies { after } => self.photos(ask, ids, true, after),
            Cursor::Albums { after } => self.albums(ask, ids, after),
            Cursor::Stacks { after } => self.stacks(ask, ids, after),
            _ => Supply::Failed(FailKind::Internal),
        }
    }
}

/// The label names to set with the photo that a unit adds.
fn names_of_new(unit: &mut Unit) -> Option<&mut Vec<(ColorLabel, String)>> {
    match &mut unit.record {
        Record::AddPhoto { label_names, .. } => Some(label_names),
        _ => None,
    }
}

/// How an image is named to the reader: its file.
fn name_of(src: &CatalogPhoto) -> String {
    file_name(&src.path)
}

fn file_name(path: &str) -> String {
    Path::new(path).file_name().map_or_else(|| path.to_string(), |n| n.to_string_lossy().into_owned())
}

impl LeftOut {
    fn unit(&self, source_id: i64, after: Cursor) -> Unit {
        left_out(source_id, &self.name, &self.identity, self.kind, &self.reason, after)
    }
}

fn left_out(source_id: i64, name: &str, identity: &str, kind: ExceptionKind, reason: &str, after: Cursor) -> Unit {
    Unit {
        source_id,
        name: name.into(),
        record: Record::SkippedPhoto { identity: identity.into(), photo: None },
        lines: vec![ExceptionLine { kind, source_id, name: name.into(), reason: reason.into() }],
        counts: Vec::new(),
        after,
    }
}

// ---- one image

/// One image of the catalog, and what is needed to make its unit.
struct One<'a> {
    ask: &'a Ask<'a>,
    src: &'a CatalogPhoto,
    identity: String,
    after: Cursor,
    look: &'a Look,
    now: &'a str,
    /// Something looks it up by its id.
    named: bool,
    settings_warnings: &'a Mutex<BTreeMap<i64, ImportWarning>>,
    label_colors: Option<&'a LabelColors>,
}

/// An image whose photo is known (and has its id, if it is new), and which is still to be mapped.
enum Piece<'a> {
    /// Nothing to map.
    Made(Unit),
    Original(One<'a>, PhotoId),
    /// A new virtual copy, and its original's record as it is now (the ask and the turn are one step).
    Copy(One<'a>, PhotoId, Arc<Photo>),
    /// The library's photo.
    There(One<'a>, Arc<Photo>),
}

impl Piece<'_> {
    /// `None`: nothing to write.
    fn unit(self, catalog: &Catalog, lookups: &Lookups) -> Result<Option<Unit>, FailKind> {
        match self {
            Piece::Made(unit) => Ok(Some(unit)),
            Piece::Original(one, id) => Ok(Some(one.added(catalog, StartFrom::Catalog { id }))),
            Piece::Copy(one, id, master) => Ok(Some(one.added(catalog, StartFrom::Master { id, master: &master }))),
            Piece::There(one, live) => one.of_the_library(catalog, lookups, live),
        }
    }
}

impl<'a> One<'a> {
    fn map(&self, catalog: &Catalog, from: StartFrom<'_>) -> Mapped {
        let ctx = MapContext {
            catalog,
            look: self.look.borrow(),
            now: self.now,
            update_existing: self.ask.update_existing,
            capture_one: false,
            develop_read: false,
            synced: false,
            labels: self.label_colors,
        };
        let started = start_photo(&ctx, self.src, from);
        // (nothing of a Lightroom image is tallied there)
        map_photo(&ctx, self.src, started, &mut CaptureOneTally::default())
    }

    /// The image is not in the library: a new record, a copy's made from its master's.
    fn new_photo(self, ids: &mut Planner<'_>, lookups: &Lookups) -> Piece<'a> {
        let master = number(&self.src.image, "masterImage");
        if master == 0 {
            #[cfg(any(test, feature = "test-support"))]
            if let Some(taken) = refused::id_for(self.src.source_id, ids) {
                return Piece::Original(self, taken);
            }
            return Piece::Original(self, ids.photo_id());
        }
        match lookups.photo_of_image(master).and_then(|id| ids.catalog().photo(id).cloned()) {
            Some(master) => Piece::Copy(self, ids.photo_id(), master),
            None => {
                let (id, name) = (self.src.source_id, name_of(self.src));
                Piece::Made(left_out(id, &name, &self.identity, ExceptionKind::MasterSkipped, "its original is not in the library", self.after))
            }
        }
    }

    fn added(self, catalog: &Catalog, from: StartFrom<'_>) -> Unit {
        let mapped = self.map(catalog, from);
        let (lines, counts) = self.report(&mapped, None);
        let record = Record::AddPhoto { identity: self.identity, photo: Box::new(mapped.photo), label_names: Vec::new() };
        Unit { source_id: self.src.source_id, name: name_of(self.src), record, lines, counts, after: self.after }
    }

    /// The image is the library's photo `live`.
    fn of_the_library(self, catalog: &Catalog, lookups: &Lookups, live: Arc<Photo>) -> Result<Option<Unit>, FailKind> {
        let mapped = self.map(catalog, StartFrom::Library { live: &live, added_now: false });
        let (planned, kept_time) = onto_live(&live, &mapped, self.src);
        let mut merged = updated(&planned, &live).map_err(|e| {
            log::error!("import: image {}: {e}", self.src.source_id);
            FailKind::Internal
        })?;
        // (a video that an earlier release stored as a still, for want of a probe that knew it: an update keeps the
        // library's kind, so the repair is made here, as the import in one step makes it)
        if mapped.photo.kind == MediaKind::Video {
            merged.kind = MediaKind::Video;
        }
        // (as `import::promote_ops`: a baseline from when the photo was browsed would have the catalog's values wait to be
        // written into its file)
        if live.local && !merged.local {
            merged.embedded = None;
        }
        let (lines, counts) = self.report(&mapped, kept_time);
        let unchanged = merged.kind == live.kind && is_unchanged(&live, &merged);
        if unchanged && (!(self.named || !lines.is_empty()) || lookups.is_known(self.src.source_id, &self.identity, live.id)) {
            return Ok(None);
        }
        let identity = self.identity;
        let record = if unchanged {
            Record::BoundPhoto { identity, photo: live.id }
        } else {
            Record::ReplacePhoto { identity, merged: Box::new(merged), live }
        };
        Ok(Some(Unit { source_id: self.src.source_id, name: name_of(self.src), record, lines, counts, after: self.after }))
    }

    /// What the mapping left out or changed, for the report.
    fn report(&self, mapped: &Mapped, kept_time: Option<MapNote>) -> (Vec<ExceptionLine>, Vec<Count>) {
        let (source_id, name) = (self.src.source_id, name_of(self.src));
        if let Some(w) = &mapped.settings_warning {
            self.settings_warnings.lock().unwrap_or_else(PoisonError::into_inner).insert(source_id, w.clone());
        }
        let line = |kind, reason| ExceptionLine { kind, source_id, name: name.clone(), reason };
        let mut lines: Vec<ExceptionLine> = mapped.notes.iter().chain(&kept_time).map(|n| line(kind_of(n), n.line(source_id, SOURCE))).collect();
        if mapped.untimed {
            lines.push(line(ExceptionKind::EditTimeMissing, format!("image {source_id}: {SOURCE}'s last edit time is missing or not a date")));
        }
        let count = |field: &String| Count { kind: ExceptionKind::SettingUnsupported, field: field.clone(), example: Some(name.clone()) };
        (lines, mapped.unmapped.iter().map(count).collect())
    }
}

fn kind_of(note: &MapNote) -> ExceptionKind {
    match note {
        MapNote::PacketSettings(_) | MapNote::PacketUnreadable(_) => ExceptionKind::PacketUnreadable,
        MapNote::CaptureTime(_) | MapNote::InheritedCaptureTime(_) => ExceptionKind::CaptureTimeInvalid,
        MapNote::SettingsUnreadable(_) => ExceptionKind::SettingsUnreadable,
        MapNote::HistoryUnreadable(_) => ExceptionKind::HistoryStepsLeftOut,
        MapNote::HistoryTrimmed(_) => ExceptionKind::HistoryTrimmed,
        MapNote::SnapshotsUnreadable(_) => ExceptionKind::SnapshotsLeftOut,
        MapNote::LibraryCaptureTimeKept(_) => ExceptionKind::LibraryCaptureTimeKept,
        MapNote::LabelNotImported(_) => ExceptionKind::LabelNotImported,
    }
}

/// The library's photo `live` with what the import says about it: exactly what the ops of an import in one step carry over,
/// and nothing else of the mapped record (a cached packet can also hold scores or a video's poster, which only a new photo
/// takes). A photo dated at the import, for want of an edit time that can be read, keeps a date it has: or every import of the
/// same catalog would find it changed.
fn onto_live(live: &Photo, mapped: &Mapped, src: &CatalogPhoto) -> (Photo, Option<MapNote>) {
    let m = &mapped.photo;
    let mut p = live.clone();
    p.local = m.local;
    p.copy_name = m.copy_name.clone();
    p.import_look = m.import_look.clone();
    p.rating = m.rating;
    p.flag = m.flag;
    p.label = m.label;
    p.meta = m.meta.clone();
    p.captured = m.captured.clone();
    let note = keep_unsettable_capture_time(live.captured.as_deref(), &mut p);
    p.develop = if m.develop.over_list_limits() {
        let mut capped = (*m.develop).clone();
        capped.cap_lists();
        Arc::new(capped)
    } else {
        m.develop.clone()
    };
    p.edited = if mapped.untimed && live.edited.is_some() { live.edited.clone() } else { m.edited.clone() };
    if !mapped.keep_develop && !src.history.is_empty() {
        p.history = m.history.clone();
        p.history_cursor = m.history_cursor;
    }
    if !mapped.keep_develop && !src.snapshots.is_empty() {
        p.versions = m.versions.clone();
    }
    (p, note)
}

// ---- which photo it is

/// A row of the journal, kept by its place in the chunk that holds it.
struct RowAt {
    rows: Arc<ChunkRows>,
    at: usize,
}

impl RowAt {
    fn row(&self) -> Option<&PhotoRow> {
        self.rows.photos.get(self.at)
    }
}

/// What the library knows of the catalog's images.
struct Lookups {
    /// The import that runs (`None`: a look at the catalog outside one).
    import: Option<ImportId>,
    /// By identity: the photo in the newest row of an earlier import that names one, of any catalog. (A row without a photo,
    /// of an image that was left out then, says nothing about which photo it is.)
    by_identity: HashMap<String, Vec<PhotoId>>,
    /// By the image's id: the newest row of an earlier import of this catalog, with or without a photo.
    earlier: HashMap<i64, RowAt>,
    /// By the image's id: this import's own rows.
    mine: HashMap<i64, Option<PhotoId>>,
    /// The photos this import added.
    added: HashSet<PhotoId>,
    /// By the collection's id: the album in the newest row of an earlier import of this catalog that names one.
    earlier_albums: HashMap<i64, AlbumId>,
    /// By the collection's id: this import's own rows.
    my_albums: HashMap<i64, AlbumRow>,
    /// The stacks this import added.
    my_stacks: HashSet<StackId>,
    /// The next chunk of this import to read.
    next_chunk: ChunkNo,
    /// The library's originals by path, without those this import added.
    by_path: HashMap<String, PhotoId>,
    /// The photos from this id on are not in `by_path` yet.
    next_photo: PhotoId,
    /// [`Catalog::files_changed_at`] when `by_path` was made.
    files_at: u64,
    /// How many photos the library had when `by_path` was last brought up to date.
    photos: usize,
}

/// The library's photos of each image that an import (other than `except`) has a row for, by the image's identity, the oldest
/// row first. A copy of a catalog has the same identities for other files, so which of them is the image is the caller's to
/// choose: the newest that has the image's path.
pub(crate) fn photos_by_identity(cat: &Catalog, except: Option<ImportId>) -> HashMap<String, Vec<PhotoId>> {
    let mut imports: Vec<_> = cat.imports().iter().filter(|(id, _)| Some(**id) != except).map(|(_, rec)| rec).collect();
    // (oldest first: the newest row stays)
    imports.sort_by_key(|rec| rec.header.ordinal);
    let rows = imports.into_iter().flat_map(|rec| rec.chunks.values()).flat_map(|rows| rows.photos.iter());
    let mut out: HashMap<String, Vec<PhotoId>> = HashMap::new();
    for (identity, photo) in rows.filter_map(|row| Some((&row.identity, row.photo?))) {
        let photos = out.entry(identity.clone()).or_default();
        if photos.last() != Some(&photo) {
            photos.push(photo);
        }
    }
    out
}

/// The library photo that each image of the catalog `data` is, by the rule an import matches images with: by what the
/// imports of this library recorded, else by the import index of older ones (the photo must still have that original), else,
/// for a master, by its original's path. A photo the user removed is matched as any other.
pub(crate) fn matched_photos(cat: &Catalog, index: &ImportIndex, data: &CatalogImport) -> HashMap<i64, PhotoId> {
    let mut lookups = Lookups::new(cat, None, &data.source);
    lookups.catch_up(cat);
    let mut out = HashMap::new();
    for src in &data.photos {
        let master = number(&src.image, "masterImage") == 0;
        if let Some(photo) = lookups.library_photo(cat, index, &identity(data, src), src, master) {
            out.insert(src.source_id, photo.id);
        }
    }
    out
}

impl Lookups {
    fn new(cat: &Catalog, import: Option<ImportId>, source: &str) -> Lookups {
        let source = key(source);
        let mut earlier = HashMap::new();
        let mut earlier_albums = HashMap::new();
        let mut others: Vec<_> = cat.imports().iter().filter(|(id, _)| Some(**id) != import).map(|(_, rec)| rec).collect();
        // (oldest first: the newest row stays)
        others.sort_by_key(|rec| rec.header.ordinal);
        for rec in others {
            if key(&rec.header.source) != source {
                continue;
            }
            for rows in rec.chunks.values() {
                for (at, row) in rows.photos.iter().enumerate() {
                    earlier.insert(row.source_id, RowAt { rows: rows.clone(), at });
                }
                earlier_albums.extend(rows.albums.iter().filter_map(|row| Some((row.source_id, row.album?))));
            }
        }
        Lookups {
            import,
            by_identity: photos_by_identity(cat, import),
            earlier,
            mine: HashMap::new(),
            added: HashSet::new(),
            earlier_albums,
            my_albums: HashMap::new(),
            my_stacks: HashSet::new(),
            next_chunk: 0,
            by_path: HashMap::new(),
            next_photo: PhotoId(0),
            files_at: cat.files_changed_at(),
            photos: 0,
        }
    }

    /// Take in the chunks this import has made and the photos added to the library since the last ask.
    fn catch_up(&mut self, cat: &Catalog) {
        if let Some(rec) = self.import.and_then(|import| cat.import(import)) {
            for (no, rows) in rec.chunks.range(self.next_chunk..) {
                for row in &rows.photos {
                    self.mine.insert(row.source_id, row.photo);
                    if let (true, Some(photo)) = (row.added, row.photo) {
                        self.added.insert(photo);
                    }
                }
                self.my_albums.extend(rows.albums.iter().map(|row| (row.source_id, row.clone())));
                self.my_stacks.extend(rows.stacks.iter().filter(|row| row.added).filter_map(|row| row.stack));
                self.next_chunk = no.saturating_add(1);
            }
        }
        // (a photo that was given another file while the import ran: one that has the path now may not be known by it)
        if self.files_at != cat.files_changed_at() {
            self.files_at = cat.files_changed_at();
            self.next_photo = PhotoId(0);
        }
        self.new_paths(cat);
        // (more photos or fewer than the new ones account for: a deletion was undone, say, and the photo has the id it had)
        if self.photos != cat.len() {
            self.next_photo = PhotoId(0);
            self.new_paths(cat);
        }
    }

    /// Take the paths of the photos from `next_photo` on into `by_path`: all of them anew when it is the first.
    fn new_paths(&mut self, cat: &Catalog) {
        if self.next_photo == PhotoId(0) {
            self.by_path.clear();
            self.photos = 0;
        }
        for p in cat.photos_from(self.next_photo) {
            if p.copy_of.is_none()
                && !self.added.contains(&p.id)
                && let Some(path) = source_path(p)
            {
                let path = key(path);
                // (of several at one path, one the user removed does not stand in for one that is still there)
                let hides = p.deleted && self.by_path.get(&path).and_then(|id| cat.photo(*id)).is_some_and(|q| !q.deleted);
                if !hides {
                    self.by_path.insert(path, p.id);
                }
            }
            self.photos = self.photos.saturating_add(1);
            self.next_photo = PhotoId(p.id.0.saturating_add(1));
        }
    }

    /// The photo of the library that image `src` is, if it has one.
    fn library_photo<'c>(
        &mut self,
        cat: &'c Catalog,
        index: &ImportIndex,
        identity: &str,
        src: &CatalogPhoto,
        master: bool,
    ) -> Option<&'c Arc<Photo>> {
        let path = key(&src.path);
        let there = |id: PhotoId| cat.photo(id).filter(|p| source_path(p).is_some_and(|q| key(q) == path));
        let recorded = self.by_identity.get(identity).and_then(|ids| ids.iter().rev().copied().find_map(there));
        let indexed = || index.photos.get(identity).copied().map(PhotoId).filter(|id| !self.added.contains(id)).and_then(there);
        if let Some(p) = recorded.or_else(indexed) {
            return Some(p);
        }
        if !master {
            return None;
        }
        let by_path = there(*self.by_path.get(&path)?).filter(|p| p.copy_of.is_none());
        if by_path.is_none() {
            // The photo has gone or has another file since the index was made: another one may have the path. (Once for an
            // ask, nearly: nothing changes the library during it, so an index made now has no such entry.)
            self.by_path.clear();
            self.next_photo = PhotoId(0);
            self.catch_up(cat);
            return self.by_path.get(&path).and_then(|id| cat.photo(*id));
        }
        by_path
    }

    /// The photo that an image was matched to or became: by this import's rows, else by the newest row of an earlier import of
    /// this catalog (an image that this import went through and that differs from it in anything has a row of its own).
    /// `None`: it was left out, or the catalog has changed under the import.
    fn photo_of_image(&self, image: i64) -> Option<PhotoId> {
        match self.mine.get(&image) {
            Some(photo) => *photo,
            None => self.earlier.get(&image).and_then(RowAt::row).and_then(|r| r.photo),
        }
    }

    /// Whether a lookup of `image` by its id finds `photo` already, with the same identity.
    fn is_known(&self, image: i64, identity: &str, photo: PhotoId) -> bool {
        self.earlier.get(&image).and_then(RowAt::row).is_some_and(|r| r.photo == Some(photo) && r.identity == identity)
    }
}

/// For tests: an image whose record the library refuses (its new photo has the id of one that is there).
#[cfg(any(test, feature = "test-support"))]
pub(crate) mod refused {
    use std::cell::Cell;

    use super::{PhotoId, Planner};

    thread_local!(pub static IMAGE: Cell<Option<i64>> = const { Cell::new(None) });

    pub(super) fn id_for(source_id: i64, ids: &Planner<'_>) -> Option<PhotoId> {
        (IMAGE.get() == Some(source_id)).then(|| ids.catalog().photos().next().map(|p| p.id)).flatten()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;

    #[test]
    fn every_note_has_its_kind_in_the_file_of_exceptions() {
        use crate::lightroom_albums::CollectionNote as C;
        use ExceptionKind as K;
        use MapNote as M;
        let s = String::new;
        for (note, kind) in [
            (M::PacketSettings(s()), K::PacketUnreadable),
            (M::PacketUnreadable(s()), K::PacketUnreadable),
            (M::CaptureTime(s()), K::CaptureTimeInvalid),
            (M::InheritedCaptureTime(s()), K::CaptureTimeInvalid),
            (M::SettingsUnreadable(s()), K::SettingsUnreadable),
            (M::HistoryUnreadable(1), K::HistoryStepsLeftOut),
            (M::HistoryTrimmed(1), K::HistoryTrimmed),
            (M::SnapshotsUnreadable(1), K::SnapshotsLeftOut),
            (M::LibraryCaptureTimeKept(s()), K::LibraryCaptureTimeKept),
            (M::LabelNotImported(s()), K::LabelNotImported),
        ] {
            assert_eq!(kind_of(&note), kind, "{note:?}");
        }
        let mut data = crate::lightroom_fixture::dir("note-kinds");
        data.push("a.lrcat");
        crate::lightroom_fixture::write(&data, &crate::lightroom_fixture::one_photo(&data, ""));
        let mut data_read = crate::lightroom_catalog::read(&data).unwrap();
        data_read.collections = vec![serde_json::from_value(serde_json::json!({"id_local": 1, "name": "c", "parent": 0})).unwrap()];
        let all = crate::lightroom_albums::Collections::of(&data_read);
        let c = all.get(1).unwrap();
        for (note, kind) in [
            (C::Duplicate { kept: s(), photos: false }, K::CollectionDuplicated),
            (C::Moved { why: s(), into: None }, K::CollectionMoved),
            (C::SetNotCreated, K::SetNotCreated),
            (C::StaysStatic, K::SmartMadeStatic),
            (C::MadeStatic(s()), K::SmartMadeStatic),
            (C::RulesLost(Vec::new()), K::SmartRulesLost),
            (C::LayoutNotImported(s()), K::LayoutNotImported),
            (C::LayoutChanged(s()), K::LayoutChanged),
            (C::LayoutNotAdded, K::LayoutNotAdded),
            (C::TakesNoPhotos { album: s(), folder: false }, K::AlbumTakesNoPhotos),
        ] {
            assert_eq!(albums::line(c, &note).kind, kind);
        }
        if let Some(dir) = data.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// A library with a photo at each of `paths` (ids from 1 on), the lookups of an import into it, and one image of a
    /// catalog, at the first path.
    fn lookups_of(tag: &str, paths: &[&str]) -> (Catalog, Lookups, CatalogPhoto) {
        let mut cat = Catalog::default();
        for path in paths {
            let id = cat.alloc_photo_id();
            let photo = Photo::new(id, lcc_catalog::Source::File { path: (*path).into() }, "x", "ARW", 3, 2, "2026-01-01T00:00:00");
            cat.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        }
        let root = crate::lightroom_fixture::dir(tag);
        let count = AtomicUsize::new(0);
        let lr = crate::lightroom_fixture::catalog(&root, "a", 1);
        let (data, _) = crate::lightroom_catalog::read_stamped(&lr, &AtomicBool::new(false), &count, &count).unwrap();
        let mut image = data.photos.into_iter().next().unwrap();
        image.path = paths[0].into();
        let _ = std::fs::remove_dir_all(root);
        let lookups = Lookups::new(&cat, Some(ImportId(1)), "lr");
        (cat, lookups, image)
    }

    #[test]
    fn a_path_entry_that_no_longer_holds_is_looked_up_again() {
        let (cat, mut lookups, image) = lookups_of("lookup-moved", &["/a/1.ARW", "/a/2.ARW"]);
        lookups.catch_up(&cat);
        lookups.by_path.insert(key("/a/1.ARW"), PhotoId(2));
        let found = lookups.library_photo(&cat, &ImportIndex::default(), "nothing", &image, true).map(|p| p.id);
        assert_eq!(found, Some(PhotoId(1)));
    }

    /// A photo that was deleted does not stand in the way of the live one at its path, whichever came first.
    #[test]
    fn a_deleted_photo_does_not_hide_the_live_one_at_its_path() {
        for deleted in [1, 2] {
            let (mut cat, mut lookups, image) = lookups_of("lookup-deleted", &["/a/1.ARW", "/a/1.ARW"]);
            cat.apply(lcc_catalog::Op::SetDeleted { id: PhotoId(deleted), deleted: true }).unwrap();
            lookups.catch_up(&cat);
            let found = lookups.library_photo(&cat, &ImportIndex::default(), "nothing", &image, true).map(|p| p.id);
            assert_eq!(found, Some(PhotoId(3 - deleted)), "{deleted} deleted");
        }
    }

    /// A catalog imported more than once: the image is the photo of the newest row that still has its path, before what the
    /// older index says.
    #[test]
    fn the_newest_row_whose_photo_has_the_path_is_the_image() {
        use lcc_catalog::Op;
        use lcc_catalog::imports::{BeforeChunk, Cursor, ImportBegin, ImportChunk, ImportKind, ImportStatus, Packed, SourceStamp};
        let (mut cat, _, image) = lookups_of("lookup-newest", &["/a/1.ARW", "/a/1.ARW", "/b/2.ARW"]);
        for n in 1..=3u64 {
            let row = PhotoRow { identity: "x".into(), source_id: 1, photo: Some(PhotoId(n)), added: false, skipped: false, fp: None };
            let chunk = ImportChunk {
                import: ImportId(u128::from(n)),
                begin: Some(ImportBegin {
                    source: "lr".into(),
                    source_stamp: SourceStamp { len: 1, head: Packed(vec![1]), wal: None },
                    update_existing: false,
                    started: "2026-01-01T00:00:00".into(),
                    labels: None,
                }),
                kind: ImportKind::Import,
                cursor: Cursor::Masters { after: None },
                rows: ChunkRows { photos: vec![row], ..Default::default() },
                before: BeforeChunk::default(),
                exceptions: Default::default(),
            };
            cat.apply(Op::ImportChunk { chunk: Box::new(chunk) }).unwrap();
            cat.apply(Op::ImportStatus { import: ImportId(u128::from(n)), status: ImportStatus::Cancelled }).unwrap();
        }
        let mut lookups = Lookups::new(&cat, None, "lr");
        lookups.catch_up(&cat);
        let index = ImportIndex { photos: [("x".to_string(), 1)].into(), ..Default::default() };
        // (the newest names a photo of another file)
        assert_eq!(lookups.library_photo(&cat, &index, "x", &image, false).map(|p| p.id), Some(PhotoId(2)));
    }

    /// An entry of the one-step import's index can name an id that this import has since given to a photo it added.
    #[test]
    fn a_stale_index_entry_does_not_match_a_photo_this_import_added() {
        let (cat, mut lookups, image) = lookups_of("lookup-stale", &["/a/1.ARW"]);
        let index = ImportIndex { photos: [("image".to_string(), 1)].into(), ..Default::default() };
        lookups.added.insert(PhotoId(1));
        lookups.catch_up(&cat);
        assert!(lookups.library_photo(&cat, &index, "image", &image, true).is_none());
        lookups.added.clear();
        assert_eq!(lookups.library_photo(&cat, &index, "image", &image, false).map(|p| p.id), Some(PhotoId(1)));
    }

    /// A row is written anew when the image's identity is another one now: the next import, which may have nothing else to
    /// find a virtual copy by, looks for the new one.
    #[test]
    fn an_image_is_known_only_with_the_same_photo_and_identity() {
        let (_, mut lookups, _) = lookups_of("lookup-known", &["/a/1.ARW"]);
        let row = PhotoRow { identity: "a".into(), source_id: 7, photo: Some(PhotoId(1)), added: false, skipped: false, fp: None };
        let rows = Arc::new(ChunkRows { photos: vec![row], ..Default::default() });
        lookups.earlier.insert(7, RowAt { rows, at: 0 });
        assert!(lookups.is_known(7, "a", PhotoId(1)));
        for (image, identity, photo) in [(7, "b", 1), (7, "a", 2), (8, "a", 1)] {
            assert!(!lookups.is_known(image, identity, PhotoId(photo)), "{image} {identity} {photo}");
        }
    }

    /// What there is one of for every photo goes to the thread that frees it: whatever stays is freed by the window's.
    #[test]
    fn a_stream_that_ends_keeps_no_record_of_the_catalog() {
        let root = crate::lightroom_fixture::dir("stream-ends");
        let lr = crate::lightroom_fixture::catalog(&root, "a", 3);
        let count = AtomicUsize::new(0);
        let (data, _) = crate::lightroom_catalog::read_stamped(&lr, &AtomicBool::new(false), &count, &count).unwrap();
        let mut stream = LightroomStream::new(&crate::Session::new(), data, ImportIndex::default()).unwrap();
        let kept = |s: &LightroomStream| {
            let members: usize = s.book.list.iter().map(|c| c.images.len()).sum();
            (s.images(), s.data.photos.len(), s.book.list.len(), members)
        };
        assert_eq!(kept(&stream), (3, 3, 2, 1));
        let (photos, [masters, copies], book, ..) = stream.take_records();
        assert_eq!((photos.len(), masters.len(), copies.len(), book.list.len()), (3, 3, 0, 2));
        assert_eq!(kept(&stream), (0, 0, 0, 0));
        drop(stream);
        let _ = std::fs::remove_dir_all(root);
    }
}
