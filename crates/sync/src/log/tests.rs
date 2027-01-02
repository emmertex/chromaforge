use serde_json::{Value, json};

use super::*;
use crate::model::{CollectionKind, Grant, Mode, Take};
use crate::pill::Depth;

/// A replica and what is on disk of it: the whole copy and the log.
struct Disk {
    r: Replica,
    copy: String,
    log: Vec<u8>,
    marks: Marks,
    cat: u64,
}

impl Disk {
    fn new() -> Disk {
        let mut r = Replica::new("a");
        r.epoch = 7;
        let copy = serde_json::to_string(&r).unwrap();
        let marks = marks(&r);
        Disk { r, copy, log: Vec::new(), marks, cat: 0 }
    }

    fn loaded(&self, log: &[u8], seq: u64) -> (Replica, bool) {
        let mut r: Replica = serde_json::from_str(&self.copy).unwrap();
        r.rebuild();
        let clean = replay(&mut r, log, seq);
        (r, clean)
    }

    /// Writes a line and checks that copy and log give what is in memory. Returns the line's size.
    fn save(&mut self) -> usize {
        self.cat += 1;
        let (line, marks) = line(&self.r, self.cat, self.marks).unwrap();
        self.marks = marks;
        self.r.clear_changes();
        self.log.extend_from_slice(line.as_bytes());
        let (back, clean) = self.loaded(&self.log, self.cat);
        assert!(clean);
        assert_eq!(serde_json::to_value(&back).unwrap(), serde_json::to_value(&self.r).unwrap(), "after line {}", self.cat);
        line.len()
    }
}

fn photo(d: &mut Disk, key: &str, rating: u64, now: u64) {
    d.r.local_photo(key, &[("rating", rating, rating == 0)], Depth::Full, now);
}

#[test]
fn every_kind_of_change_is_in_its_line() {
    let mut d = Disk::new();
    d.r.start_group("g", Mode::Catalogue, Some("a".into()), "A", 10).unwrap();
    d.save();
    d.r.add_collection("c", CollectionKind::Album, "Trip", None, Grant::Sync, Some(3), 20);
    photo(&mut d, "h1", 0, 30);
    d.r.set_member("c", "h1", true, 40);
    d.save();
    let mut b = Replica::new("b");
    b.join_group(&d.r.group.clone().unwrap(), "B", 50).unwrap();
    d.r.invited.insert("b".into());
    d.save();
    d.r.merge_group(&b.group.clone().unwrap(), "b", 60);
    d.save();
    d.r.set_grant("c", Grant::Preview, 70).unwrap();
    d.r.set_grant("c", Grant::Sync, 71).unwrap();
    d.save();
    let out = d.r.outgoing("b", 100);
    d.r.confirmed("b", &out);
    d.save();
    d.r.set_have("h1", Depth::Thumb);
    d.save();
    d.r.local_photo("h1", &[("rating", 0, true)], Depth::Preview, 80);
    d.save();
    d.r.set_was("h1", "old");
    d.save();
    assert!(d.r.rekey("h1", "h2"));
    d.save();
    let gone = d.r.forget_photo("h2").unwrap();
    d.save();
    d.r.restore_photo("h2", gone);
    d.save();
    d.r.merge_ghost("h3", &json!({"file_name": "x.jpg"}), &Default::default(), "b", 90);
    d.save();
    // (nothing new the second time, but the entry is looked at)
    d.r.merge_ghost("h3", &Value::Null, &Default::default(), "b", 91);
    d.save();
    d.r.adopt("h3", &[("rating", 5)], Depth::None);
    d.save();
    d.r.accept_field("h3", "rating", 6, crate::Stamp::ZERO, "b", 100);
    d.r.set_member("c", "h2", false, 110);
    d.save();
    let late = crate::Item::Member { coll: "c".into(), key: "h9".into(), on: crate::Lww::new(true, crate::Stamp::ZERO) };
    d.r.hold("b", late);
    d.save();
    d.r.take_held("b");
    d.save();
    // (a value from before the photo was shared, now heard by the other device: marked without being sent again)
    let mut c = d.r.collection("c").cloned().unwrap();
    c.takes.insert("b".into(), crate::Lww::new(crate::model::Take::FullSync, crate::Stamp { t: 110, c: 0, d: 9 }));
    assert!(d.r.merge_collection(&c, "b", 111));
    photo(&mut d, "h5", 4, 111);
    d.r.set_member("c", "h5", true, 112);
    d.save();
    let out = d.r.outgoing("b", 100);
    assert_eq!(d.r.confirmed("b", &out), ["h5"]);
    d.save();
    d.r.everything.insert("b".into(), crate::model::Take::Previews);
    d.r.by_hand.insert("x".into());
    d.save();
    d.r.set_collection_deleted("c", true, 120).unwrap();
    d.r.camera_roll = Some("/roll".into());
    d.r.private_immich.insert("u".into());
    d.r.albums.remove("c");
    d.r.asked.insert(3);
    d.save();
    d.r.leave("a", 130).unwrap();
    d.save();
}

/// A replica that already holds `n` photos, all in one shared collection.
fn large(n: usize) -> Disk {
    let mut d = Disk::new();
    d.r.start_group("g", Mode::Catalogue, Some("a".into()), "A", 10).unwrap();
    d.r.add_collection("c", CollectionKind::Album, "Trip", None, Grant::Sync, Some(3), 20);
    for i in 0..n {
        let key = format!("sha1:{i:040x}");
        photo(&mut d, &key, 0, 30);
        d.r.set_member("c", &key, true, 40);
    }
    d.r.clear_changes();
    d.copy = serde_json::to_string(&d.r).unwrap();
    d.marks = marks(&d.r);
    d
}

#[test]
fn a_line_is_the_size_of_what_changed_not_of_the_library() {
    let mut d = large(20_000);
    for i in 0..400 {
        photo(&mut d, &format!("new{i}"), 0, 50);
        d.r.set_member("c", &format!("new{i}"), true, 60);
    }
    let (line, _) = line(&d.r, 1, d.marks).unwrap();
    assert!(line.len() < d.copy.len() / 20, "{} of {}", line.len(), d.copy.len());
    assert!(line.len() < 400 * 1000, "{}", line.len());
}

#[test]
fn a_torn_damaged_foreign_or_ahead_line_ends_or_is_passed_over() {
    let mut d = Disk::new();
    d.r.start_group("g", Mode::Catalogue, Some("a".into()), "A", 10).unwrap();
    let mut ends = Vec::new();
    for i in 0..3 {
        photo(&mut d, &format!("h{i}"), 0, 20 + i);
        d.save();
        ends.push(d.log.len());
    }
    let held = |log: &[u8], seq| {
        let (r, clean) = d.loaded(log, seq);
        (r.photos.len(), clean)
    };
    assert_eq!(held(&d.log, 3), (3, true));
    assert_eq!(held(b"", 0), (0, true));
    assert_eq!(held(&d.log[..ends[1] + 10], 3), (2, false), "torn");
    assert_eq!(held(&d.log[..d.log.len() - 1], 3), (2, false), "whole but for its newline");
    let mut bad = d.log.clone();
    bad[ends[0] + 60] ^= 1;
    assert_eq!(held(&bad, 3), (1, false), "damaged in the middle: nothing after it");
    assert_eq!(held(&d.log, 2), (2, false), "ahead of the catalogue");
    assert_eq!(held(&d.log, 0), (0, false));
    assert_eq!(held(&[b"\xff\xfe\n".as_slice(), &d.log].concat(), 3), (0, false));
    // another copy's lines are passed over, whatever their number
    let mut other = d.loaded(b"", 0).0;
    other.epoch = 8;
    other.start_group("g", Mode::Catalogue, Some("a".into()), "A", 10).unwrap();
    other.local_photo("x", &[("rating", 1, false)], Depth::Full, 20);
    let foreign = line(&other, 99, marks(&other)).unwrap().0.into_bytes();
    assert_eq!(held(&[foreign.as_slice(), &d.log].concat(), 3), (3, false));
    // a flipped epoch or number doesn't pass the checksum
    let text = String::from_utf8(d.log.clone()).unwrap().replacen("\"cat\":1,", "\"cat\":0,", 1);
    assert_eq!(held(text.as_bytes(), 3), (0, false));

    assert_eq!(cut(&d.log, 3), None);
    assert_eq!(cut(&d.log, 2), Some(ends[1]));
    assert_eq!(cut(&d.log, 0), Some(0));
    assert_eq!(cut(&d.log[..ends[1] + 10], 0), Some(0));
}

#[test]
fn a_take_changes_one_line_and_cursors_only_when_they_change() {
    let mut d = large(100);
    let owner_changes = d.r.set_take("c", Take::None, 50);
    assert!(owner_changes.is_err());
    let (l, _) = line(&d.r, 1, d.marks).unwrap();
    assert!(!l.contains("\"cursors\""), "{l}");
    d.r.confirmed("b", &d.r.outgoing("b", 10));
    let (l, _) = line(&d.r, 1, d.marks).unwrap();
    assert!(l.contains("\"cursors\""), "{l}");
}
