//! One exchange with one device, on its own thread.
//!
//! Both sides say hello (app version, clock, the group of the open catalogue, an invitation).
//! Then, while anything moves: rounds of record batches (each side sends what changed and
//! confirms what it took), the starter asks for the files it lacks and gets them, the other side
//! does the same. Files travel in 1 MiB frames into a `.part` file that a later exchange carries
//! on from, and are checked (an original against its key, a preview by its own header) before
//! they take their place. One that fails the check, or can't be written here, is left out and the rest go on; one the
//! exchange ends in without a byte more of it steps aside for a while, so the next exchange gets to the files after it.
//!
//! A photo's key is the SHA-1 its original had when it was first hashed, and stays when the app writes metadata into
//! the file. Such an original is sent with the SHA-1 of the bytes it has now ([`Msg::Blob`]), and is checked against
//! that; only while it is the file the catalogue describes, and only to a device that says it understands
//! ([`Get`]'s `restated`): any other is answered "not here". Such a device is told to wait ([`Msg::Wait`]) while a long
//! file is read through on this side, so a slow drive doesn't end the exchange.
//!
//! The thread never touches the catalogue: it asks the session ([`Job`]) and waits. A session
//! that doesn't answer in time ends the exchange; nothing is confirmed that wasn't taken. That, and a connection that
//! drops once both have said hello, is an interruption ([`Ended`]): no error, as the next exchange carries on.

use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

use lcc_peer::Channel;
use lcc_sync::pill::Depth;
use lcc_sync::proto::{self, Batch, CHUNK, Get, Hello, MAX_GETS, Msg, Refusal, max_blob};
use lcc_sync::replica::Outgoing;

use super::{Arrived, Fault, Here, Hub, Job, Want, lock, record};
use crate::activity::Cancel;

/// How long the session may take to answer (it answers once a second).
const ANSWER_WITHIN: Duration = Duration::from_secs(30);
/// The most rounds of one exchange (each moves up to a batch and some files both ways).
const MAX_CYCLES: usize = 10_000;
/// The largest JPEG hashed before it is sent (the app writes metadata into none larger).
const MAX_REWRITTEN: u64 = 512 << 20;
/// How long a file that failed to come is named as the device's error unless it comes whole: a little longer than it isn't
/// asked for again, so the next try has its answer first.
const FAILED_SHOWN: Duration = super::catalog::ASK_AGAIN.saturating_add(Duration::from_secs(60));
/// How many interruptions in a row after the hellos, with nothing moved, make an error of it.
const STALLS: u8 = 3;
/// How many tries in a row may go unheard (no hellos) before the device is taken to be away: no longer paused. More
/// than [`STALLS`]: an app in the background (a phone in a pocket) is simply not listening. It is no error, unless no
/// connection can be made to a device that still shows as online then ([`super::shown_links`]).
const AWAY: u8 = 10;

/// How long the other device is left without a word while a file is read through before it is sent. (A device gives up
/// on an answer after 10 or 30 seconds, by which side of the connection it is on.)
#[derive(Clone, Copy)]
struct Patience {
    /// How often one that understands it is told to wait.
    tell: Duration,
    /// How long an older one, which can't be told, is kept waiting: then the file is "not here" for now.
    silent: Duration,
}

const PATIENCE: Patience = Patience { tell: Duration::from_secs(2), silent: Duration::from_secs(5) };

/// Puts a new exchange with `device` in charge of it, and returns its number.
fn take_charge(hub: &Hub, running: &mut HashMap<String, u64>, device: &str) -> u64 {
    let n = hub.exchanges.fetch_add(1, Ordering::Relaxed);
    running.insert(device.to_string(), n);
    lock(&hub.links).entry(device.to_string()).or_default().running = true;
    n
}

/// This device is about to start an exchange with `device` ([`start`]): its number, or none if one goes on already.
/// `known`: see [`super::Link`].
pub(super) fn starts(hub: &Hub, device: &str, known: bool) -> Option<u64> {
    let mut running = lock(&hub.running);
    if running.contains_key(device) {
        return None;
    }
    let n = take_charge(hub, &mut running, device);
    lock(&hub.links).entry(device.to_string()).or_default().known = known;
    Some(n)
}

/// The exchange `n` that was to start got no thread.
pub(super) fn not_started(hub: &Hub, device: &str, n: u64) {
    let mut running = lock(&hub.running);
    if running.get(device) == Some(&n) {
        running.remove(device);
        lock(&hub.links).entry(device.to_string()).or_default().running = false;
    }
}

/// Whether the exchange of `moved` is in charge of `device`. One started here that is past the hellos (`met`) takes charge
/// when no other goes on: the device's own began while this one was connecting, and is over.
fn in_charge(hub: &Hub, running: &mut HashMap<String, u64>, device: &str, moved: &Moved, met: bool) -> bool {
    match running.get(device) {
        Some(n) => *n == moved.exchange,
        None if moved.started && met => {
            running.insert(device.to_string(), moved.exchange);
            lock(&hub.links).entry(device.to_string()).or_default().running = true;
            true
        }
        None => false,
    }
}

/// What an exchange moved.
#[derive(Default)]
struct Moved {
    /// The exchange's number ([`Hub`]'s `running`).
    exchange: u64,
    /// This device started it.
    started: bool,
    sent: usize,
    received: usize,
    files: usize,
    /// Files sent to the other device.
    served: usize,
    /// A file got further without coming to its end.
    partly: bool,
    /// Both hellos were said and the two are in the same sync.
    met: bool,
}

impl Moved {
    fn by(exchange: u64, started: bool) -> Moved {
        Moved { exchange, started, ..Default::default() }
    }

    /// Whether there is anything for the status to say.
    fn counted(&self) -> bool {
        self.sent + self.received + self.files > 0
    }

    /// Whether the exchange got anywhere at all.
    fn anything(&self) -> bool {
        self.counted() || self.served > 0 || self.partly
    }

    /// Shows the counts so far as those of `device`, once there are any and while this exchange is in charge of it.
    fn publish(&self, hub: &Hub, device: &str) {
        let mut running = lock(&hub.running);
        if in_charge(hub, &mut running, device, self, self.met) {
            self.show(lock(&hub.links).entry(device.to_string()).or_default());
        }
    }

    fn show(&self, l: &mut super::Link) {
        if self.counted() {
            (l.sent, l.received, l.files) = (self.sent, self.received, self.files);
        }
    }
}

/// Why an exchange ended early.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Ended {
    /// Both devices started at once: one of the two exchanges goes on.
    Busy,
    /// The session didn't answer in time, or the connection dropped.
    Interrupted(String),
    /// The same before both hellos: the other device wasn't there to talk to.
    Unheard(String),
    /// No connection could be made at all.
    Unreached(String),
    /// Anything else (before both hellos, everything).
    Failed(String),
}

impl Ended {
    /// What the channel says: only the connection failing is an interruption.
    fn channel(e: lcc_peer::Error) -> Ended {
        match e {
            lcc_peer::Error::Io(why) => Ended::Interrupted(why),
            e => Ended::Failed(e.to_string()),
        }
    }

    /// The other device's goodbye in the middle of an exchange.
    fn bye(reason: String) -> Ended {
        if reason == BUSY { Ended::Busy } else { Ended::Failed(reason.chars().take(300).collect()) }
    }

    fn before_hellos(self) -> Ended {
        match self {
            Ended::Interrupted(why) => Ended::Unheard(why),
            other => other,
        }
    }
}

impl std::fmt::Display for Ended {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Ended::Busy => f.write_str(BUSY),
            Ended::Interrupted(why) | Ended::Unheard(why) | Ended::Unreached(why) | Ended::Failed(why) => f.write_str(why),
        }
    }
}

impl From<String> for Ended {
    fn from(why: String) -> Ended {
        Ended::Failed(why)
    }
}

impl From<&str> for Ended {
    fn from(why: &str) -> Ended {
        Ended::Failed(why.to_string())
    }
}

fn ask<T>(hub: &Hub, make: impl FnOnce(Sender<T>) -> Job) -> Result<T, Ended> {
    let (tx, rx) = channel();
    hub.ask(make(tx));
    rx.recv_timeout(ANSWER_WITHIN).map_err(|_| Ended::Interrupted("the app was busy; sync carries on at the next exchange".into()))
}

fn send(ch: &mut Channel, m: &Msg) -> Result<(), Ended> {
    ch.send_json(m).map_err(Ended::channel)
}

fn recv(ch: &mut Channel) -> Result<Msg, Ended> {
    ch.recv_json::<Msg>().map_err(Ended::channel)
}

fn refusal(r: &Refusal, name: &str) -> String {
    match r {
        Refusal::Protocol => format!("{name} runs a version of the app that syncs differently: update the app on both devices"),
        Refusal::Version(v) => {
            format!(
                "{name} runs version {v} and this device {}: update both to the same release ({}) to sync",
                lcc_catalog::APP_VERSION,
                lcc_sync::proto::release_line(lcc_catalog::APP_VERSION)
            )
        }
        Refusal::Clock(min) => format!("the clocks of this device and {name} differ by {min} minutes: set both to the right time"),
    }
}

/// Records how an exchange ended, and frees the device for the next one. All under the lock a new exchange takes the
/// device by, so none begins halfway.
fn finish(hub: &Hub, device: &str, moved: &Moved, out: Result<(), Ended>) {
    let mut running = lock(&hub.running);
    // (another is in charge, both devices having started at once or this one's connection having dropped: the device
    // stays busy with that one, which says how it goes)
    if !in_charge(hub, &mut running, device, moved, moved.met) {
        return;
    }
    if !moved.started {
        // (not put back if Sync Now or a return to the app cleared it meanwhile)
        if let Some(t) = lock(&hub.heard).get_mut(device) {
            *t = Instant::now();
        }
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    // (also what an earlier exchange got: such a file isn't asked for again for a while, and is still not here)
    let failed = hub.failed_from(device, FAILED_SHOWN);
    {
        let mut links = lock(&hub.links);
        let l = links.entry(device.to_string()).or_default();
        moved.show(l);
        l.running = false;
        match out {
            Ok(()) => {
                // (a hello that found nothing to exchange is no sync)
                l.last = if moved.met { now } else { 0 };
                l.note = failed.is_some();
                (l.error, l.interrupted, l.stalls) = (failed, false, 0);
                (l.unheard, l.away) = (0, false);
            }
            // (both devices started at once: one of the two exchanges goes on)
            Err(Ended::Busy) => {}
            // (no error: it carries on by itself, unless it keeps getting nowhere)
            Err(Ended::Interrupted(why)) => {
                l.stalls = if moved.anything() { 0 } else { l.stalls.saturating_add(1) };
                l.interrupted = l.stalls < STALLS;
                l.error = (!l.interrupted).then_some(why);
                l.note = false;
                (l.unheard, l.away) = (0, false);
            }
            // (a device that was syncing and isn't listening now is paused, then away: neither is an error. One that
            // never took anything, or had an error already, says why. A note of files that didn't come is no such
            // error: the next exchange says it again. The count of interruptions is left as it is.)
            Err(end @ (Ended::Unheard(_) | Ended::Unreached(_))) => {
                let why = end.to_string();
                if (l.error.is_none() || l.note) && (l.interrupted || l.away || l.known || l.last > 0) {
                    l.unheard = l.unheard.saturating_add(1);
                    l.away = l.unheard >= AWAY;
                    l.interrupted = !l.away;
                    (l.error, l.note) = (None, false);
                    l.unreached = matches!(end, Ended::Unreached(_)).then_some(why);
                } else {
                    (l.error, l.note, l.interrupted) = (Some(why), false, false);
                }
            }
            Err(Ended::Failed(e)) => {
                (l.error, l.interrupted, l.stalls) = (Some(e), false, 0);
                l.note = false;
                (l.unheard, l.away) = (0, false);
            }
        }
    }
    running.remove(device);
}

/// Both sides have said hello, in the same group: what stopped the last exchange is over. (Not when an exchange
/// starts, so a device that can't be reached doesn't flicker.) One that is not in charge has no say ([`in_charge`]).
fn under_way(hub: &Hub, device: &str, moved: &Moved) {
    let mut running = lock(&hub.running);
    if !in_charge(hub, &mut running, device, moved, true) {
        return;
    }
    let failed = hub.failed_from(device, FAILED_SHOWN);
    let mut links = lock(&hub.links);
    let l = links.entry(device.to_string()).or_default();
    l.note = failed.is_some();
    (l.error, l.interrupted) = (failed, false);
    (l.unheard, l.away) = (0, false);
}

const BUSY: &str = "busy";
const CANCELLED: &str = "syncing photos was cancelled";

/// Both hellos. `Ok(false)`: nothing to exchange (other groups, or none).
fn hello(hub: &Hub, peer: &lcc_peer::Peer, ch: &mut Channel, theirs: Option<Hello>, moved: &Moved) -> Result<bool, Ended> {
    let same = greet(hub, peer, ch, theirs).map_err(Ended::before_hellos)?;
    if same {
        under_way(hub, &peer.device_id, moved);
    }
    Ok(same)
}

fn greet(hub: &Hub, peer: &lcc_peer::Peer, ch: &mut Channel, theirs: Option<Hello>) -> Result<bool, Ended> {
    // (this app being too busy to say hello is nothing the person has to see to)
    let mine = ask(hub, |reply| Job::Hello { peer: peer.device_id.clone(), reply }).map_err(|_| Ended::Busy)?;
    send(ch, &Msg::Hello(mine.clone()))?;
    let theirs = match theirs {
        Some(h) => h,
        None => match recv(ch)? {
            Msg::Hello(h) => h,
            Msg::Bye { reason } => return Err(Ended::bye(reason)),
            _ => return Err("the other device answered out of turn".into()),
        },
    };
    if let Err(r) = proto::check(&mine, &theirs) {
        return Err(refusal(&r, &peer.name).into());
    }
    let same = mine.group.is_some() && mine.group == theirs.group;
    hub.ask(Job::Their { peer: peer.clone(), hello: Box::new(theirs) });
    Ok(same)
}

/// The device that starts: connects and leads the rounds, as the exchange `n` ([`starts`]).
pub(super) fn start(svc: &lcc_peer::Service, hub: &Arc<Hub>, peer: lcc_peer::Peer, n: u64) {
    let mut moved = Moved::by(n, true);
    let out = match svc.connect(&peer.device_id) {
        Ok(mut ch) => lead(hub, &peer, &mut ch, &mut moved),
        Err(e @ (lcc_peer::Error::Io(_) | lcc_peer::Error::Unreachable)) => Err(Ended::Unreached(e.to_string())),
        Err(e) => Err(Ended::Failed(e.to_string())),
    };
    finish(hub, &peer.device_id, &moved, out);
}

fn lead(hub: &Hub, peer: &lcc_peer::Peer, ch: &mut Channel, moved: &mut Moved) -> Result<(), Ended> {
    if !hello(hub, peer, ch, None, moved)? {
        let _ = send(ch, &Msg::Bye { reason: String::new() });
        return Ok(());
    }
    moved.met = true;
    // what of theirs was taken and not yet confirmed to them
    let mut ack: Option<u64> = None;
    let mut acked: Option<u64> = None;
    let mut refused: Option<Option<String>> = None;
    let mut untaken = false;
    for _ in 0..MAX_CYCLES {
        let mut busy = false;
        let mut any = false;
        // records, until neither side has more
        loop {
            let (mut batch, out): (Batch, Outgoing) = ask(hub, |reply| Job::Prepare { peer: peer.device_id.clone(), reply })?;
            batch.ack = ack.take();
            let (sent, more) = (batch.items.len(), batch.more);
            let upto = batch.upto;
            send(ch, &Msg::Batch(batch))?;
            let reply = match recv(ch)? {
                Msg::Batch(b) => b,
                Msg::Bye { reason } => return Err(Ended::bye(reason)),
                _ => return Err("the other device answered out of turn".into()),
            };
            if reply.ack == Some(upto) {
                hub.ask(Job::Confirm { peer: peer.device_id.clone(), out });
                moved.sent += sent;
            } else if sent > 0 {
                // the other side couldn't take it now (a photo is being edited there): later
                busy = true;
                untaken = true;
            }
            let (got, their_more, their_upto) = (reply.items.len(), reply.more, reply.upto);
            match ask(hub, |r| Job::Apply { peer: peer.clone(), batch: Box::new(reply), reply: r })? {
                Ok(()) => {
                    moved.received += got;
                    // (items queued to send again keep the same `upto` round after round: each still needs its ack,
                    // or the other side never confirms it and sends it again)
                    if got > 0 || acked != Some(their_upto) {
                        ack = Some(their_upto);
                        acked = Some(their_upto);
                    }
                }
                Err(why) => {
                    busy = true;
                    refused = Some(why);
                }
            }
            moved.publish(hub, &peer.device_id);
            any |= sent + got > 0;
            if busy || (sent == 0 && !more && got == 0 && !their_more && ack.is_none()) {
                break;
            }
        }
        // files: mine (not after a batch this device couldn't take), then theirs
        let mine = match refused {
            Some(_) => 0,
            None => {
                let wants: Vec<Want> = ask(hub, |reply| Job::Wants { peer: peer.device_id.clone(), reply })?;
                fetch(hub, peer, ch, wants, moved)?
            }
        };
        send(ch, &Msg::Turn)?;
        let theirs = serve_until_turn(hub, peer, ch, moved)?;
        if busy || (!any && mine + theirs == 0) {
            break;
        }
    }
    let _ = send(ch, &Msg::Bye { reason: String::new() });
    ended(refused, untaken)
}

/// How an exchange that ran to its end counts: not as a sync if a batch wasn't taken. Why, if this device can't write;
/// one that only has to wait says nothing (as [`BUSY`]).
fn ended(refused: Option<Option<String>>, untaken: bool) -> Result<(), Ended> {
    match refused {
        Some(why) => Err(why.map_or(Ended::Busy, Ended::Failed)),
        None if untaken => Err(Ended::Busy),
        None => Ok(()),
    }
}

/// An exchange `device` started is about to be answered: its number. None if this device goes on with its own instead.
fn answers(hub: &Hub, device: &str) -> Option<u64> {
    let mut running = lock(&hub.running);
    if running.contains_key(device) && hub.me.as_str() < device {
        return None;
    }
    let n = take_charge(hub, &mut running, device);
    lock(&hub.heard).insert(device.to_string(), Instant::now());
    Some(n)
}

/// The device that was called: answers until the other says goodbye.
pub(super) fn answer(hub: &Arc<Hub>, peer: lcc_peer::Peer, mut ch: Channel) {
    // the other device started while this one was starting with it: its exchange is turned away
    // by the device with the lower id, so exactly one goes on
    let first = match recv(&mut ch) {
        Ok(Msg::Hello(h)) => h,
        _ => return,
    };
    let Some(n) = answers(hub, &peer.device_id) else {
        let _ = send(&mut ch, &Msg::Bye { reason: BUSY.into() });
        return;
    };
    let mut moved = Moved::by(n, false);
    let out = follow(hub, &peer, &mut ch, first, &mut moved);
    finish(hub, &peer.device_id, &moved, out);
}

fn follow(hub: &Hub, peer: &lcc_peer::Peer, ch: &mut Channel, first: Hello, moved: &mut Moved) -> Result<(), Ended> {
    let same = hello(hub, peer, ch, Some(first), moved)?;
    moved.met = same;
    let mut last: Option<(Outgoing, usize)> = None;
    let mut refused: Option<Option<String>> = None;
    let mut untaken = false;
    for _ in 0..MAX_CYCLES.saturating_mul(64) {
        match recv(ch) {
            Ok(Msg::Batch(b)) if same => {
                if let Some((out, n)) = last.take() {
                    if b.ack == Some(out.upto) {
                        hub.ask(Job::Confirm { peer: peer.device_id.clone(), out });
                        moved.sent += n;
                    } else {
                        untaken |= n > 0;
                    }
                }
                let (got, upto) = (b.items.len(), b.upto);
                let taken = match ask(hub, |reply| Job::Apply { peer: peer.clone(), batch: Box::new(b), reply })? {
                    Ok(()) => {
                        moved.received += got;
                        true
                    }
                    Err(why) => {
                        refused = Some(why);
                        false
                    }
                };
                moved.publish(hub, &peer.device_id);
                let (mut batch, out): (Batch, Outgoing) = ask(hub, |reply| Job::Prepare { peer: peer.device_id.clone(), reply })?;
                batch.ack = taken.then_some(upto);
                let n = batch.items.len();
                send(ch, &Msg::Batch(batch))?;
                last = Some((out, n));
            }
            Ok(Msg::Gets { wants }) if same => serve(hub, peer, ch, wants, moved)?,
            Ok(Msg::Turn) if same => {
                if refused.is_none() {
                    let wants: Vec<Want> = ask(hub, |reply| Job::Wants { peer: peer.device_id.clone(), reply })?;
                    fetch(hub, peer, ch, wants, moved)?;
                }
                send(ch, &Msg::Turn)?;
            }
            Ok(Msg::Bye { .. }) => break,
            Ok(_) => return Err("the other device spoke out of turn".into()),
            // the network dropped, or the other side hung up without a goodbye
            Err(e @ Ended::Interrupted(_)) if same => return Err(e),
            Err(_) if moved.counted() || !same => break,
            Err(e) => return Err(e),
        }
    }
    untaken |= last.is_some_and(|(_, n)| n > 0);
    ended(refused, untaken)
}

/// Answers the other side's requests for files until it hands the turn back. Says how many went.
fn serve_until_turn(hub: &Hub, peer: &lcc_peer::Peer, ch: &mut Channel, moved: &mut Moved) -> Result<usize, Ended> {
    let mut n = 0;
    for _ in 0..MAX_CYCLES {
        match recv(ch)? {
            Msg::Gets { wants } => {
                n += wants.len();
                serve(hub, peer, ch, wants, moved)?;
            }
            Msg::Turn => return Ok(n),
            Msg::Bye { reason } => return Err(Ended::bye(reason)),
            _ => return Err("the other device spoke out of turn".into()),
        }
    }
    Ok(n)
}

fn part_of(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".part");
    dest.with_file_name(name)
}

/// The `.part` file a file is received into. It is tried before the file is asked for, so what can't be written here
/// is not sent for nothing, and opened again only when the file's turn to be received comes: however many are asked
/// for ahead, no more than one is open.
struct Part {
    path: PathBuf,
    /// How much of the file an earlier exchange left.
    had: u64,
    /// Whether the file itself was in its place already when it was asked for.
    was_there: bool,
}

impl Part {
    fn open(dest: &Path) -> std::io::Result<Part> {
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let path = part_of(dest);
        let had = match OpenOptions::new().create_new(true).write(true).open(&path) {
            // (nothing was there: the try leaves nothing behind)
            Ok(file) => {
                drop(file);
                let _ = std::fs::remove_file(&path);
                0
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => OpenOptions::new().write(true).open(&path)?.metadata()?.len(),
            Err(e) => return Err(e),
        };
        Ok(Part { path, had, was_there: dest.exists() })
    }
}

/// What a file's bytes are: their SHA-1 (hex), and their content hash as the catalogue has it.
struct Hashes {
    sha1: String,
    content: String,
}

impl Hashes {
    /// Reads `r` to its end. `go_on` is asked after every [`CHUNK`]: `None` once it says no.
    fn of(mut r: impl Read, mut go_on: impl FnMut() -> bool) -> std::io::Result<Option<Hashes>> {
        let (mut sha1, mut content) = (lcc_hash::Sha1::new(), lcc_preview::Hasher128::new());
        let mut buf = vec![0u8; CHUNK];
        loop {
            let n = r.read(&mut buf)?;
            if n == 0 {
                return Ok(Some(Hashes { sha1: sha1.finish().to_hex(), content: content.finish().to_string() }));
            }
            let bytes = buf.get(..n).unwrap_or(&[]);
            sha1.update(bytes);
            content.update(bytes);
            if !go_on() {
                return Ok(None);
            }
        }
    }

    /// Whether the bytes are the original photo `key` names (its SHA-1, or, for one not hashed by SHA-1 yet, its
    /// content hash).
    fn names(&self, key: &str) -> bool {
        match record::sha1_of_key(key) {
            Some(sha1) => self.sha1 == sha1,
            None => self.content == key,
        }
    }
}

/// An original about to be sent, against the key it is asked for by.
enum Original {
    /// The file the key names, or one the app writes no metadata into (the device that asked checks it).
    Named,
    /// No longer the file the key names, but the one the catalogue describes: its SHA-1 as it is now.
    Rewritten(String),
    /// Neither: something else changed it, or it is damaged.
    Changed,
    /// Not known: `go_on` ended the reading.
    Stopped,
}

/// Looks at the original in `f` (`size` bytes), which the catalogue describes by the content hash `content`. Only a
/// JPEG is read whole here, for as long as `go_on` says. Leaves the file at any position.
fn look(f: &mut File, size: u64, key: &str, content: Option<&str>, go_on: impl FnMut() -> bool) -> std::io::Result<Original> {
    let mut head = [0u8; 2];
    if size < head.len() as u64 || size > MAX_REWRITTEN {
        return Ok(Original::Named);
    }
    f.read_exact(&mut head)?;
    if head != [0xFF, 0xD8] {
        return Ok(Original::Named);
    }
    f.seek(SeekFrom::Start(0))?;
    let Some(now) = Hashes::of(f.take(size), go_on)? else { return Ok(Original::Stopped) };
    Ok(if now.names(key) {
        Original::Named
    } else if content == Some(now.content.as_str()) {
        Original::Rewritten(now.sha1)
    } else {
        Original::Changed
    })
}

/// Thumbnails asked for and not yet come, at most: what a photo opened meanwhile waits behind.
const AHEAD: usize = 128;
/// After this long no more is asked for, and the turn ends with what is on its way: the other device's files, and what
/// was edited or opened meanwhile, have their turn.
const TURN: Duration = Duration::from_secs(3);

/// How many of `wants` (from the front) to ask for in one `Gets`: up to [`MAX_GETS`] thumbnails, three previews, one
/// original. The other side sends everything a `Gets` names, so a list asked for whole can't be cut short.
fn chunk_len(wants: &[Want]) -> usize {
    const ROOM: usize = MAX_GETS;
    let (mut n, mut weight) = (0, 0);
    for w in wants {
        let cost = match w.depth {
            Depth::Thumb | Depth::None => 1,
            Depth::Preview => ROOM / 3,
            Depth::Full => ROOM,
        };
        if n > 0 && weight + cost > ROOM {
            break;
        }
        weight += cost;
        n += 1;
    }
    n.max(1).min(wants.len())
}

/// A file asked for and not yet come.
struct Asked {
    want: Want,
    part: Part,
    get: Get,
}

/// Asks `peer` for files and takes them in ([`fetch_for`], a turn of [`TURN`]). Says how many arrived whole.
fn fetch(hub: &Hub, peer: &lcc_peer::Peer, ch: &mut Channel, wants: Vec<Want>, moved: &mut Moved) -> Result<usize, Ended> {
    fetch_for(hub, peer, ch, wants, moved, TURN)
}

/// Asks `peer` for files and takes them in, a few at a time ([`chunk_len`]). Thumbnails are asked for ahead (up to
/// [`AHEAD`]), so the next are on their way while these come: a device that answers its messages in turn needs to know
/// nothing of it. Larger files are asked for only once nothing else is on its way. When a photo was opened since the
/// list was made ([`Hub::replan`]), the rest is planned again before more is asked for, so the photo on screen comes
/// next. After `turn` nothing more is asked for; what is on its way still comes. A file that can't be written here, or
/// arrives damaged, is left out ([`leave_out`]) and the rest go on. Says how many arrived whole.
fn fetch_for(hub: &Hub, peer: &lcc_peer::Peer, ch: &mut Channel, mut wants: Vec<Want>, moved: &mut Moved, turn: Duration) -> Result<usize, Ended> {
    if wants.is_empty() {
        return Ok(0);
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let task = hub.activity.start("sync", "Syncing photos with {peer}", Cancel::Flag(cancel.clone()));
    task.name("peer", &peer.name);
    let mut total = wants.len();
    task.progress(0, total as u64);
    let started = Instant::now();
    let (mut done, mut asked) = (0usize, 0usize);
    let mut coming: VecDeque<Asked> = VecDeque::new();
    // whether anything was asked for yet, whether no more is to be, and how many files in a row were still being made
    let (mut sent, mut stop, mut making) = (false, false, 0usize);
    // why the last request couldn't be sent: what is on its way is still taken in
    let mut unsent: Option<Ended> = None;
    loop {
        while !stop && !wants.is_empty() {
            if sent && started.elapsed() >= turn {
                break;
            }
            if sent && hub.replan.swap(false, Ordering::SeqCst) {
                // (the files that came are known to the session before it plans: jobs are answered in order)
                wants = ask(hub, |reply| Job::Wants { peer: peer.device_id.clone(), reply })?;
                wants.retain(|w| !coming.iter().any(|a| a.want.key == w.key));
                total = asked + coming.len() + wants.len();
                if wants.is_empty() {
                    break;
                }
            }
            let n = chunk_len(&wants);
            let thumbs = wants.iter().take(n).chain(coming.iter().map(|a| &a.want)).all(|w| w.depth == Depth::Thumb);
            if !coming.is_empty() && !(thumbs && coming.len() + n <= AHEAD) {
                break;
            }
            let mut gets: Vec<Get> = Vec::with_capacity(n);
            for w in wants.drain(..n) {
                // (held while the part is tried, so none is taken away under another exchange that receives into it)
                let moving = lock(&hub.moving);
                if moving.contains(&w.key) {
                    // another exchange is receiving it: not asked for too, and still wanted next turn if it fails
                    drop(moving);
                    asked += 1;
                    task.progress(asked as u64, total as u64);
                    continue;
                }
                let part = Part::open(&w.dest);
                drop(moving);
                match part {
                    Ok(part) => {
                        let get = Get { key: w.key.clone(), depth: w.depth, offset: part.had, restated: w.depth == Depth::Full };
                        gets.push(get.clone());
                        coming.push_back(Asked { want: w, part, get });
                    }
                    Err(e) if lcc_catalog::is_drive_full(e.kind()) => return Err(unwritten(&w.dest, &e).into()),
                    Err(e) => {
                        leave_out(hub, peer, &w, Fault::Unwritten(e.to_string()), true);
                        asked += 1;
                        task.progress(asked as u64, total as u64);
                    }
                }
            }
            if !gets.is_empty() {
                sent = true;
                unsent = send(ch, &Msg::Gets { wants: gets }).err();
                stop = unsent.is_some();
            }
        }
        let Some(Asked { want: w, part, get: g }) = coming.pop_front() else { break };
        let msg = loop {
            match recv(ch)? {
                Msg::Wait if g.restated => {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(CANCELLED.into());
                    }
                }
                m => break m,
            }
        };
        asked += 1;
        // a whole request's worth of files the other device is still making: no more this turn, rather than name all
        // there is to it, again and again
        making = if matches!(msg, Msg::NotHere { later: true, .. }) { making + 1 } else { 0 };
        stop |= making >= MAX_GETS;
        let (size, offset, stated) = match msg {
            Msg::NotHere { later, .. } => {
                if !later {
                    hub.ask(Job::Missing { peer: peer.device_id.clone(), key: w.key.clone(), lacks: Some(w.depth) });
                }
                task.progress(asked as u64, total as u64);
                continue;
            }
            Msg::Blob { key, depth, size, offset, sha1 }
                if key == w.key && depth == w.depth && size <= max_blob(w.depth) && offset <= size && (offset == 0 || offset == g.offset) =>
            {
                // (one that is no SHA-1 states nothing: the file is checked against its key. So is the original of a
                // photo known by its content hash: that goes with the bytes, and with others it would be another photo)
                let by_name = g.restated && record::sha1_of_key(&w.key).is_some();
                (size, offset, sha1.filter(|_| by_name).and_then(|h| lcc_hash::Sha1Digest::parse(&h)).map(|d| d.to_hex()))
            }
            Msg::Bye { reason } => return Err(Ended::bye(reason)),
            _ => return Err("the other device sent something that wasn't asked for".into()),
        };
        // one exchange at a time receives a photo's file: another's is read away
        let ours = lock(&hub.moving).insert(w.key.clone());
        let came = if ours {
            let came = receive(ch, &w, part, size, offset, stated.as_deref(), &cancel);
            lock(&hub.moving).remove(&w.key);
            came
        } else {
            read_away(ch, size - offset, &cancel, Came::Elsewhere)
        };
        match came? {
            // (that exchange says how it went)
            Came::Elsewhere => {}
            Came::Whole(original) => {
                hub.came_whole(&w.key);
                hub.ask(Job::Got { key: w.key.clone(), depth: w.depth, original });
                done += 1;
                moved.files += 1;
                moved.publish(hub, &peer.device_id);
            }
            // carried on from what an earlier exchange left, of a file that has changed since perhaps: that is gone
            // now, and the file is asked for from its start next. One sent whole isn't asked for again for a while,
            // or it would come damaged at every exchange.
            Came::Damaged => leave_out(hub, peer, &w, Fault::Damaged, offset == 0),
            Came::Unwritten(why) => leave_out(hub, peer, &w, Fault::Unwritten(why), true),
            Came::BrokenOff { why, further } => {
                // (one that got further is carried on with next: only the connection failed)
                if further {
                    hub.got_further(&peer.device_id, &w.key);
                    moved.partly = true;
                } else if matches!(why, Ended::Interrupted(_)) && !hub.broke_again(&peer.device_id, &w.key) {
                    // (it steps aside like any other, but is not named: the connection may be all that failed)
                    log::info!("sync: `{}` ({}) from {} was broken off ({why})", name_of(&w.dest), w.key, peer.name);
                    hub.ask(Job::Missing { peer: peer.device_id.clone(), key: w.key.clone(), lacks: None });
                } else {
                    leave_out(hub, peer, &w, Fault::BrokenOff(why.to_string()), true);
                }
                return Err(why);
            }
        }
        task.progress(asked as u64, total as u64);
    }
    unsent.map_or(Ok(done), Err)
}

fn name_of(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
}

fn unwritten(dest: &Path, e: &std::io::Error) -> String {
    format!("couldn't write `{}`: {e}", name_of(dest))
}

/// The file `w` didn't come from `peer`: it is named as the device's error, and with `later` not asked for again for a
/// while, so that the files after it have their turn.
fn leave_out(hub: &Hub, peer: &lcc_peer::Peer, w: &Want, why: Fault, later: bool) {
    let name = name_of(&w.dest);
    log::warn!("sync: `{name}` ({}) from {} {why}", w.key, peer.name);
    if later {
        hub.ask(Job::Missing { peer: peer.device_id.clone(), key: w.key.clone(), lacks: None });
    }
    hub.came_not(&peer.device_id, &w.key, name, why);
}

/// The upright size of the picture in the file at `path`, when its headers can be read.
fn upright_size(path: &Path) -> Option<(u32, u32)> {
    let bytes = lcc_readcap::read(path, MAX_REWRITTEN).ok()?;
    let h = lcc_codecs::read_header(&bytes).ok()?;
    let turned = lcc_geom::Orientation::from_exif(h.orientation).swaps_axes();
    Some(if turned { (h.height, h.width) } else { (h.width, h.height) })
}

/// How a file came.
enum Came {
    /// Checked, and in its place (an original: what its bytes are).
    Whole(Option<Arrived>),
    /// Not the file that was asked for: thrown away.
    Damaged,
    /// Another exchange received it, or is at it: what was sent was read and dropped.
    Elsewhere,
    /// It came, but could not be put in its place, and why.
    Unwritten(String),
    /// It did not come to its end, and the exchange can't go on. What came of it stays for the next one; `further`: that
    /// is more than there was.
    BrokenOff { why: Ended, further: bool },
}

/// Reads one file's frames into its `.part` file, checks it (an original against the SHA-1 `stated` for it, else
/// against its key) and puts it in place. An error (the drive is full, or it was cancelled) ends the exchange.
fn receive(ch: &mut Channel, w: &Want, part: Part, size: u64, offset: u64, stated: Option<&str>, cancel: &AtomicBool) -> Result<Came, Ended> {
    let full = |e: &std::io::Error| lcc_catalog::is_drive_full(e.kind());
    let mut at = offset;
    let broken = |why: Ended, at: u64| {
        remove_empty(&part.path);
        Ok(Came::BrokenOff { why, further: at > offset })
    };
    // (a full drive ends the exchange; an empty file left there would never be asked for or taken away)
    let no_room = |e: &std::io::Error| {
        remove_empty(&part.path);
        Err(unwritten(&w.dest, e).into())
    };
    // (put in place by another exchange since it was asked for: that file is not touched)
    if !part.was_there && w.dest.exists() {
        return read_away(ch, size - offset, cancel, Came::Elsewhere);
    }
    let opened = OpenOptions::new().create(true).write(true).truncate(false).open(&part.path);
    let mut f = match opened {
        Ok(f) => f,
        Err(e) if full(&e) => return Err(unwritten(&w.dest, &e).into()),
        Err(e) => return read_away(ch, size - offset, cancel, Came::Unwritten(e.to_string())),
    };
    // (what was to be carried on is gone: another exchange finished it)
    if f.metadata().is_ok_and(|m| m.len() < offset) {
        drop(f);
        remove_empty(&part.path);
        return read_away(ch, size - offset, cancel, Came::Elsewhere);
    }
    match f.set_len(offset).and_then(|()| f.seek(SeekFrom::Start(offset))) {
        Ok(_) => {}
        Err(e) if full(&e) => return no_room(&e),
        Err(e) => return broken(unwritten(&w.dest, &e).into(), at),
    }
    while at < size {
        if cancel.load(Ordering::Relaxed) {
            // (what arrived stays, and the next exchange carries on from there)
            remove_empty(&part.path);
            return Err(CANCELLED.into());
        }
        let frame = match ch.recv_frame() {
            Ok(lcc_peer::Frame::Bytes(b)) => b,
            Ok(lcc_peer::Frame::Json(_)) => return broken("the other device broke off a file".into(), at),
            Err(e) => return broken(Ended::channel(e), at),
        };
        if frame.is_empty() || frame.len() > CHUNK || frame.len() as u64 > size - at {
            return broken("the other device sent a file that doesn't match its size".into(), at);
        }
        match f.write_all(&frame) {
            Ok(()) => at += frame.len() as u64,
            Err(e) if full(&e) => return no_room(&e),
            Err(e) => return broken(unwritten(&w.dest, &e).into(), at),
        }
    }
    let synced = lcc_sysmem::sync_file(&f, false);
    drop(f);
    let placed = synced.and_then(|()| {
        let (good, original) = match w.depth {
            Depth::Full => {
                // (never stopped, so always there)
                let is = Hashes::of(File::open(&part.path)?, || true)?.ok_or_else(|| std::io::Error::other("it was not read"))?;
                let good = stated.map_or_else(|| is.names(&w.key), |sha1| is.sha1 == sha1);
                // (another program may have saved it in another size than the record tells of)
                let pixels = if good && stated.is_some() { upright_size(&part.path) } else { None };
                (good, Some(Arrived { content: is.content, size, pixels }))
            }
            Depth::Thumb | Depth::Preview => (crate::smart::is_valid(&part.path), None),
            Depth::None => (false, None),
        };
        if good {
            std::fs::rename(&part.path, &w.dest)?;
            return Ok(Came::Whole(original));
        }
        let _ = std::fs::remove_file(&part.path);
        Ok(Came::Damaged)
    });
    match placed {
        Ok(came) => Ok(came),
        Err(e) if full(&e) => Err(unwritten(&w.dest, &e).into()),
        Err(e) => {
            // (a whole file is nothing to carry on from: the next try starts over)
            let _ = std::fs::remove_file(&part.path);
            Ok(Came::Unwritten(e.to_string()))
        }
    }
}

/// Takes the `.part` file at `path` away if it holds nothing.
fn remove_empty(path: &Path) {
    if std::fs::metadata(path).is_ok_and(|m| m.len() == 0) {
        let _ = std::fs::remove_file(path);
    }
}

/// Reads the `left` bytes of a file that isn't written here off the connection, and says `then`.
fn read_away(ch: &mut Channel, mut left: u64, cancel: &AtomicBool, then: Came) -> Result<Came, Ended> {
    let broken = |why: Ended| Ok(Came::BrokenOff { why, further: false });
    while left > 0 {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        match ch.recv_frame() {
            Ok(lcc_peer::Frame::Bytes(b)) if !b.is_empty() && b.len() <= CHUNK && b.len() as u64 <= left => left -= b.len() as u64,
            Ok(_) => return broken("the other device sent a file that doesn't match its size".into()),
            Err(e) => return broken(Ended::channel(e)),
        }
    }
    Ok(then)
}

/// Sends the files `peer` asked for (those it may have and that are here), in order.
fn serve(hub: &Hub, peer: &lcc_peer::Peer, ch: &mut Channel, wants: Vec<Get>, moved: &mut Moved) -> Result<(), Ended> {
    serve_with(hub, peer, ch, wants, PATIENCE, moved)
}

fn serve_with(hub: &Hub, peer: &lcc_peer::Peer, ch: &mut Channel, wants: Vec<Get>, patience: Patience, moved: &mut Moved) -> Result<(), Ended> {
    if wants.len() > MAX_GETS {
        return Err("the other device asked for too much at once".into());
    }
    let asked: Vec<(String, Depth)> = wants.iter().map(|g| (g.key.clone(), g.depth)).collect();
    let found = ask(hub, |reply| Job::Locate { peer: peer.device_id.clone(), wants: asked, reply })?;
    for (i, g) in wants.iter().enumerate() {
        let not_here = |later: bool| Msg::NotHere { key: g.key.clone(), depth: g.depth, later };
        let Here { path, content } = match found.get(i) {
            Some(Ok(here)) => here,
            Some(Err(later)) => {
                send(ch, &not_here(*later))?;
                continue;
            }
            None => {
                send(ch, &not_here(false))?;
                continue;
            }
        };
        // (a FIFO or a device at the path is not opened: it would hold this thread; a link to a photo is followed)
        let opened = lcc_readcap::open_read(path, lcc_readcap::Follow::Links);
        let Ok((mut f, size)) = opened else {
            // (an original on a drive that isn't connected, say)
            send(ch, &not_here(false))?;
            continue;
        };
        if size > max_blob(g.depth) {
            send(ch, &not_here(false))?;
            continue;
        }
        let sha1 = if g.depth == Depth::Full {
            let mut told = Instant::now();
            let mut gone = None;
            let looked = look(&mut f, size, &g.key, content.as_deref(), || {
                if !g.restated {
                    return told.elapsed() < patience.silent;
                }
                if told.elapsed() >= patience.tell {
                    gone = send(ch, &Msg::Wait).err();
                    told = Instant::now();
                }
                gone.is_none()
            });
            if let Some(e) = gone {
                return Err(e);
            }
            // (a content hash goes with the bytes: with others the photo would become another one there)
            let named = record::sha1_of_key(&g.key).is_some();
            match looked {
                Ok(Original::Named) => None,
                Ok(Original::Rewritten(sha1)) if g.restated && named => Some(sha1),
                other => {
                    let why = match other {
                        Ok(Original::Rewritten(_)) if g.restated => "it was changed, and that device doesn't know the photo by its SHA-1 yet",
                        Ok(Original::Rewritten(_)) => "metadata was written into it, and that device needs a newer version of the app to take it",
                        Ok(Original::Stopped) => "reading it takes too long for that device, which needs a newer version of the app to wait for it",
                        Ok(_) => "it was changed outside the app and not reloaded, or is damaged",
                        Err(_) => "it can't be read",
                    };
                    log::warn!("sync: the original {} is not sent to {}: {why}", g.key, peer.name);
                    send(ch, &not_here(false))?;
                    continue;
                }
            }
        } else {
            None
        };
        if send_file(ch, &mut f, g, size, sha1)? {
            moved.served += 1;
        } else {
            log::warn!("sync: the file {} is not sent to {}: it can't be read", g.key, peer.name);
            send(ch, &not_here(false))?;
        }
    }
    Ok(())
}

/// Sends the file `f` of `size` bytes, from where `g` asks for it on. `false`: it can't be read there, and nothing was
/// sent. One that stops being readable further on (a bad block, or it shrank) ends the exchange, as nothing in the
/// protocol breaks off a file; the next exchange asks for it from there, and is told so before it is announced.
fn send_file(ch: &mut Channel, f: &mut (impl Read + Seek), g: &Get, size: u64, sha1: Option<String>) -> Result<bool, Ended> {
    let mut at = if g.offset < size { g.offset } else { 0 };
    let mut buf = vec![0u8; (size - at).min(CHUNK as u64) as usize];
    if f.seek(SeekFrom::Start(at)).and_then(|_| f.read_exact(&mut buf)).is_err() {
        return Ok(false);
    }
    send(ch, &Msg::Blob { key: g.key.clone(), depth: g.depth, size, offset: at, sha1 })?;
    while at < size {
        ch.send_bytes(&buf).map_err(Ended::channel)?;
        at += buf.len() as u64;
        buf.truncate((size - at).min(CHUNK as u64) as usize);
        f.read_exact(&mut buf).map_err(|e| format!("couldn't read a file to send: {e}"))?;
    }
    Ok(true)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// An exchange this device just started with `device`.
    fn led(hub: &Hub, device: &str) -> Moved {
        let known = lock(&hub.links).get(device).is_some_and(|l| l.known);
        Moved::by(starts(hub, device, known).expect("no other goes on"), true)
    }

    /// The exchange [`start`] leads, over a connection that is there already.
    pub(crate) fn lead_over(hub: &Hub, peer: &lcc_peer::Peer, mut ch: Channel) {
        let mut moved = led(hub, &peer.device_id);
        let out = lead(hub, peer, &mut ch, &mut moved);
        finish(hub, &peer.device_id, &moved, out);
    }

    /// A try that got no connection, as [`start`] ends it.
    pub(crate) fn not_reached(hub: &Hub, device: &str, why: &str) {
        finish(hub, device, &led(hub, device), Err(Ended::Unreached(why.into())));
    }

    fn charge(hub: &Hub) -> Option<u64> {
        lock(&hub.running).get("you").copied()
    }

    fn link_of_you(hub: &Hub) -> crate::device_sync::Link {
        lock(&hub.links).get("you").cloned().unwrap()
    }

    /// The hub of the device that gives way when both start at once, as `you` is the lower id.
    fn yielding() -> Hub {
        Hub { me: "zz".into(), ..crate::device_sync::testing::hub(None) }
    }

    /// Turned away because both started at once, or cut off, while the other's exchange is being answered: the device
    /// is still busy with that one, and nothing is said of the one that ended.
    #[test]
    fn an_exchange_that_ends_leaves_the_one_being_answered_running() {
        for end in [
            Ok(()),
            Err(Ended::Busy),
            Err(Ended::Interrupted("cut off".into())),
            Err(Ended::Unreached("no way".into())),
            Err(Ended::Failed("no".into())),
        ] {
            let hub = yielding();
            let own = led(&hub, "you");
            let n = answers(&hub, "you").unwrap();
            finish(&hub, "you", &own, end);
            assert_eq!(charge(&hub), Some(n));
            let l = link_of_you(&hub);
            assert_eq!((l.running, l.error, l.interrupted, l.last), (true, None, false, 0));
            finish(&hub, "you", &Moved::by(n, false), Ok(()));
            assert_eq!((charge(&hub), link_of_you(&hub).running), (None, false));
        }
    }

    /// An answered exchange whose connection dropped silently goes on, and ends, long after the next one began: neither
    /// its counts nor its end are shown as the device's.
    #[test]
    fn an_older_answered_exchange_has_no_say_once_a_newer_began() {
        let hub = yielding();
        let old = Moved { sent: 7, received: 7, files: 7, ..Moved::by(answers(&hub, "you").unwrap(), false) };
        let new = Moved { sent: 1, met: true, ..Moved::by(answers(&hub, "you").unwrap(), false) };
        new.publish(&hub, "you");
        let shown = |running: bool, error: Option<&str>| {
            let l = link_of_you(&hub);
            assert_eq!((l.running, l.error.as_deref(), l.interrupted), (running, error, false));
            assert_eq!((l.sent, l.received, l.files), (1, 0, 0));
        };
        lock(&hub.links).get_mut("you").unwrap().error = Some("as it was".into());
        old.publish(&hub, "you");
        under_way(&hub, "you", &old);
        finish(&hub, "you", &old, Err(Ended::Interrupted("cut off".into())));
        finish(&hub, "you", &old, Ok(()));
        shown(true, Some("as it was"));
        assert_eq!(charge(&hub), Some(new.exchange), "the newer goes on");
        finish(&hub, "you", &new, Ok(()));
        shown(false, None);
        // (and when the newer ended first)
        old.publish(&hub, "you");
        under_way(&hub, "you", &old);
        finish(&hub, "you", &old, Err(Ended::Failed("no".into())));
        shown(false, None);
        assert_eq!(charge(&hub), None);
    }

    /// A new exchange that begins while an older one is ending waits for it: the older has given the device up and said
    /// how it went, all at once, before the newer has it.
    #[test]
    fn an_exchange_begun_while_another_ends_stays_in_charge() {
        let hub = Arc::new(yielding());
        let old = Moved { sent: 7, met: true, ..Moved::by(answers(&hub, "you").unwrap(), false) };
        // (holds the older one up halfway through its end)
        let halfway = lock(&hub.links);
        let h = hub.clone();
        let ending = std::thread::spawn(move || finish(&h, "you", &old, Ok(())));
        let t = Instant::now();
        while hub.running.try_lock().is_ok_and(|r| r.contains_key("you")) {
            assert!(t.elapsed() < Duration::from_secs(30), "the older one ends");
            std::thread::yield_now();
        }
        let (h, given) = (hub.clone(), hub.exchanges.load(Ordering::SeqCst));
        let beginning = std::thread::spawn(move || answers(&h, "you").unwrap());
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(hub.exchanges.load(Ordering::SeqCst), given, "the newer one has not begun");
        drop(halfway);
        ending.join().unwrap();
        let n = beginning.join().unwrap();
        assert_eq!(charge(&hub), Some(n));
        assert!(link_of_you(&hub).running, "the newer one is shown to go on");
    }

    /// This device's own exchange was slow to connect, and the other's came and went meanwhile: it is the one that goes
    /// on now. Not if yet another does.
    #[test]
    fn a_slow_exchange_takes_the_device_back_when_no_other_goes_on() {
        let hub = yielding();
        let slow = led(&hub, "you");
        let n = answers(&hub, "you").unwrap();
        under_way(&hub, "you", &slow);
        assert_eq!(charge(&hub), Some(n));
        finish(&hub, "you", &Moved::by(n, false), Ok(()));
        under_way(&hub, "you", &slow);
        assert_eq!((charge(&hub), link_of_you(&hub).running), (Some(slow.exchange), true));
        finish(&hub, "you", &slow, Ok(()));
        assert_eq!((charge(&hub), link_of_you(&hub).running), (None, false));
    }

    /// The same when the other's had been cut off and was only found to be over once this one was past the hellos: what
    /// this one moves and how it ends are shown from then on.
    #[test]
    fn an_exchange_past_the_hellos_takes_over_when_a_dead_one_is_given_up() {
        for publishes in [true, false] {
            let hub = yielding();
            let mut own = led(&hub, "you");
            let dead = Moved::by(answers(&hub, "you").unwrap(), false);
            under_way(&hub, "you", &own);
            (own.met, own.sent) = (true, 3);
            own.publish(&hub, "you");
            assert_eq!((charge(&hub), link_of_you(&hub).sent), (Some(dead.exchange), 0));
            finish(&hub, "you", &dead, Err(Ended::Interrupted("cut off".into())));
            if publishes {
                own.publish(&hub, "you");
                assert_eq!((charge(&hub), link_of_you(&hub).running, link_of_you(&hub).sent), (Some(own.exchange), true, 3));
            }
            finish(&hub, "you", &own, Ok(()));
            let l = link_of_you(&hub);
            assert_eq!((charge(&hub), l.running, l.interrupted, l.sent, l.last > 0), (None, false, false, 3, true));
        }
    }

    /// While an exchange goes on, none is started, and the device with the lower id answers none. One that got no thread
    /// gives the device up only while it is in charge.
    #[test]
    fn a_device_is_busy_while_an_exchange_goes_on() {
        // (`me` is the lower id)
        let hub = crate::device_sync::testing::hub(None);
        let n = starts(&hub, "you", false).unwrap();
        assert_eq!((starts(&hub, "you", false), answers(&hub, "you")), (None, None));
        not_started(&hub, "you", n);
        assert_eq!((charge(&hub), link_of_you(&hub).running), (None, false));
        assert!(answers(&hub, "you").is_some());

        let hub = yielding();
        let n = starts(&hub, "you", false).unwrap();
        let newer = answers(&hub, "you").unwrap();
        not_started(&hub, "you", n);
        assert_eq!((charge(&hub), link_of_you(&hub).running), (Some(newer), true));
    }

    /// After a restart of this app too, a device that took records before and can't be reached is paused, not an error.
    #[test]
    fn a_device_known_from_before_a_restart_is_paused_when_it_cannot_be_reached() {
        for known in [false, true] {
            let hub = crate::device_sync::testing::hub(None);
            lock(&hub.links).entry("you".into()).or_default().known = known;
            not_reached(&hub, "you", "no way");
            let l = lock(&hub.links).get("you").cloned().unwrap();
            assert_eq!((l.interrupted, l.error.is_none(), l.unheard), (known, known, u8::from(known)));
        }
    }

    fn want(depth: Depth) -> Want {
        Want { key: "k".into(), depth, dest: PathBuf::from("x") }
    }

    /// An original synced into a library on an SMB share (issue #1407), where the full flush is refused.
    #[test]
    fn a_received_file_is_put_in_place_where_the_full_flush_is_refused() {
        let dir = lcc_testkit::TempDir::new("lcc-engine-sync-smb");
        let (mut ch, mut sender) = channels();
        sender.send_bytes(b"original").unwrap();
        let want = Want { key: key(b"original"), depth: Depth::Full, dest: dir.join("one.raw") };
        let part = Part::open(&want.dest).unwrap();
        let _smb = lcc_sysmem::full_sync_unsupported();
        let before = lcc_sysmem::plain_fsyncs_on_this_thread();
        let received = receive(&mut ch, &want, part, 8, 0, None, &AtomicBool::new(false)).unwrap();
        assert!(matches!(received, Came::Whole(Some(_))));
        assert_eq!(lcc_sysmem::plain_fsyncs_on_this_thread() - before, 1);
        assert_eq!(std::fs::read(&want.dest).unwrap(), b"original");
    }

    /// Two devices may be asked for one photo. The exchange whose turn comes second leaves what the first put in
    /// place as it is, reads its own copy away and goes on.
    #[test]
    fn a_file_another_exchange_put_in_place_meanwhile_is_left_alone() {
        let dir = lcc_testkit::TempDir::new("lcc-engine-sync-twice");
        let (mut ch, mut sender) = channels();
        let want = Want { key: key(b"original"), depth: Depth::Full, dest: dir.join("one.raw") };
        let asked = Part::open(&want.dest).unwrap();
        assert!(!part_of(&want.dest).exists(), "a file only asked for holds nothing open and leaves nothing");
        std::fs::write(&want.dest, b"original").unwrap();
        sender.send_bytes(b"cut short").unwrap();
        sender.send_bytes(b"next").unwrap();
        let came = receive(&mut ch, &want, asked, 9, 0, None, &AtomicBool::new(false)).unwrap();
        assert!(matches!(came, Came::Elsewhere));
        assert_eq!(std::fs::read(&want.dest).unwrap(), b"original");
        assert!(!part_of(&want.dest).exists());
        assert!(matches!(ch.recv_frame(), Ok(lcc_peer::Frame::Bytes(b)) if b == b"next"), "its bytes were read");
    }

    #[test]
    fn a_file_another_exchange_is_receiving_is_not_asked_for() {
        let dir = lcc_testkit::TempDir::new("lcc-engine-sync-busy");
        let (mut mine, mut theirs) = channels();
        let (hub, told) = answering(Vec::new());
        let to = dir.join("to.nef");
        std::fs::write(part_of(&to), b"r").unwrap();
        lock(&hub.moving).insert("k".into());
        assert_eq!(
            fetch(&hub, &peer(), &mut mine, vec![Want { key: "k".into(), depth: Depth::Full, dest: to.clone() }], &mut Moved::default()),
            Ok(0)
        );
        send(&mut mine, &Msg::Turn).unwrap();
        assert!(matches!(recv(&mut theirs), Ok(Msg::Turn)), "nothing was asked for");
        assert_eq!(std::fs::read(part_of(&to)).unwrap(), b"r", "the other exchange's part is its own");
        assert!(lock(&told).is_empty());
    }

    /// Another exchange may start on a file after it was asked for here.
    #[test]
    fn a_file_another_exchange_took_after_it_was_asked_for_is_read_away() {
        let dir = lcc_testkit::TempDir::new("lcc-engine-sync-race");
        let raw = b"raw".to_vec();
        std::fs::write(dir.join("a.nef"), &raw).unwrap();
        let ka = key(&raw);
        let here = vec![(ka.clone(), dir.join("a.nef"), content(&raw))];
        let (mut mine, mut theirs) = channels();
        let (hub, told) = answering(Vec::new());
        let (asking, taken) = (hub.clone(), ka.clone());
        let sender = std::thread::spawn(move || {
            let (sending, _) = answering(here);
            let Ok(Msg::Gets { wants }) = recv(&mut theirs) else { panic!("a request") };
            lock(&asking.moving).insert(taken);
            serve(&sending, &peer(), &mut theirs, wants, &mut Moved::default()).unwrap();
        });
        let to = dir.join("to.nef");
        assert_eq!(
            fetch(&hub, &peer(), &mut mine, vec![Want { key: ka.clone(), depth: Depth::Full, dest: to.clone() }], &mut Moved::default()),
            Ok(0)
        );
        sender.join().unwrap();
        assert!(!to.exists() && !part_of(&to).exists());
        assert!(lock(&hub.moving).contains(&ka) && lock(&told).is_empty());
    }

    /// Files are asked for a few at a time: a request names no more than [`MAX_GETS`] thumbnails, three previews or one
    /// original, and a list never makes an empty request.
    #[test]
    fn files_are_asked_for_a_few_at_a_time() {
        let n = |ds: &[Depth]| chunk_len(&ds.iter().map(|d| want(*d)).collect::<Vec<_>>());
        assert_eq!(n(&[Depth::Thumb; 30]), 30);
        assert_eq!(n(&[Depth::Thumb; 100]), MAX_GETS);
        assert_eq!(n(&[Depth::Preview; 10]), 3);
        assert_eq!(n(&[Depth::Full; 4]), 1);
        assert_eq!(n(&[Depth::Preview, Depth::Thumb, Depth::Thumb]), 3);
        assert_eq!(n(&[Depth::Thumb, Depth::Full]), 1, "an original after a thumbnail waits for the next request");
        assert_eq!(n(&[Depth::Full, Depth::Thumb]), 1);
        assert_eq!(n(&[Depth::Thumb]), 1);
    }

    /// A JPEG as far as the exchange looks at one: its first bytes.
    fn jpeg(rest: &str) -> Vec<u8> {
        [&[0xFF, 0xD8][..], rest.as_bytes()].concat()
    }

    fn sha1(bytes: &[u8]) -> String {
        lcc_hash::sha1_bytes(bytes).to_hex()
    }

    fn content(bytes: &[u8]) -> String {
        lcc_preview::hash_bytes(bytes).to_string()
    }

    fn key(bytes: &[u8]) -> String {
        format!("{}{}", super::super::record::SHA1_KEY, sha1(bytes))
    }

    fn peer() -> lcc_peer::Peer {
        lcc_peer::Peer { device_id: "p".into(), name: "Studio".into(), public_key: String::new(), paired_at: 0, address: None }
    }

    /// Both ends of a connection between two devices.
    pub(crate) fn channels() -> (Channel, Channel) {
        let (a, b) = (lcc_peer::Identity::generate("A").unwrap(), lcc_peer::Identity::generate("B").unwrap());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let other = std::thread::spawn(move || Channel::handshake(listener.accept().unwrap().0, &b, false).unwrap());
        let mut mine = Channel::handshake(std::net::TcpStream::connect(addr).unwrap(), &a, true).unwrap();
        let mut theirs = other.join().unwrap();
        for ch in [&mut mine, &mut theirs] {
            ch.allow_large_frames();
            ch.set_timeout(Some(Duration::from_secs(30))).unwrap();
        }
        (mine, theirs)
    }

    /// A hub whose session answers at once: it has `here` (key, path, the catalogue's content hash), and notes what it
    /// is told of the files that come.
    fn answering(here: Vec<(String, PathBuf, String)>) -> (Arc<Hub>, Arc<std::sync::Mutex<Vec<String>>>) {
        let hub = Arc::new(super::super::testing::hub(None));
        let told = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (weak, notes) = (Arc::downgrade(&hub), told.clone());
        let session = move || {
            let Some(hub) = weak.upgrade() else { return };
            let jobs = std::mem::take(&mut *lock(&hub.jobs));
            for job in jobs {
                match job {
                    Job::Locate { wants, reply, .. } => {
                        let at = |h: &(String, PathBuf, String)| Here { path: h.1.clone(), content: Some(h.2.clone()) };
                        let find = |k: &String| here.iter().find(|h| h.0 == *k).map(at);
                        reply.send(wants.iter().map(|(k, _)| find(k).ok_or(false)).collect()).unwrap();
                    }
                    Job::Got { key, original, .. } => lock(&notes).push(format!("got {key} {}", original.unwrap().content)),
                    Job::Missing { key, .. } => lock(&notes).push(format!("missing {key}")),
                    _ => panic!("a job these tests don't make"),
                }
            }
        };
        *lock(&hub.waker) = Some(Arc::new(session));
        (hub, told)
    }

    /// Fetches the originals `wants` (key, destination) from a device that has `here`: how many came, the one that failed
    /// to, and what the session was told.
    fn transfer(here: Vec<(String, PathBuf, String)>, wants: &[(&str, &Path)]) -> (usize, Option<String>, Vec<String>) {
        let (mut mine, mut theirs) = channels();
        let sender = std::thread::spawn(move || {
            let (hub, _) = answering(here);
            serve_until_turn(&hub, &peer(), &mut theirs, &mut Moved::default())
        });
        let (hub, told) = answering(Vec::new());
        let wants = wants.iter().map(|(key, dest)| Want { key: (*key).into(), depth: Depth::Full, dest: dest.to_path_buf() }).collect();
        let files = fetch(&hub, &peer(), &mut mine, wants, &mut Moved::default()).expect("the exchange goes on");
        send(&mut mine, &Msg::Turn).unwrap();
        sender.join().unwrap().expect("the sender's side goes on too");
        let told = lock(&told).clone();
        let failed = lock(&hub.failed).values().next().map(|(name, _, _)| name.clone());
        (files, failed, told)
    }

    /// One exchange between a device that leads and one that answers, each refusing the other's batch or not: how it
    /// ended for each, and what each was asked about files. The one that answers wants a file.
    fn refusing(leads: Option<Option<String>>, follows: Option<Option<String>>) -> [(Result<(), String>, Vec<&'static str>); 2] {
        let device = |refuses: Option<Option<String>>, wants: bool| {
            let hub = Arc::new(super::super::testing::hub(None));
            let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (weak, notes) = (Arc::downgrade(&hub), asked.clone());
            let session = move || {
                let Some(hub) = weak.upgrade() else { return };
                let jobs = std::mem::take(&mut *lock(&hub.jobs));
                for job in jobs {
                    match job {
                        Job::Hello { reply, .. } => {
                            let app = lcc_catalog::APP_VERSION.to_string();
                            let hello = Hello {
                                proto: proto::VERSION,
                                app,
                                name: "d".into(),
                                now_ms: 1,
                                group: Some("g".into()),
                                catalogue: "c".into(),
                                invite: None,
                            };
                            reply.send(hello).unwrap();
                        }
                        Job::Prepare { reply, .. } => reply.send((Batch { upto: 1, ..Default::default() }, Default::default())).unwrap(),
                        Job::Apply { reply, .. } => reply.send(refuses.clone().map_or(Ok(()), Err)).unwrap(),
                        Job::Wants { reply, .. } => {
                            lock(&notes).push("wants");
                            let want = Want { key: "k".into(), depth: Depth::Full, dest: std::env::temp_dir().join("lcc-never-written") };
                            reply.send(if wants { vec![want] } else { Vec::new() }).unwrap();
                        }
                        Job::Locate { wants, reply, .. } => {
                            lock(&notes).push("locate");
                            reply.send(wants.iter().map(|_| Err(false)).collect()).unwrap();
                        }
                        _ => {}
                    }
                }
            };
            *lock(&hub.waker) = Some(Arc::new(session));
            (hub, asked)
        };
        let (mut mine, mut theirs) = channels();
        let other = std::thread::spawn(move || {
            let Ok(Msg::Hello(first)) = recv(&mut theirs) else { panic!("no hello") };
            let (hub, asked) = device(follows, true);
            let out = follow(&hub, &peer(), &mut theirs, first, &mut Moved::default()).map_err(|e| e.to_string());
            (out, lock(&asked).clone())
        });
        let (hub, asked) = device(leads, false);
        let out = lead(&hub, &peer(), &mut mine, &mut Moved::default()).map_err(|e| e.to_string());
        let asked = lock(&asked).clone();
        [(out, asked), other.join().unwrap()]
    }

    /// A batch a device can't take costs only that device's own fetch: the turn is handed over and the other side's
    /// files are served. Why it can't write is the link's error; a backup or a drag says nothing. Neither counts as a
    /// sync.
    #[test]
    fn a_refused_batch_still_serves_files_and_says_why_it_cannot_write() {
        let full = || Some(Some("the drive is full".to_string()));
        let [lead, follow] = refusing(full(), None);
        assert_eq!(lead, (Err("the drive is full".into()), vec!["locate"]));
        assert_eq!(follow.1, vec!["wants"]);
        let [lead, follow] = refusing(Some(None), None);
        assert_eq!(lead, (Err(BUSY.into()), vec!["locate"]), "quiet, and not a sync");
        assert_eq!(follow.1, vec!["wants"]);
        let [lead, follow] = refusing(None, full());
        assert_eq!(follow, (Err("the drive is full".into()), Vec::new()));
        assert_eq!(lead.0, Ok(()));
        let [_, follow] = refusing(None, Some(None));
        assert_eq!(follow, (Err(BUSY.into()), Vec::new()));
    }

    /// An original the app wrote metadata into goes under the key it always had, and is checked against the bytes it
    /// has now; the session learns what they are. Asked for by its old content hash it is not sent: that goes with the
    /// bytes, so the photo would become another one.
    #[test]
    fn a_rewritten_original_is_sent_under_its_key_and_checked_against_its_own_bytes() {
        let dir = lcc_testkit::TempDir::new("lcc-engine-wire-rewritten");
        let (before, after) = (jpeg("as imported"), jpeg("with a rating in it"));
        let file = dir.join("a.jpg");
        std::fs::write(&file, &after).unwrap();
        for (i, key) in [key(&before), content(&before)].iter().enumerate() {
            let dest = dir.join(format!("came-{i}.jpg"));
            let (files, damaged, told) = transfer(vec![(key.clone(), file.clone(), content(&after))], &[(key.as_str(), dest.as_path())]);
            assert_eq!((files, damaged), (1 - i, None), "{key}");
            if i == 0 {
                assert_eq!(std::fs::read(&dest).unwrap(), after);
                assert_eq!(told, vec![format!("got {key} {}", content(&after))]);
            } else {
                assert!(!dest.exists());
                assert_eq!(told, vec![format!("missing {key}")]);
            }
            assert!(!part_of(&dest).exists());
        }
    }

    /// A JPEG that neither its key nor the catalogue describes (another program saved it, or the disk damaged it) is not
    /// passed off as the photo, and the files after it still come.
    #[test]
    fn an_original_the_catalogue_does_not_know_is_not_sent_and_the_rest_come() {
        let dir = lcc_testkit::TempDir::new("lcc-engine-wire-changed");
        let (before, other, good) = (jpeg("as imported"), jpeg("saved elsewhere"), jpeg("untouched"));
        std::fs::write(dir.join("a.jpg"), &other).unwrap();
        std::fs::write(dir.join("b.jpg"), &good).unwrap();
        let (ka, kb) = (key(&before), key(&good));
        let here = vec![(ka.clone(), dir.join("a.jpg"), content(&before)), (kb.clone(), dir.join("b.jpg"), content(&good))];
        let (to_a, to_b) = (dir.join("to-a.jpg"), dir.join("to-b.jpg"));
        let (files, damaged, told) = transfer(here, &[(ka.as_str(), to_a.as_path()), (kb.as_str(), to_b.as_path())]);
        assert_eq!((files, damaged), (1, None));
        assert!(!to_a.exists());
        assert_eq!(std::fs::read(&to_b).unwrap(), good);
        assert_eq!(told, vec![format!("missing {ka}"), format!("got {kb} {}", content(&good))]);
    }

    /// A file that comes damaged (the sender doesn't look into a raw) ends neither the exchange nor the fetch: it is
    /// named, not kept, and not asked for again at once.
    #[test]
    fn a_damaged_file_does_not_end_the_fetch() {
        let dir = lcc_testkit::TempDir::new("lcc-engine-wire-damaged");
        std::fs::write(dir.join("a.nef"), b"raw, one bit off").unwrap();
        std::fs::write(dir.join("b.nef"), b"raw, whole").unwrap();
        let (ka, kb) = (key(b"raw, as imported"), key(b"raw, whole"));
        let here = vec![(ka.clone(), dir.join("a.nef"), content(b"raw, as imported")), (kb.clone(), dir.join("b.nef"), content(b"raw, whole"))];
        let (to_a, to_b) = (dir.join("to-a.nef"), dir.join("to-b.nef"));
        let (files, damaged, told) = transfer(here, &[(ka.as_str(), to_a.as_path()), (kb.as_str(), to_b.as_path())]);
        assert_eq!((files, damaged.as_deref()), (1, Some("to-a.nef")));
        assert!(!to_a.exists() && !part_of(&to_a).exists());
        assert_eq!(std::fs::read(&to_b).unwrap(), b"raw, whole");
        assert_eq!(told, vec![format!("missing {ka}"), format!("got {kb} {}", content(b"raw, whole"))]);
    }

    /// A file that can't be written here is not asked for (what is in the way is a file where its folder goes), and one
    /// that can't take its place once it came (a folder is there) is let go of: either is named, the rest come, and
    /// nothing is left of them.
    #[test]
    fn a_file_that_cannot_be_written_here_does_not_end_the_fetch() {
        let dir = lcc_testkit::TempDir::new("lcc-engine-wire-unwritten");
        let (raw, good) = (b"raw".to_vec(), b"another raw".to_vec());
        std::fs::write(dir.join("a.nef"), &raw).unwrap();
        std::fs::write(dir.join("b.nef"), &good).unwrap();
        std::fs::write(dir.join("in the way"), b"").unwrap();
        std::fs::create_dir_all(dir.join("taken.nef").join("full")).unwrap();
        let (ka, kb) = (key(&raw), key(&good));
        for (to_a, sent) in [(dir.join("in the way").join("a.nef"), 1), (dir.join("taken.nef"), 2)] {
            let here = vec![(ka.clone(), dir.join("a.nef"), content(&raw)), (kb.clone(), dir.join("b.nef"), content(&good))];
            let (mut mine, mut theirs) = channels();
            let sender = std::thread::spawn(move || {
                let (hub, _) = answering(here);
                serve_until_turn(&hub, &peer(), &mut theirs, &mut Moved::default())
            });
            let (hub, told) = answering(Vec::new());
            let to_b = dir.join("to-b.nef");
            let _ = std::fs::remove_file(&to_b);
            let to = |key: &String, dest: &Path| Want { key: key.clone(), depth: Depth::Full, dest: dest.to_path_buf() };
            assert_eq!(fetch(&hub, &peer(), &mut mine, vec![to(&ka, &to_a), to(&kb, &to_b)], &mut Moved::default()), Ok(1), "{to_a:?}");
            send(&mut mine, &Msg::Turn).unwrap();
            assert_eq!(sender.join().unwrap(), Ok(sent), "{to_a:?}: what was asked for");
            assert_eq!(std::fs::read(&to_b).unwrap(), good);
            assert!(!part_of(&to_a).exists());
            assert_eq!(*lock(&told), vec![format!("missing {ka}"), format!("got {kb} {}", content(&good))]);
            let why = hub.failed_from("p", FAILED_SHOWN).expect("the file is named");
            assert!(why.contains(&name_of(&to_a)) && why.contains("couldn't be written"), "{why}");
        }
    }

    /// The other device hangs up in the middle of a file. Got further with, it is carried on with next; when not a byte
    /// more came of it, it steps aside for the files after it, or every exchange would end in it.
    #[test]
    fn a_file_the_exchange_ends_in_steps_aside_once_it_gets_no_further() {
        let dir = lcc_testkit::TempDir::new("lcc-engine-wire-broken");
        let raw = b"a raw file that can't be read to its end".to_vec();
        let (key, dest) = (key(&raw), dir.join("to-a.nef"));
        for (offset, more) in [(0usize, 10usize), (10, 0)] {
            let (mut mine, mut theirs) = channels();
            let (k, bytes) = (key.clone(), raw.clone());
            let sender = std::thread::spawn(move || {
                let Ok(Msg::Gets { wants }) = recv(&mut theirs) else { panic!("a request for files") };
                assert_eq!(wants[0].offset, offset as u64);
                send(&mut theirs, &Msg::Blob { key: k, depth: Depth::Full, size: bytes.len() as u64, offset: offset as u64, sha1: None }).unwrap();
                if more > 0 {
                    theirs.send_bytes(&bytes[offset..offset + more]).unwrap();
                }
            });
            let (hub, told) = answering(Vec::new());
            let want = Want { key: key.clone(), depth: Depth::Full, dest: dest.clone() };
            assert!(fetch(&hub, &peer(), &mut mine, vec![want], &mut Moved::default()).is_err());
            sender.join().unwrap();
            assert_eq!(std::fs::read(part_of(&dest)).unwrap(), raw[..10], "what came stays");
            let aside = if more > 0 { vec![] } else { vec![format!("missing {key}")] };
            assert_eq!(*lock(&told), aside, "from {offset}");
            assert_eq!(hub.failed_from("p", FAILED_SHOWN), None, "once: not named");
        }
    }

    /// A file cut off once by a dropped connection is no error, then or when the next exchange is under way. Cut off
    /// again with not a byte more of it, it is named: a file the sender can't read halfway looks just like that.
    #[test]
    fn a_file_broken_off_is_named_only_when_it_happens_again() {
        let dir = lcc_testkit::TempDir::new("lcc-engine-wire-broken-again");
        let raw = b"a raw file".to_vec();
        let (key, dest) = (key(&raw), dir.join("to-a.nef"));
        let (hub, told) = answering(Vec::new());
        let break_off = || {
            let (mut mine, mut theirs) = channels();
            let (k, size) = (key.clone(), raw.len() as u64);
            let sender = std::thread::spawn(move || {
                assert!(matches!(recv(&mut theirs), Ok(Msg::Gets { .. })));
                send(&mut theirs, &Msg::Blob { key: k, depth: Depth::Full, size, offset: 0, sha1: None }).unwrap();
            });
            let mut moved = led(&hub, "p");
            let want = Want { key: key.clone(), depth: Depth::Full, dest: dest.clone() };
            let out = fetch(&hub, &peer(), &mut mine, vec![want], &mut moved).map(drop);
            sender.join().unwrap();
            finish(&hub, "p", &moved, out);
        };
        let link = || lock(&hub.links).get("p").cloned().unwrap();
        let next_under_way = || {
            let next = led(&hub, "p");
            under_way(&hub, "p", &next);
            not_started(&hub, "p", next.exchange);
        };

        break_off();
        assert_eq!((link().interrupted, link().error), (true, None));
        next_under_way();
        assert_eq!((link().interrupted, link().error), (false, None));
        assert_eq!(*lock(&told), vec![format!("missing {key}")], "it steps aside all the same");

        break_off();
        next_under_way();
        assert!(link().error.is_some_and(|e| e.contains("to-a.nef") && e.contains("broken off")));

        // once it has come whole, the next time is the first again
        hub.came_whole(&key);
        break_off();
        next_under_way();
        assert_eq!(link().error, None);
    }

    /// A file that can't be read past a bad block ends one exchange; asked for from there again it is "not here" before
    /// anything of it is announced, so a device of any version goes on with the files after it.
    #[test]
    fn a_file_that_cannot_be_read_to_its_end_is_not_announced_again() {
        /// Bytes that can't be read from `bad` on.
        struct Failing(std::io::Cursor<Vec<u8>>, u64);
        impl Read for Failing {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let left = self.1.saturating_sub(self.0.position()) as usize;
                if left == 0 && !buf.is_empty() {
                    return Err(std::io::Error::other("a bad block"));
                }
                let n = buf.len().min(left);
                self.0.read(&mut buf[..n])
            }
        }
        impl Seek for Failing {
            fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
                self.0.seek(to)
            }
        }
        let bytes = vec![7u8; 2 * CHUNK];
        let size = bytes.len() as u64;
        let mut f = Failing(std::io::Cursor::new(bytes), CHUNK as u64);
        let get = |offset: u64| Get { key: "k".into(), depth: Depth::Full, offset, restated: false };
        let (mut mine, mut theirs) = channels();
        let receiver = std::thread::spawn(move || {
            assert!(matches!(recv(&mut mine), Ok(Msg::Blob { offset: 0, .. })));
            assert!(matches!(mine.recv_frame(), Ok(lcc_peer::Frame::Bytes(b)) if b.len() == CHUNK));
            recv(&mut mine)
        });
        assert!(send_file(&mut theirs, &mut f, &get(0), size, None).is_err());
        assert_eq!(send_file(&mut theirs, &mut f, &get(CHUNK as u64), size, None), Ok(false));
        send(&mut theirs, &Msg::Turn).unwrap();
        assert_eq!(receiver.join().unwrap(), Ok(Msg::Turn), "nothing was sent of it the second time");
    }

    /// Metadata was written into the file between two exchanges, the first of which was cut short: what had come of the
    /// old file doesn't fit the new one, is thrown away, and the next try starts over.
    #[test]
    fn a_part_of_the_file_before_it_was_rewritten_is_fetched_from_the_start_again() {
        let dir = lcc_testkit::TempDir::new("lcc-engine-wire-part");
        let (before, after) = (jpeg("as imported, and long"), jpeg("with a rating in it, and longer"));
        let (file, dest, key) = (dir.join("a.jpg"), dir.join("to-a.jpg"), key(&before));
        std::fs::write(&file, &after).unwrap();
        std::fs::write(part_of(&dest), &before[..12]).unwrap();
        let here = || vec![(key.clone(), file.clone(), content(&after))];
        let (files, damaged, told) = transfer(here(), &[(key.as_str(), dest.as_path())]);
        assert_eq!((files, damaged.as_deref()), (0, Some("to-a.jpg")));
        assert!(told.is_empty(), "it may be asked for again at once: {told:?}");
        assert!(!dest.exists() && !part_of(&dest).exists());
        let (files, damaged, _) = transfer(here(), &[(key.as_str(), dest.as_path())]);
        assert_eq!((files, damaged), (1, None));
        assert_eq!(std::fs::read(&dest).unwrap(), after);
    }

    /// The bytes that come are held to the checksum stated for them, and a statement that is no SHA-1 leaves the key. A
    /// photo known by its content hash takes no other bytes at all: with them it would become another photo.
    #[test]
    fn the_stated_checksum_is_checked() {
        let dir = lcc_testkit::TempDir::new("lcc-engine-wire-stated");
        let (named, sent) = (jpeg("as imported"), jpeg("sent"));
        let (by_sha1, by_content) = (key(&named), content(&named));
        for (key, stated, whole) in [
            (&by_sha1, Some(sha1(&sent)), true),
            (&by_sha1, Some(sha1(&named)), false),
            (&by_sha1, Some("no checksum".into()), false),
            (&by_sha1, None, false),
            (&by_content, Some(sha1(&sent)), false),
        ] {
            let (mut mine, mut theirs) = channels();
            let (k, blob, bytes) = (key.clone(), stated.clone(), sent.clone());
            let sender = std::thread::spawn(move || {
                assert!(matches!(recv(&mut theirs), Ok(Msg::Gets { wants }) if wants[0].restated));
                send(&mut theirs, &Msg::Blob { key: k, depth: Depth::Full, size: bytes.len() as u64, offset: 0, sha1: blob }).unwrap();
                theirs.send_bytes(&bytes).unwrap();
            });
            let (hub, _) = answering(Vec::new());
            let dest = dir.join("came.jpg");
            let _ = std::fs::remove_file(&dest);
            let want = Want { key: key.clone(), depth: Depth::Full, dest: dest.clone() };
            let files = fetch(&hub, &peer(), &mut mine, vec![want], &mut Moved::default()).unwrap();
            sender.join().unwrap();
            let clean = lock(&hub.failed).is_empty();
            assert_eq!((files == 1, dest.exists(), clean), (whole, whole, whole), "{key} {stated:?}");
        }
    }

    /// Reading a long file through before it is sent keeps the other device waiting: one that understands it hears so
    /// and gets the file, an older one is told in time that the file isn't here for now. Either way the next file comes.
    #[test]
    fn a_slow_look_at_a_file_does_not_end_the_exchange() {
        let dir = lcc_testkit::TempDir::new("lcc-engine-wire-slow");
        let (long, raw) = (jpeg(&"x".repeat(3 * CHUNK)), b"raw".to_vec());
        std::fs::write(dir.join("a.jpg"), &long).unwrap();
        std::fs::write(dir.join("b.nef"), &raw).unwrap();
        let (ka, kb) = (key(&long), key(&raw));
        let here = vec![(ka.clone(), dir.join("a.jpg"), content(&long)), (kb.clone(), dir.join("b.nef"), content(&raw))];
        // (every read takes too long)
        let slow = Patience { tell: Duration::ZERO, silent: Duration::ZERO };
        let sending = |mut ch: Channel, requests: usize| {
            let here = here.clone();
            std::thread::spawn(move || {
                let (hub, _) = answering(here);
                for _ in 0..requests {
                    let Ok(Msg::Gets { wants }) = recv(&mut ch) else { panic!("a request for files") };
                    serve_with(&hub, &peer(), &mut ch, wants, slow, &mut Moved::default()).unwrap();
                }
            })
        };
        let get = |key: &String, restated: bool| Get { key: key.clone(), depth: Depth::Full, offset: 0, restated };

        let (mut mine, theirs) = channels();
        let sender = sending(theirs, 1);
        send(&mut mine, &Msg::Gets { wants: vec![get(&ka, true)] }).unwrap();
        assert_eq!(recv(&mut mine).unwrap(), Msg::Wait);
        let mut next = recv(&mut mine).unwrap();
        while next == Msg::Wait {
            next = recv(&mut mine).unwrap();
        }
        assert!(matches!(next, Msg::Blob { sha1: None, .. }), "{next:?}");
        let mut came = Vec::new();
        while came.len() < long.len() {
            let Ok(lcc_peer::Frame::Bytes(b)) = mine.recv_frame() else { panic!("the file's bytes") };
            came.extend(b);
        }
        assert!(came == long);
        sender.join().unwrap();

        let (mut mine, theirs) = channels();
        let sender = sending(theirs, 2);
        let (hub, _) = answering(Vec::new());
        let to = |name: &str, key: &String| Want { key: key.clone(), depth: Depth::Full, dest: dir.join(name) };
        assert_eq!(fetch(&hub, &peer(), &mut mine, vec![to("to-a.jpg", &ka), to("to-b.nef", &kb)], &mut Moved::default()), Ok(2));
        sender.join().unwrap();
        assert!(std::fs::read(dir.join("to-a.jpg")).unwrap() == long);

        let (mut mine, theirs) = channels();
        let sender = sending(theirs, 1);
        send(&mut mine, &Msg::Gets { wants: vec![get(&ka, false), get(&kb, false)] }).unwrap();
        assert_eq!(recv(&mut mine).unwrap(), Msg::NotHere { key: ka.clone(), depth: Depth::Full, later: false });
        assert!(matches!(recv(&mut mine).unwrap(), Msg::Blob { key, .. } if key == kb));
        assert!(matches!(mine.recv_frame(), Ok(lcc_peer::Frame::Bytes(b)) if b == raw));
        sender.join().unwrap();
    }

    /// The size recorded for a file that came is that of the picture as it is seen.
    #[test]
    fn the_size_of_a_file_is_read_from_its_headers() {
        let dir = lcc_testkit::TempDir::new("lcc-engine-wire-size");
        let img = lcc_raster::Rgba8::from_fn(24, 16, |x, y| [(x * 7) as u8, (y * 9) as u8, 90, 255]);
        let file = dir.join("a.jpg");
        std::fs::write(&file, lcc_codecs::encode_jpeg(&lcc_codecs::EncodeImage::rgba8(&img), 90, Default::default(), &Default::default()).unwrap())
            .unwrap();
        assert_eq!(upright_size(&file), Some((24, 16)));
        std::fs::write(&file, jpeg("no picture")).unwrap();
        assert_eq!(upright_size(&file), None);
        assert_eq!(upright_size(&dir.join("none.jpg")), None);
    }

    /// An older build of the same release checks every original against its key alone: it is told a rewritten one isn't
    /// here (it asks again after a while), not sent a file it would throw away and stop at. Any other it gets as before.
    #[test]
    fn an_older_device_is_not_sent_a_rewritten_original() {
        let dir = lcc_testkit::TempDir::new("lcc-engine-wire-older");
        let (before, after, good) = (jpeg("as imported"), jpeg("with a rating in it"), jpeg("untouched"));
        std::fs::write(dir.join("a.jpg"), &after).unwrap();
        std::fs::write(dir.join("b.jpg"), &good).unwrap();
        let (ka, kb) = (key(&before), key(&good));
        let here = vec![(ka.clone(), dir.join("a.jpg"), content(&after)), (kb.clone(), dir.join("b.jpg"), content(&good))];
        let (mut mine, mut theirs) = channels();
        let sender = std::thread::spawn(move || {
            let (hub, _) = answering(here);
            serve_until_turn(&hub, &peer(), &mut theirs, &mut Moved::default())
        });
        let get = |key: &String| Get { key: key.clone(), depth: Depth::Full, offset: 0, restated: false };
        send(&mut mine, &Msg::Gets { wants: vec![get(&ka), get(&kb)] }).unwrap();
        assert_eq!(recv(&mut mine).unwrap(), Msg::NotHere { key: ka, depth: Depth::Full, later: false });
        assert_eq!(recv(&mut mine).unwrap(), Msg::Blob { key: kb, depth: Depth::Full, size: good.len() as u64, offset: 0, sha1: None });
        assert!(matches!(mine.recv_frame(), Ok(lcc_peer::Frame::Bytes(b)) if b == good));
        send(&mut mine, &Msg::Turn).unwrap();
        assert_eq!(sender.join().unwrap(), Ok(2));
    }

    /// A damaged file is the device's error on the Sync screen, beside what did come, for as long as it isn't asked for
    /// again: an exchange that moves nothing meanwhile doesn't take it away, and the file coming whole does.
    #[test]
    fn a_damaged_file_is_shown_with_what_came() {
        let hub = super::super::testing::hub(None);
        let after = |device: &str, files: usize| {
            finish(&hub, device, &Moved { files, met: true, ..led(&hub, device) }, Ok(()));
            lock(&hub.links).get(device).cloned().unwrap()
        };
        hub.came_not("p", "ka", "a.nef".into(), Fault::Damaged);
        let link = after("p", 2);
        assert!(link.error.as_deref().is_some_and(|e| e.contains("a.nef")), "{link:?}");
        assert_eq!((link.files, link.running, link.last > 0), (2, false, true));
        let link = after("p", 0);
        assert!(link.error.as_deref().is_some_and(|e| e.contains("a.nef")), "still not here: {link:?}");
        assert_eq!(link.files, 2, "an exchange with nothing to move keeps the last counts");
        assert_eq!(after("q", 0).error, None, "the other device sent nothing damaged");

        hub.came_not("p", "kb", "b.nef".into(), Fault::Unwritten("no".into()));
        assert!(after("p", 0).error.is_some_and(|e| e.contains("2 files") && e.contains("a.nef")));
        hub.came_whole("ka");
        assert!(after("p", 0).error.is_some_and(|e| e.contains("b.nef") && !e.contains("a.nef")));
        hub.came_whole("kb");
        assert_eq!(after("p", 0).error, None);

        hub.came_not("p", "ka", "a.nef".into(), Fault::Damaged);
        assert_eq!(hub.failed_from("p", Duration::ZERO), None, "not named for ever");
        assert_eq!(after("p", 0).error, None);
    }

    /// A hub whose session notes the thumbnails that came and the files said to be missing, and answers `Wants` with what
    /// `again` returns.
    fn noting(again: impl Fn() -> Vec<Want> + Send + Sync + 'static) -> (Arc<Hub>, Arc<std::sync::Mutex<Vec<String>>>) {
        let hub = Arc::new(super::super::testing::hub(None));
        let told = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (weak, notes) = (Arc::downgrade(&hub), told.clone());
        let session = move || {
            let Some(hub) = weak.upgrade() else { return };
            let jobs = std::mem::take(&mut *lock(&hub.jobs));
            for job in jobs {
                match job {
                    Job::Got { key, .. } => lock(&notes).push(key),
                    Job::Missing { key, .. } => lock(&notes).push(format!("missing {key}")),
                    Job::Wants { reply, .. } => reply.send(again()).unwrap(),
                    _ => panic!("a job these tests don't make"),
                }
            }
        };
        *lock(&hub.waker) = Some(Arc::new(session));
        (hub, told)
    }

    fn thumbs(dir: &Path, n: usize) -> Vec<Want> {
        (0..n).map(|i| Want { key: format!("k{i:04}"), depth: Depth::Thumb, dest: dir.join(format!("t{i:04}.lcsp")) }).collect()
    }

    /// The next `Gets`, as the keys it names.
    fn gets(ch: &mut Channel) -> Vec<String> {
        match recv(ch).unwrap() {
            Msg::Gets { wants } => wants.into_iter().map(|g| g.key).collect(),
            m => panic!("not a request: {m:?}"),
        }
    }

    fn give(ch: &mut Channel, key: &str, depth: Depth, bytes: &[u8]) {
        let g = Get { key: key.into(), depth, offset: 0, restated: false };
        assert!(send_file(ch, &mut std::io::Cursor::new(bytes), &g, bytes.len() as u64, None).unwrap());
    }

    fn no_parts(dir: &Path) -> bool {
        std::fs::read_dir(dir).unwrap().all(|e| e.unwrap().path().extension().is_none_or(|x| x != "part"))
    }

    /// The next thumbnails are asked for before the first have come, so a slow line isn't waited for between them; no
    /// more than [`AHEAD`] are ever on their way, and a file the other side hasn't got among them holds nothing up.
    #[test]
    fn thumbnails_are_asked_for_ahead() {
        let dir = lcc_testkit::TempDir::new("lc-sync-ahead");
        let bytes = super::super::testing::proxy_bytes(64, 40, true);
        let (mut mine, mut theirs) = channels();
        let file = bytes.clone();
        let sender = std::thread::spawn(move || {
            let mut asked: VecDeque<String> = gets(&mut theirs).into();
            // nothing is answered yet, and more is asked for
            assert!(theirs.wait_readable(Duration::from_secs(10)).unwrap(), "no second request before the first file");
            let (mut most, mut messages) = (0, vec![asked.len()]);
            let mut turn = false;
            let mut i = 0;
            while !turn {
                while theirs.wait_readable(Duration::from_millis(if asked.is_empty() { 10_000 } else { 20 })).unwrap() {
                    match recv(&mut theirs).unwrap() {
                        Msg::Gets { wants } => {
                            messages.push(wants.len());
                            asked.extend(wants.into_iter().map(|g| g.key));
                        }
                        Msg::Turn => {
                            turn = true;
                            break;
                        }
                        m => panic!("out of turn: {m:?}"),
                    }
                }
                most = most.max(asked.len());
                if let Some(key) = asked.pop_front() {
                    i += 1;
                    match i % 9 {
                        0 => send(&mut theirs, &Msg::NotHere { key, depth: Depth::Thumb, later: true }).unwrap(),
                        5 if i < 20 => send(&mut theirs, &Msg::NotHere { key, depth: Depth::Thumb, later: false }).unwrap(),
                        _ => give(&mut theirs, &key, Depth::Thumb, &file),
                    }
                }
            }
            (most, messages)
        });
        let (hub, told) = noting(Vec::new);
        let wants = thumbs(&dir, 300);
        let files = fetch_for(&hub, &peer(), &mut mine, wants.clone(), &mut Moved::default(), Duration::from_secs(60)).unwrap();
        send(&mut mine, &Msg::Turn).unwrap();
        let (most, messages) = sender.join().unwrap();
        assert!(most > MAX_GETS && most <= AHEAD, "{most} files on their way at most");
        assert!(messages.iter().all(|n| *n <= MAX_GETS), "{messages:?}");
        assert_eq!(files, 300 - 300 / 9 - 2);
        assert_eq!(wants.iter().filter(|w| w.dest.is_file()).count(), files);
        assert_eq!(lock(&told).len(), files + 2);
        assert!(no_parts(&dir));
    }

    /// The real sender, which answers each message in turn (26.52.1's is the same), gives all of them.
    #[test]
    fn a_sender_that_answers_in_turn_gives_all_that_was_asked_ahead() {
        let dir = lcc_testkit::TempDir::new("lc-sync-ahead-old");
        let bytes = super::super::testing::proxy_bytes(64, 40, true);
        let src = dir.join("src.lcsp");
        std::fs::write(&src, &bytes).unwrap();
        let wants = thumbs(&dir, 300);
        let here: Vec<(String, PathBuf, String)> = wants.iter().map(|w| (w.key.clone(), src.clone(), String::new())).collect();
        let (mut mine, mut theirs) = channels();
        let sender = std::thread::spawn(move || serve_until_turn(&answering(here).0, &peer(), &mut theirs, &mut Moved::default()));
        let (hub, told) = noting(Vec::new);
        let files = fetch_for(&hub, &peer(), &mut mine, wants.clone(), &mut Moved::default(), Duration::from_secs(60)).unwrap();
        send(&mut mine, &Msg::Turn).unwrap();
        assert_eq!((files, sender.join().unwrap().unwrap(), lock(&told).len()), (300, 300, 300));
        assert!(wants.iter().all(|w| std::fs::read(&w.dest).is_ok_and(|b| b == bytes)));
    }

    /// A turn that has taken long asks for no more: what is on its way comes, and the rest waits for the next.
    #[test]
    fn a_long_turn_asks_for_no_more() {
        let dir = lcc_testkit::TempDir::new("lc-sync-turn");
        let bytes = super::super::testing::proxy_bytes(64, 40, true);
        let (mut mine, mut theirs) = channels();
        let sender = std::thread::spawn(move || {
            let first = gets(&mut theirs);
            for k in &first {
                give(&mut theirs, k, Depth::Thumb, &bytes);
            }
            assert!(matches!(recv(&mut theirs).unwrap(), Msg::Turn), "asked for more");
            first.len()
        });
        let files = fetch_for(&noting(Vec::new).0, &peer(), &mut mine, thumbs(&dir, 300), &mut Moved::default(), Duration::ZERO).unwrap();
        send(&mut mine, &Msg::Turn).unwrap();
        assert_eq!((files, sender.join().unwrap()), (MAX_GETS, MAX_GETS));
    }

    /// The connection goes while files asked ahead are on their way: what came is whole and in place, and nothing else is
    /// left behind.
    #[test]
    fn a_connection_lost_with_files_on_their_way_leaves_no_broken_file() {
        let dir = lcc_testkit::TempDir::new("lc-sync-ahead-cut");
        let bytes = super::super::testing::proxy_bytes(64, 40, true);
        let (mut mine, mut theirs) = channels();
        let file = bytes.clone();
        let sender = std::thread::spawn(move || {
            let mut asked = gets(&mut theirs);
            asked.extend(gets(&mut theirs));
            for k in asked.iter().take(70) {
                give(&mut theirs, k, Depth::Thumb, &file);
            }
            // announced, and never sent
            let key = asked.get(70).unwrap().clone();
            send(&mut theirs, &Msg::Blob { key, depth: Depth::Thumb, size: file.len() as u64, offset: 0, sha1: None }).unwrap();
        });
        let (hub, told) = noting(Vec::new);
        let wants = thumbs(&dir, 300);
        assert!(fetch_for(&hub, &peer(), &mut mine, wants.clone(), &mut Moved::default(), Duration::from_secs(60)).is_err());
        sender.join().unwrap();
        // (the last on their way may go with the connection)
        let came = lock(&told).iter().filter(|k| !k.starts_with("missing")).count();
        assert!((MAX_GETS..=70).contains(&came), "{came}");
        assert!(wants.iter().take(came).all(|w| std::fs::read(&w.dest).is_ok_and(|b| b == bytes)));
        assert!(wants.iter().skip(came).all(|w| !w.dest.exists()), "nothing is in place that wasn't said to have come");
        assert!(no_parts(&dir));
    }

    /// A photo opened while thumbnails are on their way is asked for next, behind those alone, and nothing on its way is
    /// asked for twice.
    #[test]
    fn a_photo_opened_meanwhile_comes_after_what_is_on_its_way() {
        let dir = lcc_testkit::TempDir::new("lc-sync-ahead-open");
        let thumb = super::super::testing::proxy_bytes(64, 40, true);
        let preview = super::super::testing::proxy_bytes(64, 40, false);
        let wants = thumbs(&dir, 300);
        let opened = Want { key: "opened".into(), depth: Depth::Preview, dest: dir.join("opened.lcsp") };
        // (as the session would: the opened photo first, then all still wanted, some of it on its way already)
        let again: Vec<Want> = std::iter::once(opened).chain(wants.iter().skip(1).cloned()).collect();
        let (hub, _) = noting(move || again.clone());
        let (mut mine, mut theirs) = channels();
        let flag = hub.clone();
        let sender = std::thread::spawn(move || {
            let mut asked: VecDeque<String> = gets(&mut theirs).into();
            asked.extend(gets(&mut theirs));
            flag.replan.store(true, Ordering::SeqCst);
            let mut order = Vec::new();
            loop {
                while theirs.wait_readable(Duration::from_millis(if asked.is_empty() { 10_000 } else { 20 })).unwrap() {
                    match recv(&mut theirs).unwrap() {
                        Msg::Gets { wants } => asked.extend(wants.into_iter().map(|g| g.key)),
                        Msg::Turn => return order,
                        m => panic!("out of turn: {m:?}"),
                    }
                }
                if let Some(key) = asked.pop_front() {
                    let (depth, bytes) = if key == "opened" { (Depth::Preview, &preview) } else { (Depth::Thumb, &thumb) };
                    give(&mut theirs, &key, depth, bytes);
                    order.push(key);
                }
            }
        });
        let files = fetch_for(&hub, &peer(), &mut mine, wants, &mut Moved::default(), Duration::from_secs(60)).unwrap();
        send(&mut mine, &Msg::Turn).unwrap();
        let order = sender.join().unwrap();
        assert_eq!(files, 301);
        assert!(order.iter().position(|k| k == "opened").unwrap() <= AHEAD, "{:?}", order.iter().position(|k| k == "opened"));
        assert_eq!(order.iter().collect::<std::collections::HashSet<_>>().len(), order.len(), "asked for once each");
    }

    /// A device that is still making the thumbnails is not asked for all there is: after a request's worth of them the
    /// turn ends. Files it says it hasn't got at all don't end it.
    #[test]
    fn a_device_still_making_files_is_not_asked_for_all_of_them() {
        for (later, asked) in [(true, AHEAD), (false, 300)] {
            let dir = lcc_testkit::TempDir::new("lc-sync-ahead-making");
            let (mut mine, mut theirs) = channels();
            let sender = std::thread::spawn(move || {
                let mut named = 0;
                loop {
                    match recv(&mut theirs).unwrap() {
                        Msg::Gets { wants } => {
                            named += wants.len();
                            for g in wants {
                                send(&mut theirs, &Msg::NotHere { key: g.key, depth: g.depth, later }).unwrap();
                            }
                        }
                        Msg::Turn => return named,
                        m => panic!("out of turn: {m:?}"),
                    }
                }
            });
            let files =
                fetch_for(&noting(Vec::new).0, &peer(), &mut mine, thumbs(&dir, 300), &mut Moved::default(), Duration::from_secs(60)).unwrap();
            send(&mut mine, &Msg::Turn).unwrap();
            assert_eq!((files, sender.join().unwrap()), (0, asked), "later: {later}");
        }
    }
}
