//! What a Lightroom catalog says of its collections and stacks, and what an import makes of it: read once from the tables'
//! rows ([`Collections::of`], [`stacks_of`]) and decided here for both imports, the one in one step
//! ([`crate::lightroom_catalog`]) and the streamed one ([`crate::lightroom_stream`]). Which album a collection is, which photo
//! an image is, and when each is written, is theirs.
//!
//! - A collection set becomes a folder; a smart collection a smart album, if its rules can be expressed here; everything else
//!   (collections, saved prints, books, slideshows, web galleries) an album with its photos, a saved print with its layout.
//! - An album goes into the nearest collection set above it ([`Collections::parent`]).
//! - What did not come over as it was is a [`CollectionNote`].

use std::collections::{BTreeMap, HashMap, HashSet};

use lcc_catalog::{Album, AlbumId, Catalog, ColorLabel, Filter, PhotoId, RuleSet};
use serde_json::Value;

use crate::lightroom_catalog::{CatalogImport, Row, id_of, image_of, number, text};
use crate::lightroom_print::SavedPrint;

/// How deep a collection can be nested (`lightroom_catalog::validate` refuses a deeper catalog).
pub(crate) const MAX_NESTING: usize = 64;

/// What a collection is, by its `creationId`: the one place that says so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CollectionKind {
    /// `com.adobe.ag.library.group`
    Set,
    /// `com.adobe.ag.library.smart_collection`
    Smart,
    /// `com.adobe.ag.print` (an unsaved one is `….print.unsaved`)
    SavedPrint,
    /// Collections, books, slideshows, web galleries: an album.
    Plain,
}

impl CollectionKind {
    fn of(r: &Row) -> CollectionKind {
        let id = text(r, "creationId");
        // (a set first: a folder can have no rules)
        if id.contains("group") {
            CollectionKind::Set
        } else if id.contains("smart") {
            CollectionKind::Smart
        } else if id == "com.adobe.ag.print" {
            CollectionKind::SavedPrint
        } else {
            CollectionKind::Plain
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Collection {
    pub id: i64,
    pub name: String,
    /// 0: at the top.
    pub parent: i64,
    pub kind: CollectionKind,
    /// Lightroom's own (the Quick Collection, …): not imported.
    pub system_only: bool,
    /// Its images, in Lightroom's custom order.
    pub images: Vec<i64>,
    pub label: Option<ColorLabel>,
    /// A smart collection's rules, as Lightroom writes them.
    rules: Option<String>,
    /// A saved print's layout, as Lightroom writes it.
    layout: Option<String>,
}

/// A different collection with the id of an earlier one: two albums can't have one id, so it is left out (#1588: one bad
/// Lightroom record costs that record, not the import). The photos listed under the id go to the first.
#[derive(Clone, Debug)]
pub(crate) struct Duplicate {
    /// The id, which is the kept collection's.
    pub id: i64,
    pub name: String,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Collections {
    /// Each id once, in catalog order.
    pub list: Vec<Collection>,
    /// Where in `list` an id is.
    at: BTreeMap<i64, usize>,
    pub duplicates: Vec<Duplicate>,
    /// What Lightroom's Collection rule can match, by name: ordinary collections only, never a set, nor a smart collection (so
    /// a smart collection never matches itself, nor one whose rules match it back).
    names: Vec<(String, i64)>,
    /// Members whose collection is not a collection id.
    pub unkeyed_members: usize,
}

impl Collections {
    pub fn of(data: &CatalogImport) -> Collections {
        let mut out = Collections::default();
        let content = |module: &str| -> HashMap<i64, &str> {
            data.collection_content
                .iter()
                .filter(|r| text(r, "owningModule") == module)
                .map(|r| (number(r, "collection"), text(r, "content")))
                .collect()
        };
        let (rules, layouts) = (content("ag.library.smart_collection"), content("com.adobe.ag.print"));
        let labels: HashMap<i64, ColorLabel> = data.collection_labels.iter().map(|l| (l.collection, l.label)).collect();
        let mut first: HashMap<i64, &Row> = HashMap::new();
        for r in &data.collections {
            let (id, name, kind) = (number(r, "id_local"), text(r, "name"), CollectionKind::of(r));
            if !matches!(kind, CollectionKind::Set | CollectionKind::Smart) {
                out.names.push((name.into(), id));
            }
            if let Some(kept) = first.get(&id) {
                // (a row repeated as it is drops quietly)
                if *kept != r {
                    out.duplicates.push(Duplicate { id, name: name.into() });
                }
                continue;
            }
            first.insert(id, r);
            out.at.insert(id, out.list.len());
            out.list.push(Collection {
                id,
                name: name.into(),
                parent: number(r, "parent"),
                kind,
                system_only: number(r, "systemOnly") != 0,
                images: Vec::new(),
                label: labels.get(&id).copied(),
                rules: rules.get(&id).map(|c| (*c).into()),
                layout: layouts.get(&id).map(|c| (*c).into()),
            });
        }
        let mut members: HashMap<i64, Vec<&Row>> = HashMap::new();
        for r in &data.members {
            // read strictly: a NULL, text or fractional `collection` names no collection, not collection 0 (or 1 for 1.5)
            match id_of(r, "collection") {
                Some(id) => members.entry(id).or_default().push(r),
                None => out.unkeyed_members = out.unkeyed_members.saturating_add(1),
            }
        }
        for (id, mut rows) in members {
            rows.sort_by(|a, b| text(a, "positionInCollection").cmp(text(b, "positionInCollection")));
            if let Some(c) = out.at.get(&id).and_then(|at| out.list.get_mut(*at)) {
                c.images = rows.into_iter().filter_map(image_of).collect();
            }
        }
        out
    }

    pub fn get(&self, id: i64) -> Option<&Collection> {
        self.at.get(&id).and_then(|at| self.list.get(*at))
    }

    /// The collections after the id `after`, by id.
    pub fn after(&self, after: Option<i64>) -> impl Iterator<Item = &Collection> {
        use std::ops::Bound;
        self.at.range((after.map_or(Bound::Unbounded, Bound::Excluded), Bound::Unbounded)).filter_map(|(_, at)| self.list.get(*at))
    }

    /// The collections with parents before what is in them (whatever kind the parent is).
    pub fn parents_first(&self) -> Vec<&Collection> {
        let mut out: Vec<&Collection> = self.list.iter().collect();
        out.sort_by_cached_key(|c| {
            let (mut depth, mut at) = (0usize, c.parent);
            while at != 0 && depth < MAX_NESTING {
                depth = depth.saturating_add(1);
                at = self.get(at).map_or(0, |c| c.parent);
            }
            depth
        });
        out
    }

    /// The collection set `c`'s album goes into (`None`: the top level), and whether that isn't its Lightroom parent.
    /// `is_folder`: whether the album of a collection is one. An imported album nests only in a folder, but Lightroom also
    /// keeps a print, book, slideshow or web gallery (or, in an odd catalog, a collection) inside a plain or smart
    /// collection, and a parent can be system-only (not imported) or gone from the catalog. Such an album joins the nearest
    /// collection set above it.
    pub fn parent(&self, c: &Collection, is_folder: &dyn Fn(i64) -> bool) -> (Option<i64>, bool) {
        let mut at = c.parent;
        let mut seen = HashSet::from([c.id]);
        while at != 0 && !is_folder(at) {
            // `validate` rejects cycles and deep chains; stop at the top level if one got here anyway.
            if seen.len() > MAX_NESTING || !seen.insert(at) {
                return (None, true);
            }
            at = self.get(at).map_or(0, |c| c.parent);
        }
        ((at != 0).then_some(at), at != c.parent)
    }

    /// Why `c` goes into `set` (`None`: to the top level) and not where Lightroom has it. `album`: the library's album of a
    /// collection, as far as it is there already.
    pub fn moved<'a>(&self, c: &Collection, set: Option<i64>, album: &dyn Fn(i64) -> Option<&'a Album>) -> CollectionNote {
        let why = match self.get(c.parent) {
            None => "its parent collection isn't in the catalog".to_string(),
            Some(p) => match album(p.id) {
                // a set imported earlier whose album is no longer a folder
                Some(a) if p.kind == CollectionKind::Set => {
                    format!("its collection set “{}” is the album “{}” in this library, which isn't a folder", p.name, a.name)
                }
                _ => format!("Lightroom keeps it inside “{}”, which isn't a collection set", p.name),
            },
        };
        // the set's name in this library: the user may have renamed it since an earlier import
        let into = set.and_then(|id| album(id).map(|a| a.name.clone()).or_else(|| self.get(id).map(|s| s.name.clone())));
        CollectionNote::Moved { why, into }
    }

    /// The collections that a Collection rule can match, with their albums: those `album` gives one.
    pub fn named(&self, album: &dyn Fn(i64) -> Option<AlbumId>) -> Vec<(&str, AlbumId)> {
        self.names.iter().filter_map(|(name, id)| Some((name.as_str(), album(*id)?))).collect()
    }

    /// The names of the collections that `c`'s rules test and that `is_lost` says have no album.
    pub fn rules_lost(&self, c: &Collection, is_lost: &dyn Fn(i64) -> bool) -> Vec<&str> {
        if !self.names.iter().any(|(_, id)| is_lost(*id)) {
            return Vec::new();
        }
        // (each collection under a number of its own, whether it has an album or not; what the rules test then is by that number)
        let numbered: Vec<(&str, AlbumId)> = self.names.iter().zip(0u64..).map(|((name, _), n)| (name.as_str(), AlbumId(n))).collect();
        let tested: HashSet<AlbumId> = match c.rules(&numbered) {
            Some(Ok(rules)) => rules.albums_tested().into_iter().collect(),
            _ => return Vec::new(),
        };
        let lost = self.names.iter().zip(0u64..).filter(|((_, id), n)| is_lost(*id) && tested.contains(&AlbumId(*n)));
        lost.map(|((name, _), _)| name.as_str()).collect()
    }
}

impl Collection {
    /// The rules of a smart collection, or why they can't be used; `None`: it is none. `named`: [`Collections::named`].
    pub fn rules(&self, named: &[(&str, AlbumId)]) -> Option<Result<RuleSet, String>> {
        (self.kind == CollectionKind::Smart).then(|| match &self.rules {
            Some(content) => crate::lightroom_smart::smart_rules(content, named),
            None => Err("smart rules missing".into()),
        })
    }

    /// The layout of a saved print whose photos are `members`, or why it can't be used. `photo`: the photo an image became.
    pub fn saved_print(&self, photo: &dyn Fn(i64) -> Option<PhotoId>, members: &[PhotoId]) -> Result<SavedPrint, String> {
        let content = self.layout.as_deref().ok_or("the catalog has no layout for it")?;
        let mut print = crate::lightroom_print::saved_print(content, photo, members)?;
        print.document = crate::creations::stored_print(&print.document)?;
        Ok(print)
    }

    /// The images that the cells of a saved print's layout name.
    pub fn print_images(&self) -> Vec<i64> {
        let named = std::cell::RefCell::new(Vec::new());
        if self.kind == CollectionKind::SavedPrint {
            // (the reader of the layout asks for each; what it makes of the layout without them is of no use here)
            let _ = self.saved_print(
                &|image| {
                    named.borrow_mut().push(image);
                    None
                },
                &[],
            );
        }
        named.into_inner()
    }
}

/// What to say of collection `c` when `album`, the library's album of it, can't be given its photos (it is a folder or a smart
/// album by now) and `new`, those it doesn't have, is not empty. A set that is a folder and a smart collection that is a smart
/// album are as they should be.
pub(crate) fn takes_no_photos(c: &Collection, album: &Album, new: &[PhotoId]) -> Option<CollectionNote> {
    if !(album.folder || album.is_smart()) || new.is_empty() {
        return None;
    }
    let as_it_is_there = if album.folder { c.kind == CollectionKind::Set } else { c.kind == CollectionKind::Smart };
    (!as_it_is_there).then(|| CollectionNote::TakesNoPhotos { album: album.name.clone(), folder: album.folder })
}

/// Whether albums `from` test album `to`, directly or through the smart albums they test: those of the library, and `queued`,
/// the smart albums this import adds (each with the albums it tests). Loops already there end the search.
/// (`Catalog::apply_new` refuses an album that would include itself. The rules test ordinary collections only, so only a library
/// album that already tests the new id, in a damaged library, can close a loop.)
fn leads_to(cat: &Catalog, queued: &HashMap<AlbumId, Vec<AlbumId>>, from: Vec<AlbumId>, to: AlbumId) -> bool {
    let mut seen = HashSet::new();
    let mut next = from;
    while let Some(a) = next.pop() {
        if a == to {
            return true;
        }
        if !seen.insert(a) {
            continue;
        }
        match queued.get(&a) {
            Some(tested) => next.extend(tested.iter().copied()),
            None => next.extend(cat.album(a).and_then(|al| al.smart.as_deref()).map(Filter::albums_tested).unwrap_or_default()),
        }
    }
    false
}

/// The most conditions all the smart albums of one import may come to together: each is capped on its own
/// ([`crate::lightroom_smart::MAX_CONDITIONS`]), and a catalog can hold any number of them.
pub(crate) const MAX_IMPORT_CONDITIONS: usize = 100_000;

/// The smart albums an import is adding: what each tests, which the library doesn't know yet, and how many conditions
/// they come to together.
#[derive(Default)]
pub(crate) struct NewSmartAlbums {
    tested: HashMap<AlbumId, Vec<AlbumId>>,
    conditions: usize,
}

impl NewSmartAlbums {
    /// The filter of the new smart album `id` with `rules`, unless they would make it include itself or take the
    /// import past its conditions.
    pub fn filter(&mut self, cat: &Catalog, id: AlbumId, rules: RuleSet) -> Result<Box<Filter>, String> {
        let tested = rules.albums_tested();
        if leads_to(cat, &self.tested, tested.clone(), id) {
            return Err("its rules would make it include itself through the albums they test".into());
        }
        let more = rules.rules.iter().map(crate::lightroom_smart::conditions).fold(0, usize::saturating_add);
        let conditions = self.conditions.saturating_add(more);
        if conditions > MAX_IMPORT_CONDITIONS {
            return Err(format!("the catalog's smart collections come to more than {MAX_IMPORT_CONDITIONS} conditions together"));
        }
        self.conditions = conditions;
        self.tested.insert(id, tested);
        Ok(Box::new(Filter { rule_set: Some(rules), ..Default::default() }))
    }
}

/// What became of a collection other than an album just like it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CollectionNote {
    /// Left out: it has the id of the collection `kept`, to which the photos listed under the id go, if there are any.
    Duplicate { kept: String, photos: bool },
    /// It isn't where Lightroom has it, but in the set `into` (`None`: at the top level).
    Moved { why: String, into: Option<String> },
    /// The album of its set is not there.
    SetNotCreated,
    /// A smart collection that an earlier import made static, and whose rules could be used now.
    StaysStatic,
    /// A smart collection whose rules can't be used.
    MadeStatic(String),
    /// The rules of a smart collection test these collections, which have no album.
    RulesLost(Vec<String>),
    /// The layout of a saved print can't be used.
    LayoutNotImported(String),
    /// Something of a saved print's layout is different.
    LayoutChanged(String),
    /// The album was there before the import.
    LayoutNotAdded,
    /// Its album, of this name, is a folder or a smart album by now.
    TakesNoPhotos { album: String, folder: bool },
}

impl CollectionNote {
    /// The line of the import's report for the collection `name`. `source`: the program the catalog comes from.
    pub fn line(&self, name: &str, id: i64, source: &str) -> String {
        match self {
            Self::Duplicate { kept, photos } => {
                let photos = if *photos { format!("; the photos listed under that id go to “{kept}”") } else { String::new() };
                format!("collection “{name}”: not imported, it has the id of collection “{kept}”{photos}")
            }
            // the Lightroom id tells apart collections that share a name (#2165)
            Self::Moved { why, into } => {
                let to = into.as_ref().map_or_else(|| "at the top level".to_string(), |set| format!("into “{set}”"));
                format!("{name}: {why}; imported {to} ({source} collection {id})")
            }
            Self::SetNotCreated => {
                format!("{name}: its collection set could not be created first; imported at the top level ({source} collection {id})")
            }
            Self::StaysStatic => {
                format!("{name}: an earlier import created a static album; it stays static (delete it and reimport to get a smart album)")
            }
            Self::MadeStatic(why) => format!("{name}: {why}; imported current membership (the rules are only in the Lightroom catalog)"),
            Self::RulesLost(lost) => {
                let lost = lost.iter().map(|n| format!("“{n}”")).collect::<Vec<_>>().join(", ");
                format!(
                    "{name}: its rules test {lost}, which could not be created or is not in the library any more; that part of the rules was left out"
                )
            }
            Self::LayoutNotImported(why) => {
                format!(
                    "{name}: its print layout isn't imported: {why}; imported as a plain collection (the layout is only in the Lightroom catalog)"
                )
            }
            Self::LayoutChanged(what) => format!("{name}: saved print: {what}"),
            Self::LayoutNotAdded => format!(
                "{name}: its album was in the library already, so its print layout wasn't added (delete the album and import again to get it)"
            ),
            Self::TakesNoPhotos { album, folder } => {
                let what = if *folder { "folder" } else { "smart album" };
                format!("{name}: it is the {what} “{album}” in this library, which can't be given photos; its photos were not added to an album")
            }
        }
    }
}

/// The line for the members of no collection.
pub(crate) fn unkeyed_members_line(count: usize) -> Option<String> {
    match count {
        0 => None,
        1 => Some("AgLibraryCollectionImage: 1 record added to no album; its collection is not a collection id".into()),
        n => Some(format!("AgLibraryCollectionImage: {n} records added to no album; their collection is not a collection id")),
    }
}

// ---- stacks

#[derive(Clone, Copy, Debug)]
pub(crate) struct StackMember {
    pub image: i64,
    pub collapsed: bool,
}

/// Lightroom's folder stacks, top (position 1) first. A row whose stack is not a whole number names no stack: read as 0, rows
/// with a missing or NULL stack would all join one stack of unrelated photos.
#[derive(Clone, Debug, Default)]
pub(crate) struct Stacks {
    pub by_id: BTreeMap<i64, Vec<StackMember>>,
    /// The images whose stack is not a stack id.
    pub unkeyed: Vec<i64>,
}

pub(crate) fn stacks_of(data: &CatalogImport) -> Stacks {
    let mut unkeyed = Vec::new();
    let mut placed: BTreeMap<i64, Vec<(f64, StackMember)>> = BTreeMap::new();
    for r in &data.stacks {
        let Some(image) = image_of(r) else { continue };
        let Some(stack) = id_of(r, "stack") else {
            unkeyed.push(image);
            continue;
        };
        let position = r.get("position").and_then(Value::as_f64).filter(|p| p.is_finite()).unwrap_or(f64::MAX);
        placed.entry(stack).or_default().push((position, StackMember { image, collapsed: number(r, "collapsed") != 0 }));
    }
    let by_id = placed.into_iter().map(|(id, mut members)| {
        members.sort_by(|a, b| a.0.total_cmp(&b.0));
        (id, members.into_iter().map(|(_, m)| m).collect())
    });
    Stacks { by_id: by_id.collect(), unkeyed }
}

/// What is left of a stack's photos to make one of.
pub(crate) enum ToStack {
    Make {
        photos: Vec<PhotoId>,
        collapsed: bool,
    },
    /// Fewer than two, and none that was in a stack before.
    TooFew,
    /// Fewer than two: the others are in stacks. Or none was imported.
    Nothing,
}

/// The photos of `members` that a new stack takes: photos already stacked in the library keep their stack, and so do those of
/// `taken`, which an earlier stack of the same go takes. `before`: whether a photo that is in a stack was in it before this
/// import.
pub(crate) fn to_stack(
    cat: &Catalog,
    members: &[StackMember],
    photo: &dyn Fn(i64) -> Option<PhotoId>,
    taken: &mut HashSet<PhotoId>,
    before: &dyn Fn(PhotoId) -> bool,
) -> ToStack {
    let (mut photos, mut collapsed, mut stacked, mut any) = (Vec::new(), false, false, false);
    let mut seen = HashSet::new();
    for m in members {
        let Some(p) = photo(m.image) else { continue };
        any = true;
        collapsed |= m.collapsed;
        if cat.stack_of(p).is_some() {
            stacked |= before(p);
        } else if !taken.contains(&p) && seen.insert(p) {
            photos.push(p);
        }
    }
    if photos.len() >= 2 {
        taken.extend(photos.iter().copied());
        ToStack::Make { photos, collapsed }
    } else if stacked || !any {
        ToStack::Nothing
    } else {
        ToStack::TooFew
    }
}

pub(crate) fn too_few_line(stack: i64) -> String {
    format!("stack {stack}: fewer than two photos left to stack; skipped")
}

/// The line for `count` images whose stack is not a stack id.
pub(crate) fn unkeyed_stacks_line(count: usize) -> Option<String> {
    match count {
        0 => None,
        1 => Some("AgLibraryFolderStackImage: 1 record skipped; its stack is not a stack id".into()),
        n => Some(format!("AgLibraryFolderStackImage: {n} records skipped; their stack is not a stack id")),
    }
}
