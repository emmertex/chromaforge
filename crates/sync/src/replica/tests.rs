use super::*;
use crate::model::{CollectionKind, Grant, Mode, Take};
use serde_json::json;

struct Dev {
    r: Replica,
    cat: HashMap<String, BTreeMap<String, Value>>,
    now: u64,
}

impl Dev {
    fn new(id: &str) -> Dev {
        Dev { r: Replica::new(id), cat: HashMap::new(), now: 1000 }
    }
    fn tick(&mut self) -> u64 {
        self.now += 10;
        self.now
    }
    fn scan(&mut self, key: &str) {
        let now = self.tick();
        let fields: Vec<(String, u64, bool)> = self.cat[key].iter().map(|(n, v)| (n.clone(), crate::digest(v), v.is_null())).collect();
        let refs: Vec<(&str, u64, bool)> = fields.iter().map(|(n, d, def)| (n.as_str(), *d, *def)).collect();
        self.r.local_photo(key, &refs, Depth::Full, now);
    }
    fn import(&mut self, key: &str) {
        self.cat.insert(key.into(), [("rating".to_string(), Value::Null), ("develop".to_string(), Value::Null)].into());
        self.scan(key);
    }
    fn edit(&mut self, key: &str, field: &str, v: Value) {
        self.cat.get_mut(key).unwrap().insert(field.into(), v);
        self.scan(key);
    }
    fn value(&self, key: &str, field: &str) -> Value {
        self.cat.get(key).and_then(|f| f.get(field)).cloned().unwrap_or(Value::Null)
    }
}

fn send(from: &mut Dev, to: &mut Dev) -> usize {
    let (a, b) = (from.r.device.clone(), to.r.device.clone());
    let now = to.now.max(from.now);
    let mut sent = 0;
    loop {
        let out = from.r.outgoing(&b, 3);
        for r in &out.refs {
            let item = from.r.item(r, |k| from.cat.get(k).map(|f| (json!({"name": k}), f.clone()))).unwrap();
            let item: Item = serde_json::from_str(&serde_json::to_string(&item).unwrap()).unwrap();
            match item {
                Item::Group(g) => {
                    to.r.merge_group(&g, &a, now);
                }
                Item::Coll(c) => {
                    to.r.merge_collection(&c, &a, now);
                }
                Item::Member { coll, key, on } => {
                    to.r.merge_member(&coll, &key, &on, &a, now);
                }
                Item::Photo { key, info, fields, .. } => match to.cat.get_mut(&key) {
                    Some(row) => {
                        for (name, lww) in &fields {
                            if to.r.incoming_wins(&key, name, lww) {
                                row.insert(name.clone(), lww.v.clone());
                                to.r.accept_field(&key, name, crate::digest(&lww.v), lww.s, &a, now);
                            }
                        }
                    }
                    None => {
                        to.r.merge_ghost(&key, &info, &fields, &a, now);
                    }
                },
            }
            sent += 1;
        }
        from.r.confirmed(&b, &out);
        if !out.more {
            return sent;
        }
    }
}

fn both(a: &mut Dev, b: &mut Dev) {
    send(a, b);
    send(b, a);
}

fn group(mode: Mode, grant: Grant, a: &mut Dev, others: &mut [&mut Dev]) {
    let now = a.tick();
    a.r.start_group("g", mode, Some(a.r.device.clone()), "A", now).unwrap();
    a.r.add_collection("c", CollectionKind::Album, "Trip", None, grant, Some(1), now);
    a.import("p");
    a.r.set_member("c", "p", true, now);
    for (i, d) in others.iter_mut().enumerate() {
        let now = d.tick();
        let g = a.r.group.clone().unwrap();
        d.r.join_group(&g, &format!("D{i}"), now).unwrap();
        d.import("p");
        both(d, a);
        both(a, d);
    }
}

#[test]
fn an_edit_travels_down_a_chain_and_settles() {
    let (mut a, mut b, mut c) = (Dev::new("a"), Dev::new("b"), Dev::new("c"));
    group(Mode::Catalogue, Grant::Sync, &mut a, &mut [&mut b, &mut c]);
    for d in [&mut b, &mut c] {
        let now = d.tick();
        d.r.set_take("c", Take::FullSync, now).unwrap();
    }
    for _ in 0..3 {
        both(&mut a, &mut b);
        both(&mut b, &mut c);
    }
    a.edit("p", "rating", json!(4));
    c.edit("p", "develop", json!({"exposure": 1.0}));
    for _ in 0..3 {
        both(&mut a, &mut b);
        both(&mut b, &mut c);
    }
    for d in [&a, &b, &c] {
        assert_eq!(d.value("p", "rating"), json!(4), "{}", d.r.device);
        assert_eq!(d.value("p", "develop"), json!({"exposure": 1.0}), "{}", d.r.device);
    }
    a.edit("p", "rating", json!(1));
    c.edit("p", "develop", json!({"exposure": 2.0}));
    both(&mut b, &mut c);
    both(&mut a, &mut b);
    both(&mut b, &mut c);
    both(&mut a, &mut b);
    for d in [&a, &b, &c] {
        assert_eq!((d.value("p", "rating"), d.value("p", "develop")), (json!(1), json!({"exposure": 2.0})), "{}", d.r.device);
    }
    assert_eq!(send(&mut a, &mut b) + send(&mut b, &mut a) + send(&mut b, &mut c) + send(&mut c, &mut b), 0);
    assert!(!b.r.photo_ahead("p"));
    assert!(a.r.photo_ahead("p") && c.r.photo_ahead("p"));
    both(&mut a, &mut c);
    assert!(!a.r.photo_ahead("p") && !c.r.photo_ahead("p"));
}

#[test]
fn edits_of_the_same_field_on_two_devices_end_as_the_later_one_everywhere() {
    let (mut a, mut b) = (Dev::new("a"), Dev::new("b"));
    group(Mode::Catalogue, Grant::Sync, &mut a, &mut [&mut b]);
    let now = b.tick();
    b.r.set_take("c", Take::FullSync, now).unwrap();
    both(&mut a, &mut b);
    both(&mut a, &mut b);
    a.now = 5000;
    b.now = 6000;
    a.edit("p", "rating", json!(1));
    b.edit("p", "rating", json!(5));
    assert!(a.r.photo_ahead("p"), "an unsent edit shows as ahead");
    both(&mut a, &mut b);
    both(&mut a, &mut b);
    assert_eq!((a.value("p", "rating"), b.value("p", "rating")), (json!(5), json!(5)));
    a.now = 100;
    a.edit("p", "rating", json!(2));
    both(&mut a, &mut b);
    assert_eq!(b.value("p", "rating"), json!(2));
}

#[test]
fn a_device_is_told_only_what_its_owner_allows_and_it_takes() {
    let (mut a, mut b) = (Dev::new("a"), Dev::new("b"));
    group(Mode::Collections, Grant::None, &mut a, &mut [&mut b]);
    a.edit("p", "rating", json!(3));
    both(&mut a, &mut b);
    assert!(b.r.collection("c").is_none(), "an unshared collection isn't even listed in collections mode");
    assert_eq!(b.value("p", "rating"), Value::Null);
    let now = a.tick();
    a.r.set_grant("c", Grant::Preview, now).unwrap();
    both(&mut a, &mut b);
    assert_eq!(b.r.collection("c").map(|c| c.grant.v), Some(Grant::Preview));
    assert_eq!(b.r.members_of("c").count(), 0);
    assert_eq!(b.value("p", "rating"), Value::Null);
    let now = b.tick();
    assert_eq!(b.r.set_take("c", Take::FullQuality, now), Err(Refused::NotAllowed));
    assert_eq!(b.r.set_grant("c", Grant::Sync, now), Err(Refused::NotOwner));
    b.r.set_take("c", Take::Previews, now).unwrap();
    both(&mut b, &mut a);
    both(&mut a, &mut b);
    assert_eq!(b.r.members_of("c").collect::<Vec<_>>(), ["p"]);
    assert_eq!(b.value("p", "rating"), json!(3));
    assert_eq!(b.r.depth_wanted("p"), Depth::Preview);
    assert!(a.r.may_fetch("b", "p", Depth::Preview) && !a.r.may_fetch("b", "p", Depth::Full));
    assert!(!a.r.may_fetch("stranger", "p", Depth::Preview));
    let now = a.tick();
    a.r.set_grant("c", Grant::None, now).unwrap();
    both(&mut a, &mut b);
    a.edit("p", "rating", json!(1));
    both(&mut a, &mut b);
    assert_eq!(b.value("p", "rating"), json!(3));
    assert!(!a.r.photo_ahead("p"), "nobody is owed a photo that isn't shared");
}

#[test]
fn a_photo_put_into_a_shared_collection_later_brings_its_record() {
    let (mut a, mut b) = (Dev::new("a"), Dev::new("b"));
    group(Mode::Collections, Grant::Sync, &mut a, &mut [&mut b]);
    let now = b.tick();
    b.r.set_take("c", Take::FullSync, now).unwrap();
    both(&mut b, &mut a);
    both(&mut a, &mut b);
    a.import("q");
    a.edit("q", "rating", json!(5));
    both(&mut a, &mut b);
    assert!(!b.r.photos.contains_key("q"), "a photo in no shared collection isn't told");
    let now = a.tick();
    a.r.set_member("c", "q", true, now);
    both(&mut a, &mut b);
    let ghost = b.r.photos.get("q").and_then(|e| e.ghost.clone()).expect("told as a photo to fetch");
    assert_eq!(ghost.info, json!({"name": "q"}));
    assert_eq!(ghost.values.get("rating"), Some(&json!(5)));
    assert_eq!(b.r.depth_wanted("q"), Depth::Full);
    b.import("r");
    let now = b.tick();
    b.r.set_member("c", "r", true, now);
    both(&mut b, &mut a);
    assert!(a.r.members_of("c").any(|k| k == "r") && a.r.photos.get("r").is_some_and(|e| e.ghost.is_some()));
}

#[test]
fn what_is_still_to_send_survives_saving_and_loading() {
    let (mut a, mut b) = (Dev::new("a"), Dev::new("b"));
    group(Mode::Catalogue, Grant::Sync, &mut a, &mut [&mut b]);
    let now = b.tick();
    b.r.set_take("c", Take::FullSync, now).unwrap();
    both(&mut b, &mut a);
    both(&mut a, &mut b);
    a.edit("p", "rating", json!(2));
    let before = a.r.outgoing("b", 100);
    assert!(!before.refs.is_empty());
    let mut loaded: Replica = serde_json::from_str(&serde_json::to_string(&a.r).unwrap()).unwrap();
    loaded.rebuild();
    assert_eq!(loaded.outgoing("b", 100), before);
    let now = a.tick();
    assert!(loaded.set_member("c", "z", true, now));
    assert!(loaded.outgoing("b", 100).upto > before.upto);
}

#[test]
fn hostile_items_change_nothing_and_never_panic() {
    let mut a = Dev::new("a");
    let now = a.tick();
    a.r.start_group("g", Mode::Collections, None, "A", now).unwrap();
    let long = "x".repeat(10_000);
    assert!(!a.r.merge_member(&long, "k", &Lww::new(true, Stamp { t: 1, c: 0, d: 0 }), "b", now));
    assert!(!a.r.merge_member("c", "", &Lww::new(true, Stamp { t: 1, c: 0, d: 0 }), "b", now));
    assert!(!a.r.merge_ghost("\u{0}", &json!({}), &BTreeMap::new(), "b", now));
    let mut c = Collection::new(&long, "b", CollectionKind::Album, "n", None, Grant::Sync, Stamp::ZERO);
    assert!(!a.r.merge_collection(&c, "b", now));
    c.id = "ok".into();
    c.owner = String::new();
    assert!(!a.r.merge_collection(&c, "b", now));
    let other = Group { id: "other".into(), mode: Mode::Catalogue, keeper: None, devices: BTreeMap::new() };
    assert!(!a.r.merge_group(&other, "b", now));
    let fields: BTreeMap<String, Lww<Value>> = (0..500).map(|i| (format!("f{i}"), Lww::new(json!(i), Stamp { t: 9, c: 0, d: 0 }))).collect();
    a.r.merge_ghost("k", &json!({}), &fields, "b", now);
    assert!(a.r.photos["k"].fields.len() <= 32);
    assert!(a.r.outgoing("stranger", 10).refs.is_empty());
    assert!(!a.r.may_fetch("stranger", "k", Depth::Preview));
}

/// A device that started a sync of its own and invited another, then left it to join that other's: it has no
/// invitation out, so nothing is waited for.
#[test]
fn leaving_or_joining_a_sync_forgets_the_invitations_this_device_had_out() {
    let (mut phone, mut pc) = (Replica::new("phone"), Replica::new("pc"));
    phone.start_group("own", Mode::Catalogue, Some("phone".into()), "Phone", 1000).unwrap();
    pc.start_group("g", Mode::Catalogue, Some("pc".into()), "PC", 1000).unwrap();
    phone.invited.insert("pc".into());
    phone.leave("phone", 2000).unwrap();
    assert!(phone.invited.is_empty());
    // (one an older build kept over the leaving goes when another sync is joined)
    phone.invited.insert("pc".into());
    phone.join_group(pc.group.as_ref().unwrap(), "Phone", 3000).unwrap();
    assert!(phone.invited.is_empty());
}

#[test]
fn a_second_group_is_refused_and_names_are_unique() {
    let (mut a, mut b) = (Dev::new("a"), Dev::new("b"));
    let now = a.tick();
    a.r.start_group("g1", Mode::Collections, None, "Studio", now).unwrap();
    assert_eq!(a.r.start_group("g2", Mode::Collections, None, "Studio", now), Err(Refused::AlreadyInGroup));
    let g = a.r.group.clone().unwrap();
    assert_eq!(b.r.join_group(&g, "studio", 5), Err(Refused::NameTaken("studio".into())));
    b.r.join_group(&g, "Tablet", 5).unwrap();
    both(&mut b, &mut a);
    assert_eq!(a.r.rename_me("TABLET", 9000), Err(Refused::NameTaken("TABLET".into())));
    let other = Group { id: "g9".into(), mode: Mode::Catalogue, keeper: None, devices: BTreeMap::new() };
    assert_eq!(b.r.join_group(&other, "Tablet", 6), Err(Refused::AlreadyInGroup));
    b.r.leave("b", 7000).unwrap();
    both(&mut b, &mut a);
    assert!(!a.r.in_group_with("b"), "the others learn that a device left");
    assert!(a.r.outgoing("b", 10).refs.iter().all(|r| *r == Ref::Group), "a device that left is told no more than that");
}

#[test]
fn what_waits_to_be_sent_follows_a_photo_to_its_new_key() {
    let mut a = Dev::new("a");
    a.import("p");
    let old = [Ref::Photo("p".into()), Ref::Member("c".into(), "p".into())];
    let other = [Ref::Photo("q".into()), Ref::Member("c".into(), "q".into())];
    let now = a.tick();
    for k in ["p", "q"] {
        a.r.set_member("c", k, true, now);
    }
    a.r.cursors.entry("b".into()).or_default().resend.extend(old.into_iter().chain(other.clone()));
    assert!(a.r.rekey("p", "sha1:x"));
    let new = [Ref::Photo("sha1:x".into()), Ref::Member("c".into(), "sha1:x".into())];
    assert_eq!(a.r.cursors["b"].resend, new.into_iter().chain(other).collect());
}

#[test]
fn a_photo_rekeyed_to_its_sha1_keeps_its_record_and_collections() {
    let (mut a, mut b) = (Dev::new("a"), Dev::new("b"));
    group(Mode::Catalogue, Grant::Sync, &mut a, &mut [&mut b]);
    let now = b.tick();
    b.r.set_take("c", Take::FullSync, now).unwrap();
    both(&mut a, &mut b);
    both(&mut b, &mut a);
    a.edit("p", "rating", json!(3));
    both(&mut a, &mut b);
    let row = a.cat.remove("p").unwrap();
    a.cat.insert("sha1:x".into(), row);
    assert!(a.r.rekey("p", "sha1:x"));
    assert_eq!(a.r.photos.get("sha1:x").and_then(|e| e.was.as_deref()), Some("p"), "what others may still call it");
    assert!(!a.r.photos.contains_key("p") && a.r.members_of("c").any(|k| k == "sha1:x"));
    assert_eq!(a.r.collections_of("sha1:x").count(), 1);
    b.edit("p", "develop", json!({"exposure": 1.0}));
    send(&mut a, &mut b);
    assert!(b.r.photos.get("sha1:x").is_some_and(|e| e.ghost.is_some()));
    let row = b.cat.remove("p").unwrap();
    b.cat.insert("sha1:x".into(), row);
    assert!(b.r.rekey("p", "sha1:x"));
    let g = b.r.photos["sha1:x"].ghost.clone().unwrap();
    assert!(!g.values.contains_key("develop"));
    for (f, v) in &g.values {
        b.cat.get_mut("sha1:x").unwrap().insert(f.clone(), v.clone());
    }
    let digests: Vec<(String, u64)> = b.cat["sha1:x"].iter().map(|(n, v)| (n.clone(), crate::digest(v))).collect();
    let refs: Vec<(&str, u64)> = digests.iter().map(|(n, d)| (n.as_str(), *d)).collect();
    b.r.adopt("sha1:x", &refs, Depth::Full);
    for _ in 0..3 {
        both(&mut a, &mut b);
    }
    for d in [&a, &b] {
        assert_eq!((d.value("sha1:x", "rating"), d.value("sha1:x", "develop")), (json!(3), json!({"exposure": 1.0})), "{}", d.r.device);
    }
    assert!(!a.r.has_outgoing("b") && !b.r.has_outgoing("a"), "settled");
    assert!(!a.r.photos.contains_key("p") && !b.r.photos.contains_key("p"));
    assert!(b.r.members_of("c").any(|k| k == "sha1:x") && !b.r.members_of("c").any(|k| k == "p"));
    assert!(!a.r.rekey("sha1:x", "sha1:x") && !a.r.rekey("nope", "sha1:y") && !a.r.rekey("sha1:x", ""));
    assert!(!a.r.rekey("sha1:x", &"k".repeat(500)));
}

#[test]
fn immich_albums_are_collections_every_device_shares_but_members_come_from_the_server() {
    let (mut a, mut b) = (Dev::new("a"), Dev::new("b"));
    group(Mode::Collections, Grant::None, &mut a, &mut [&mut b]);
    for d in [&mut a, &mut b] {
        let now = d.tick();
        assert!(d.r.immich_collection("immich:u1", "u1", None, "Immich", None, now));
        assert!(d.r.immich_collection("immich:u1:al1", "u1", Some("al1"), "Holiday", Some("immich:u1".into()), now));
        assert!(!d.r.immich_collection("immich:u1:al1", "u1", Some("al1"), "Holiday", Some("immich:u1".into()), now), "nothing new");
    }
    both(&mut a, &mut b);
    let c = b.r.collection("immich:u1:al1").unwrap().clone();
    assert!(c.is_immich() && c.grant.v == Grant::Sync && c.kind == CollectionKind::Album);
    assert!(b.r.collection("immich:u1").is_some_and(|c| c.kind == CollectionKind::Set));
    let now = b.tick();
    assert_eq!(b.r.set_take("immich:u1:al1", Take::FullSync, now), Err(Refused::NotAllowed));
    assert_eq!(b.r.set_take("immich:u1:al1", Take::Thumbnails, now), Err(Refused::NotAllowed), "Immich has no thumbnails to give");
    b.r.set_take("immich:u1:al1", Take::Previews, now).unwrap();
    let now = a.tick();
    a.r.set_member("immich:u1:al1", "p", true, now);
    both(&mut a, &mut b);
    assert!(b.r.members_of("immich:u1:al1").next().is_none(), "B lists the album's photos itself");
    assert!(a.r.tells("b", &Ref::Photo("p".into())), "the record travels to a device that takes it");
    assert!(!a.r.may_fetch("b", "p", Depth::Preview), "files come from Immich");
    assert_eq!(a.r.depth_from_peers("p"), Depth::Full, "p is also in A's own collection c");
    a.r.private_immich.insert("u1".into());
    let now = a.tick();
    a.r.immich_collection("immich:u1:al2", "u1", Some("al2"), "Secret", Some("immich:u1".into()), now);
    both(&mut a, &mut b);
    assert!(b.r.collection("immich:u1:al2").is_none());
    assert!(!a.r.tells("b", &Ref::Coll("immich:u1:al1".into())));
    assert!(!a.r.immich_collection("", "u1", None, "x", None, now));
    assert!(!a.r.immich_collection(&"x".repeat(500), "u1", None, "x", None, now));
    assert!(!a.r.immich_collection("immich:x", "u\u{0}", None, "x", None, now));
}

#[test]
fn far_future_fields_are_held_back_one_by_one_and_taken_once_due() {
    let now = 1_000_000_000u64;
    let day = now + 24 * 3600 * 1000;
    let at = |t: u64| Lww::new(json!(t), Stamp { t, c: 0, d: 9 });
    let photo = Item::Photo {
        key: "k".into(),
        info: json!({"name": "k"}),
        fields: [("rating".to_string(), at(now)), ("flag".to_string(), at(day))].into_iter().collect(),
        here: Depth::default(),
    };
    assert_eq!(photo.ahead_of(now).map(|s| s.t), Some(day));
    let (ready, late) = photo.split_ahead(now);
    let Some(Item::Photo { fields: ok, info, .. }) = ready else { panic!("{ready:?}") };
    assert_eq!(ok.keys().collect::<Vec<_>>(), ["rating"]);
    assert_eq!(info, json!({"name": "k"}));
    let Some(late @ Item::Photo { .. }) = late else { panic!("{late:?}") };
    let Item::Photo { fields: held, .. } = &late else { panic!("a photo") };
    assert_eq!(held.keys().collect::<Vec<_>>(), ["flag"]);
    assert_eq!(photo.split_ahead(day), (Some(photo.clone()), None));

    let mut r = Replica::new("a");
    r.start_group("g", Mode::Collections, None, "A", now).unwrap();
    let Item::Photo { fields, .. } = &photo else { panic!("a photo") };
    assert!(r.merge_ghost("k", &json!({}), fields, "b", now));
    assert!(r.photos["k"].fields.contains_key("rating"));
    assert!(!r.photos["k"].fields.contains_key("flag"));
    r.accept_field("k2", "flag", 1, Stamp { t: day, c: 0, d: 9 }, "b", now);
    assert!(!r.photos.contains_key("k2"));
    let member = Lww::new(true, Stamp { t: u64::MAX, c: u32::MAX, d: 0 });
    assert!(!r.merge_member("c", "k", &member, "b", now));
    let c = Collection::new("c", "b", CollectionKind::Album, "n", None, Grant::Sync, Stamp { t: day, c: 0, d: 9 });
    assert!(!r.merge_collection(&c, "b", now));
    assert!(r.clock.last().t < day, "the clock never takes a future stamp: {:?}", r.clock.last());

    assert_eq!(r.hold("b", late.clone()), 0);
    let mut back: Replica = serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap();
    back.rebuild();
    assert_eq!(back.take_held("b"), vec![late.clone()]);
    assert!(back.take_held("b").is_empty());
    let Item::Photo { fields, .. } = &late else { panic!("a photo") };
    assert!(back.merge_ghost("k", &json!({}), fields, "b", day));
    assert!(back.photos["k"].fields.contains_key("flag"));
}

#[test]
fn held_items_are_capped() {
    let mut r = Replica::new("a");
    let item = Item::Member { coll: "c".into(), key: "k".into(), on: Lww::new(true, Stamp { t: u64::MAX, c: 0, d: 0 }) };
    let mut dropped = 0;
    for i in 0..(MAX_HELD + 10) {
        dropped += r.hold(if i % 2 == 0 { "b" } else { "c" }, item.clone());
    }
    assert_eq!(dropped, 10);
    assert_eq!(r.held.values().map(Vec::len).sum::<usize>(), MAX_HELD);
    assert_eq!(r.hold("\u{0}", item.clone()), 1);
    assert!(!r.held.contains_key("\u{0}"));
}

#[test]
fn a_desktop_and_a_phone_a_patch_apart_pair_and_sync_both_ways() {
    use crate::proto::{self, Hello, Msg};
    let (mut mac, mut phone) = (Dev::new("mac"), Dev::new("phone"));
    let hello = |d: &Dev, app: &str, invite: Option<crate::model::Group>| Hello {
        proto: proto::VERSION,
        app: app.into(),
        name: d.r.device.clone(),
        now_ms: d.now,
        group: d.r.group.as_ref().map(|g| g.id.clone()),
        catalogue: "Photos".into(),
        invite,
    };
    let wire = |h: Hello| -> Hello {
        match serde_json::from_str::<Msg>(&serde_json::to_string(&Msg::Hello(h)).unwrap()).unwrap() {
            Msg::Hello(h) => h,
            other => panic!("{other:?}"),
        }
    };
    let now = mac.tick();
    mac.r.start_group("g", Mode::Catalogue, Some("mac".into()), "Mac", now).unwrap();
    mac.r.add_collection("c", CollectionKind::Album, "Trip", None, Grant::Sync, Some(1), now);
    mac.import("p");
    mac.r.set_member("c", "p", true, now);
    let from_mac = wire(hello(&mac, "26.47.2", mac.r.group.clone()));
    let from_phone = wire(hello(&phone, "26.47.1", None));
    assert_eq!(proto::check(&from_phone, &from_mac), Ok(()));
    assert_eq!(proto::check(&from_mac, &from_phone), Ok(()));
    let now = phone.tick();
    phone.r.join_group(from_mac.invite.as_ref().unwrap(), "Phone", now).unwrap();
    phone.import("p");
    both(&mut phone, &mut mac);
    both(&mut mac, &mut phone);
    assert!(mac.r.in_group_with("phone") && phone.r.in_group_with("mac"));
    let now = phone.tick();
    phone.r.set_take("c", Take::FullSync, now).unwrap();
    both(&mut phone, &mut mac);
    mac.edit("p", "rating", json!(5));
    both(&mut mac, &mut phone);
    phone.edit("p", "develop", json!({"exposure": 0.5}));
    both(&mut phone, &mut mac);
    for d in [&mac, &phone] {
        assert_eq!((d.value("p", "rating"), d.value("p", "develop")), (json!(5), json!({"exposure": 0.5})), "{}", d.r.device);
    }
    assert_eq!(send(&mut mac, &mut phone) + send(&mut phone, &mut mac), 0, "settled");
    let old = wire(hello(&phone, "26.46.1", None));
    assert_eq!(proto::check(&from_mac, &old), Err(proto::Refusal::Version("26.46.1".into())));
}

/// A replica file written before the thumbnail level (depths `none`/`preview`/`full`, takes up to
/// `fullSync`) loads as it was; one holding a thumbnail and a thumbnails take saves and loads back.
#[test]
fn replica_files_from_before_thumbnails_still_load() {
    let old = json!({
        "device": "b",
        "collections": {"c": {"c": {
            "id": "c", "owner": "a", "kind": "album",
            "meta": {"v": {"name": "Trip"}, "s": {"t": 1, "c": 0, "d": 0}},
            "grant": {"v": "preview", "s": {"t": 1, "c": 0, "d": 0}},
            "takes": {"b": {"v": "previews", "s": {"t": 2, "c": 0, "d": 0}}}
        }, "seq": 1}},
        "photos": {"p": {"fields": {}, "seq": 2, "have": "preview"}, "q": {"fields": {}, "seq": 3, "have": "full"}}
    });
    let r: Replica = serde_json::from_value(old).unwrap();
    assert_eq!(r.photos["p"].have, Depth::Preview);
    assert_eq!(r.photos["q"].have, Depth::Full);
    assert_eq!(r.collection("c").unwrap().take_of("b"), Take::Previews);
    let mut r = r;
    r.photos.get_mut("p").unwrap().have = Depth::Thumb;
    let now = 10;
    r.collections
        .get_mut("c")
        .unwrap()
        .c
        .takes
        .insert("b".into(), crate::clock::Lww::new(Take::Thumbnails, crate::clock::Stamp { t: now, c: 0, d: 0 }));
    let text = serde_json::to_string(&r).unwrap();
    assert!(text.contains(r#""have":"thumb""#) && text.contains(r#""v":"thumbnails""#), "{text}");
    let back: Replica = serde_json::from_str(&text).unwrap();
    assert_eq!(back.photos["p"].have, Depth::Thumb);
    assert_eq!(back.collection("c").unwrap().take_of("b"), Take::Thumbnails);
}

/// A desktop with one collection allowed in full, and a phone that syncs collections with it.
fn owner_and_phone() -> (Dev, Dev) {
    let (mut a, mut b) = (Dev::new("a"), Dev::new("b"));
    group(Mode::Collections, Grant::Sync, &mut a, &mut [&mut b]);
    (a, b)
}

fn another(a: &mut Dev, b: &mut Dev, id: &str, grant: Grant) {
    let now = a.tick();
    a.r.add_collection(id, CollectionKind::Album, id, None, grant, None, now);
    both(a, b);
    both(a, b);
}

#[test]
fn a_new_collection_follows_the_level_chosen_for_everything() {
    let (mut a, mut b) = owner_and_phone();
    let now = b.tick();
    b.r.take_everything("a", Take::Previews, now).unwrap();
    assert_eq!(b.r.collection("c").unwrap().take_of("b"), Take::Previews);
    another(&mut a, &mut b, "later", Grant::Sync);
    assert_eq!(b.r.collection("later").unwrap().take_of("b"), Take::Previews);
    assert_eq!(a.r.collection("later").unwrap().take_of("b"), Take::Previews, "the owner is told what is taken");
    // one not allowed yet follows when it first is, and one allowed less follows up as far as it may
    another(&mut a, &mut b, "kept", Grant::None);
    let now = a.tick();
    a.r.set_grant("kept", Grant::Preview, now).unwrap();
    both(&mut a, &mut b);
    assert_eq!(b.r.collection("kept").unwrap().take_of("b"), Take::Previews);
    let now = b.tick();
    b.r.take_everything("a", Take::FullSync, now).unwrap();
    assert_eq!(b.r.collection("kept").unwrap().take_of("b"), Take::Previews, "capped");
    let now = a.tick();
    a.r.set_grant("kept", Grant::Serve, now).unwrap();
    both(&mut a, &mut b);
    assert_eq!(b.r.collection("kept").unwrap().take_of("b"), Take::FullQuality);
}

#[test]
fn a_collection_set_differently_and_none_by_hand_stay() {
    let (mut a, mut b) = owner_and_phone();
    another(&mut a, &mut b, "big", Grant::Sync);
    another(&mut a, &mut b, "off", Grant::Sync);
    let now = b.tick();
    b.r.take_everything("a", Take::Thumbnails, now).unwrap();
    b.r.set_take("big", Take::FullQuality, now).unwrap();
    b.r.set_take("off", Take::None, now).unwrap();
    let now = b.tick();
    b.r.take_everything("a", Take::Previews, now).unwrap();
    let takes: Vec<Take> = ["c", "big", "off"].iter().map(|id| b.r.collection(id).unwrap().take_of("b")).collect();
    assert_eq!(takes, [Take::Previews, Take::FullQuality, Take::None]);
    // (told of again, it stays none)
    let now = a.tick();
    a.r.set_grant("off", Grant::Serve, now).unwrap();
    both(&mut a, &mut b);
    assert_eq!(b.r.collection("off").unwrap().take_of("b"), Take::None);
}

#[test]
fn a_replica_from_before_keeps_what_it_has_until_a_level_is_picked() {
    let (mut a, mut b) = owner_and_phone();
    let now = b.tick();
    b.r.set_take("c", Take::Previews, now).unwrap();
    let saved = serde_json::to_string(&b.r).unwrap();
    assert!(!saved.contains("everything"), "nothing is written until a level is picked");
    let mut old: Replica = serde_json::from_str(&saved).unwrap();
    old.rebuild();
    assert!(old.everything.is_empty());
    assert_eq!(old.everything_from("a"), Take::Previews, "what most have");
    b.r = old;
    another(&mut a, &mut b, "later", Grant::Sync);
    assert_eq!(b.r.collection("later").unwrap().take_of("b"), Take::None, "nothing changes by itself");
    assert!(b.r.everything.is_empty());
}

#[test]
fn the_level_for_everything_is_never_sent_and_goes_with_the_device() {
    let (mut a, mut b) = owner_and_phone();
    let now = b.tick();
    b.r.take_everything("a", Take::Previews, now).unwrap();
    let out = b.r.outgoing("a", 100);
    for r in &out.refs {
        let item = b.r.item(r, |k| b.cat.get(k).map(|f| (json!({}), f.clone()))).unwrap();
        let sent = serde_json::to_string(&item).unwrap();
        assert!(!sent.contains("everything") && !sent.contains("by_hand"));
    }
    send(&mut b, &mut a);
    assert!(a.r.everything.is_empty());
    assert_eq!(b.r.take_everything("b", Take::Previews, now), Err(Refused::Owner));
    assert_eq!(b.r.take_everything("nobody", Take::Previews, now), Err(Refused::NoGroup));
    // the other device leaves: what was chosen for it goes
    let now = a.tick();
    a.r.leave("a", now).unwrap();
    send(&mut a, &mut b);
    assert!(b.r.everything.is_empty() && b.r.by_hand.is_empty());
}

fn takes(d: &Dev, id: &str) -> Take {
    d.r.collection(id).unwrap().take_of(&d.r.device)
}

fn allow(a: &mut Dev, b: &mut Dev, id: &str, grant: Grant) {
    let now = a.tick();
    a.r.set_grant(id, grant, now).unwrap();
    both(a, b);
    both(a, b);
}

#[test]
fn a_follower_goes_down_with_what_is_allowed_and_comes_back_up() {
    let (mut a, mut b) = owner_and_phone();
    let now = b.tick();
    b.r.take_everything("a", Take::FullQuality, now).unwrap();
    for grant in [Grant::Preview, Grant::None, Grant::Serve] {
        allow(&mut a, &mut b, "c", grant);
    }
    assert_eq!(takes(&b, "c"), Take::FullQuality);
    allow(&mut a, &mut b, "c", Grant::Preview);
    allow(&mut a, &mut b, "c", Grant::Sync);
    assert_eq!(takes(&b, "c"), Take::FullQuality);
    assert!(b.r.by_hand.is_empty());
}

#[test]
fn a_level_picked_by_hand_stays_also_when_it_equals_everything() {
    let (mut a, mut b) = owner_and_phone();
    another(&mut a, &mut b, "same", Grant::Preview);
    let now = b.tick();
    b.r.take_everything("a", Take::Previews, now).unwrap();
    b.r.set_take("same", Take::Previews, now).unwrap();
    allow(&mut a, &mut b, "same", Grant::Sync);
    assert_eq!(takes(&b, "same"), Take::Previews, "not taken up with what is allowed");
    let now = b.tick();
    b.r.take_everything("a", Take::FullSync, now).unwrap();
    assert_eq!((takes(&b, "c"), takes(&b, "same")), (Take::FullSync, Take::Previews));
    let now = b.tick();
    b.r.take_same("same", now).unwrap();
    assert_eq!(takes(&b, "same"), Take::FullSync, "same as everything again");
    let now = b.tick();
    b.r.take_everything("a", Take::Thumbnails, now).unwrap();
    assert_eq!(takes(&b, "same"), Take::Thumbnails);
}

#[test]
fn picking_a_level_the_first_time_leaves_what_differs_and_lowers_none_of_it() {
    let (mut a, mut b) = owner_and_phone();
    another(&mut a, &mut b, "two", Grant::Sync);
    another(&mut a, &mut b, "big", Grant::Sync);
    let now = b.tick();
    for (id, take) in [("c", Take::Previews), ("two", Take::Previews), ("big", Take::FullSync)] {
        b.r.set_take(id, take, now).unwrap();
    }
    // (as a library from before has it: nothing recorded)
    b.r.by_hand.clear();
    assert_eq!(b.r.everything_from("a"), Take::Previews);
    let now = b.tick();
    b.r.take_everything("a", Take::Previews, now).unwrap();
    assert_eq!(b.r.by_hand.iter().collect::<Vec<_>>(), ["big"]);
    assert_eq!(takes(&b, "big"), Take::FullSync);
    let now = b.tick();
    b.r.take_everything("a", Take::Thumbnails, now).unwrap();
    assert_eq!((takes(&b, "c"), takes(&b, "big")), (Take::Thumbnails, Take::FullSync));
}

#[test]
fn what_was_chosen_goes_with_the_collection_the_device_and_the_group() {
    let chosen = |b: &mut Dev| {
        let now = b.tick();
        b.r.take_everything("a", Take::Previews, now).unwrap();
        b.r.set_take("c", Take::None, now).unwrap();
    };
    // the collection is deleted
    let (mut a, mut b) = owner_and_phone();
    chosen(&mut b);
    let now = a.tick();
    a.r.set_collection_deleted("c", true, now).unwrap();
    both(&mut a, &mut b);
    assert!(b.r.by_hand.is_empty());
    // this device leaves
    let (_a, mut b) = owner_and_phone();
    chosen(&mut b);
    let now = b.tick();
    b.r.leave("b", now).unwrap();
    assert!(b.r.everything.is_empty() && b.r.by_hand.is_empty());
    // another removes this one
    let (mut a, mut b) = owner_and_phone();
    chosen(&mut b);
    let now = a.tick();
    a.r.leave("b", now).unwrap();
    send(&mut a, &mut b);
    assert!(b.r.everything.is_empty() && b.r.by_hand.is_empty());
    // it joins (again)
    let (a, mut b) = owner_and_phone();
    chosen(&mut b);
    let now = b.tick();
    b.r.join_group(a.r.group.as_ref().unwrap(), "b", now).unwrap();
    assert!(b.r.everything.is_empty() && b.r.by_hand.is_empty());
}

#[test]
fn an_immich_album_cannot_be_the_same_as_everything() {
    let (mut a, mut b) = owner_and_phone();
    let now = a.tick();
    assert!(a.r.immich_collection("immich:u1", "u1", None, "Immich", None, now));
    assert!(a.r.immich_collection("immich:u1:al1", "u1", Some("al1"), "Holiday", Some("immich:u1".into()), now));
    both(&mut a, &mut b);
    both(&mut a, &mut b);
    let now = b.tick();
    assert_eq!(b.r.take_same("immich:u1:al1", now), Err(Refused::NotAllowed));
    assert!(b.r.by_hand.is_empty());
}
