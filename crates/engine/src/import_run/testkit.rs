//! A synthetic unit maker for tests: a small, seeded source with the four phases, and what is needed to say what the library
//! must hold afterwards without using the code under test. Plain on purpose: the tests of stages 4b and 5 use it too.
//!
//! **The source** ([`Src`]): masters (photos, with a rowid that increases), copies of masters, collections (sets and
//! collections, a collection in a set) with the masters they hold, and stacks of masters. Any record can be `poison`: the
//! catalog refuses what is made of it (an add or an update whose position is not a number, a collection whose parent is not
//! a set, a stack of a photo that is not there, members given to a set).
//!
//! **The library before** ([`Before`]): which masters are already in it (`Same`: as the source says them, `Different`: another
//! rating and title), a user's album that a collection of the source maps onto, and a photo that is the user's alone.
//!
//! **The maker** ([`Synth`]): what the Lightroom reader will be, with none of Lightroom. It follows [`UnitSource`] as it is
//! documented, including what depends on a skipped record.
//!
//! **The oracle** ([`expected`]) computes the library an uninterrupted import leaves from the model alone, by plain loops; and
//! [`canonical`] reduces a live library to the same form (ids, which differ between runs, replaced by what they stand for).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use lcc_catalog::imports::{AlbumRow, Cursor, ExceptionKind, ExceptionLine, FailKind, Phase, StackRow};
use lcc_catalog::{Album, AlbumId, Catalog, Op, Photo, PhotoId, Source, Stack, StackId};
use serde_json::{Value, json};

use super::unit::{Ask, Count, Planned, Planner, Record, Supply, Unit, UnitSource};
use crate::Session;

// ---- the source

#[derive(Clone, Debug)]
pub struct SrcMaster {
    pub id: i64,
    pub path: String,
    pub rating: u8,
    pub title: String,
    pub poison: bool,
}

#[derive(Clone, Debug)]
pub struct SrcCopy {
    pub id: i64,
    pub master: i64,
    pub name: String,
    pub rating: u8,
    pub poison: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CollKind {
    Set,
    Collection,
}

#[derive(Clone, Debug)]
pub struct SrcColl {
    pub id: i64,
    pub name: String,
    pub parent: Option<i64>,
    pub kind: CollKind,
    /// Master ids.
    pub members: Vec<i64>,
    pub poison: bool,
}

#[derive(Clone, Debug)]
pub struct SrcStack {
    pub id: i64,
    /// Master ids.
    pub members: Vec<i64>,
    pub poison: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Src {
    pub masters: Vec<SrcMaster>,
    pub copies: Vec<SrcCopy>,
    pub colls: Vec<SrcColl>,
    pub stacks: Vec<SrcStack>,
}

/// How a master stands in the library before the import.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Was {
    /// Not in the library.
    New,
    /// In it, as the source says.
    Same,
    /// In it with another rating and title.
    Different,
}

/// The library before the import.
#[derive(Clone, Debug, Default)]
pub struct Before {
    /// By master id; a master not named is new.
    pub masters: BTreeMap<i64, Was>,
    /// The user's album that the collection of this name maps onto holds these masters' photos already (by master id).
    pub existing_album: Option<(String, Vec<i64>)>,
}

impl Src {
    /// `n` masters with rowids 10, 20, ... , `n` copies of every `copy_every`th (0: none), and nothing else.
    pub fn masters(n: usize, copy_every: usize) -> Src {
        let masters: Vec<SrcMaster> = (1..=n as i64)
            .map(|k| SrcMaster { id: k * 10, path: format!("/lr/m{k:04}.cr3"), rating: (k % 6) as u8, title: format!("Title {k}"), poison: false })
            .collect();
        let copies = if copy_every == 0 {
            Vec::new()
        } else {
            masters
                .iter()
                .filter(|m| (m.id / 10) % copy_every as i64 == 0)
                .map(|m| SrcCopy { id: m.id * 100 + 1, master: m.id, name: format!("copy of {}", m.id / 10), rating: 4, poison: false })
                .collect()
        };
        Src { masters, copies, colls: Vec::new(), stacks: Vec::new() }
    }

    /// A small source with every kind of record: 12 masters, 3 copies, a set holding a collection, two collections, a stack.
    pub fn small() -> Src {
        let mut s = Src::masters(12, 4);
        s.colls = vec![
            SrcColl { id: 1, name: "Trips".into(), parent: None, kind: CollKind::Set, members: vec![], poison: false },
            SrcColl { id: 2, name: "Goa".into(), parent: Some(1), kind: CollKind::Collection, members: vec![10, 20, 30, 40], poison: false },
            SrcColl { id: 3, name: "Best".into(), parent: None, kind: CollKind::Collection, members: vec![50, 60, 70], poison: false },
            SrcColl { id: 4, name: "Existing".into(), parent: None, kind: CollKind::Collection, members: vec![30, 80, 90], poison: false },
        ];
        s.stacks = vec![SrcStack { id: 1, members: vec![100, 110], poison: false }, SrcStack { id: 2, members: vec![40, 50, 60], poison: false }];
        s
    }

    pub fn master_mut(&mut self, id: i64) -> &mut SrcMaster {
        self.masters.iter_mut().find(|m| m.id == id).expect("a master of the source")
    }
}

fn base_photo(id: PhotoId, path: &str, name: &str) -> Photo {
    Photo::new(id, Source::File { path: path.to_string() }, name, "CR3", 600, 400, "2026-01-01T00:00:00")
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The library before: photos for the masters that are in it, the user's own photo `/user/mine.jpg`, and the user's album.
pub fn seed_library(s: &mut Session, src: &Src, before: &Before) {
    let mut ops = Vec::new();
    let mut ids: BTreeMap<i64, PhotoId> = BTreeMap::new();
    for m in &src.masters {
        let was = before.masters.get(&m.id).copied().unwrap_or(Was::New);
        if was == Was::New {
            continue;
        }
        let id = s.catalog.alloc_photo_id();
        let mut p = base_photo(id, &m.path, file_name(&m.path));
        match was {
            Was::Same => {
                p.rating = m.rating;
                p.meta.title = m.title.clone();
            }
            _ => {
                p.rating = (m.rating + 1) % 6;
                p.meta.title = "User's title".into();
                p.meta.keywords = vec!["mine".into()];
            }
        }
        ids.insert(m.id, id);
        ops.push(Op::AddPhoto { photo: Box::new(p) });
    }
    let mine = s.catalog.alloc_photo_id();
    ops.push(Op::AddPhoto { photo: Box::new(base_photo(mine, "/user/mine.jpg", "mine.jpg")) });
    if let Some((name, members)) = &before.existing_album {
        let album = s.catalog.alloc_album_id();
        let mut photos: Vec<PhotoId> = members.iter().filter_map(|m| ids.get(m).copied()).collect();
        photos.push(mine);
        let mut a = Album::new(album, name.clone());
        a.photos = photos;
        ops.push(Op::AddAlbum { album: a });
    }
    s.commit("seed", Op::Batch { ops }).expect("the seed is accepted");
    s.persist().expect("the seed is saved");
    s.undo.clear();
    s.redo.clear();
}

// ---- the maker

/// What the maker was told: a counter of its calls and the asks it was given, for tests that look at them.
#[derive(Clone, Debug, Default)]
pub struct Seen {
    pub asks: Vec<(Cursor, usize)>,
}

pub struct Synth {
    pub src: Src,
    /// `Some(n)`: say "not yet" for the first `n` calls.
    pub not_yet: usize,
    /// Fail the next call with this kind.
    pub fail: Option<FailKind>,
    pub seen: Seen,
    /// A hook that runs on every call, before it answers.
    pub on_ask: Option<Box<dyn FnMut(&mut Planner<'_>)>>,
    /// A hook that runs on every call that has units, after they are made and before they are handed over: a user who
    /// edits the library between the plan and the bind.
    pub after_plan: Option<Box<dyn FnMut(&mut Planner<'_>)>>,
    /// Make the cursor of the last unit of each chunk one that no import chunk takes (the catalog then refuses the chunk's
    /// own record, whatever the units are).
    pub corrupt_cursor: bool,
    /// Hand over every unit that is left, whatever `ask.limit` says: the run must cut the chunk itself.
    pub ignore_limit: bool,
}

impl Synth {
    pub fn new(src: Src) -> Synth {
        Synth { src, not_yet: 0, fail: None, seen: Seen::default(), on_ask: None, after_plan: None, corrupt_cursor: false, ignore_limit: false }
    }
}

/// The photo of source master `id` in this import: by the rows of the import, then by path in the library.
fn master_photo(cat: &Catalog, import: lcc_catalog::imports::ImportId, id: i64) -> Option<PhotoId> {
    cat.import(import)?
        .chunks
        .values()
        .flat_map(|c| c.photos.iter())
        .filter(|r| r.source_id == id && r.identity.starts_with("m:"))
        .filter_map(|r| r.photo)
        .next_back()
}

fn row_exists(cat: &Catalog, import: lcc_catalog::imports::ImportId, album: Option<i64>, stack: Option<i64>) -> bool {
    let Some(rec) = cat.import(import) else { return false };
    rec.chunks
        .values()
        .any(|c| album.is_some_and(|a| c.albums.iter().any(|r| r.source_id == a)) || stack.is_some_and(|k| c.stacks.iter().any(|r| r.source_id == k)))
}

fn line(kind: ExceptionKind, id: i64, name: &str, reason: &str) -> ExceptionLine {
    ExceptionLine { kind, source_id: id, name: name.to_string(), reason: reason.to_string() }
}

impl UnitSource for Synth {
    fn units(&mut self, ask: &Ask<'_>, ids: &mut Planner<'_>) -> Supply {
        self.seen.asks.push((ask.cursor, ask.skipped.len()));
        let unlimited;
        let ask = if self.ignore_limit {
            unlimited = Ask { limit: usize::MAX, ..*ask };
            &unlimited
        } else {
            ask
        };
        if let Some(h) = self.on_ask.as_mut() {
            h(ids);
        }
        if self.not_yet > 0 {
            self.not_yet -= 1;
            return Supply::NotYet;
        }
        if let Some(k) = self.fail.take() {
            return Supply::Failed(k);
        }
        let supply = match ask.cursor {
            Cursor::Masters { after } => self.masters(ask, ids, after),
            Cursor::Copies { after } => self.copies(ask, ids, after),
            Cursor::Albums { after } => self.albums(ask, ids, after),
            Cursor::Stacks { after } => self.stacks(ask, ids, after),
            _ => Supply::Failed(FailKind::Internal),
        };
        let mut supply = supply;
        if let Supply::Ready(p) = &mut supply
            && self.corrupt_cursor
            && let Some(u) = p.units.last_mut()
        {
            u.after = Cursor::RemoveAlbums;
            p.cursor = Cursor::RemoveAlbums;
        }
        if let (Supply::Ready(p), Some(h)) = (&supply, self.after_plan.as_mut())
            && !p.units.is_empty()
        {
            h(ids);
        }
        supply
    }
}

impl Synth {
    fn masters(&mut self, ask: &Ask<'_>, ids: &mut Planner<'_>, after: Option<i64>) -> Supply {
        let by_path: HashMap<String, Arc<Photo>> = ids
            .catalog()
            .photos()
            .filter(|p| p.copy_of.is_none())
            .filter_map(|p| match &p.source {
                Source::File { path } => Some((path.clone(), p.clone())),
                _ => None,
            })
            .collect();
        let todo: Vec<&SrcMaster> = self.src.masters.iter().filter(|m| after.is_none_or(|a| m.id > a)).collect();
        let mut units = Vec::new();
        for m in todo.iter().take(ask.limit) {
            let after = Cursor::Masters { after: Some(m.id) };
            let identity = format!("m:{}", m.path);
            let record = match by_path.get(&m.path) {
                Some(live) if ask.update_existing => {
                    let mut planned = (**live).clone();
                    planned.rating = m.rating;
                    planned.meta.title = m.title.clone();
                    if m.poison {
                        planned.meta.gps = Some((f64::NAN, 0.0));
                    }
                    let merged = lcc_catalog::record::updated(&planned, live).expect("the same photo");
                    if lcc_catalog::record::is_unchanged(live, &merged) {
                        Record::BoundPhoto { identity, photo: live.id }
                    } else {
                        Record::ReplacePhoto { identity, merged: Box::new(merged), live: live.clone() }
                    }
                }
                Some(live) => Record::BoundPhoto { identity, photo: live.id },
                None => {
                    // (a poisoned add takes the id of a photo that is there: the catalog refuses it)
                    let id = if m.poison { ids.catalog().photos().next().map_or(PhotoId(1), |p| p.id) } else { ids.photo_id() };
                    let mut p = base_photo(id, &m.path, file_name(&m.path));
                    p.rating = m.rating;
                    p.meta.title = m.title.clone();
                    Record::AddPhoto { identity, photo: Box::new(p), label_names: Vec::new() }
                }
            };
            let counts = if m.title.is_empty() {
                vec![Count { kind: ExceptionKind::ApplyRejected, field: "title".into(), example: Some(m.path.clone()) }]
            } else {
                Vec::new()
            };
            units.push(Unit { source_id: m.id, name: file_name(&m.path).to_string(), record, lines: vec![], counts, after });
        }
        let done = todo.len() <= ask.limit;
        let cursor = todo.iter().take(ask.limit).next_back().map_or(Cursor::Masters { after }, |m| Cursor::Masters { after: Some(m.id) });
        Supply::Ready(Planned { units, cursor, done, exempt: false })
    }

    fn copies(&mut self, ask: &Ask<'_>, ids: &mut Planner<'_>, after: Option<i64>) -> Supply {
        let todo: Vec<&SrcCopy> = self.src.copies.iter().filter(|c| after.is_none_or(|a| c.id > a)).collect();
        let mut units = Vec::new();
        for c in todo.iter().take(ask.limit) {
            let after = Cursor::Copies { after: Some(c.id) };
            let identity = format!("c:{}", c.id);
            let name = c.name.clone();
            let master = master_photo(ids.catalog(), ask.import, c.master).filter(|p| ids.catalog().photo(*p).is_some());
            let Some(master) = master else {
                units.push(Unit {
                    source_id: c.id,
                    name: name.clone(),
                    record: Record::SkippedPhoto { identity, photo: None },
                    lines: vec![line(ExceptionKind::MasterSkipped, c.id, &name, "its master was left out")],
                    counts: vec![],
                    after,
                });
                continue;
            };
            let live = ids.catalog().photos().find(|p| p.copy_of == Some(master) && p.copy_name.as_deref() == Some(name.as_str())).cloned();
            let record = match live {
                Some(live) => Record::BoundPhoto { identity, photo: live.id },
                None => {
                    let id = if c.poison { ids.catalog().photos().next().map_or(PhotoId(1), |p| p.id) } else { ids.photo_id() };
                    let path = match ids.catalog().photo(master).map(|m| m.source.clone()) {
                        Some(Source::File { path }) => path,
                        _ => String::new(),
                    };
                    let mut p = base_photo(id, &path, file_name(&path));
                    p.copy_of = Some(master);
                    p.copy_name = Some(name.clone());
                    p.rating = c.rating;
                    Record::AddPhoto { identity, photo: Box::new(p), label_names: Vec::new() }
                }
            };
            units.push(Unit { source_id: c.id, name, record, lines: vec![], counts: vec![], after });
        }
        let done = todo.len() <= ask.limit;
        let cursor = todo.iter().take(ask.limit).next_back().map_or(Cursor::Copies { after }, |c| Cursor::Copies { after: Some(c.id) });
        Supply::Ready(Planned { units, cursor, done, exempt: false })
    }

    fn albums(&mut self, ask: &Ask<'_>, ids: &mut Planner<'_>, after: Option<i64>) -> Supply {
        let cat_has = |name: &str, parent: Option<AlbumId>, cat: &Catalog| {
            cat.albums().find(|a| a.name == name && a.parent == parent && !a.smart.is_some()).map(|a| a.id)
        };
        // the albums that have no row in this import yet, sets first and parents before children: one chunk, exempt
        let missing: Vec<&SrcColl> = self.src.colls.iter().filter(|c| !row_exists(ids.catalog(), ask.import, Some(c.id), None)).collect();
        if !missing.is_empty() {
            let skipped: BTreeSet<i64> = ask.skipped.iter().filter(|s| s.phase == Phase::Albums).map(|s| s.source_id).collect();
            let mut ordered: Vec<&SrcColl> = missing.clone();
            ordered.sort_by_key(|c| (c.kind != CollKind::Set, c.parent.is_some(), c.id));
            let mut made: BTreeMap<i64, AlbumId> = BTreeMap::new();
            // the albums an earlier chunk made, for a continued creation
            for c in &self.src.colls {
                if let Some(a) = row_album(ids.catalog(), ask.import, c.id) {
                    made.insert(c.id, a);
                }
            }
            let mut units = Vec::new();
            for c in ordered {
                let parent =
                    c.parent.filter(|p| !skipped.contains(p)).and_then(|p| made.get(&p).copied().or_else(|| row_album(ids.catalog(), ask.import, p)));
                let found = cat_has(&c.name, parent, ids.catalog());
                let (row, ops) = match found {
                    Some(a) => (AlbumRow { source_id: c.id, album: Some(a), added: false, skipped: false }, vec![]),
                    None => {
                        let id = ids.album_id();
                        let mut album = Album::new(id, c.name.clone());
                        album.folder = c.kind == CollKind::Set;
                        // (a poisoned collection has a parent that is no set)
                        album.parent = if c.poison { Some(AlbumId(9_999_999)) } else { parent };
                        made.insert(c.id, id);
                        (AlbumRow { source_id: c.id, album: Some(id), added: true, skipped: false }, vec![Op::AddAlbum { album }])
                    }
                };
                if let Some(a) = row.album {
                    made.entry(c.id).or_insert(a);
                }
                units.push(Unit {
                    source_id: c.id,
                    name: c.name.clone(),
                    record: Record::Album { row: Some(row), ops },
                    lines: vec![],
                    counts: vec![],
                    after: Cursor::Albums { after },
                });
            }
            return Supply::Ready(Planned { units, cursor: Cursor::Albums { after }, done: false, exempt: true });
        }
        // members: one unit per collection, never split
        let todo: Vec<&SrcColl> = self.src.colls.iter().filter(|c| after.is_none_or(|a| c.id > a)).collect();
        let mut units = Vec::new();
        for c in todo.iter().take(ask.limit) {
            let after = Cursor::Albums { after: Some(c.id) };
            let Some(album) = row_album(ids.catalog(), ask.import, c.id) else { continue };
            if c.members.is_empty() {
                continue;
            }
            let was_added = ids
                .catalog()
                .import(ask.import)
                .is_some_and(|r| r.chunks.values().flat_map(|k| k.albums.iter()).any(|a| a.source_id == c.id && a.added));
            let members: Vec<PhotoId> = c.members.iter().filter_map(|m| master_photo(ids.catalog(), ask.import, *m)).collect();
            // (a set that has members: the catalog refuses a photo in a set)
            units.push(Unit {
                source_id: c.id,
                name: c.name.clone(),
                record: Record::Append { album, members, keep_before: !was_added },
                lines: vec![],
                counts: vec![],
                after,
            });
        }
        let done = todo.len() <= ask.limit;
        let cursor = todo.iter().take(ask.limit).next_back().map_or(Cursor::Albums { after }, |c| Cursor::Albums { after: Some(c.id) });
        Supply::Ready(Planned { units, cursor, done, exempt: false })
    }

    fn stacks(&mut self, ask: &Ask<'_>, ids: &mut Planner<'_>, after: Option<i64>) -> Supply {
        let todo: Vec<&SrcStack> = self.src.stacks.iter().filter(|k| after.is_none_or(|a| k.id > a)).collect();
        let mut units = Vec::new();
        for k in todo.iter().take(ask.limit) {
            let after = Cursor::Stacks { after: Some(k.id) };
            let mut members: Vec<PhotoId> =
                k.members.iter().filter_map(|m| master_photo(ids.catalog(), ask.import, *m)).filter(|p| ids.catalog().photo(*p).is_some()).collect();
            if k.poison {
                members.push(PhotoId(9_999_999));
            }
            // (a source stack that is in the library already: no row, no unit)
            if members.len() < 2 || members.iter().any(|m| ids.catalog().stacks().any(|k| k.photos.contains(m))) && !k.poison {
                continue;
            }
            let id: StackId = ids.stack_id();
            let row = StackRow { source_id: k.id, stack: Some(id), added: true, skipped: false };
            units.push(Unit {
                source_id: k.id,
                name: format!("stack {}", k.id),
                record: Record::Stack { row: Some(row), ops: vec![Op::AddStack { stack: Stack { id, photos: members, collapsed: false } }] },
                lines: vec![],
                counts: vec![],
                after,
            });
        }
        let done = todo.len() <= ask.limit;
        let cursor = todo.iter().take(ask.limit).next_back().map_or(Cursor::Stacks { after }, |k| Cursor::Stacks { after: Some(k.id) });
        Supply::Ready(Planned { units, cursor, done, exempt: false })
    }
}

fn row_album(cat: &Catalog, import: lcc_catalog::imports::ImportId, coll: i64) -> Option<AlbumId> {
    cat.import(import)?.chunks.values().flat_map(|c| c.albums.iter()).filter(|r| r.source_id == coll).filter_map(|r| r.album).next_back()
}

// ---- what a library holds, and what it should

/// A photo as it is compared: no id, and the master of a copy by its path.
fn photo_value(p: &Photo, cat: &Catalog) -> Value {
    let mut v = serde_json::to_value(p).expect("a record is JSON");
    if let Some(o) = v.as_object_mut() {
        o.remove("id");
        o.insert("copy_of".into(), json!(p.copy_of.map(|m| key(cat, m))));
    }
    v
}

fn key(cat: &Catalog, id: PhotoId) -> String {
    match cat.photo(id) {
        Some(p) => {
            let path = match &p.source {
                Source::File { path } => path.clone(),
                _ => String::new(),
            };
            format!("{path}#{}", p.copy_name.as_deref().unwrap_or(""))
        }
        None => "gone".into(),
    }
}

fn album_path(cat: &Catalog, a: &Album) -> String {
    let mut parts = vec![a.name.clone()];
    let mut at = a.parent;
    for _ in 0..16 {
        let Some(p) = at.and_then(|p| cat.album(p)) else { break };
        parts.push(p.name.clone());
        at = p.parent;
    }
    parts.reverse();
    parts.join("/")
}

/// Every photo, album and stack of the library, by what it is called, with no id.
pub fn canonical(cat: &Catalog) -> Value {
    let photos: BTreeMap<String, Value> = cat.photos().map(|p| (key(cat, p.id), photo_value(p, cat))).collect();
    let albums: BTreeMap<String, Value> = cat
        .albums()
        .map(|a| {
            (album_path(cat, a), json!({"folder": a.folder, "label": a.label, "photos": a.photos.iter().map(|p| key(cat, *p)).collect::<Vec<_>>(), "order": a.photo_order.iter().map(|p| key(cat, *p)).collect::<Vec<_>>()}))
        })
        .collect();
    let mut stacks: Vec<Value> = cat.stacks().map(|k| json!(k.photos.iter().map(|p| key(cat, *p)).collect::<Vec<_>>())).collect();
    stacks.sort_by_key(|v| v.to_string());
    json!({ "photos": photos, "albums": albums, "stacks": stacks })
}

/// The journal's rows of every import, by what they stand for (a run that was cut and continued has the same rows as one
/// that was not, though its chunks may differ): `source id, identity, photo, added, skipped, fp matches`.
pub fn rows(cat: &Catalog) -> Value {
    let mut out = Vec::new();
    for rec in cat.imports().values() {
        let mut photos: Vec<Value> = rec
            .chunks
            .values()
            .flat_map(|c| c.photos.iter())
            .map(|r| {
                let fp_ok = r.photo.and_then(|p| cat.photo(p)).map(|p| lcc_catalog::record::fp(p).ok() == r.fp);
                json!([r.source_id, r.identity, r.photo.map(|p| key(cat, p)), r.added, r.skipped, r.fp.is_some(), fp_ok])
            })
            .collect();
        photos.sort_by_key(|v| v.to_string());
        let albums: Vec<Value> =
            rec.chunks.values().flat_map(|c| c.albums.iter()).map(|r| json!([r.source_id, r.album.is_some(), r.added, r.skipped])).collect();
        let stacks: Vec<Value> =
            rec.chunks.values().flat_map(|c| c.stacks.iter()).map(|r| json!([r.source_id, r.stack.is_some(), r.added, r.skipped])).collect();
        out.push(json!({"status": rec.header.status, "photos": photos, "albums": albums, "stacks": stacks}));
    }
    json!(out)
}

/// The library an uninterrupted import leaves, from the model: `left_out` are the source records that were not imported
/// (`m`: masters, `c`: copies, `a`: collections, `s`: stacks, with their ids).
pub fn expected(src: &Src, before: &Before, update_existing: bool, left_out: &BTreeSet<(char, i64)>) -> Value {
    // (a library photo is a record to start from, as seed_library makes it)
    let mut photos: BTreeMap<String, Value> = BTreeMap::new();
    let probe = |path: &str, name: &str| base_photo(PhotoId(0), path, name);
    let to_value = |p: Photo, copy_of: Option<String>| {
        let mut v = serde_json::to_value(&p).expect("JSON");
        if let Some(o) = v.as_object_mut() {
            o.remove("id");
            o.insert("copy_of".into(), json!(copy_of));
        }
        v
    };
    let mine = probe("/user/mine.jpg", "mine.jpg");
    photos.insert("/user/mine.jpg#".into(), to_value(mine, None));
    for m in &src.masters {
        let was = before.masters.get(&m.id).copied().unwrap_or(Was::New);
        let mut p = probe(&m.path, file_name(&m.path));
        match was {
            Was::New if left_out.contains(&('m', m.id)) => continue,
            Was::New | Was::Same => {
                p.rating = m.rating;
                p.meta.title = m.title.clone();
            }
            Was::Different => {
                let updated = update_existing && !left_out.contains(&('m', m.id));
                if updated {
                    p.rating = m.rating;
                    p.meta.title = m.title.clone();
                } else {
                    p.rating = (m.rating + 1) % 6;
                    p.meta.title = "User's title".into();
                }
                p.meta.keywords = vec!["mine".into()];
            }
        }
        photos.insert(format!("{}#", m.path), to_value(p, None));
    }
    let present: BTreeSet<i64> = src.masters.iter().filter(|m| photos.contains_key(&format!("{}#", m.path))).map(|m| m.id).collect();
    let master_in = |id: i64| src.masters.iter().find(|m| m.id == id).filter(|m| present.contains(&m.id));
    let mut copy_photos = BTreeMap::new();
    for c in &src.copies {
        let Some(m) = master_in(c.master) else { continue };
        if left_out.contains(&('c', c.id)) {
            continue;
        }
        let mut p = probe(&m.path, file_name(&m.path));
        p.copy_name = Some(c.name.clone());
        p.rating = c.rating;
        copy_photos.insert(format!("{}#{}", m.path, c.name), to_value(p, Some(format!("{}#", m.path))));
    }
    photos.extend(copy_photos);
    let mut albums: BTreeMap<String, Value> = BTreeMap::new();
    let path_of = |c: &SrcColl, left_out: &BTreeSet<(char, i64)>| -> String {
        // a collection whose set was left out has no parent
        match c.parent.and_then(|p| src.colls.iter().find(|x| x.id == p)).filter(|p| !left_out.contains(&('a', p.id))) {
            Some(p) => format!("{}/{}", p.name, c.name),
            None => c.name.clone(),
        }
    };
    if let Some((name, members)) = &before.existing_album {
        // (the members that were in the library before the import, then the user's own photo)
        let was_there = |m: &i64| before.masters.get(m).is_some_and(|w| *w != Was::New);
        let mut list: Vec<String> = members.iter().filter(|m| was_there(m)).filter_map(|m| master_in(*m)).map(|m| format!("{}#", m.path)).collect();
        list.push("/user/mine.jpg#".into());
        albums.insert(name.clone(), json!({"folder": false, "label": null, "photos": list, "order": Vec::<String>::new()}));
    }
    for c in &src.colls {
        if left_out.contains(&('a', c.id)) {
            continue;
        }
        let path = path_of(c, left_out);
        let members: Vec<String> = c.members.iter().filter_map(|m| master_in(*m)).map(|m| format!("{}#", m.path)).collect();
        let entry = albums.entry(path).or_insert_with(
            || json!({"folder": c.kind == CollKind::Set, "label": null, "photos": Vec::<String>::new(), "order": Vec::<String>::new()}),
        );
        // (a set holds no photos: the catalog refuses them, and the collection is left out of the model's photos)
        if c.kind == CollKind::Collection
            && let Some(list) = entry.get_mut("photos").and_then(Value::as_array_mut)
        {
            for m in members {
                if !list.contains(&json!(m)) {
                    list.push(json!(m));
                }
            }
        }
    }
    let mut stacks: Vec<Value> = src
        .stacks
        .iter()
        .filter(|k| !left_out.contains(&('s', k.id)))
        .filter_map(|k| {
            let members: Vec<String> = k.members.iter().filter_map(|m| master_in(*m)).map(|m| format!("{}#", m.path)).collect();
            (members.len() >= 2).then(|| json!(members))
        })
        .collect();
    stacks.sort_by_key(|v| v.to_string());
    json!({ "photos": photos, "albums": albums, "stacks": stacks })
}

// ---- running

/// A library in a folder of its own, with the user's photos of `before` in it.
pub fn library(tag: &str, src: &Src, before: &Before) -> (lcc_testkit::TempDir, Session) {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let dir = lcc_testkit::TempDir::new(&format!("ir-{tag}-{}", N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let mut s = Session::new().with_fs();
    s.open_library(&dir, false).expect("a library opens");
    seed_library(&mut s, src, before);
    (dir, s)
}

/// The same library opened again (as after a crash: whatever was not saved is gone).
pub fn reopen(dir: &lcc_testkit::TempDir) -> Session {
    let mut s = Session::new().with_fs();
    s.open_library(dir, false).expect("a library opens");
    s
}

/// A stamp for a source of `len` bytes.
pub fn stamp(len: u64) -> lcc_catalog::imports::SourceStamp {
    lcc_catalog::imports::SourceStamp { len, head: lcc_catalog::imports::Packed(vec![7; 8]), wal: None }
}

pub fn begin_source(update_existing: bool) -> super::BeginSource {
    super::BeginSource {
        source: "/lr/cat.lrcat".into(),
        stamp: stamp(1000),
        update_existing,
        started: "2026-12-22T10:00:00".into(),
        labels: None,
        label_names: None,
    }
}

pub fn continue_source(update_existing: bool) -> super::ContinueSource {
    super::ContinueSource { stamp: stamp(1000), update_existing, confirmed_source_changed: false }
}
