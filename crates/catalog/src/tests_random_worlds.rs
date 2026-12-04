//! Random worlds of collections, sets, smart albums (their rules, their album field, albums that test one another, a
//! collection that is gone, a smart album with a rule that can't be read) asked every way a collection can be asked,
//! against an independent reading of the three-valued rules: the list, the grid view, the count of the view, the
//! sidebar count (one album and the whole tally), and one photo at a time. A fixed seed and a modest number of
//! worlds, so it runs in a moment; raise `WORLDS` to look further.
use std::collections::{BTreeSet, HashMap};

use serde_json::{Value, json};

use crate::tally::AlbumTally;
use crate::*;

#[derive(Clone, Copy, PartialEq, Debug)]
enum V {
    T,
    F,
    U,
}

#[derive(Clone, Debug)]
enum Atom {
    Pick,
    Rating2,
    Unknown,
    Is(usize),
    IsNot(usize),
}

#[derive(Clone, Debug)]
enum Node {
    Atom(Atom),
    Group(&'static str, Vec<Node>),
}

#[derive(Clone, Debug)]
enum Kind {
    Plain(BTreeSet<usize>),
    Gone,
    Pending,
    Folder,
    Smart { root: Node, field: Option<usize> },
}

#[derive(Clone, Debug)]
struct Slot {
    kind: Kind,
    parent: Option<usize>,
}

struct Rng(u64);
impl Rng {
    fn n(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % n.max(1)
    }
}

const NP: usize = 5;
const PICK: [bool; NP] = [true, true, false, false, false];
const RATING: [u8; NP] = [0, 1, 2, 3, 4];

struct World {
    slots: Vec<Slot>,
    deleted: Option<usize>,
}

impl World {
    fn children(&self, f: usize) -> Vec<usize> {
        (0..self.slots.len()).filter(|i| self.slots[*i].parent == Some(f)).collect()
    }
    fn collections(&self, f: usize) -> Vec<usize> {
        let mut out = vec![];
        for c in self.children(f) {
            match self.slots[c].kind {
                Kind::Gone => {}
                Kind::Folder => out.extend(self.collections(c)),
                _ => out.push(c),
            }
        }
        out
    }
    fn degraded(&self, s: usize) -> bool {
        match &self.slots[s].kind {
            Kind::Gone => true,
            Kind::Pending => false,
            Kind::Plain(_) => false,
            Kind::Folder => self.collections(s).iter().any(|c| self.degraded(*c)),
            Kind::Smart { root, field } => field.is_some_and(|f| self.degraded(f)) || self.node_degraded(root),
        }
    }
    fn node_degraded(&self, n: &Node) -> bool {
        match n {
            Node::Atom(Atom::Unknown) => true,
            Node::Atom(Atom::Is(y)) | Node::Atom(Atom::IsNot(y)) => self.degraded(*y),
            Node::Atom(_) => false,
            Node::Group(_, k) => k.iter().any(|k| self.node_degraded(k)),
        }
    }
    fn listing(&self, s: usize, memo: &mut HashMap<usize, BTreeSet<usize>>) -> BTreeSet<usize> {
        if let Some(m) = memo.get(&s) {
            return m.clone();
        }
        let out: BTreeSet<usize> = match &self.slots[s].kind {
            Kind::Gone | Kind::Pending => BTreeSet::new(),
            Kind::Plain(p) => p.clone(),
            Kind::Folder => {
                let mut u = BTreeSet::new();
                for c in self.collections(s) {
                    u.extend(self.listing(c, memo));
                }
                u
            }
            Kind::Smart { root, field } => {
                let fl = field.map(|f| self.listing(f, memo));
                (0..NP)
                    .filter(|ph| Some(*ph) != self.deleted)
                    .filter(|ph| fl.as_ref().is_none_or(|l| l.contains(ph)))
                    .filter(|ph| self.ask(root, *ph, false, memo) == V::T)
                    .collect()
            }
        };
        memo.insert(s, out.clone());
        out
    }
    fn ask(&self, n: &Node, ph: usize, neg: bool, memo: &mut HashMap<usize, BTreeSet<usize>>) -> V {
        match n {
            Node::Atom(Atom::Pick) => tv(PICK[ph]),
            Node::Atom(Atom::Rating2) => tv(RATING[ph] >= 2),
            Node::Atom(Atom::Unknown) => V::U,
            Node::Atom(Atom::Is(y)) | Node::Atom(Atom::IsNot(y)) => {
                let is = matches!(n, Node::Atom(Atom::Is(_)));
                let gone = matches!(self.slots[*y].kind, Kind::Gone);
                let deg = self.degraded(*y);
                if gone {
                    return if is && !neg { V::F } else { V::U };
                }
                if deg {
                    if !is || neg {
                        return V::U;
                    }
                    return tv(self.listing(*y, memo).contains(&ph));
                }
                let m = self.listing(*y, memo).contains(&ph);
                tv(m == is)
            }
            Node::Group(mode, kids) => {
                if kids.is_empty() {
                    return if *mode == "any" { V::F } else { V::T };
                }
                let inner = neg != (*mode == "none");
                let answers: Vec<V> = kids.iter().map(|k| self.ask(k, ph, inner, memo)).collect();
                let (settles, otherwise) = if *mode == "all" { (V::F, V::T) } else { (V::T, V::F) };
                let r = if answers.contains(&settles) {
                    settles
                } else if answers.contains(&V::U) {
                    V::U
                } else {
                    otherwise
                };
                if *mode == "none" {
                    match r {
                        V::T => V::F,
                        V::F => V::T,
                        V::U => V::U,
                    }
                } else {
                    r
                }
            }
        }
    }
}

fn tv(b: bool) -> V {
    if b { V::T } else { V::F }
}

fn gen_node(r: &mut Rng, depth: usize, targets: &[usize]) -> Node {
    if depth == 0 || r.n(3) == 0 {
        let k = r.n(if targets.is_empty() { 3 } else { 7 });
        return Node::Atom(match k {
            0 => Atom::Pick,
            1 => Atom::Rating2,
            2 => Atom::Unknown,
            3 | 4 => Atom::Is(targets[r.n(targets.len())]),
            _ => Atom::IsNot(targets[r.n(targets.len())]),
        });
    }
    let mode = ["all", "any", "none"][r.n(3)];
    Node::Group(mode, (0..r.n(4)).map(|_| gen_node(r, depth - 1, targets)).collect())
}

fn json_of(n: &Node, ids: &[AlbumId]) -> Value {
    match n {
        Node::Atom(Atom::Pick) => json!({"field": "flag", "op": "is", "value": "pick"}),
        Node::Atom(Atom::Rating2) => json!({"field": "rating", "op": "gte", "value": 2}),
        Node::Atom(Atom::Unknown) => json!({"field": "aFieldFromANewerBuild", "op": "is", "value": 1}),
        Node::Atom(Atom::Is(y)) => json!({"field": "album", "op": "is", "value": ids[*y].0}),
        Node::Atom(Atom::IsNot(y)) => json!({"field": "album", "op": legacy_op(ids[*y].0), "value": ids[*y].0}),
        Node::Group(m, k) => json!({"group": {"match": m, "rules": k.iter().map(|k| json_of(k, ids)).collect::<Vec<_>>()}}),
    }
}

fn legacy_op(id: u64) -> &'static str {
    ["isNot", "gte", "contains"][(id % 3) as usize]
}

fn rs_json(root: &Node, ids: &[AlbumId]) -> Value {
    match json_of(root, ids) {
        Value::Object(o) if o.contains_key("group") => o["group"].clone(),
        other => json!({"match": "all", "rules": [other]}),
    }
}

fn gen_world(r: &mut Rng) -> World {
    let nplain = 1 + r.n(3);
    let ngone = r.n(3);
    let nfold = r.n(3);
    let nsmart = 1 + r.n(6);
    let mut slots: Vec<Slot> = vec![];
    for _ in 0..nplain {
        let set: BTreeSet<usize> = (0..NP).filter(|_| r.n(2) == 0).collect();
        slots.push(Slot { kind: Kind::Plain(set), parent: None });
    }
    for _ in 0..ngone {
        slots.push(Slot { kind: Kind::Gone, parent: None });
    }
    let fold0 = slots.len();
    for k in 0..nfold {
        let parent = (k > 0 && r.n(2) == 0).then(|| fold0 + r.n(k));
        slots.push(Slot { kind: Kind::Folder, parent });
    }
    let folders: Vec<usize> = (fold0..fold0 + nfold).collect();
    // plain albums may sit in folders
    for i in 0..nplain {
        if !folders.is_empty() && r.n(2) == 0 {
            slots[i].parent = Some(folders[r.n(folders.len())]);
        }
    }
    let smart0 = slots.len();
    for _ in 0..nsmart {
        let parent = (!folders.is_empty() && r.n(2) == 0).then(|| folders[r.n(folders.len())]);
        slots.push(Slot { kind: Kind::Pending, parent }); // placeholder
    }
    // rules: smart i may test plain, gone, smart j<i, folders whose smart descendants all precede i
    let mut w = World { slots, deleted: None };
    for i in 0..nsmart {
        let me = smart0 + i;
        let mut targets: Vec<usize> = (0..nplain + ngone).collect();
        targets.extend(smart0..me);
        for &f in &folders {
            let ok = w.collections(f).iter().all(|c| !(smart0..smart0 + nsmart).contains(c) || *c < me);
            if ok {
                targets.push(f);
            }
        }
        let root = gen_node(r, 4, &targets);
        let field = (r.n(4) == 0 && !targets.is_empty())
            .then(|| {
                // a view of a plain/gone/folder collection only (as commands allow)
                let t: Vec<usize> = targets.iter().copied().filter(|t| !(smart0..).contains(t)).collect();
                t
            })
            .and_then(|t| (!t.is_empty()).then(|| t[r.n(t.len())]));
        w.slots[me].kind = Kind::Smart { root, field };
    }
    w
}

fn build(w: &World) -> (Catalog, Vec<PhotoId>, Vec<AlbumId>) {
    let mut c = Catalog::new();
    let mut photos = vec![];
    for i in 0..NP {
        let id = c.alloc_photo_id();
        let p = Photo::new(id, Source::File { path: format!("/pics/{i}.jpg") }, &format!("{i}.jpg"), "JPEG", 60, 40, "2026-05-01T10:00:00");
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        if PICK[i] {
            c.apply(Op::SetFlag { id, flag: Flag::Pick }).unwrap();
        }
        c.apply(Op::SetRating { id, rating: RATING[i] }).unwrap();
        photos.push(id);
    }
    if let Some(d) = w.deleted {
        c.apply(Op::SetDeleted { id: photos[d], deleted: true }).unwrap();
    }
    let ids: Vec<AlbumId> = (0..w.slots.len()).map(|_| c.alloc_album_id()).collect();
    // folders first, then plain/gone, then smart (in order)
    let parent_of = |i: usize| w.slots[i].parent.map(|p| ids[p]);
    for (i, s) in w.slots.iter().enumerate() {
        if matches!(s.kind, Kind::Folder) {
            c.apply(Op::AddAlbum { album: Album { folder: true, parent: parent_of(i), ..Album::new(ids[i], format!("F{i}")) } }).unwrap();
        }
    }
    for (i, s) in w.slots.iter().enumerate() {
        match &s.kind {
            Kind::Plain(set) => {
                c.apply(Op::AddAlbum { album: Album { parent: parent_of(i), ..Album::new(ids[i], format!("P{i}")) } }).unwrap();
                c.apply(Op::SetAlbumPhotos { id: ids[i], photos: set.iter().map(|p| photos[*p]).collect() }).unwrap();
            }
            Kind::Gone if s.parent.is_none() => {
                // a collection to be removed
                c.apply(Op::AddAlbum { album: Album::new(ids[i], format!("G{i}")) }).unwrap();
            }
            _ => {}
        }
    }
    for (i, s) in w.slots.iter().enumerate() {
        if let Kind::Smart { root, field } = &s.kind {
            let mut f = json!({"ruleSet": rs_json(root, &ids)});
            if let Some(fl) = field {
                f["album"] = json!(ids[*fl].0);
            }
            let filter: Filter = serde_json::from_value(f).unwrap();
            c.apply(Op::AddAlbum { album: Album { smart: Some(Box::new(filter)), parent: parent_of(i), ..Album::new(ids[i], format!("S{i}")) } })
                .unwrap();
        }
    }
    for (i, s) in w.slots.iter().enumerate() {
        if matches!(s.kind, Kind::Gone) && c.album(ids[i]).is_some() {
            c.apply(Op::RemoveAlbum { id: ids[i] }).unwrap();
        }
    }
    (c, photos, ids)
}

fn check_catalog(w: &World, c: &Catalog, photos: &[PhotoId], ids: &[AlbumId], label: &str) -> Vec<String> {
    let mut bad = vec![];
    let mut memo = HashMap::new();
    let tally = AlbumTally::of(c);
    for (i, s) in w.slots.iter().enumerate() {
        let id = ids[i];
        if w.deleted.is_some() && !matches!(s.kind, Kind::Smart { .. }) {
            continue;
        }
        let want: BTreeSet<u64> = w.listing(i, &mut memo).iter().map(|p| photos[*p].0).collect();
        let list: BTreeSet<u64> = c.album_photos(id).iter().map(|p| p.0).collect();
        let filter = Filter { album: Some(id), ..Default::default() };
        let view: BTreeSet<u64> = c.query(&filter, &Sort::default()).iter().map(|p| p.0).collect();
        let cnt = c.count(&filter);
        let acount = c.album_count(id);
        let is_folder = matches!(s.kind, Kind::Folder);
        let mut row = vec![];
        if list != want {
            row.push(format!("list {list:?}"));
        }
        if view != want {
            row.push(format!("view {view:?}"));
        }
        if cnt != want.len() {
            row.push(format!("count(filter) {cnt}"));
        }
        if !is_folder && acount != want.len() {
            row.push(format!("album_count {acount}"));
        }
        if let Kind::Smart { .. } = s.kind {
            let t = tally.counts().get(&id).copied();
            if t != Some(want.len()) {
                row.push(format!("tally {t:?}"));
            }
        }
        if !is_folder && !matches!(s.kind, Kind::Gone) {
            for (pi, p) in photos.iter().enumerate() {
                let ph = c.photo(*p).unwrap();
                let a = c.album_contains(id, ph);
                let b = c.albums_of(*p).contains(&id);
                let wnt = want.contains(&p.0);
                if a != wnt || b != wnt {
                    row.push(format!("single photo {pi}: album_contains {a} albums_of {b}"));
                }
            }
        }
        if !row.is_empty() {
            bad.push(format!("{label} slot {i} {:?} want {want:?}: {}", short(&s.kind), row.join("; ")));
        }
    }
    bad
}

fn extra_checks(w: &World, c: &Catalog, photos: &[PhotoId], ids: &[AlbumId], r: &mut Rng, label: &str) -> Vec<String> {
    let mut bad = vec![];
    let mut memo = HashMap::new();
    let targets: Vec<usize> = (0..w.slots.len()).filter(|i| !matches!(w.slots[*i].kind, Kind::Pending)).collect();
    for _ in 0..4 {
        let node = gen_node(r, 3, &targets);
        let rs: RuleSet = serde_json::from_value(rs_json(&node, ids)).unwrap();
        let root = match &node {
            Node::Group(..) => node.clone(),
            a => Node::Group("all", vec![a.clone()]),
        };
        // a view of a collection with extra rules on top (the filter bar over a collection), and rules alone
        let s = r.n(w.slots.len());
        let album = (!matches!(w.slots[s].kind, Kind::Pending) && r.n(3) != 0).then_some(s);
        let in_album = album.map(|a| w.listing(a, &mut memo));
        let want: BTreeSet<u64> = (0..NP)
            .filter(|ph| Some(*ph) != w.deleted)
            .filter(|ph| in_album.as_ref().is_none_or(|l| l.contains(ph)))
            .filter(|ph| w.ask(&root, *ph, false, &mut memo) == V::T)
            .map(|ph| photos[ph].0)
            .collect();
        let filter = Filter { album: album.map(|a| ids[a]), rule_set: Some(rs), ..Default::default() };
        let view: BTreeSet<u64> = c.query(&filter, &Sort::default()).iter().map(|p| p.0).collect();
        let cnt = c.count(&filter);
        if view != want || cnt != want.len() {
            bad.push(format!("{label}: filter album {album:?} rules {:?}: view {view:?} count {cnt} want {want:?}", root));
        }
    }
    bad
}

fn short(k: &Kind) -> String {
    format!("{k:?}")
}

const WORLDS: usize = 4000;

#[test]
fn every_way_of_asking_a_collection_gives_the_same_answer_in_random_worlds() {
    let mut r = Rng(0x9E37_79B9_7F4A_7C15);
    let mut failing = Vec::new();
    let mut degraded_smart = 0;
    for k in 0..WORLDS {
        let mut w = gen_world(&mut r);
        if k % 2 == 1 {
            w.deleted = Some(4);
        }
        degraded_smart += (0..w.slots.len()).filter(|i| matches!(w.slots[*i].kind, Kind::Smart { .. }) && w.degraded(*i)).count();
        let (c, photos, ids) = build(&w);
        let mut bad = check_catalog(&w, &c, &photos, &ids, &format!("world {k}"));
        bad.extend(extra_checks(&w, &c, &photos, &ids, &mut r, &format!("world {k}")));
        if !bad.is_empty() {
            failing.push(format!("{}\n  world: {:?}", bad.join("\n"), w.slots));
        }
    }
    assert!(degraded_smart > 100, "the worlds have to reach smart albums that can't be read as a whole: {degraded_smart}");
    assert!(failing.is_empty(), "{} of {WORLDS} worlds disagree, the first:\n{}", failing.len(), failing.first().map_or("", String::as_str));
}
