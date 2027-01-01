use proptest::prelude::*;

use crate::clock::{Lww, Stamp};
use crate::model::{Collection, CollectionKind, CollectionMeta, DeviceInfo, Grant, Group, Mode, Take};
use crate::pill::Depth;
use crate::proto::Msg;
use crate::replica::{Item, Ref, Replica};

const OWNER: &str = "o";
const PEERS: [&str; 3] = ["p", "q", "r"];

fn stamp() -> impl Strategy<Value = Stamp> {
    (0u64..4, 0u32..2, 0u32..2).prop_map(|(t, c, d)| Stamp { t, c, d })
}

fn lww<T: std::fmt::Debug + Clone + 'static>(v: impl Strategy<Value = T>) -> impl Strategy<Value = Lww<T>> {
    (v, stamp()).prop_map(|(v, s)| Lww { v, s })
}

fn grant() -> impl Strategy<Value = Grant> {
    prop::sample::select(Grant::ALL.to_vec())
}

fn take() -> impl Strategy<Value = Take> {
    prop::sample::select(Take::ALL.to_vec())
}

fn name() -> impl Strategy<Value = String> {
    prop::sample::select(vec!["Trip", "Trip 2", "Family", "B"]).prop_map(str::to_string)
}

fn collection() -> impl Strategy<Value = Collection> {
    let meta = (name(), prop::option::of(Just("set".to_string()))).prop_map(|(name, parent)| CollectionMeta { name, parent });
    let takes = prop::collection::btree_map(prop::sample::select(PEERS.to_vec()).prop_map(str::to_string), lww(take()), 0..=PEERS.len());
    (lww(meta), lww(grant()), takes, lww(any::<bool>())).prop_map(|(meta, grant, takes, deleted)| Collection {
        id: "c".into(),
        owner: OWNER.into(),
        kind: CollectionKind::Album,
        meta,
        grant,
        takes,
        deleted,
        immich: None,
    })
}

fn group() -> impl Strategy<Value = Group> {
    let ids = prop::sample::select(vec![OWNER, "p", "q", "r"]).prop_map(str::to_string);
    let info = (name(), any::<bool>()).prop_map(|(name, left)| DeviceInfo { name, left });
    prop::collection::btree_map(ids, lww(info), 0..=4).prop_map(|devices| Group { id: "g".into(), mode: Mode::Collections, keeper: None, devices })
}

fn join<T: Clone>(a: &T, b: &T, merge: impl Fn(&mut T, &T) -> bool) -> T {
    let mut x = a.clone();
    merge(&mut x, b);
    x
}

fn lww_merge(a: &mut Lww<u8>, b: &Lww<u8>) -> bool {
    a.merge(b)
}
fn coll_merge(a: &mut Collection, b: &Collection) -> bool {
    a.merge(b)
}
fn group_merge(a: &mut Group, b: &Group) -> bool {
    a.merge(b)
}

fn no_leak(c: &Collection) -> Result<(), TestCaseError> {
    let most = c.grant.v.most();
    for d in PEERS {
        prop_assert!(c.take_of(d) <= most, "{d} takes {:?} of a {:?} grant", c.take_of(d), c.grant.v);
        prop_assert!(c.depth_for(d) <= most.depth());
        prop_assert!(c.take_of(d) <= c.takes.get(d).map_or(Take::None, |t| t.v), "{d} got more than it chose");
        for depth in Depth::LEVELS {
            prop_assert!(!c.may_fetch(d, depth) || depth <= most.depth());
        }
        if c.grant.v == Grant::None {
            prop_assert!(!c.shares_with(d) && !c.may_add(d), "{d} reaches an unshared collection");
        }
        if c.grant.v != Grant::Sync {
            prop_assert!(!c.may_add(d), "{d} may add under a {:?} grant", c.grant.v);
        }
    }
    Ok(())
}

proptest! {
    #[test]
    fn lww_merge_is_a_join(a in lww(0u8..4), b in lww(0u8..4), c in lww(0u8..4)) {
        prop_assert_eq!(join(&a, &b, lww_merge), join(&b, &a, lww_merge));
        prop_assert_eq!(join(&join(&a, &b, lww_merge), &c, lww_merge), join(&a, &join(&b, &c, lww_merge), lww_merge));
        let mut again = a.clone();
        prop_assert!(!again.merge(&a));
        prop_assert_eq!(again, a);
    }

    #[test]
    fn collection_merge_is_a_join(a in collection(), b in collection(), c in collection()) {
        prop_assert_eq!(join(&a, &b, coll_merge), join(&b, &a, coll_merge));
        prop_assert_eq!(join(&join(&a, &b, coll_merge), &c, coll_merge), join(&a, &join(&b, &c, coll_merge), coll_merge));
        let mut again = a.clone();
        prop_assert!(!again.merge(&a), "merging a copy into itself changed it");
        prop_assert_eq!(&again, &a);
        let ab = join(&a, &b, coll_merge);
        prop_assert_eq!(join(&ab, &b, coll_merge), ab);
    }

    #[test]
    fn group_merge_is_a_join(a in group(), b in group(), c in group()) {
        prop_assert_eq!(join(&a, &b, group_merge), join(&b, &a, group_merge));
        prop_assert_eq!(join(&join(&a, &b, group_merge), &c, group_merge), join(&a, &join(&b, &c, group_merge), group_merge));
        let mut again = a.clone();
        prop_assert!(!again.merge(&a));
        prop_assert_eq!(again, a);
    }

    #[test]
    fn copies_converge_in_any_order_without_leaking(
        copies in prop::collection::vec(collection(), 1..6),
        order in Just((0..12usize).collect::<Vec<_>>()).prop_shuffle(),
    ) {
        let n = copies.len();
        let mut forward = copies[0].clone();
        for c in &copies {
            forward.merge(c);
            no_leak(&forward)?;
        }
        let mut shuffled = copies[order[0] % n].clone();
        for i in &order {
            shuffled.merge(&copies[i % n]);
            no_leak(&shuffled)?;
        }
        for c in copies.iter().chain(&copies) {
            shuffled.merge(c);
        }
        prop_assert_eq!(forward, shuffled);
    }

    #[test]
    fn the_owner_tells_a_peer_only_what_it_was_granted(
        steps in prop::collection::vec((grant(), take(), any::<bool>()), 1..12),
    ) {
        let mut owner = Replica::new(OWNER);
        let mut peer = Replica::new("p");
        owner.start_group("g", Mode::Collections, None, "Owner", 1000).map_err(|e| TestCaseError::fail(e.to_string()))?;
        let Some(Item::Group(g)) = owner.item(&Ref::Group, |_| None) else { return Err(TestCaseError::fail("no group")) };
        peer.join_group(&g, "Peer", 1001).map_err(|e| TestCaseError::fail(e.to_string()))?;
        let Some(Item::Group(pg)) = peer.item(&Ref::Group, |_| None) else { return Err(TestCaseError::fail("no group")) };
        owner.merge_group(&pg, "p", 1001);
        owner.add_collection("c", CollectionKind::Album, "Trip", None, Grant::None, Some(1), 1002);
        let mut now = 1010;
        for (i, (grant, take, on)) in steps.iter().enumerate() {
            now += 10;
            let _ = owner.set_grant("c", *grant, now);
            let key = format!("k{}", i % 3);
            owner.local_photo(&key, &[("rating", 1, false)], Depth::Full, now);
            owner.set_member("c", &key, *on, now);
            if let Some(c) = owner.collection("c").cloned() {
                peer.merge_collection(&c, OWNER, now);
                let _ = peer.set_take("c", *take, now + 1);
                if let Some(back) = peer.collection("c").cloned() {
                    owner.merge_collection(&back, "p", now + 1);
                }
            }
            let c = owner.collection("c").cloned().ok_or_else(|| TestCaseError::fail("collection lost"))?;
            no_leak(&c)?;
            let shared = c.shares_with("p");
            let out = owner.outgoing("p", 1000);
            for r in &out.refs {
                match r {
                    Ref::Member(coll, _) => prop_assert!(coll != "c" || shared, "membership told under {:?}/{:?}", c.grant.v, c.take_of("p")),
                    Ref::Photo(k) => prop_assert!(shared, "photo {k} sent under {:?}/{:?}", c.grant.v, c.take_of("p")),
                    _ => {}
                }
            }
            if steps.len() % 2 == 0 {
                owner.confirmed("p", &out);
            }
        }
        let c = owner.collection("c").cloned().ok_or_else(|| TestCaseError::fail("collection lost"))?;
        if !c.shares_with("p") {
            let out = owner.outgoing("p", 1000);
            prop_assert!(out.refs.iter().all(|r| !matches!(r, Ref::Member(..) | Ref::Photo(_))), "{:?}", out.refs);
        }
    }

    /// Whatever bytes a peer sends, reading them as a message is an error or a message, never a panic;
    /// and a `Gets` or `Blob` names a depth only by one of its four names.
    #[test]
    fn hostile_bytes_and_depth_names_never_panic(bytes in prop::collection::vec(any::<u8>(), 0..256), depth in "[A-Za-z0-9 _-]{0,12}") {
        let _ = serde_json::from_slice::<Msg>(&bytes);
        for text in [
            format!(r#"{{"t":"gets","wants":[{{"key":"k","depth":"{depth}"}}]}}"#),
            format!(r#"{{"t":"blob","key":"k","depth":"{depth}","size":1,"offset":0}}"#),
        ] {
            let parsed = serde_json::from_str::<Msg>(&text);
            prop_assert_eq!(parsed.is_ok(), ["none", "thumb", "preview", "full"].contains(&depth.as_str()), "{}", text);
        }
    }

    /// A file's size is held to the cap of its depth: thumbnails to `MAX_THUMB`, the rest to `MAX_BLOB`.
    #[test]
    fn a_size_over_the_depth_cap_is_over(size in any::<u64>()) {
        for d in [Depth::None, Depth::Thumb, Depth::Preview, Depth::Full] {
            let cap = if d == Depth::Thumb { crate::proto::MAX_THUMB } else { crate::proto::MAX_BLOB };
            prop_assert_eq!(size > crate::proto::max_blob(d), size > cap);
        }
    }
}

mod first_words {
    //! Two devices that both have a photo, in any order of edits, deliveries and confirmations. The catalogue side is
    //! as the engine's `device_sync::catalog` does it.

    use std::collections::{BTreeMap, BTreeSet};

    use proptest::prelude::*;
    use serde_json::{Value, json};

    use crate::clock::{Lww, Stamp, device_tag};
    use crate::model::{CollectionKind, DeviceInfo, Grant, Mode, Take};
    use crate::pill::Depth;
    use crate::replica::{FieldState, Item, Merge, Outgoing, Ref, Replica};

    const KEY: &str = "k";

    struct Dev {
        r: Replica,
        cat: BTreeMap<&'static str, Value>,
        /// a record of the other device's has been applied here
        heard: bool,
    }

    fn digests<'a>(cat: &BTreeMap<&'a str, Value>) -> Vec<(&'a str, u64, bool)> {
        cat.iter()
            .map(|(n, v)| {
                // (an own copy that isn't deleted has a first word too)
                let default = match *n {
                    "meta" => v.as_object().is_some_and(serde_json::Map::is_empty),
                    "flag" => v.is_null(),
                    "rating" => *v == json!(0),
                    _ => false,
                };
                (*n, crate::digest(v), default)
            })
            .collect()
    }

    impl Dev {
        fn scan(&mut self, now: u64) {
            self.r.local_photo(KEY, &digests(&self.cat), Depth::Full, now);
        }

        fn meta_stamp(&self) -> Option<Stamp> {
            self.r.photos.get(KEY).map(|p| p.fields["meta"].s)
        }

        fn entered(&self) -> bool {
            self.r.photos.contains_key(KEY)
        }

        fn meet(&mut self) {
            if !self.entered() {
                self.cat.insert("deleted", json!(false));
                self.r.first_meeting(KEY, &digests(&self.cat), Depth::Full);
            }
        }

        fn keywords(&self) -> BTreeSet<String> {
            let words = self.cat["meta"].get("keywords").and_then(Value::as_array);
            words.into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect()
        }

        fn set_keywords(&mut self, words: &BTreeSet<String>) {
            let words = (!words.is_empty()).then(|| json!(words));
            self.set_part("keywords", words);
        }

        /// An edit of one part of `meta`, as the catalogue takes it.
        fn set_part(&mut self, part: &str, v: Option<Value>) {
            let mut meta = self.cat.get("meta").and_then(Value::as_object).cloned().unwrap_or_default();
            match v {
                Some(v) => meta.insert(part.to_string(), v),
                None => meta.remove(part),
            };
            self.write_meta(meta);
        }

        /// The catalogue keeps the position that was cleared in step (`Meta::gps_removed_after`).
        fn write_meta(&mut self, mut new: serde_json::Map<String, Value>) {
            let old = self.cat.get("meta").cloned().unwrap_or(Value::Null);
            let mark = match (old.get("gps"), new.contains_key("gps")) {
                (_, true) => None,
                (Some(was), false) => Some(was.clone()),
                (None, false) => old.get("gps_removed").cloned(),
            };
            match mark {
                Some(m) => new.insert("gps_removed".into(), m),
                None => new.remove("gps_removed"),
            };
            self.cat.insert("meta", Value::Object(new));
        }

        fn part(&self, part: &str) -> Value {
            self.cat["meta"].get(part).cloned().unwrap_or(Value::Null)
        }

        fn write(&mut self, name: &'static str, v: Value) {
            match v {
                Value::Object(meta) if name == "meta" => self.write_meta(meta),
                v => {
                    self.cat.insert(name, v);
                }
            }
        }

        /// The entry as a released version wrote it: the default with the earliest stamp there is, anything else new.
        fn as_released(&mut self, now: u64) {
            let d = device_tag(&self.r.device);
            let defaults: Vec<(&str, bool)> =
                digests(&self.cat).into_iter().map(|(n, _, def)| (n, def || (n == "deleted" && self.cat[n] == json!(false)))).collect();
            let entry = self.r.photos.get_mut(KEY).unwrap();
            for (name, default) in defaults {
                entry.fields.get_mut(name).unwrap().s = if default { Stamp::ZERO } else { Stamp { t: now, c: 0, d } };
            }
        }

        fn apply(&mut self, items: &[Item], from: &str, now: u64) {
            for item in items {
                let Item::Photo { fields, .. } = item else { continue };
                self.meet();
                self.heard = true;
                for (name, lww) in fields {
                    let Some((&name, mine)) = self.cat.get_key_value(name.as_str()) else { continue };
                    match self.r.merge_field(KEY, name, lww, Some(mine), true, from) {
                        Merge::Keep => {}
                        Merge::Take(v) => {
                            self.write(name, v);
                            self.r.accept_field(KEY, name, crate::digest(&self.cat[name]), lww.s, from, now);
                        }
                        Merge::New(v) => {
                            self.write(name, v);
                            self.r.new_field(KEY, name, crate::digest(&self.cat[name]), lww.s, now);
                        }
                    }
                }
            }
        }

        fn prepare(&self, peer: &str) -> (Vec<Item>, Outgoing) {
            let out = self.r.outgoing(peer, 100);
            let record = |_: &str| Some((json!({}), self.cat.iter().map(|(n, v)| (n.to_string(), v.clone())).collect()));
            (out.refs.iter().filter(|r| matches!(r, Ref::Photo(_))).filter_map(|r| self.r.item(r, record)).collect(), out)
        }
    }

    /// Where the exchange is: what the next step of it does.
    #[derive(Default)]
    struct Wire {
        step: u8,
        starter: usize,
        sent: Vec<Item>,
        out: Outgoing,
        back: Vec<Item>,
        back_out: Outgoing,
    }

    struct World {
        d: [Dev; 2],
        wire: Wire,
        now: u64,
        moved: usize,
    }

    impl World {
        fn new(first: [First; 2], swap_ids: bool) -> World {
            let ids = if swap_ids { ["b", "a"] } else { ["a", "b"] };
            let mut d = [0, 1].map(|i| {
                let mut dev = Dev { r: Replica::new(ids[i]), cat: BTreeMap::new(), heard: false };
                let f = &first[i];
                dev.set_keywords(&f.words.iter().map(|w| format!("{}{w}", ids[i])).chain(f.both.then(|| "s".to_string())).collect());
                dev.cat.insert("rating", json!(f.rating));
                if f.caption {
                    dev.set_part("caption", Some(json!(format!("by {}", ids[i]))));
                }
                if let Some(at) = f.gps {
                    dev.set_part("gps", Some(json!([at, i])));
                }
                dev.cat.insert("deleted", json!(f.deleted));
                dev
            });
            let [a, b] = &mut d;
            a.r.start_group("g", Mode::Collections, None, "A", 100).unwrap();
            b.r.join_group(&a.r.group.clone().unwrap(), "B", 101).unwrap();
            a.r.merge_group(&b.r.group.clone().unwrap(), ids[1], 102);
            a.r.add_collection("c", CollectionKind::Album, "Trip", None, Grant::Sync, Some(1), 103);
            a.r.set_member("c", KEY, true, 104);
            b.r.merge_collection(&a.r.collection("c").cloned().unwrap(), ids[0], 105);
            b.r.set_take("c", Take::FullSync, 106).unwrap();
            a.r.merge_collection(&b.r.collection("c").cloned().unwrap(), ids[1], 107);
            // (a photo entered before the collection's membership came: nothing told of it then)
            if first[1].entry != Entry::None {
                b.scan(108);
                if first[1].entry == Entry::Released {
                    b.as_released(108);
                }
                let out = b.r.outgoing(ids[0], 100);
                b.r.confirmed(ids[0], &out);
            }
            if first[0].entry != Entry::None {
                a.scan(109);
                if first[0].entry == Entry::Released {
                    a.as_released(109);
                }
            }
            let on = a.r.members["c"][KEY].on.clone();
            b.r.merge_member("c", KEY, &on, ids[0], 110);
            World { d, wire: Wire::default(), now: 1000, moved: 0 }
        }

        fn ids(&self) -> [String; 2] {
            [self.d[0].r.device.clone(), self.d[1].r.device.clone()]
        }

        fn step(&mut self, starter: usize) {
            self.now += 10;
            let (ids, now) = (self.ids(), self.now);
            if self.wire.step == 0 {
                self.wire.starter = starter;
            }
            let (s, f) = (self.wire.starter, 1 - self.wire.starter);
            match self.wire.step {
                0 => (self.wire.sent, self.wire.out) = self.d[s].prepare(&ids[f]),
                1 => self.d[f].apply(&self.wire.sent, &ids[s], now),
                2 => (self.wire.back, self.wire.back_out) = self.d[f].prepare(&ids[s]),
                3 => {
                    self.d[s].r.confirmed(&ids[f], &self.wire.out);
                }
                4 => self.d[s].apply(&self.wire.back, &ids[f], now),
                _ => {
                    self.d[f].r.confirmed(&ids[s], &self.wire.back_out);
                    self.moved += self.wire.sent.len() + self.wire.back.len();
                }
            }
            self.wire.step = (self.wire.step + 1) % 6;
        }

        fn run(&mut self, op: &Op) {
            self.now += 10;
            let now = self.now;
            let d = match *op {
                Op::Step(s) => return self.step(s),
                Op::Drop => return self.wire.step = 0,
                Op::Scan(d) => return self.d[d].scan(now),
                Op::Meet(d) => return self.d[d].meet(),
                Op::Add(d) => {
                    let mut words = self.d[d].keywords();
                    words.insert(format!("n{now}"));
                    self.d[d].set_keywords(&words);
                    d
                }
                Op::Remove(d, n) => {
                    let mut words = self.d[d].keywords();
                    if let Some(w) = words.iter().nth(n % words.len().max(1)).cloned() {
                        words.remove(&w);
                    }
                    self.d[d].set_keywords(&words);
                    d
                }
                Op::Caption(d, on) => {
                    self.d[d].set_part("caption", on.then(|| json!(format!("c{now}"))));
                    d
                }
                Op::Place(d, at) => {
                    self.d[d].set_part("gps", at.map(|at| json!([at, 9])));
                    d
                }
                Op::Rate(d, r) => {
                    self.d[d].cat.insert("rating", json!(r));
                    d
                }
                Op::Delete(d, on) => {
                    self.d[d].cat.insert("deleted", json!(on));
                    d
                }
            };
            if self.d[d].entered() {
                self.d[d].scan(now);
            }
        }

        fn settle(&mut self) -> Result<(), TestCaseError> {
            for i in 0..2 {
                if !self.d[i].entered() {
                    self.now += 10;
                    self.d[i].scan(self.now);
                }
            }
            let mut quiet = 0;
            for round in 0..40 {
                let before = self.moved;
                loop {
                    self.step(round % 2);
                    if self.wire.step == 0 {
                        break;
                    }
                }
                quiet = if self.moved == before { quiet + 1 } else { 0 };
                if quiet == 2 {
                    return Ok(());
                }
            }
            Err(TestCaseError::fail("never quiet"))
        }

        fn same(&self) -> Result<(), TestCaseError> {
            let [a, b] = &self.d;
            prop_assert_eq!(a.keywords(), b.keywords());
            prop_assert_eq!(a.part("caption"), b.part("caption"));
            prop_assert_eq!(a.part("gps"), b.part("gps"));
            prop_assert_eq!(&a.cat["rating"], &b.cat["rating"]);
            prop_assert_eq!(&a.cat["deleted"], &b.cat["deleted"]);
            Ok(())
        }
    }

    #[derive(Clone, Debug)]
    struct First {
        words: BTreeSet<u8>,
        both: bool,
        rating: u8,
        deleted: bool,
        caption: bool,
        gps: Option<u8>,
        /// whether it is in the replica before the two hear of each other over it
        entry: Entry,
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Entry {
        None,
        Own,
        /// written by a released version
        Released,
    }

    #[derive(Clone, Debug)]
    enum Op {
        Step(usize),
        Drop,
        Scan(usize),
        Meet(usize),
        Add(usize),
        Remove(usize, usize),
        Rate(usize, u8),
        Caption(usize, bool),
        Place(usize, Option<u8>),
        Delete(usize, bool),
    }

    fn first() -> impl Strategy<Value = First> {
        let words = (prop::collection::btree_set(0u8..3, 0..3), any::<bool>(), any::<bool>(), prop::option::of(0u8..2));
        let entry = prop::sample::select(vec![Entry::None, Entry::Own, Entry::Released]);
        (words, 0u8..3, prop::bool::weighted(0.2), entry).prop_map(|((words, both, caption, gps), rating, deleted, entry)| First {
            words,
            both,
            rating,
            deleted,
            caption,
            gps,
            entry,
        })
    }

    fn edit() -> impl Strategy<Value = Op> {
        prop_oneof![
            (0..2usize).prop_map(Op::Add),
            (0..2usize, 0..6usize).prop_map(|(d, n)| Op::Remove(d, n)),
            (0..2usize, 0u8..6).prop_map(|(d, r)| Op::Rate(d, r)),
            (0..2usize, any::<bool>()).prop_map(|(d, on)| Op::Delete(d, on)),
            (0..2usize, any::<bool>()).prop_map(|(d, on)| Op::Caption(d, on)),
            (0..2usize, prop::option::of(2u8..4)).prop_map(|(d, at)| Op::Place(d, at)),
        ]
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            8 => (0..2usize).prop_map(Op::Step),
            1 => Just(Op::Drop),
            1 => (0..2usize).prop_map(Op::Scan),
            1 => Just(Op::Meet(1)),
            3 => edit(),
        ]
    }

    #[test]
    fn a_joined_value_older_than_one_a_third_device_may_hold_is_stamped_anew() {
        let mut r = Replica::new("a");
        r.start_group("g", Mode::Collections, None, "A", 100).unwrap();
        r.group.as_mut().unwrap().devices.insert("b".to_string(), Lww::new(DeviceInfo { name: "B".into(), left: false }, Stamp::ZERO));
        let incoming = Lww { v: json!({"caption": "x", "keywords": ["k"]}), s: Stamp { t: 1, c: 0, d: device_tag("b") } };
        let mine = json!({"caption": "x"});
        // (heard or not: a confirmation may be on the way)
        let cases =
            [(false, 0, Merge::Take(incoming.v.clone())), (false, 1, Merge::New(incoming.v.clone())), (true, 0, Merge::New(incoming.v.clone()))];
        for (third, heard, want) in cases {
            if third {
                r.group.as_mut().unwrap().devices.insert("c".to_string(), Lww::new(DeviceInfo { name: "C".into(), left: false }, Stamp::ZERO));
            }
            let own = Stamp { t: 2, c: heard, d: device_tag("a") };
            r.photos.entry(KEY.to_string()).or_default().fields.insert("meta".to_string(), FieldState { d: crate::digest(&mine), s: own });
            assert_eq!(r.merge_field(KEY, "meta", &incoming, Some(&mine), true, "b"), want);
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 4_000, max_shrink_iters: 20_000, ..ProptestConfig::default() })]

        #[test]
        fn both_end_the_same(a in first(), b in first(), swap in any::<bool>(), ops in prop::collection::vec(op(), 0..40)) {
            let mut w = World::new([a, b], swap);
            for op in &ops {
                w.run(op);
            }
            w.settle()?;
            w.same()?;
        }

        #[test]
        fn an_edit_made_once_both_are_quiet_holds(
            a in first(), b in first(), swap in any::<bool>(),
            ops in prop::collection::vec(op(), 0..30),
            later in prop::collection::vec(edit(), 1..6),
        ) {
            let mut w = World::new([a, b], swap);
            // (a lost confirmation may bring a removed item back once: not looked for here)
            for op in ops.iter().filter(|o| !matches!(o, Op::Drop)) {
                w.run(op);
            }
            w.settle()?;
            for op in &later {
                w.run(op);
                let d = match *op {
                    Op::Add(d) | Op::Remove(d, _) | Op::Rate(d, _) | Op::Delete(d, _) | Op::Caption(d, _) | Op::Place(d, _) => d,
                    _ => 0,
                };
                let (words, rating, deleted) = (w.d[d].keywords(), w.d[d].cat["rating"].clone(), w.d[d].cat["deleted"].clone());
                let (caption, gps) = (w.d[d].part("caption"), w.d[d].part("gps"));
                w.settle()?;
                w.same()?;
                prop_assert_eq!(w.d[0].part("caption"), caption);
                prop_assert_eq!(w.d[0].part("gps"), gps);
                prop_assert_eq!(w.d[0].keywords(), words);
                prop_assert_eq!(&w.d[0].cat["rating"], &rating);
                prop_assert_eq!(&w.d[0].cat["deleted"], &deleted);
            }
        }

        #[test]
        fn a_deletion_from_before_they_met_takes_no_copy_of_the_others(
            mut a in first(), mut b in first(), swap in any::<bool>(), ops in prop::collection::vec(op(), 0..40),
        ) {
            // (a deletion a released version entered has a time of its own: nothing says it is from before)
            for f in [&mut a, &mut b] {
                f.deleted &= f.entry != Entry::Released;
            }
            let mut w = World::new([a.clone(), b.clone()], swap);
            let mut deleted = [a.deleted, b.deleted];
            for op in &ops {
                if let Op::Delete(d, on) = *op {
                    // (restoring a photo and deleting it again are choices made since: the latest wins)
                    // (nor one of a photo already in the replica, against what a released version entered: it has a
                    // time, and so has that)
                    if w.d[d].heard || !on || (w.d[d].entered() && [&a, &b][1 - d].entry == Entry::Released) {
                        continue;
                    }
                    deleted[d] |= on;
                }
                w.run(op);
            }
            w.settle()?;
            w.same()?;
            if !(deleted[0] && deleted[1]) {
                prop_assert_eq!(&w.d[0].cat["deleted"], &json!(false));
            }
        }

        #[test]
        fn what_was_set_before_the_photo_was_shared_and_never_removed_stays(
            a in first(), mut b in first(), swap in any::<bool>(), ops in prop::collection::vec(op(), 0..40),
        ) {
            // (two entries a released version wrote hold times: the latest of them wins, as it did)
            if a.entry == Entry::Released && b.entry == Entry::Released {
                b.entry = Entry::Own;
            }
            let mut w = World::new([a.clone(), b.clone()], swap);
            let had: BTreeSet<String> = w.d[0].keywords().union(&w.d[1].keywords()).cloned().collect();
            let mut removed = BTreeSet::new();
            let (mut caption, mut gps) = (a.caption || b.caption, a.gps.is_some() || b.gps.is_some());
            for op in &ops {
                // (a `meta` edit before hearing of the other, whose `meta` is no longer its first word, replaces it
                // whole: docs/sync.md)
                if let Op::Add(d) | Op::Remove(d, _) | Op::Caption(d, _) | Op::Place(d, _) = *op
                    && w.d[d].entered()
                    && !w.d[d].heard
                    && w.d[1 - d].meta_stamp().is_some_and(|s| s.t > 2 || s.c != 0)
                {
                    continue;
                }
                caption &= !matches!(op, Op::Caption(..));
                gps &= !matches!(op, Op::Place(..));
                let before = match *op {
                    Op::Remove(d, _) => Some((d, w.d[d].keywords())),
                    _ => None,
                };
                w.run(op);
                if let Some((d, before)) = before {
                    removed.extend(before.difference(&w.d[d].keywords()).cloned());
                }
            }
            w.settle()?;
            let now = w.d[0].keywords();
            let gone: Vec<&String> = had.difference(&removed).filter(|k| !now.contains(*k)).collect();
            prop_assert!(gone.is_empty(), "gone: {gone:?}");
            prop_assert!(!caption || w.d[0].part("caption") != Value::Null, "the caption is gone");
            prop_assert!(!gps || w.d[0].part("gps") != Value::Null, "the location is gone");
        }
    }
}
