//! The replica's change log: what changed since the whole replica was last written, one line per save, so that a save
//! costs what changed and not the whole library.
//!
//! A line is `{"epoch":E,"cat":N,"crc":C,"d":{…}}`. `E` names the whole copy the line follows ([`Replica::epoch`]).
//! `N` is the number of the catalogue's last change the line's state goes with: the writer puts the line down **before**
//! the catalogue gets that change, so a line whose change the catalogue never got is not used ([`replay`], [`cut`]).
//! `C` is the CRC-32 of `"E,N,"` and the text of `d`. `d` holds the entries that changed, each whole (`null`: gone), and
//! the small parts of the replica; the two that can be large (`held`, `cursors`) only when they changed.
//!
//! Loading = the whole copy, then its lines in order. Nothing is applied to the catalogue a second time.

use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use serde::{Deserialize, Serialize};

use crate::model::{Group, Take};
use crate::replica::{CollEntry, Cursor, MemberEntry, PhotoEntry, Ref, Replica};
use crate::{Clock, Item};

/// What was last written of the parts that are only written when they change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Marks {
    cursors: u64,
    held: u64,
}

fn mark(v: &impl Serialize) -> u64 {
    let mut h = DefaultHasher::new();
    serde_json::to_vec(v).unwrap_or_default().hash(&mut h);
    h.finish()
}

/// The marks of a replica as it is on disk (just loaded, or just written whole).
pub fn marks(r: &Replica) -> Marks {
    Marks { cursors: mark(&r.cursors), held: mark(&r.held) }
}

/// The body of a line. Written from borrowed parts (`P`, `M`, `C`), read back owned.
#[derive(Serialize, Deserialize)]
struct Body<P, M, C> {
    #[serde(default = "BTreeMap::new")]
    photos: BTreeMap<String, Option<P>>,
    #[serde(default = "BTreeMap::new")]
    members: BTreeMap<String, BTreeMap<String, Option<M>>>,
    #[serde(default = "BTreeMap::new")]
    collections: BTreeMap<String, Option<C>>,
    rest: Rest,
}

#[derive(Serialize, Deserialize)]
struct Rest {
    group: Option<Group>,
    group_seq: u64,
    group_via: Option<String>,
    invited: std::collections::BTreeSet<String>,
    albums: BTreeMap<String, u64>,
    asked: std::collections::BTreeSet<u64>,
    private_immich: std::collections::BTreeSet<String>,
    camera_roll: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    everything: BTreeMap<String, Take>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    by_hand: std::collections::BTreeSet<String>,
    clock: Clock,
    seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cursors: Option<BTreeMap<String, Cursor>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    held: Option<BTreeMap<String, Vec<Item>>>,
}

fn checksum(epoch: u64, cat: u64, body: &str) -> u32 {
    let mut h = crc32fast::Hasher::new();
    h.update(format!("{epoch},{cat},").as_bytes());
    h.update(body.as_bytes());
    h.finalize()
}

/// The line (newline and all) of what changed in `r` since [`Replica::clear_changes`], for the catalogue's change `cat`,
/// and the marks once it is written. `None` if it can't be written as JSON.
pub fn line(r: &Replica, cat: u64, last: Marks) -> Option<(String, Marks)> {
    let now = marks(r);
    let mut body: Body<&PhotoEntry, &MemberEntry, &CollEntry> = Body {
        photos: BTreeMap::new(),
        members: BTreeMap::new(),
        collections: BTreeMap::new(),
        rest: Rest {
            group: r.group.clone(),
            group_seq: r.group_seq,
            group_via: r.group_via.clone(),
            invited: r.invited.clone(),
            albums: r.albums.clone(),
            asked: r.asked.clone(),
            private_immich: r.private_immich.clone(),
            camera_roll: r.camera_roll.clone(),
            everything: r.everything.clone(),
            by_hand: r.by_hand.clone(),
            clock: r.clock.clone(),
            seq: r.seq,
            cursors: (now.cursors != last.cursors).then(|| r.cursors.clone()),
            held: (now.held != last.held).then(|| r.held.clone()),
        },
    };
    for changed in &r.changed {
        match changed {
            Ref::Group => {}
            Ref::Coll(id) => {
                body.collections.insert(id.clone(), r.collections.get(id));
            }
            Ref::Member(coll, key) => {
                body.members.entry(coll.clone()).or_default().insert(key.clone(), r.members.get(coll).and_then(|m| m.get(key)));
            }
            Ref::Photo(key) => {
                body.photos.insert(key.clone(), r.photos.get(key));
            }
        }
    }
    let body = serde_json::to_string(&body).ok()?;
    let crc = checksum(r.epoch, cat, &body);
    Some((format!("{{\"epoch\":{},\"cat\":{cat},\"crc\":{crc},\"d\":{body}}}\n", r.epoch), now))
}

/// The parts of a line: (epoch, cat, crc, body).
fn parts(line: &str) -> Option<(u64, u64, u32, &str)> {
    let rest = line.strip_prefix("{\"epoch\":")?;
    let (epoch, rest) = rest.split_once(",\"cat\":")?;
    let (cat, rest) = rest.split_once(",\"crc\":")?;
    let (crc, rest) = rest.split_once(",\"d\":")?;
    Some((epoch.parse().ok()?, cat.parse().ok()?, crc.parse().ok()?, rest.strip_suffix('}')?))
}

fn apply(r: &mut Replica, body: Body<PhotoEntry, MemberEntry, CollEntry>) {
    for (key, e) in body.photos {
        match e {
            Some(e) => r.photos.insert(key, e),
            None => r.photos.remove(&key),
        };
    }
    for (coll, keys) in body.members {
        for (key, e) in keys {
            match e {
                Some(e) => {
                    r.members.entry(coll.clone()).or_default().insert(key, e);
                }
                None => {
                    if let Some(m) = r.members.get_mut(&coll) {
                        m.remove(&key);
                    }
                }
            }
        }
    }
    for (id, e) in body.collections {
        match e {
            Some(e) => r.collections.insert(id, e),
            None => r.collections.remove(&id),
        };
    }
    let rest = body.rest;
    r.group = rest.group;
    r.group_seq = rest.group_seq;
    r.group_via = rest.group_via;
    r.invited = rest.invited;
    r.albums = rest.albums;
    r.asked = rest.asked;
    r.private_immich = rest.private_immich;
    r.camera_roll = rest.camera_roll;
    r.everything = rest.everything;
    r.by_hand = rest.by_hand;
    r.clock = rest.clock;
    r.seq = rest.seq;
    if let Some(c) = rest.cursors {
        r.cursors = c;
    }
    if let Some(h) = rest.held {
        r.held = h;
    }
}

/// Takes the lines of `log` into `r`, the whole copy they follow, for a catalogue whose last change is `seq`. Lines of
/// another copy are passed over. It stops at the first line that is torn, damaged or ahead of the catalogue. `false`:
/// something was left out, so the log must not be added to before the whole replica is written again.
pub fn replay(r: &mut Replica, log: &[u8], seq: u64) -> bool {
    let mut clean = true;
    for chunk in log.split_inclusive(|b| *b == b'\n') {
        let Some(text) = chunk.strip_suffix(b"\n").and_then(|l| std::str::from_utf8(l).ok()) else {
            clean = false;
            break;
        };
        let Some((epoch, cat, _, body)) = parts(text).filter(|(e, c, crc, body)| checksum(*e, *c, body) == *crc) else {
            clean = false;
            break;
        };
        if epoch != r.epoch || epoch == 0 {
            clean = false;
            continue;
        }
        let body = (cat <= seq).then(|| serde_json::from_str(body).ok()).flatten();
        let Some(body) = body else {
            clean = false;
            break;
        };
        apply(r, body);
    }
    r.rebuild();
    clean
}

/// Whether `log` holds a line that isn't whole with more behind it: damage, not the end of a write that was cut.
pub fn damaged(log: &[u8]) -> bool {
    let mut lines = log.split_inclusive(|b| *b == b'\n').peekable();
    while let Some(chunk) = lines.next() {
        let whole = chunk
            .strip_suffix(b"\n")
            .and_then(|l| std::str::from_utf8(l).ok())
            .and_then(parts)
            .is_some_and(|(e, c, crc, body)| checksum(e, c, body) == crc);
        if !whole {
            return lines.peek().is_some();
        }
    }
    false
}

/// Where `log` is to be cut for a catalogue whose last change is `seq`: the start of its first line that is ahead of it.
/// The catalogue gives out the numbers after `seq` again, and such a line would then pass for theirs.
pub fn cut(log: &[u8], seq: u64) -> Option<usize> {
    let mut at = 0;
    for chunk in log.split_inclusive(|b| *b == b'\n') {
        let text = std::str::from_utf8(chunk).ok().and_then(|l| l.strip_suffix('\n'));
        if text.and_then(parts).is_some_and(|p| p.1 > seq) {
            return Some(at);
        }
        at += chunk.len();
    }
    None
}

#[cfg(test)]
mod tests;
